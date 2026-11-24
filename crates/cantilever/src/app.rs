//! Application state and the operations that change it.
//!
//! The UI follows an Elm-like loop: input becomes an action, the action
//! mutates [`App`], and the views render from it. Captures are parsed on
//! worker threads and arrive through a channel, as does every other piece of
//! work that grows with the size of a capture. A capture that is being
//! recorded (see [`crate::live`]) grows by what its reader heard on each tick.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use cantilever_core::cache::{self, CACHE_DIR};
use cantilever_core::capture::{CaptureId, LoadOptions, Progress, default_label, load_capture};
use cantilever_core::compare::{CompareBy, CompareRow, CompareTable, Preset, RowKey, compare};
use cantilever_core::dtc::DtcAnalysis;
use cantilever_core::filter::{Filter, FilterContext};
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::{J1939Analysis, NameTable};
use cantilever_core::playback::{CaptureSource, Engine, FrameSource, PlayState, compute_shifts};
use cantilever_core::project::{CaptureRef, Colour, Project, ProjectError, Protocol, autosave_path, project_dir};
use cantilever_core::undo::{Edit, History};
use cantilever_core::{Capture, analysis};
use cantilever_socketcan::{ApplyError, CanHost, CanInterface};
use ratatui::layout::Rect;

use crate::capture_view::CaptureUi;
use crate::config::Config;
use crate::dtc_view::DtcUi;
use crate::keymap::Keymap;
use crate::live::{LiveJob, LiveSession};
use crate::popup::{Confirm, ConfirmAction, LineKind, Popup};
use crate::rows::{TraceIndex, TraceStamp};
use crate::signals::SignalsUi;
use crate::theme::{ColourMode, Theme};
use crate::ui::bits::BitSel;
use crate::util::absolute_clean;

/// Read a project file the user named. Returns it with its own path; both
/// that and the paths in the project are absolute and free of `.` and `..`,
/// however the file was named and wherever its captures are relative to it.
pub fn load_project(path: &Path) -> Result<(Project, PathBuf), ProjectError> {
    let path = absolute_clean(path);
    let mut project = Project::load(&path)?;
    let files = project.captures.iter_mut().map(|c| &mut c.path);
    for p in files.chain(&mut project.j1939_names).chain(&mut project.dbc_settings.output) {
        *p = absolute_clean(p);
    }
    Ok((project, path))
}

/// The main views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The captures of the project and the CAN interfaces to record more from.
    Capture,
    Playback,
    Compare,
    /// The signals of the selected message, plotted.
    Signals,
    /// The J1939 trouble codes the captures report, and what is known of them.
    Dtc,
}

/// Which pane receives navigation keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The main table (strip `n` in stacked mode; in the Capture view the
    /// capture table and the interface list, see [`crate::capture_view`]).
    Main(usize),
    Inspector,
}

/// How several captures are shown in the Playback view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    Single,
    Stacked,
    Merged,
}

impl DisplayMode {
    pub fn name(self) -> &'static str {
        match self {
            DisplayMode::Single => "Single",
            DisplayMode::Stacked => "Stacked",
            DisplayMode::Merged => "Merged",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Id,
    Name,
    Rate,
    Count,
    LastChanged,
}

impl SortKey {
    pub const ALL: [SortKey; 5] = [SortKey::Id, SortKey::Name, SortKey::Rate, SortKey::Count, SortKey::LastChanged];

    pub fn name(self) -> &'static str {
        match self {
            SortKey::Id => "ID",
            SortKey::Name => "name",
            SortKey::Rate => "rate",
            SortKey::Count => "count",
            SortKey::LastChanged => "last changed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareSort {
    Score,
    Id,
    Name,
    Count,
    Rate,
    Jitter,
    Unique,
    Bits,
}

impl CompareSort {
    pub const ALL: [CompareSort; 8] = [
        CompareSort::Score,
        CompareSort::Id,
        CompareSort::Name,
        CompareSort::Count,
        CompareSort::Rate,
        CompareSort::Jitter,
        CompareSort::Unique,
        CompareSort::Bits,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CompareSort::Score => "diff score",
            CompareSort::Id => "ID",
            CompareSort::Name => "name",
            CompareSort::Count => "count",
            CompareSort::Rate => "rate",
            CompareSort::Jitter => "jitter",
            CompareSort::Unique => "unique payloads",
            CompareSort::Bits => "changing bits",
        }
    }
}

/// Loading state of one capture of the project.
pub enum SlotState {
    Loading(Arc<Progress>),
    Ready(Arc<Capture>),
    /// Loading failed; `missing` when the file does not exist.
    Failed {
        error: String,
        missing: bool,
    },
}

/// Runtime companion of a [`CaptureRef`].
pub struct Slot {
    /// Stable identity while slots are added and removed.
    pub uid: u64,
    pub state: SlotState,
    /// Takes part in Stacked / Merged playback.
    pub selected: bool,
    pub j1939: Option<Arc<J1939Analysis>>,
    /// The trouble codes its ECUs report, once they have been looked for.
    pub dtc: Option<Arc<DtcAnalysis>>,
    pub trace: TraceIndex,
    /// The reader that is recording the capture, while it is being recorded.
    pub live: Option<LiveSession>,
}

impl Slot {
    pub fn capture(&self) -> Option<&Arc<Capture>> {
        match &self.state {
            SlotState::Ready(c) => Some(c),
            _ => None,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, SlotState::Ready(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub kind: StatusKind,
    pub text: String,
    /// App clock value at which the message disappears.
    pub until: Duration,
}

/// Scroll and cursor state of one trace strip.
#[derive(Clone, Debug, Default)]
pub struct TraceView {
    /// Whether the view sticks to the playhead.
    pub follow: bool,
    /// Per slot: number of trace entries at or above the bottom of the window.
    pub ends: Vec<(usize, usize)>,
    /// Selected row, counted up from the bottom of the window.
    pub cursor: usize,
}

/// State of the Playback view.
pub struct PlaybackUi {
    pub mode: DisplayMode,
    /// Trace (chronological) instead of Monitor (per ID).
    pub trace: bool,
    pub sort: SortKey,
    pub reverse: bool,
    pub hide_static: bool,
    pub binary: bool,
    pub j1939_columns: bool,
    pub group_pgn: bool,
    /// Folded PGN groups.
    pub folded: BTreeSet<u32>,
    /// Cursor is on the parent row of this PGN group.
    pub on_group: Option<u32>,
    /// First visible row per strip.
    pub scroll: Vec<usize>,
    /// First strip on screen when there are more than fit (Stacked mode).
    pub strip_offset: usize,
    pub traces: Vec<TraceView>,
    /// Collapse J1939 transport sessions into one trace entry.
    pub collapse_tp: bool,
    /// Capture-local times marked for "align on event", per slot uid.
    pub align_marks: Vec<(u64, u64)>,
}

/// State of the message diff detail inside the Compare view.
pub struct DetailState {
    pub keys: Vec<MessageKey>,
    pub sel: BitSel,
    /// Per ready slot: detail of the message in that capture.
    pub details: Vec<(usize, Option<analysis::MessageDetail>)>,
    /// First capture column shown.
    pub col_offset: usize,
    /// Which member key (PGN rows) is shown.
    pub member: usize,
}

/// State of the Compare view. Its cursor is on the row of the selected
/// message ([`App::sel_key`]), which is the same message in every view.
pub struct CompareUi {
    pub table: Option<CompareTable>,
    /// Slots the table's capture columns correspond to.
    pub table_slots: Vec<usize>,
    pub dirty: bool,
    pub scroll: usize,
    /// Capture column under the cursor (index into `table_slots`).
    pub col: usize,
    pub col_offset: usize,
    /// Reference capture, as a slot uid.
    pub reference: Option<u64>,
    pub by: CompareBy,
    pub preset: usize,
    pub sort: CompareSort,
    pub reverse: bool,
    pub detail: Option<DetailState>,
}

pub struct InspectorUi {
    pub visible: bool,
    /// Item under the cursor when the Inspector has the focus, as an index
    /// into [`App::inspector_items`].
    pub cursor: usize,
    pub scroll: usize,
    /// The message the cursor belongs to.
    pub(crate) key: Option<MessageKey>,
}

/// Screen areas from the last draw, for mouse hit-testing and paging.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub tabs: Vec<(Rect, View)>,
    /// Body rows of each main table strip.
    pub strips: Vec<Rect>,
    pub scrubber: Rect,
    pub inspector: Rect,
    pub screen: Rect,
    /// Lanes of the Signals view with the row each belongs to.
    pub lanes: Vec<(Rect, usize)>,
    /// Where the Signals view plots time, and the timeline span it shows there.
    pub plot: Option<(Rect, u64, u64)>,
}

/// Captures up to this many frames are processed on the UI thread, where a
/// full scan takes a few milliseconds; larger ones go to a worker thread.
pub const SYNC_LIMIT: usize = 100_000;

/// A capture together with the analysis that is prepared off the UI thread.
pub(crate) struct Analysed {
    capture: Capture,
    j1939: J1939Analysis,
}

impl Analysed {
    fn new(capture: Capture) -> Analysed {
        let j1939 = J1939Analysis::analyze(&capture);
        Analysed { capture, j1939 }
    }
}

/// Facts about a freshly parsed file, reported when it arrives.
pub(crate) struct LoadSummary {
    frames: usize,
    keys: usize,
    malformed: u64,
    truncated: bool,
    delta_timestamps: bool,
    sha256: Option<String>,
}

/// Results of work done on worker threads.
pub(crate) enum WorkerMsg {
    /// A file was parsed: one capture, or one per interface when splitting on load.
    Loaded { uid: u64, result: Result<(LoadSummary, Vec<Analysed>), (String, bool)> },
    /// A trace index for the capture at address `capture`; `None` when cancelled.
    Trace { uid: u64, capture: usize, stamp: TraceStamp, list: Option<Vec<u32>> },
    /// A capture was split by interface.
    Split { uid: u64, capture: usize, parts: Vec<Analysed> },
    /// A job without a result of its own finished; the text goes to the status line.
    Finished { result: Result<String, String> },
    /// `sudo` said something while an attempt to set up a CAN interface waits for it.
    SudoSaid { ticket: u64, line: String },
    /// `sudo` waits for an answer to a question of its own before it lets that attempt go on.
    SudoAsked { ticket: u64, question: String, again: bool },
    /// An attempt to set up a CAN interface finished: how it went, and how
    /// the interfaces are set now.
    Configured { ticket: u64, result: Result<(), ApplyError>, interfaces: Result<Vec<CanInterface>, String> },
}

/// The whole application.
pub struct App {
    pub project: Project,
    pub project_path: Option<PathBuf>,
    pub dirty: bool,
    pub history: History,
    pub config: Config,
    pub theme: Theme,
    pub keymap: Keymap,

    /// Runtime state per `project.captures` entry.
    pub slots: Vec<Slot>,
    pub engine: Engine,
    /// Engine source index per slot.
    pub source_of_slot: Vec<Option<usize>>,
    /// Slot shown in Single mode / owning the cursor.
    pub current: usize,
    /// The user chose `current` explicitly; until then the first loaded capture is shown.
    pub current_pinned: bool,
    next_uid: u64,
    pub(crate) worker_tx: Sender<WorkerMsg>,
    worker_rx: Receiver<WorkerMsg>,
    /// Background jobs (other than loads) whose result has not arrived yet.
    jobs: usize,
    /// Threads writing files; joined before the program exits.
    writers: Vec<std::thread::JoinHandle<()>>,
    /// Captures with more frames than this are processed on worker threads.
    pub sync_limit: usize,

    pub view: View,
    pub focus: Focus,
    pub filter: Filter,
    /// Bumped whenever filter results may have changed.
    pub filter_gen: u64,
    /// The selected message: the one under the cursor of Playback and of
    /// Compare, the one the Signals view plots, and the one the Inspector
    /// and annotation actions refer to. It is the same in all of them.
    pub sel_key: Option<MessageKey>,
    /// The selection made on the user's behalf: the first row of a table,
    /// for as long as the user has not chosen a message (see
    /// [`App::select_key`]).
    pub(crate) auto_sel: Option<MessageKey>,
    /// Rows marked for bulk tagging.
    pub marked: BTreeSet<MessageKey>,
    pub capture_ui: CaptureUi,
    pub dtc_ui: DtcUi,
    pub playback: PlaybackUi,
    pub compare: CompareUi,
    pub signals: SignalsUi,
    pub inspector: InspectorUi,
    /// Open dialogs, topmost last.
    pub popups: Vec<Popup>,
    /// Parsed DBC files waiting to be merged, one after the other.
    pub(crate) pending_imports: VecDeque<(PathBuf, cantilever_dbc::Imported)>,
    pub status: Option<Status>,
    pub names: Option<NameTable>,
    pub layout: Layout,
    /// Monotonic time since start, advanced by [`App::tick`].
    pub clock: Duration,
    last_autosave: Duration,
    /// Text to hand to the terminal clipboard after the next draw.
    pub clipboard: Option<String>,
    /// Split multi-interface captures into one capture per interface as they load.
    pub split_on_load: bool,
    /// The machine's CAN interfaces: where live captures come from.
    pub can: Arc<dyn CanHost>,
    /// The interface that was captured from last, which the dialog offers first.
    pub(crate) last_live_iface: Option<String>,
    /// Numbers the attempts to set up an interface.
    pub(crate) live_ticket: u64,
    /// The attempt that is running.
    pub(crate) live_job: Option<LiveJob>,
    /// App clock when the comparison was last refreshed for a growing capture.
    pub(crate) live_compared: Duration,
    /// Draw the whole screen anew, not only what changed: something other
    /// than this program may have written to the terminal.
    pub repaint: bool,
    pub quit: bool,
}

impl App {
    pub fn new(config: Config) -> App {
        let (worker_tx, worker_rx) = channel();
        let theme = Theme::new(config.theme.unwrap_or_else(ColourMode::detect));
        let keymap = Keymap::with_overrides(&config.key_overrides).unwrap_or_default();
        let history = History::new(config.undo_levels);
        App {
            project: Project::new(),
            project_path: None,
            dirty: false,
            history,
            config,
            theme,
            keymap,
            slots: Vec::new(),
            engine: Engine::new(Vec::new()),
            source_of_slot: Vec::new(),
            current: 0,
            current_pinned: false,
            next_uid: 1,
            worker_tx,
            worker_rx,
            jobs: 0,
            writers: Vec::new(),
            sync_limit: SYNC_LIMIT,
            view: View::Playback,
            focus: Focus::Main(0),
            filter: Filter::all(),
            filter_gen: 0,
            sel_key: None,
            auto_sel: None,
            marked: BTreeSet::new(),
            capture_ui: CaptureUi::default(),
            dtc_ui: DtcUi::default(),
            playback: PlaybackUi {
                mode: DisplayMode::Single,
                trace: false,
                sort: SortKey::Id,
                reverse: false,
                hide_static: false,
                binary: false,
                j1939_columns: false,
                group_pgn: false,
                folded: BTreeSet::new(),
                on_group: None,
                scroll: vec![0],
                strip_offset: 0,
                traces: vec![TraceView { follow: true, ..Default::default() }],
                collapse_tp: true,
                align_marks: Vec::new(),
            },
            compare: CompareUi {
                table: None,
                table_slots: Vec::new(),
                dirty: true,
                scroll: 0,
                col: 0,
                col_offset: 0,
                reference: None,
                by: CompareBy::Id,
                preset: 0,
                sort: CompareSort::Score,
                reverse: false,
                detail: None,
            },
            signals: SignalsUi::default(),
            inspector: InspectorUi { visible: false, cursor: 0, scroll: 0, key: None },
            popups: Vec::new(),
            pending_imports: VecDeque::new(),
            status: None,
            names: None,
            layout: Layout::default(),
            clock: Duration::ZERO,
            last_autosave: Duration::ZERO,
            clipboard: None,
            split_on_load: false,
            can: Arc::new(cantilever_socketcan::System),
            last_live_iface: None,
            live_ticket: 0,
            live_job: None,
            live_compared: Duration::ZERO,
            repaint: false,
            quit: false,
        }
    }

    // ---------------------------------------------------------------- status

    pub fn set_status(&mut self, kind: StatusKind, text: impl Into<String>) {
        let secs = match kind {
            StatusKind::Info => 5,
            StatusKind::Warn => 8,
            StatusKind::Error => 12,
        };
        let text = text.into();
        match kind {
            StatusKind::Error => tracing::error!("{text}"),
            StatusKind::Warn => tracing::warn!("{text}"),
            StatusKind::Info => tracing::debug!("{text}"),
        }
        self.status = Some(Status { kind, text, until: self.clock + Duration::from_secs(secs) });
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.set_status(StatusKind::Info, text);
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.set_status(StatusKind::Warn, text);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.set_status(StatusKind::Error, text);
    }

    // -------------------------------------------------------------- captures

    pub fn capture(&self, slot: usize) -> Option<&Arc<Capture>> {
        self.slots.get(slot).and_then(|s| s.capture())
    }

    /// Indices of slots whose capture is loaded.
    pub fn ready_slots(&self) -> Vec<usize> {
        (0..self.slots.len()).filter(|&i| self.slots[i].is_ready()).collect()
    }

    pub fn label(&self, slot: usize) -> &str {
        self.project.captures.get(slot).map_or("?", |c| c.label.as_str())
    }

    pub fn colour(&self, slot: usize) -> Colour {
        self.project.captures.get(slot).map_or(Colour::Gray, |c| c.colour)
    }

    pub fn slot_by_uid(&self, uid: u64) -> Option<usize> {
        self.slots.iter().position(|s| s.uid == uid)
    }

    /// Whether any capture is still being parsed.
    pub fn is_loading(&self) -> bool {
        self.slots.iter().any(|s| matches!(s.state, SlotState::Loading(_)))
    }

    pub(crate) fn new_slot(&mut self, state: SlotState) -> Slot {
        let uid = self.next_uid;
        self.next_uid += 1;
        Slot { uid, state, selected: true, j1939: None, dtc: None, trace: TraceIndex::default(), live: None }
    }

    fn cache_dir(&self) -> Option<PathBuf> {
        if !self.config.cache {
            return None;
        }
        let base = match &self.project_path {
            Some(p) => project_dir(p),
            None => std::env::current_dir().ok()?,
        };
        Some(base.join(CACHE_DIR))
    }

    fn spawn_load(&mut self, slot: usize) {
        let Some(cref) = self.project.captures.get(slot) else { return };
        let progress = Arc::new(Progress::default());
        self.slots[slot].state = SlotState::Loading(progress.clone());
        let uid = self.slots[slot].uid;
        let path = cref.path.clone();
        let opts =
            LoadOptions { iface_filter: cref.iface.clone(), label: Some(cref.label.clone()), ..Default::default() };
        let cache_dir = self.cache_dir();
        let split = self.split_on_load;
        let tx = self.worker_tx.clone();
        let id = CaptureId(uid as u32);
        std::thread::Builder::new()
            .name("cantilever-load".into())
            .spawn(move || {
                // Whatever happens in here, the slot must not stay "loading" forever.
                let load = std::panic::AssertUnwindSafe(|| {
                    let capture = match &cache_dir {
                        Some(dir) => cache::load_capture_cached(&path, id, &opts, Some(&progress), dir),
                        None => load_capture(&path, id, &opts, Some(&progress)),
                    }
                    .map_err(|e| (e.to_string(), !path.exists()))?;
                    let summary = LoadSummary {
                        frames: capture.frames.len(),
                        keys: capture.key_count(),
                        malformed: capture.parse_error_count,
                        truncated: capture.truncated,
                        delta_timestamps: capture.delta_timestamps,
                        sha256: capture.sha256.clone(),
                    };
                    let captures = if split && capture.interfaces.len() > 1 {
                        let parts = capture.split_by_interface(|| id);
                        drop(capture);
                        parts.into_iter().map(Analysed::new).collect()
                    } else {
                        vec![Analysed::new(capture)]
                    };
                    Ok((summary, captures))
                });
                let result = std::panic::catch_unwind(load).unwrap_or_else(|_| {
                    Err(("internal error while reading the file (see the log file)".to_string(), false))
                });
                let _ = tx.send(WorkerMsg::Loaded { uid, result });
            })
            .expect("spawn loader thread");
    }

    /// Run `work` on a worker thread; its message is handled by a later [`App::tick`].
    pub(crate) fn spawn_job(
        &mut self,
        work: impl FnOnce() -> WorkerMsg + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let tx = self.worker_tx.clone();
        self.jobs += 1;
        std::thread::Builder::new()
            .name("cantilever-job".into())
            .spawn(move || {
                // Exactly one message per job, so the job count stays right.
                let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .unwrap_or_else(|_| WorkerMsg::Finished { result: Err("a background task failed".to_string()) });
                let _ = tx.send(msg);
            })
            .expect("spawn worker thread")
    }

    /// Run a job that writes a file. Unlike other jobs it is allowed to
    /// finish when the user quits in the meantime.
    pub(crate) fn spawn_writer(&mut self, work: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let handle = self.spawn_job(move || WorkerMsg::Finished { result: work() });
        self.writers.retain(|h| !h.is_finished());
        self.writers.push(handle);
    }

    /// Whether files are still being written in the background.
    pub fn is_writing(&self) -> bool {
        self.writers.iter().any(|h| !h.is_finished())
    }

    /// Wait for files that are still being written, and return the reports
    /// the user has not seen on the status line yet.
    pub fn finish_writers(&mut self) -> Vec<Result<String, String>> {
        for handle in self.writers.drain(..) {
            let _ = handle.join();
        }
        let mut reports = Vec::new();
        while let Ok(msg) = self.worker_rx.try_recv() {
            if let WorkerMsg::Finished { result } = msg {
                reports.push(result);
            }
        }
        reports
    }

    /// Add a capture file to the project and start parsing it in the background.
    ///
    /// A relative path is resolved against the working directory; what the
    /// project keeps is absolute and free of `.` and `..`.
    pub fn add_capture_path(&mut self, path: &Path, iface: Option<String>) -> usize {
        let path = absolute_clean(path);
        let mut label = default_label(&path);
        if let Some(i) = &iface {
            label = format!("{label}:{i}");
        }
        let label = self.project.unique_label(&label);
        let colour = Colour::auto(self.project.captures.len());
        self.project.captures.push(CaptureRef {
            path,
            label,
            colour,
            offset_us: 0,
            iface,
            bitrate: None,
            sha256: None,
        });
        let slot = self.new_slot(SlotState::Failed { error: String::new(), missing: false });
        self.slots.push(slot);
        self.source_of_slot.push(None);
        let index = self.slots.len() - 1;
        self.spawn_load(index);
        self.dirty = true;
        // In the Capture view the cursor goes to what was just added.
        self.capture_ui.cursor = index;
        index
    }

    /// Add an already parsed capture at the end of the project.
    pub fn add_capture_ready(&mut self, capture: Capture, cref: CaptureRef) -> usize {
        let index = self.slots.len();
        self.insert_capture_ready(index, capture, cref)
    }

    /// Add an already parsed capture as slot `index`.
    pub fn insert_capture_ready(&mut self, index: usize, mut capture: Capture, cref: CaptureRef) -> usize {
        let index = index.min(self.slots.len());
        let mut slot = self.new_slot(SlotState::Failed { error: String::new(), missing: false });
        capture.id = CaptureId(slot.uid as u32);
        slot.state = SlotState::Ready(Arc::new(capture));
        self.project.captures.insert(index, cref);
        self.slots.insert(index, slot);
        // Keep showing the capture that was current.
        if index <= self.current && self.slots.len() > 1 {
            self.current += 1;
        }
        self.rebuild_engine();
        index
    }

    /// Re-parse a capture from disk.
    pub fn reload_capture(&mut self, slot: usize) {
        if self.is_recording(slot) {
            // The file is still being written, and what it holds is on display already.
            self.warn(format!(
                "{} is still being recorded: stop the capture before reading it again",
                self.label(slot)
            ));
            return;
        }
        if slot < self.slots.len() {
            self.slots[slot].j1939 = None;
            self.slots[slot].dtc = None;
            self.slots[slot].trace = TraceIndex::default();
            self.spawn_load(slot);
            self.rebuild_engine();
        }
    }

    /// Remove a capture from the project.
    pub fn remove_capture(&mut self, slot: usize) {
        if slot >= self.slots.len() {
            return;
        }
        let label = self.project.captures[slot].label.clone();
        let uid = self.slots[slot].uid;
        self.project.captures.remove(slot);
        self.slots.remove(slot);
        self.source_of_slot.remove(slot);
        self.project.bookmarks.retain(|b| b.capture != label);
        self.playback.align_marks.retain(|(u, _)| *u != uid);
        if self.compare.reference == Some(uid) {
            self.compare.reference = None;
        }
        // Keep showing the capture that was current, if it is still there.
        if slot < self.current {
            self.current -= 1;
        }
        if self.current >= self.slots.len() {
            self.current = self.slots.len().saturating_sub(1);
        }
        // The cursor of the Capture view stays on the capture it was on, or on what took its place.
        if slot < self.capture_ui.cursor {
            self.capture_ui.cursor -= 1;
        }
        self.capture_ui.cursor = self.capture_ui.cursor.min(self.slots.len().saturating_sub(1));
        self.dirty = true;
        self.rebuild_engine();
    }

    /// Replace a multi-interface capture with one capture per interface.
    /// Large captures are split on a worker thread and replaced when ready.
    pub fn split_interfaces(&mut self, slot: usize) -> Result<(), String> {
        let cap = self.capture(slot).cloned().ok_or("capture is not loaded")?;
        if cap.interfaces.len() < 2 {
            return Err(format!("`{}` has only one interface", self.label(slot)));
        }
        let split = move |cap: &Capture| -> Vec<Analysed> {
            cap.split_by_interface(|| cap.id).into_iter().map(Analysed::new).collect()
        };
        if cap.frames.len() <= self.sync_limit {
            let n = self.install_split(slot, split(&cap));
            self.info(format!("Split into {n} captures, one per interface"));
        } else {
            let uid = self.slots[slot].uid;
            self.info(format!("Splitting {} by interface in the background…", self.label(slot)));
            self.spawn_job(move || WorkerMsg::Split { uid, capture: Arc::as_ptr(&cap) as usize, parts: split(&cap) });
        }
        Ok(())
    }

    /// Put the per-interface `parts` in the place of the capture in `slot`.
    fn install_split(&mut self, slot: usize, parts: Vec<Analysed>) -> usize {
        let base = self.project.captures[slot].clone();
        let was_current = self.current == slot;
        let was_selected = self.slots[slot].selected;
        let was_reference = self.compare.reference == Some(self.slots[slot].uid);
        let cursor = self.capture_ui.cursor;
        self.remove_capture(slot);
        let n = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            let label = self.project.unique_label(&part.capture.label);
            let cref = CaptureRef {
                path: base.path.clone(),
                label,
                colour: if i == 0 { base.colour } else { Colour::auto(self.project.captures.len()) },
                offset_us: base.offset_us,
                iface: part.capture.interfaces.first().cloned(),
                bitrate: base.bitrate,
                sha256: base.sha256.clone(),
            };
            let index = self.insert_capture_ready(slot + i, part.capture, cref);
            self.slots[index].j1939 = Some(Arc::new(part.j1939));
            self.slots[index].selected = was_selected;
            if i == 0 && was_reference {
                self.compare.reference = Some(self.slots[index].uid);
            }
        }
        if was_current && n > 0 {
            self.current = slot;
        }
        // The cursor of the Capture view: on the first of the parts if it was on
        // the capture, and otherwise on the capture it was on.
        self.capture_ui.cursor = if cursor > slot { cursor + n.saturating_sub(1) } else { cursor };
        self.dirty = true;
        self.rebuild_engine();
        n
    }

    /// Whether `slot` still holds the capture a job was started for.
    fn holds(&self, slot: usize, capture: usize) -> bool {
        self.capture(slot).is_some_and(|c| Arc::as_ptr(c) as usize == capture)
    }

    fn poll_workers(&mut self) {
        let mut changed = false;
        while let Ok(msg) = self.worker_rx.try_recv() {
            let (uid, result) = match msg {
                WorkerMsg::Loaded { uid, result } => (uid, result),
                WorkerMsg::Trace { uid, capture, stamp, list } => {
                    self.jobs = self.jobs.saturating_sub(1);
                    if let Some(slot) = self.slot_by_uid(uid)
                        && self.holds(slot, capture)
                    {
                        self.slots[slot].trace.deliver(stamp, list);
                    }
                    continue;
                }
                WorkerMsg::Split { uid, capture, parts } => {
                    self.jobs = self.jobs.saturating_sub(1);
                    if let Some(slot) = self.slot_by_uid(uid)
                        && self.holds(slot, capture)
                    {
                        let label = self.label(slot).to_string();
                        let n = self.install_split(slot, parts);
                        self.info(format!("Split {label} into {n} captures, one per interface"));
                    }
                    continue;
                }
                WorkerMsg::Finished { result } => {
                    self.jobs = self.jobs.saturating_sub(1);
                    match result {
                        Ok(text) => self.info(text),
                        Err(text) => self.error(text),
                    }
                    continue;
                }
                WorkerMsg::SudoSaid { ticket, line } => {
                    self.sudo_said(ticket, line);
                    continue;
                }
                WorkerMsg::SudoAsked { ticket, question, again } => {
                    self.sudo_asked(ticket, question, again);
                    continue;
                }
                WorkerMsg::Configured { ticket, result, interfaces } => {
                    self.jobs = self.jobs.saturating_sub(1);
                    self.live_configured(ticket, result, interfaces);
                    continue;
                }
            };
            let Some(slot) = self.slot_by_uid(uid) else { continue };
            match result {
                Ok((summary, mut captures)) => {
                    let label = self.label(slot).to_string();
                    let mut notes = Vec::new();
                    if summary.malformed > 0 {
                        notes.push(format!("{} malformed lines (:errors)", summary.malformed));
                    }
                    if summary.truncated {
                        notes.push("truncated at the size limit".to_string());
                    }
                    if summary.delta_timestamps {
                        notes.push("delta timestamps".to_string());
                    }
                    let cref = &mut self.project.captures[slot];
                    if let (Some(old), Some(new)) = (&cref.sha256, &summary.sha256)
                        && old != new
                    {
                        notes.push("file changed since the project was saved".to_string());
                        self.dirty = true;
                    }
                    cref.sha256 = summary.sha256.clone();
                    let mut text = format!(
                        "Loaded {label}: {} frames, {} IDs",
                        crate::util::fmt_count(summary.frames as u64),
                        summary.keys
                    );
                    let first = self.ready_slots().is_empty();
                    let installed = if captures.len() == 1 {
                        let Analysed { capture, j1939 } = captures.remove(0);
                        self.slots[slot].state = SlotState::Ready(Arc::new(capture));
                        self.slots[slot].j1939 = Some(Arc::new(j1939));
                        self.slots[slot].dtc = None;
                        self.slots[slot].trace = TraceIndex::default();
                        slot..slot + 1
                    } else {
                        let was_dirty = self.dirty;
                        let n = self.install_split(slot, captures);
                        // Splitting as requested on the command line is not an edit.
                        self.dirty = was_dirty;
                        text.push_str(&format!(", split into {n} captures by interface"));
                        slot..slot + n
                    };
                    let hint = if first { self.j1939_hint(installed) } else { None };
                    if !notes.is_empty() {
                        self.warn(format!("{text} — {}", notes.join(", ")));
                    } else if let Some(hint) = hint {
                        self.info(format!("{text} — {hint}"));
                    } else {
                        self.info(text);
                    }
                }
                Err((error, missing)) => {
                    self.error(format!("Cannot load {}: {error}", self.label(slot)));
                    self.slots[slot].state = SlotState::Failed { error, missing };
                }
            }
            changed = true;
        }
        if changed {
            self.rebuild_engine();
        }
    }

    /// A suggestion to switch to J1939 when the captures in `slots` are almost entirely 29-bit.
    fn j1939_hint(&self, slots: std::ops::Range<usize>) -> Option<String> {
        if self.project.protocol != Protocol::Raw {
            return None;
        }
        let (mut frames, mut extended) = (0u64, 0u64);
        for cap in slots.filter_map(|s| self.capture(s)) {
            for (key, stats) in cap.keys().iter().filter_map(|k| cap.stats(*k).map(|s| (k, s))) {
                frames += stats.count;
                if key.extended {
                    extended += stats.count;
                }
            }
        }
        (frames > 0 && extended * 10 > frames * 9)
            .then(|| "mostly 29-bit IDs: this looks like J1939 (:protocol j1939)".to_string())
    }

    // ---------------------------------------------------------------- engine

    /// Rebuild the playback engine from the loaded captures, keeping the
    /// transport state.
    pub fn rebuild_engine(&mut self) {
        let transport = self.engine.transport();
        let ready = self.ready_slots();
        let params: Vec<(u64, i64)> = ready
            .iter()
            .map(|&s| (self.capture(s).unwrap().start_abs_us, self.project.captures[s].offset_us))
            .collect();
        let shifts = compute_shifts(&params, self.project.time_align);
        let sources: Vec<Box<dyn FrameSource>> = ready
            .iter()
            .zip(&shifts)
            .map(|(&s, &shift)| {
                Box::new(CaptureSource::new(self.capture(s).unwrap().clone(), shift)) as Box<dyn FrameSource>
            })
            .collect();
        self.source_of_slot = vec![None; self.slots.len()];
        for (i, &s) in ready.iter().enumerate() {
            self.source_of_slot[s] = Some(i);
        }
        self.engine = Engine::new(sources);
        // Until the user picks one, show the first capture in project order
        // (captures finish loading in any order).
        if !self.current_pinned || !self.slots.get(self.current).is_some_and(|s| s.is_ready()) {
            self.current = ready.first().copied().unwrap_or(0);
        }
        // Until the user selects a message, the selection is the first message
        // of the capture on display, whichever capture finished loading first.
        // (In Compare the cursor is on the row it was put on when the view was entered.)
        if self.selection_is_automatic() && (self.view != View::Compare || self.sel_key.is_none()) {
            self.auto_sel = self.capture(self.current).and_then(|c| c.keys().first().copied());
            self.sel_key = self.auto_sel;
        }
        self.apply_mode();
        self.engine.restore(transport);
        self.compare.dirty = true;
        self.filter_gen += 1;
    }

    /// Slots that take part in playback under the current display mode.
    pub fn active_slots(&self) -> Vec<usize> {
        match self.playback.mode {
            DisplayMode::Single => {
                if self.slots.get(self.current).is_some_and(|s| s.is_ready()) {
                    vec![self.current]
                } else {
                    Vec::new()
                }
            }
            _ => {
                let chosen: Vec<usize> = self.ready_slots().into_iter().filter(|&s| self.slots[s].selected).collect();
                if chosen.is_empty() && self.slots.get(self.current).is_some_and(|s| s.is_ready()) {
                    vec![self.current]
                } else {
                    chosen
                }
            }
        }
    }

    /// Strips of the Playback view: each is a list of slots shown together.
    pub fn strips(&self) -> Vec<Vec<usize>> {
        let active = self.active_slots();
        match self.playback.mode {
            DisplayMode::Stacked => active.into_iter().map(|s| vec![s]).collect(),
            _ => {
                if active.is_empty() {
                    Vec::new()
                } else {
                    vec![active]
                }
            }
        }
    }

    /// Tell the engine which sources are enabled and size per-strip state.
    pub fn apply_mode(&mut self) {
        let active = self.active_slots();
        let mut enabled = vec![false; self.engine.source_count()];
        for s in &active {
            if let Some(src) = self.source_of_slot[*s] {
                enabled[src] = true;
            }
        }
        self.engine.set_enabled(&enabled);
        let n = self.strips().len().max(1);
        self.playback.scroll.resize(n, 0);
        self.playback.traces.resize_with(n, || TraceView { follow: true, ..Default::default() });
        // In the Capture view the focus is on a pane of its own, not on a strip.
        if let Focus::Main(i) = self.focus
            && i >= n
            && self.view != View::Capture
        {
            self.focus = Focus::Main(0);
        }
    }

    /// The strip that has (or last had) the focus.
    pub fn focus_strip(&self) -> usize {
        match self.focus {
            Focus::Main(i) => i,
            Focus::Inspector => self.strips().iter().position(|s| s.contains(&self.current)).unwrap_or(0),
        }
    }

    pub fn source(&self, slot: usize) -> Option<usize> {
        self.source_of_slot.get(slot).copied().flatten()
    }

    /// Recompute timeline shifts after an offset or alignment change.
    pub fn update_shifts(&mut self) {
        let ready = self.ready_slots();
        let params: Vec<(u64, i64)> = ready
            .iter()
            .map(|&s| (self.capture(s).unwrap().start_abs_us, self.project.captures[s].offset_us))
            .collect();
        let shifts = compute_shifts(&params, self.project.time_align);
        for (&slot, &shift) in ready.iter().zip(&shifts) {
            if let Some(src) = self.source(slot) {
                self.engine.set_shift(src, shift);
            }
        }
        for t in &mut self.playback.traces {
            t.follow = true;
        }
    }

    /// J1939 analysis of a capture, computed on first use. That of a capture
    /// that is being recorded is continued with the frames that have arrived
    /// since, not begun again.
    pub fn j1939(&mut self, slot: usize) -> Option<Arc<J1939Analysis>> {
        let cap = self.capture(slot)?.clone();
        match &mut self.slots[slot].j1939 {
            Some(analysis) if cap.is_growing() && analysis.scanned() < cap.frames.len() => {
                Arc::make_mut(analysis).extend(&cap);
            }
            Some(_) => {}
            none => *none = Some(Arc::new(J1939Analysis::analyze(&cap))),
        }
        self.slots[slot].j1939.clone()
    }

    /// The trouble codes the ECUs of a capture report, looked for on first
    /// use. Like the J1939 analysis they are read from, those of a capture
    /// that is being recorded are continued with what has arrived since.
    pub fn dtcs(&mut self, slot: usize) -> Option<Arc<DtcAnalysis>> {
        let cap = self.capture(slot)?.clone();
        let transport = self.j1939(slot)?;
        match &mut self.slots[slot].dtc {
            Some(found) if found.scanned() < cap.frames.len() => Arc::make_mut(found).extend(&cap, &transport),
            Some(_) => {}
            none => *none = Some(Arc::new(DtcAnalysis::analyze(&cap, &transport))),
        }
        self.slots[slot].dtc.clone()
    }

    pub fn is_j1939(&self) -> bool {
        self.project.protocol == Protocol::J1939
    }

    // ------------------------------------------------------------- selection

    /// Make `key` the selected message because the user chose it. It then
    /// stays selected, in every view, until they choose another.
    pub fn select_key(&mut self, key: MessageKey) {
        self.sel_key = Some(key);
        self.auto_sel = None;
    }

    /// Whether the selection is still the one made on the user's behalf (or
    /// there is none), so that a table may put it on its first row.
    pub fn selection_is_automatic(&self) -> bool {
        self.sel_key.is_none() || self.sel_key == self.auto_sel
    }

    /// Keys an annotation action applies to: the marked rows, or the selected one.
    pub fn target_keys(&self) -> Vec<MessageKey> {
        if !self.marked.is_empty() {
            return self.marked.iter().copied().collect();
        }
        self.sel_key.into_iter().collect()
    }

    /// Every message key known from captures or annotations.
    pub fn all_keys(&self) -> BTreeSet<MessageKey> {
        let mut keys: BTreeSet<MessageKey> = self.project.messages.keys().copied().collect();
        for s in &self.slots {
            if let Some(c) = s.capture() {
                keys.extend(c.keys().iter().copied());
            }
        }
        keys
    }

    /// Longest payload of `key` in any loaded capture.
    pub fn max_len(&self, key: MessageKey) -> Option<u8> {
        self.slots.iter().filter_map(|s| s.capture()).filter_map(|c| c.stats(key)).map(|s| s.max_len).max()
    }

    /// The slot whose capture provides payloads for `key`: the current one
    /// if it has the key, otherwise the first that does.
    pub fn slot_with_key(&self, key: MessageKey) -> Option<usize> {
        if self.capture(self.current).is_some_and(|c| c.contains(key)) {
            return Some(self.current);
        }
        self.ready_slots().into_iter().find(|&s| self.capture(s).unwrap().contains(key))
    }

    /// Payload of `key` at the playhead in `slot`.
    pub fn payload_at_playhead(&self, slot: usize, key: MessageKey) -> Option<&[u8]> {
        let cap = self.capture(slot)?;
        let src = self.source(slot)?;
        if !self.engine.is_enabled(src) {
            return None;
        }
        let state = self.engine.key_state(src, key)?;
        (state.last_data != cantilever_core::capture::NONE).then(|| cap.data_at(state.last_data))
    }

    /// Payload for previews: at the playhead when available, otherwise the
    /// first frame of the key in any capture.
    pub fn sample_payload(&self, key: MessageKey) -> Option<Vec<u8>> {
        let slot = self.slot_with_key(key)?;
        if let Some(p) = self.payload_at_playhead(slot, key) {
            return Some(p.to_vec());
        }
        let cap = self.capture(slot)?;
        let first = cap.index(key)?.iter().find(|&&i| cap.frames[i as usize].is_data())?;
        Some(cap.data_at(*first).to_vec())
    }

    // ------------------------------------------------------------ annotation

    /// Apply an annotation edit as one undo step.
    pub fn commit(&mut self, label: impl Into<String>, edit: Option<Edit>) -> bool {
        let Some(edit) = edit else { return false };
        self.history.commit(&mut self.project, label, edit);
        self.after_edit();
        true
    }

    fn after_edit(&mut self) {
        self.dirty = true;
        self.filter_gen += 1;
    }

    pub fn undo(&mut self) {
        match self.history.undo(&mut self.project) {
            Some(label) => {
                self.after_edit();
                self.info(format!("Undid: {label}"));
            }
            None => self.info("Nothing to undo"),
        }
    }

    pub fn redo(&mut self) {
        match self.history.redo(&mut self.project) {
            Some(label) => {
                self.after_edit();
                self.info(format!("Redid: {label}"));
            }
            None => self.info("Nothing to redo"),
        }
    }

    // ---------------------------------------------------------------- filter

    pub fn set_filter(&mut self, text: &str) -> Result<(), String> {
        let filter = Filter::parse(text).map_err(|e| e.to_string())?;
        self.filter = filter;
        self.filter_gen += 1;
        for t in &mut self.playback.traces {
            t.follow = true;
            t.cursor = 0;
        }
        Ok(())
    }

    /// Message-level filter context for `key` as seen in `slot`.
    pub fn filter_ctx<'a>(&'a self, slot: usize, key: MessageKey, ifaces: &'a mut Vec<&'a str>) -> FilterContext<'a> {
        let mut ctx = FilterContext { key, annotation: self.project.annotation(key), ..Default::default() };
        if let Some(cap) = self.capture(slot) {
            ctx.capture = Some(self.label(slot));
            if let Some(stats) = cap.stats(key) {
                ctx.changing = Some(!stats.is_static());
                ctx.rate_hz = Some(stats.rate_hz());
                ctx.count = Some(stats.count);
                ctx.dlc = Some(stats.max_len);
                ifaces.extend(stats.ifaces.iter().filter_map(|&i| cap.interfaces.get(i as usize).map(String::as_str)));
            }
            ctx.data = self.payload_at_playhead(slot, key);
        }
        ctx.ifaces = Some(ifaces.as_slice());
        ctx
    }

    // --------------------------------------------------------------- compare

    /// Slot index of the reference capture.
    pub fn reference_slot(&self) -> Option<usize> {
        self.compare.reference.and_then(|uid| self.slot_by_uid(uid)).filter(|&s| self.slots[s].is_ready())
    }

    /// Make sure the comparison table reflects the loaded captures.
    pub fn ensure_compare(&mut self) {
        if !self.compare.dirty && self.compare.table.is_some() {
            return;
        }
        let slots = self.ready_slots();
        let caps: Vec<Arc<Capture>> = slots.iter().map(|&s| self.capture(s).unwrap().clone()).collect();
        let refs: Vec<&Capture> = caps.iter().map(|c| c.as_ref()).collect();
        let reference = self.reference_slot().and_then(|s| slots.iter().position(|&x| x == s)).unwrap_or(0);
        self.compare.table = Some(compare(&refs, reference, self.compare.by, &self.config.weights));
        self.compare.table_slots = slots;
        self.compare.col = self.compare.col.min(self.compare.table_slots.len().saturating_sub(1));
        self.compare.dirty = false;
    }

    pub fn presets(&self) -> [Preset; 6] {
        Preset::cycle(self.config.rate_change_percent)
    }

    /// Whether a comparison row passes the text filter.
    fn compare_row_matches(&self, row: &CompareRow) -> bool {
        if self.filter.is_all() {
            return true;
        }
        let cells: Vec<_> = row.cells.iter().flatten().collect();
        row.keys.iter().any(|&key| {
            let ctx = FilterContext {
                key,
                annotation: self.project.annotation(key),
                changing: Some(cells.iter().any(|c| c.unique_payloads > 1)),
                rate_hz: cells
                    .iter()
                    .map(|c| c.rate_hz)
                    .fold(None, |m: Option<f64>, r| Some(m.map_or(r, |m| m.max(r)))),
                count: cells.iter().map(|c| c.count).max(),
                dlc: cells.iter().map(|c| c.max_len).max(),
                ..Default::default()
            };
            self.filter.matches(&ctx)
        })
    }

    /// Name shown for a comparison row.
    pub fn row_name(&self, row: &CompareRow) -> String {
        if let Some(n) = row.keys.iter().find_map(|k| self.project.name(*k)) {
            return n.to_string();
        }
        if let RowKey::Pgn(pgn) = row.key {
            if let Some(n) = self.names.as_ref().and_then(|t| t.pgn_name(pgn)) {
                return n.to_string();
            }
            if let Some(n) = cantilever_core::j1939::protocol_pgn_name(pgn) {
                return n.to_string();
            }
        }
        String::new()
    }

    /// Indices into the table's rows after filter, preset and sort.
    pub fn compare_rows(&mut self) -> Vec<usize> {
        self.ensure_compare();
        let Some(table) = &self.compare.table else { return Vec::new() };
        let preset = self.presets()[self.compare.preset % 6];
        let reference = table.reference;
        let col = self.compare.col;
        let mut rows: Vec<usize> = (0..table.rows.len())
            .filter(|&i| preset.matches(&table.rows[i], reference) && self.compare_row_matches(&table.rows[i]))
            .collect();
        let cell = |i: usize| table.rows[i].cells.get(col).and_then(|c| c.as_ref());
        let num = |i: usize, f: &dyn Fn(&cantilever_core::compare::CellStats) -> f64| cell(i).map_or(-1.0, f);
        let sort = self.compare.sort;
        let names: BTreeMap<usize, String> = if sort == CompareSort::Name {
            rows.iter().map(|&i| (i, self.row_name(&table.rows[i]).to_lowercase())).collect()
        } else {
            BTreeMap::new()
        };
        rows.sort_by(|&a, &b| {
            let desc = |x: f64, y: f64| y.total_cmp(&x);
            let ord = match sort {
                CompareSort::Score => desc(table.rows[a].score, table.rows[b].score),
                CompareSort::Id => std::cmp::Ordering::Equal,
                CompareSort::Name => {
                    // Unnamed rows last.
                    let (x, y) = (&names[&a], &names[&b]);
                    x.is_empty().cmp(&y.is_empty()).then_with(|| x.cmp(y))
                }
                CompareSort::Count => desc(num(a, &|c| c.count as f64), num(b, &|c| c.count as f64)),
                CompareSort::Rate => desc(num(a, &|c| c.rate_hz), num(b, &|c| c.rate_hz)),
                CompareSort::Jitter => desc(num(a, &|c| c.jitter_us), num(b, &|c| c.jitter_us)),
                CompareSort::Unique => {
                    desc(num(a, &|c| c.unique_payloads as f64), num(b, &|c| c.unique_payloads as f64))
                }
                CompareSort::Bits => {
                    desc(num(a, &|c| c.changing_bits.count() as f64), num(b, &|c| c.changing_bits.count() as f64))
                }
            };
            ord.then_with(|| table.rows[a].key.cmp(&table.rows[b].key))
        });
        if self.compare.reverse {
            rows.reverse();
        }
        rows
    }

    // --------------------------------------------------------------- project

    /// Default location for a project that has not been saved yet.
    pub fn default_project_path(&self) -> PathBuf {
        let dir = self
            .project
            .captures
            .first()
            .and_then(|c| c.path.parent().map(Path::to_path_buf))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        dir.join("analysis.cantilever.toml")
    }

    /// Where autosaves go (next to the project, or the working directory for untitled ones).
    pub fn autosave_file(&self) -> PathBuf {
        match &self.project_path {
            Some(p) => autosave_path(p),
            None => PathBuf::from("untitled.cantilever.toml.autosave"),
        }
    }

    pub fn save_project(&mut self, path: &Path) -> Result<(), ProjectError> {
        self.project.save(path)?;
        let old_autosave = self.autosave_file();
        self.project_path = Some(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        self.dirty = false;
        let _ = std::fs::remove_file(old_autosave);
        let _ = std::fs::remove_file(self.autosave_file());
        Ok(())
    }

    /// Replace the current session with a project (already parsed).
    pub fn install_project(&mut self, project: Project, path: Option<PathBuf>) {
        // A capture that is being recorded belongs to the session that ends here: its file is finished first.
        self.stop_all_live();
        self.project = project;
        self.project_path = path;
        self.dirty = false;
        self.history.clear();
        self.marked.clear();
        self.sel_key = None;
        self.slots.clear();
        self.current = 0;
        self.compare.reference = None;
        self.playback.align_marks.clear();
        for i in 0..self.project.captures.len() {
            let exists = self.project.captures[i].path.exists();
            let state = SlotState::Failed {
                error: if exists { String::new() } else { "file not found".into() },
                missing: !exists,
            };
            let slot = self.new_slot(state);
            self.slots.push(slot);
            if exists {
                self.spawn_load(i);
            }
        }
        self.source_of_slot = vec![None; self.slots.len()];
        self.names = None;
        if let Some(p) = self.project.j1939_names.clone() {
            match NameTable::load(&p) {
                Ok(t) => self.names = Some(t),
                Err(e) => self.warn(format!("Cannot load J1939 names: {e}")),
            }
        }
        if self.is_j1939() {
            self.playback.j1939_columns = true;
        }
        let missing = self.slots.iter().filter(|s| matches!(s.state, SlotState::Failed { missing: true, .. })).count();
        if missing > 0 {
            self.warn(format!("{missing} capture file(s) not found — relocate them in the capture list (C)"));
        }
        self.rebuild_engine();
    }

    /// Open a project file from disk.
    pub fn open_project(&mut self, path: &Path) -> Result<(), ProjectError> {
        let (project, path) = load_project(path)?;
        self.install_project(project, Some(path));
        Ok(())
    }

    /// An autosave newer than the saved project (or any, for untitled sessions).
    pub fn pending_recovery(&self) -> Option<PathBuf> {
        let auto = self.autosave_file();
        let auto_time = std::fs::metadata(&auto).and_then(|m| m.modified()).ok()?;
        match &self.project_path {
            Some(p) => {
                // Saving removes the autosave, so one that is at least as new as
                // the project file holds changes that were never saved.
                let saved = std::fs::metadata(p).and_then(|m| m.modified()).ok();
                saved.is_none_or(|s| auto_time >= s).then_some(auto)
            }
            None => Some(auto),
        }
    }

    /// Ask whether to recover an autosave that is newer than the project just opened.
    pub fn offer_recovery(&mut self) {
        let Some(auto) = self.pending_recovery() else { return };
        self.popups.push(Popup::Confirm(Confirm {
            title: "Recover unsaved work?".into(),
            lines: vec![
                (
                    LineKind::Normal,
                    format!("An autosave exists that is newer than the saved project: {}", auto.display()),
                ),
                (LineKind::Dim, "Recovering loads it; you can still decide not to save.".into()),
            ],
            options: vec![
                ('r', "recover".into(), ConfirmAction::RecoverAutosave),
                ('d', "delete the autosave".into(), ConfirmAction::DiscardAutosave),
            ],
            scroll: 0,
        }));
    }

    /// Load the autosave over the current project.
    pub fn recover_autosave(&mut self) -> Result<(), ProjectError> {
        let auto = self.autosave_file();
        let mut project = Project::load(&auto)?;
        // Autosaves live next to the project, so relative paths resolve the same way.
        project.normalise();
        let path = self.project_path.clone();
        self.install_project(project, path);
        self.dirty = true;
        Ok(())
    }

    fn autosave(&mut self) {
        if self.config.autosave_secs == 0 || !self.dirty {
            // The interval runs from the first unsaved change.
            self.last_autosave = self.clock;
            return;
        }
        if self.clock - self.last_autosave < Duration::from_secs(self.config.autosave_secs) {
            return;
        }
        self.last_autosave = self.clock;
        let path = self.autosave_file();
        if let Err(e) = self.project.save(&path) {
            tracing::warn!("autosave failed: {e}");
        }
    }

    // ------------------------------------------------------------------ tick

    /// Advance time: collect loaded captures and what recordings heard, move
    /// the playhead, autosave.
    pub fn tick(&mut self, dt: Duration) {
        self.clock += dt;
        self.poll_workers();
        self.poll_live();
        self.live_dialog_tick();
        self.capture_view_tick();
        self.engine.tick(dt);
        if self.status.as_ref().is_some_and(|s| self.clock >= s.until) {
            self.status = None;
        }
        self.autosave();
    }

    /// Whether the screen changes without input (playback, loading,
    /// background work, a capture that is being recorded).
    pub fn animating(&self) -> bool {
        self.engine.state() == PlayState::Playing || self.is_busy() || self.slots.iter().any(|s| s.live.is_some())
    }

    /// Whether captures are loading or background jobs are running.
    pub fn is_busy(&self) -> bool {
        self.is_loading() || self.jobs > 0
    }

    /// Block until every capture has loaded and every background job has
    /// delivered its result (CLI and tests).
    pub fn wait_for_loads(&mut self) {
        while self.is_busy() {
            match self.worker_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(msg) => {
                    // Put it back through the normal path.
                    let _ = self.worker_tx.send(msg);
                    self.poll_workers();
                }
                Err(_) => self.poll_workers(),
            }
        }
        self.poll_workers();
    }
}
