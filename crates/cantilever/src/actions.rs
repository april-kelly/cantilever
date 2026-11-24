//! What happens when the user asks for something: key-bound actions and
//! `:` commands.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cantilever_core::Capture;
use cantilever_core::analysis;
use cantilever_core::compare::{CompareBy, RowKey, to_csv};
use cantilever_core::filter::{Filter, FilterContext};
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::{self, NameTable};
use cantilever_core::playback::PlayState;
use cantilever_core::project::{
    Bookmark, ByteOrder, Colour, Confidence, DbcEncoding, ExportScope, Protocol, SavedFilter, SignalAnnotation,
    TimeAlign,
};
use cantilever_core::signal;
use cantilever_core::undo::Edit;
use cantilever_dbc::{ExportInput, ImportOptions, Resolution, export, merge, observe};
use rayon::prelude::*;

use crate::app::{App, CompareSort, DetailState, DisplayMode, Focus, SortKey, StatusKind, View, load_project};
use crate::help::{self, Help};
use crate::keymap::{Action, Context};
use crate::popup::{
    Bits, ColourTarget, Confirm, ConfirmAction, Field, Form, FormKind, LineKind, Mark, Merge, PickItem, Picker,
    PickerKind, Popup, PromptKind, TextEdit, TextTarget,
};
use crate::signals::{GraphKind, SigRow, SignalField};
use crate::ui::bits::BitSel;
use crate::util::{
    TimeSpec, expand_home, fmt_offset, fmt_time, is_dbc, is_project, parse_bitrate, parse_offset, parse_time,
};

/// The commands of the `:` line by subject, each with its usage and a
/// one-line description.
pub const COMMAND_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Project and files",
        &[
            ("w [file]", "save the project (optionally under a new name)"),
            ("q", "quit; q! discards changes, wq saves first"),
            ("open <file>...", "add capture files; a .toml project is opened, .dbc files are imported"),
            ("project <file>", "open another project (whatever the file is called)"),
            ("export dbc [file]", "export annotations as DBC"),
            ("export compare <file.csv>", "write the comparison table as CSV"),
            ("export log <file>", "write the current capture as a candump log"),
            ("import dbc <file>", "merge a DBC file into the project"),
            ("export dtc <file.csv>", "write the J1939 trouble codes: what is defined and what the captures report"),
            ("import dtc <file.csv>", "merge a table of trouble codes and SPN names into the project"),
        ],
    ),
    (
        "Captures",
        &[
            ("live [interface|stop]", "capture from a CAN interface as it happens; :live stop ends it"),
            ("close [capture]", "remove a capture from the project"),
            ("reload [capture]", "re-read a capture from disk"),
            ("split-iface [capture]", "replace a capture by one capture per interface"),
            ("offset <capture> <time>", "shift a capture on the timeline, e.g. :offset 2 -1.25s"),
            ("align first|absolute", "start all captures at 0, or keep their real start times"),
            ("bitrate <capture> <rate>", "set the bus bitrate used for load estimates, e.g. 500k"),
            ("label <capture> <name>", "rename a capture"),
            ("errors", "show malformed lines of the current capture"),
        ],
    ),
    (
        "Playback",
        &[
            ("goto <time>", "seek, e.g. 1:23.456 or +5s"),
            ("speed <factor|max>", "set the playback speed"),
            ("stop", "pause and rewind"),
        ],
    ),
    (
        "Filter",
        &[
            ("filter [expr]", "set or clear the filter; filter save|load|delete <name>"),
            ("filters", "list saved filters"),
        ],
    ),
    (
        "Annotations",
        &[
            ("name <name>", "name the selected message"),
            ("tag <tag>", "toggle a tag on the selected message(s)"),
            ("tags", "manage tags: rename, merge, recolour, describe, delete"),
            ("nodes", "manage nodes (ECUs)"),
            ("bookmarks", "list bookmarks"),
            ("undo / redo", "undo or redo an annotation edit"),
        ],
    ),
    (
        "J1939",
        &[
            ("protocol raw|j1939", "choose how 29-bit IDs are interpreted"),
            ("compare-by id|pgn", "match comparison rows by full ID or by PGN"),
            ("names <file.csv>", "load PGN/SPN names"),
            ("apply-names [all]", "label the selected (or every) message from the name table"),
            ("j1939-nodes", "create nodes from address claims"),
            ("claims", "show J1939 address claims"),
            ("tp on|off", "collapse J1939 transport sessions in the trace"),
        ],
    ),
    (
        "Views and settings",
        &[
            ("graph line|histogram|waterfall|auto", "choose the graph of the Signals view for this message"),
            ("set <option> <value>", "theme, fps, rate-threshold, byte-order"),
            ("help [words]", "show the keys and commands, or search them for the words"),
        ],
    ),
];

/// Every command of the `:` line: its usage and a one-line description.
pub fn commands() -> impl Iterator<Item = (&'static str, &'static str)> {
    COMMAND_GROUPS.iter().flat_map(|(_, commands)| commands.iter().copied())
}

fn item(label: &str, detail: String, colour: Option<Colour>, mark: Mark) -> PickItem {
    PickItem { label: label.to_string(), detail, colour, mark }
}

impl App {
    /// Key-binding context of the current view.
    pub fn context(&self) -> Context {
        match self.view {
            View::Capture => Context::Capture,
            View::Playback => Context::Playback,
            View::Compare => Context::Compare,
            View::Signals => Context::Signals,
            View::Dtc => Context::Dtc,
        }
    }

    fn page(&self) -> isize {
        let strip = self.focus_strip();
        self.layout.strips.get(strip).map_or(10, |r| r.height.max(2) as isize - 1)
    }

    // ------------------------------------------------------------ navigation

    /// Move the cursor of the focused table by `delta` rows (positive = down).
    pub fn move_rows(&mut self, delta: isize) {
        if self.focus == Focus::Inspector {
            self.sync_inspector();
            let n = self.inspector_items().len();
            if n > 0 {
                self.inspector.cursor = (self.inspector.cursor as isize + delta).clamp(0, n as isize - 1) as usize;
            }
            return;
        }
        match self.view {
            View::Capture => {
                let on_interfaces = self.on_interfaces();
                let ui = &mut self.capture_ui;
                let (cursor, n) = match on_interfaces {
                    true => (&mut ui.iface, ui.interfaces.len()),
                    false => (&mut ui.cursor, self.slots.len()),
                };
                if n > 0 {
                    *cursor = (*cursor as isize + delta).clamp(0, n as isize - 1) as usize;
                }
            }
            View::Signals => self.move_signal_cursor(delta),
            View::Dtc => self.move_dtc_cursor(delta),
            View::Compare => {
                let rows = self.compare_rows();
                let Some(table) = &self.compare.table else { return };
                if rows.is_empty() {
                    return;
                }
                let cur = self.compare_cursor(&rows);
                let next = match cur {
                    Some(c) => (c as isize + delta).clamp(0, rows.len() as isize - 1) as usize,
                    None if delta < 0 => rows.len() - 1,
                    None => 0,
                };
                // A move that stays on its row keeps the ID of the row that is selected.
                let key = match self.sel_key {
                    Some(key) if cur == Some(next) => key,
                    _ => table.rows[rows[next]].first_key(),
                };
                self.select_key(key);
            }
            View::Playback => {
                let strip = self.focus_strip();
                let Some(slots) = self.strips().get(strip).cloned() else { return };
                if self.playback.trace {
                    let height = self.layout.strips.get(strip).map_or(20, |r| r.height as usize);
                    self.trace_move(strip, &slots, -delta, height);
                } else {
                    let rows = self.monitor_rows(&slots);
                    if rows.is_empty() {
                        return;
                    }
                    let next = match self.monitor_cursor(&rows) {
                        Some(c) => (c as isize + delta).clamp(0, rows.len() as isize - 1) as usize,
                        None if delta < 0 => rows.len() - 1,
                        None => 0,
                    };
                    let row = rows[next];
                    self.select_monitor_row(&row);
                }
            }
        }
    }

    fn cycle_focus(&mut self, forward: bool) {
        // The Signals view is one pane, and so is the DTC view.
        if matches!(self.view, View::Signals | View::Dtc) {
            return;
        }
        let panes = match self.view {
            View::Playback => self.strips().len().max(1),
            // The captures, and the interfaces to capture more from.
            View::Capture => 2,
            _ => 1,
        };
        let mut order: Vec<Focus> = (0..panes).map(Focus::Main).collect();
        if self.inspector.visible && self.view != View::Capture {
            order.push(Focus::Inspector);
        }
        let pos = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if forward { (pos + 1) % order.len() } else { (pos + order.len() - 1) % order.len() };
        self.focus = order[next];
        if let Focus::Main(i) = self.focus
            && self.view == View::Playback
            && self.playback.mode == DisplayMode::Stacked
            && let Some(slot) = self.strips().get(i).and_then(|s| s.first().copied())
        {
            self.current = slot;
        }
    }

    // -------------------------------------------------------------- dispatch

    /// Perform a key-bound action.
    pub fn dispatch(&mut self, action: Action) {
        use Action::*;
        // The Capture view is about captures and the DTC view about trouble
        // codes: what is done to a message has no message on screen to be
        // done to there.
        if action.has_no_target_in(self.context()) {
            let key = |action| self.keymap.hint(self.context(), action).unwrap_or_default();
            let (playback, compare, signals) = (key(ViewPlayback), key(ViewCompare), key(ViewSignals));
            self.info(format!(
                "That works on messages: see Playback ({playback}), Compare ({compare}) or Signals ({signals})"
            ));
            return;
        }
        // What is done to the selected message makes it the user's choice,
        // also when they never moved the cursor to it: it stays selected.
        if action.uses_selection() && matches!(self.view, View::Playback | View::Compare | View::Signals) {
            self.auto_sel = None;
        }
        match action {
            Quit => self.request_quit(),
            Help => self.open_help(),
            Save => self.save(),
            ViewCapture => self.enter_capture(),
            ViewPlayback => self.enter_playback(),
            ViewCompare => self.enter_compare(),
            ViewSignals => self.enter_signals(),
            ViewDtc => self.enter_dtc(),
            FocusNext => self.cycle_focus(true),
            FocusPrev => self.cycle_focus(false),
            Open => self.open_capture_prompt(),
            Live => self.live_key(),
            Export => self.open_export_form(),
            Filter if self.view == View::Dtc => self.open_dtc_find(),
            Filter => {
                let current = self.filter.source().to_string();
                self.popups.push(Popup::prompt("Filter", "", &current, PromptKind::Filter));
            }
            Command => self.popups.push(Popup::prompt(":", "", "", PromptKind::Command)),
            // The Signals view has no Inspector to show or hide.
            ToggleInspector if !matches!(self.view, View::Playback | View::Compare) => {}
            ToggleInspector if self.inspector_shown() => {
                self.inspector.visible = false;
                if self.focus == Focus::Inspector {
                    self.leave_inspector();
                }
            }
            ToggleInspector => {
                // It is opened to be used: it has the keys from the start.
                self.inspector.visible = true;
                if self.sel_key.is_some() {
                    self.focus_inspector();
                }
            }
            CaptureSelector => self.open_captures(),
            CaptureToggle => {
                if let Some(slot) = self.need_capture() {
                    self.toggle_capture(slot);
                }
            }
            CaptureSettings => {
                if let Some(slot) = self.need_capture() {
                    self.open_capture_settings(slot);
                }
            }
            CaptureReload => {
                if let Some(slot) = self.need_capture() {
                    self.reload_capture(slot);
                }
            }
            CaptureRelocate => {
                if let Some(slot) = self.need_capture() {
                    self.ask_relocate(slot);
                }
            }
            CaptureSplit => {
                if let Some(slot) = self.need_capture()
                    && let Err(e) = self.split_interfaces(slot)
                {
                    self.error(e);
                }
            }
            CaptureInfo => {
                if let Some(slot) = self.need_capture() {
                    self.capture_info(slot);
                }
            }
            CaptureExport => {
                if let Some(slot) = self.need_capture() {
                    self.ask_export_log(slot);
                }
            }
            CaptureRemove => {
                if let Some(slot) = self.need_capture() {
                    self.ask_remove_capture(slot);
                }
            }
            ToggleTimeAlign => self.toggle_time_align(),
            Undo => self.undo(),
            Redo => self.redo(),
            Cancel => self.cancel(),
            Up => self.move_rows(-1),
            Down => self.move_rows(1),
            PageUp => self.move_rows(-self.page()),
            PageDown => self.move_rows(self.page()),
            Top => self.move_rows(-1_000_000),
            Bottom => self.move_rows(1_000_000),
            Activate => self.activate(),
            Tag => self.open_tag_picker(),
            Rename if self.view == View::Dtc => self.open_spn_name(),
            Rename => self.open_rename(),
            Describe if self.view == View::Dtc => self.open_dtc_describe(),
            Describe => self.open_describe(),
            SignalEditor => self.open_signal_action(),
            BitInspector => self.open_bits(),
            SetTransmitter => self.open_transmitter(),
            ToggleMark => {
                if let Some(key) = self.sel_key {
                    if !self.marked.remove(&key) {
                        self.marked.insert(key);
                    }
                    self.move_rows(1);
                }
            }
            ApplyToPgn => self.apply_to_pgn(),
            ToggleJ1939 => self.playback.j1939_columns = !self.playback.j1939_columns,
            GroupByPgn => match self.view {
                View::Playback => {
                    self.playback.group_pgn = !self.playback.group_pgn;
                    self.playback.on_group = None;
                }
                View::Compare => {
                    let by = if self.compare.by == CompareBy::Id { CompareBy::Pgn } else { CompareBy::Id };
                    self.set_compare_by(by);
                }
                View::Signals | View::Capture | View::Dtc => {}
            },
            TogglePlay => {
                if self.engine.source_count() == 0 {
                    self.info("Open a capture first (o)");
                } else {
                    self.engine.toggle_play();
                }
            }
            Stop => self.engine.stop(),
            SpeedUp => self.engine.faster(),
            SpeedDown => self.engine.slower(),
            SpeedReset => self.engine.reset_speed(),
            SeekBack => self.engine.seek_by(-1_000_000),
            SeekFwd => self.engine.seek_by(1_000_000),
            SeekBackBig => self.engine.seek_by(-10_000_000),
            SeekFwdBig => self.engine.seek_by(10_000_000),
            SeekStart => self.engine.seek(0),
            // The end of a recording in progress is now: go there and stay with it.
            SeekEnd if self.engine.has_live_source() => self.follow_live(),
            SeekEnd => self.engine.seek(u64::MAX),
            GotoTime => {
                self.popups.push(Popup::prompt("Go to time", "e.g. 1:23.456, 83.5 or +5s", "", PromptKind::GotoTime));
            }
            StepBack => {
                self.engine.step_frame(false);
            }
            StepFwd => {
                self.engine.step_frame(true);
            }
            StepKeyBack if self.view == View::Dtc => self.step_dtc_change(false),
            StepKeyFwd if self.view == View::Dtc => self.step_dtc_change(true),
            StepKeyBack => self.step_key(false),
            StepKeyFwd => self.step_key(true),
            AddBookmark => {
                if self.source(self.current).is_some() {
                    self.popups.push(Popup::prompt(
                        "Bookmark",
                        "optional note; Enter to add",
                        "",
                        PromptKind::BookmarkNote,
                    ));
                }
            }
            NextBookmark => self.jump_bookmark(true),
            PrevBookmark => self.jump_bookmark(false),
            ToggleLoop => {
                let on = !self.engine.looping();
                self.engine.set_looping(on);
                self.info(if on { "Loop on" } else { "Loop off" });
            }
            ToggleTrace => {
                self.playback.trace = !self.playback.trace;
                for t in &mut self.playback.traces {
                    t.follow = true;
                    t.cursor = 0;
                }
            }
            Follow => {
                for t in &mut self.playback.traces {
                    t.follow = true;
                    t.cursor = 0;
                }
            }
            CycleSort => match self.view {
                View::Playback => {
                    let i = SortKey::ALL.iter().position(|s| *s == self.playback.sort).unwrap_or(0);
                    self.playback.sort = SortKey::ALL[(i + 1) % SortKey::ALL.len()];
                    self.info(format!("Sorted by {}", self.playback.sort.name()));
                }
                View::Compare => {
                    let i = CompareSort::ALL.iter().position(|s| *s == self.compare.sort).unwrap_or(0);
                    self.compare.sort = CompareSort::ALL[(i + 1) % CompareSort::ALL.len()];
                    self.compare.reverse = false;
                    self.info(format!("Sorted by {}", self.compare.sort.name()));
                }
                View::Dtc => self.cycle_dtc_sort(),
                View::Signals | View::Capture => {}
            },
            ReverseSort => match self.view {
                View::Playback => self.playback.reverse = !self.playback.reverse,
                View::Compare => self.compare.reverse = !self.compare.reverse,
                View::Dtc => self.dtc_ui.reverse = !self.dtc_ui.reverse,
                View::Signals | View::Capture => {}
            },
            ToggleStatic => {
                self.playback.hide_static = !self.playback.hide_static;
                self.info(if self.playback.hide_static { "Hiding IDs that never change" } else { "Showing all IDs" });
            }
            ToggleBinary => self.playback.binary = !self.playback.binary,
            CycleMode => {
                self.playback.mode = match self.playback.mode {
                    DisplayMode::Single => DisplayMode::Stacked,
                    DisplayMode::Stacked => DisplayMode::Merged,
                    DisplayMode::Merged => DisplayMode::Single,
                };
                // The strips are other ones now; the panes of the Capture view are not.
                if self.view != View::Capture {
                    self.focus = Focus::Main(0);
                }
                self.apply_mode();
                self.info(format!("{} view", self.playback.mode.name()));
            }
            AlignEvent => self.align_event(),
            ToggleFold => self.toggle_fold(),
            NextCapture if self.view == View::Signals => self.cycle_signals_capture(1),
            PrevCapture if self.view == View::Signals => self.cycle_signals_capture(-1),
            NextCapture => self.cycle_capture(1),
            PrevCapture => self.cycle_capture(-1),
            SetReference if self.view == View::Capture => {
                if let Some(slot) = self.need_capture() {
                    self.set_reference(slot);
                }
            }
            SetReference => {
                self.ensure_compare();
                if let Some(&slot) = self.compare.table_slots.get(self.compare.col) {
                    self.set_reference(slot);
                }
            }
            CyclePreset => {
                self.compare.preset = (self.compare.preset + 1) % 6;
                self.compare.scroll = 0;
                let label = self.presets()[self.compare.preset].label();
                self.info(format!("Showing: {label}"));
            }
            JumpToPlayback if self.view == View::Dtc => self.dtc_to_playback(),
            JumpToPlayback => self.jump_to_playback(),
            CopyCsv if self.view == View::Dtc => self.copy_dtc_csv(),
            CopyCsv => self.copy_csv(),
            DtcEdit => self.edit_dtc(),
            DtcAdd => self.open_dtc_form(None),
            DtcDelete => self.delete_dtc(),
            DtcImport => self.ask_import_dtcs(),
            DtcExport => self.ask_export_dtcs(),
            DtcScope => self.toggle_dtc_scope(),
            ColumnLeft => self.compare.col = self.compare.col.saturating_sub(1),
            ColumnRight => {
                self.compare.col = (self.compare.col + 1).min(self.compare.table_slots.len().saturating_sub(1));
            }
            GraphType => self.cycle_graph(),
            ZoomIn => self.zoom_signals(true),
            ZoomOut => self.zoom_signals(false),
            ToggleRaw => {
                self.signals.hide_raw = !self.signals.hide_raw;
                self.sync_signals();
                self.info(if self.signals.hide_raw {
                    "Bytes without a signal are hidden"
                } else {
                    "Showing the bytes that change and have no signal yet"
                });
            }
            SignalAdd => self.add_signal(),
            SignalDuplicate => self.duplicate_signal(),
            SignalDelete => self.delete_signal_row(),
            SignalSplit => self.split_signal(),
            SignalLeft => self.move_signal(-1, 0),
            SignalRight => self.move_signal(1, 0),
            SignalUp => self.move_signal(0, -1),
            SignalDown => self.move_signal(0, 1),
            SignalNarrow => self.resize_signal(-1, false),
            SignalWiden => self.resize_signal(1, false),
            SignalNarrowByte => self.resize_signal(-1, true),
            SignalWidenByte => self.resize_signal(1, true),
            SignalOrder => self.swap_signal_order(),
            SignalType => self.cycle_signal_kind(true),
            SignalTypeBack => self.cycle_signal_kind(false),
            SignalExponentWiden => self.step_float_exponent(1),
            SignalExponentNarrow => self.step_float_exponent(-1),
            SignalScale => self.open_signal_prompt(SignalField::Scale),
            SignalOffset => self.open_signal_prompt(SignalField::Offset),
            SignalUnit => self.open_signal_prompt(SignalField::Unit),
            SignalRename => self.open_signal_prompt(SignalField::Name),
            SignalExport => self.toggle_signal_row_export(),
        }
    }

    fn cancel(&mut self) {
        if self.view == View::Compare && self.compare.detail.is_some() {
            self.compare.detail = None;
        } else if self.view == View::Signals && self.signals.zoom > 0 {
            self.signals.zoom = 0;
            self.info("Showing the whole capture");
        } else if self.focus == Focus::Inspector {
            self.leave_inspector();
        } else if self.on_interfaces() {
            self.focus = Focus::Main(0);
        } else if self.view == View::Dtc && !self.dtc_ui.query.is_empty() {
            self.dtc_ui.query.clear();
            self.info("Showing all trouble codes again");
        } else if !self.marked.is_empty() {
            self.marked.clear();
        } else if !self.playback.align_marks.is_empty() {
            self.playback.align_marks.clear();
            self.info("Alignment marks cleared");
        } else {
            self.status = None;
        }
    }

    fn activate(&mut self) {
        if self.focus == Focus::Inspector {
            self.edit_inspector_item();
            return;
        }
        match self.view {
            View::Playback => {
                // The Inspector shows for as long as it has the focus, also when it is hidden otherwise.
                if self.sel_key.is_some() {
                    self.focus_inspector();
                }
            }
            View::Compare => self.open_detail(),
            View::Signals => self.open_signal_action(),
            View::Capture => self.activate_capture_view(),
            View::Dtc => self.edit_dtc(),
        }
    }

    // ------------------------------------------------------------- inspector

    /// Whether the Inspector is on screen: pinned beside a view that has the
    /// room for it, or shown for as long as it has the focus.
    pub fn inspector_shown(&self) -> bool {
        let beside = match self.view {
            View::Playback => true,
            View::Compare => self.compare.detail.is_none(),
            View::Capture | View::Signals | View::Dtc => false,
        };
        let pinned = self.inspector.visible && crate::ui::inspector_fits(self, self.layout.screen.width);
        beside && (pinned || self.focus == Focus::Inspector)
    }

    /// Give the Inspector the keys, with its cursor where it starts for the
    /// selected message. It shows for as long as it has them, also where it
    /// is not pinned. Returns whether there is a screen wide enough for it.
    fn focus_inspector(&mut self) -> bool {
        let width = self.layout.screen.width;
        if width > 0 && !crate::ui::inspector_has_room(width) {
            self.info("The Inspector needs a wider screen than this");
            return false;
        }
        self.focus = Focus::Inspector;
        self.inspector.key = self.sel_key;
        self.inspector.cursor = self.inspector_home();
        true
    }

    /// Give the keys back to the table the Inspector was opened from.
    fn leave_inspector(&mut self) {
        self.focus = Focus::Main(if self.view == View::Playback { self.focus_strip() } else { 0 });
    }

    // ----------------------------------------------------------------- views

    /// Show the Playback view. The selected message is the one that was
    /// selected: a message the user chose is shown on a capture that has it.
    fn enter_playback(&mut self) {
        self.view = View::Playback;
        self.focus = Focus::Main(0);
        let Some(key) = self.sel_key else { return };
        if self.playback.mode != DisplayMode::Single || self.capture(self.current).is_none_or(|c| c.contains(key)) {
            return;
        }
        if self.selection_is_automatic() {
            // Nobody chose it: the cursor is on the first message of what is on display.
            self.auto_sel = self.capture(self.current).and_then(|c| c.keys().first().copied());
            self.sel_key = self.auto_sel;
        } else if let Some(slot) = self.slot_with_key(key) {
            self.current = slot;
            self.current_pinned = true;
            self.apply_mode();
        }
    }

    /// Show the Compare view. Its cursor is on the row of the selected
    /// message; before the user has chosen one, on its first row, where the
    /// table has what differs most.
    fn enter_compare(&mut self) {
        self.view = View::Compare;
        self.focus = Focus::Main(0);
        self.ensure_compare();
        if self.selection_is_automatic() {
            let rows = self.compare_rows();
            let first = self.compare.table.as_ref().zip(rows.first()).map(|(table, &i)| table.rows[i].first_key());
            if first.is_some() {
                self.auto_sel = first;
                self.sel_key = first;
            }
        }
    }

    pub fn request_quit(&mut self) {
        if !self.dirty {
            self.quit = true;
            return;
        }
        let mut lines = vec![(LineKind::Normal, "The project has unsaved changes.".to_string())];
        for slot in self.live_slots() {
            lines.push((
                LineKind::Dim,
                format!(
                    "Quitting ends the capture of {}; what was heard is in {}.",
                    self.recording(slot).map_or("", |l| l.iface.as_str()),
                    self.project.captures[slot].path.display()
                ),
            ));
        }
        self.popups.push(Popup::Confirm(Confirm {
            title: "Unsaved changes".into(),
            lines,
            options: vec![
                ('s', "save and quit".into(), ConfirmAction::SaveAndQuit),
                ('d', "discard and quit".into(), ConfirmAction::Quit),
            ],
            scroll: 0,
        }));
    }

    /// Save to the project file, asking for a name the first time.
    pub fn save(&mut self) {
        match self.project_path.clone() {
            Some(path) => match self.save_project(&path) {
                Ok(()) => self.info(format!("Saved {}", path.display())),
                Err(e) => self.error(format!("Save failed: {e}")),
            },
            None => self.open_save_as(false),
        }
    }

    pub fn open_save_as(&mut self, then_quit: bool) {
        let default = self.default_project_path().to_string_lossy().into_owned();
        self.popups.push(Popup::prompt(
            "Save project as",
            "Tab completes paths",
            &default,
            PromptKind::SaveProjectAs { then_quit },
        ));
    }

    fn open_capture_prompt(&mut self) {
        let dir = self
            .project
            .captures
            .last()
            .and_then(|c| c.path.parent())
            .map(|p| format!("{}/", p.display()))
            .unwrap_or_default();
        self.popups.push(Popup::prompt(
            "Open capture, project or DBC",
            "candump logs (.gz/.zst too) open as captures, a .toml as the project; a .dbc is imported.\n\
             Separate files with spaces. Tab completes. Relative paths start at the working directory.",
            &dir,
            PromptKind::OpenCapture,
        ));
    }

    /// Open files the user named: a `.toml` file replaces the session with
    /// that project, `.dbc` files are imported into the project, everything
    /// else is added as a capture. Relative paths are resolved against the
    /// working directory. Nothing is opened unless every file exists and the
    /// project and every DBC parse.
    pub fn open_files(&mut self, files: &[PathBuf]) -> Result<(), String> {
        if files.is_empty() {
            return Err("enter one or more file names".into());
        }
        let (mut projects, files): (Vec<PathBuf>, Vec<PathBuf>) = files.iter().cloned().partition(|f| is_project(f));
        if let [a, b, ..] = projects.as_slice() {
            return Err(format!("only one project can be open: {} or {}", a.display(), b.display()));
        }
        self.open_session(projects.pop(), files, false)
    }

    /// Open `project` (if any) in place of the session, then `files` in it.
    /// Unsaved changes are only replaced when `discard` says so; otherwise
    /// the user is asked first.
    pub fn open_session(&mut self, project: Option<PathBuf>, files: Vec<PathBuf>, discard: bool) -> Result<(), String> {
        for f in project.iter().chain(&files) {
            // Reason first: long paths get cut off on the status line.
            let problem = if f.is_dir() {
                "is a directory"
            } else if !f.exists() {
                "no such file"
            } else {
                continue;
            };
            return Err(match std::env::current_dir() {
                Ok(cwd) if f.is_relative() => format!("{problem}: {} (relative to {})", f.display(), cwd.display()),
                _ => format!("{problem}: {}", f.display()),
            });
        }
        let loaded = project.as_deref().map(load_project).transpose().map_err(|e| e.to_string())?;
        // Databases are read the way the project they go into asks for.
        let pattern = &loaded.as_ref().map_or(&self.project, |(p, _)| p).dbc_settings.name_pattern;
        let mut imports = Vec::new();
        for f in files.iter().filter(|f| is_dbc(f)) {
            imports.push((f.clone(), read_dbc(f, pattern)?));
        }
        if let (Some(typed), Some((loaded, path))) = (project, loaded) {
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
            if self.dirty && !discard {
                self.popups.push(Popup::Confirm(Confirm {
                    title: "Unsaved changes".into(),
                    lines: vec![
                        (
                            LineKind::Normal,
                            format!("Opening {name} replaces the current project, which has unsaved changes."),
                        ),
                        (LineKind::Dim, "Esc cancels; save first (Ctrl-s) to keep them.".into()),
                    ],
                    options: vec![(
                        'd',
                        "discard them and open".into(),
                        ConfirmAction::OpenProject { project: typed, files },
                    )],
                    scroll: 0,
                }));
                return Ok(());
            }
            self.info(format!("Opened {name}"));
            self.install_project(loaded, Some(path));
            self.offer_recovery();
        }
        for f in files.iter().filter(|f| !is_dbc(f)) {
            self.add_capture_path(f, None);
        }
        self.queue_imports(imports);
        Ok(())
    }

    // -------------------------------------------------------------- playback

    fn step_key(&mut self, forward: bool) {
        let (Some(key), Some(src)) = (self.sel_key, self.source(self.current)) else { return };
        if !self.engine.step_key(src, key, forward) {
            self.info(if forward { "No later frame of this ID" } else { "No earlier frame of this ID" });
        }
    }

    fn cycle_capture(&mut self, delta: isize) {
        let ready = self.ready_slots();
        if ready.is_empty() {
            return;
        }
        let pos = ready.iter().position(|&s| s == self.current).unwrap_or(0) as isize;
        self.current = ready[(pos + delta).rem_euclid(ready.len() as isize) as usize];
        self.current_pinned = true;
        self.apply_mode();
        if self.playback.mode == DisplayMode::Stacked
            && let Some(i) = self.strips().iter().position(|s| s.contains(&self.current))
        {
            self.focus = Focus::Main(i);
        }
        self.info(format!("Capture: {}", self.label(self.current)));
    }

    /// Timeline time of a bookmark, when its capture is loaded.
    pub fn bookmark_time(&self, b: &Bookmark) -> Option<u64> {
        let slot = self.project.captures.iter().position(|c| c.label == b.capture)?;
        self.source(slot)?;
        Some(b.ts_us + self.shift(slot))
    }

    fn jump_bookmark(&mut self, forward: bool) {
        let mut times: Vec<u64> = self.project.bookmarks.iter().filter_map(|b| self.bookmark_time(b)).collect();
        times.sort_unstable();
        times.dedup();
        if times.is_empty() {
            self.info("No bookmarks (m adds one)");
            return;
        }
        let now = self.engine.playhead_us();
        let target = if forward {
            times.iter().find(|&&t| t > now).or(times.first())
        } else {
            times.iter().rev().find(|&&t| t < now).or(times.last())
        };
        if let Some(&t) = target {
            self.engine.seek(t);
        }
    }

    pub fn add_bookmark(&mut self, note: &str) {
        let Some(src) = self.source(self.current) else { return };
        let ts_us = self.engine.local_time(src).unwrap_or(0);
        let bookmark = Bookmark { capture: self.label(self.current).to_string(), ts_us, note: note.trim().to_string() };
        let edit = Edit::diff(&self.project, |p| {
            p.bookmarks.push(bookmark);
            p.bookmarks.sort_by(|a, b| (&a.capture, a.ts_us).cmp(&(&b.capture, b.ts_us)));
        });
        if self.commit("add bookmark", edit) {
            self.info(format!("Bookmark at {}", fmt_time(ts_us)));
        }
    }

    /// The moment "align on event" would mark in the current capture.
    fn align_point(&mut self) -> Option<u64> {
        let slot = self.current;
        let src = self.source(slot)?;
        if self.playback.trace {
            let strip = self.focus_strip();
            let slots = self.strips().get(strip)?.clone();
            let row = self.trace_cursor_row(strip, &slots)?;
            if row.slot == slot {
                return Some(self.capture(slot)?.frames[row.frame as usize].ts_us);
            }
        }
        if let Some(key) = self.sel_key
            && let Some(last) = self.live(slot, key).last
        {
            return Some(self.capture(slot)?.frames[last as usize].ts_us);
        }
        self.engine.local_time(src)
    }

    /// Mark the current moment in the current capture; once two captures
    /// are marked, shift the later-marked ones so the marks coincide.
    fn align_event(&mut self) {
        let Some(point) = self.align_point() else {
            self.info("Nothing to mark here");
            return;
        };
        let uid = self.slots[self.current].uid;
        self.playback.align_marks.retain(|(u, _)| *u != uid);
        self.playback.align_marks.push((uid, point));
        if self.playback.align_marks.len() < 2 {
            self.info(format!(
                "Marked {} at {} — mark the same event in another capture (A) to align them",
                self.label(self.current),
                fmt_time(point)
            ));
            return;
        }
        let marks = std::mem::take(&mut self.playback.align_marks);
        let (base_uid, base_point) = marks[0];
        let Some(base_slot) = self.slot_by_uid(base_uid) else { return };
        // Start offset contributed by absolute alignment.
        let base_of = |app: &App, slot: usize| -> i64 {
            match app.project.time_align {
                TimeAlign::FirstFrame => 0,
                TimeAlign::Absolute => app.capture(slot).map_or(0, |c| c.start_abs_us as i64),
            }
        };
        let anchor = base_of(self, base_slot) + self.project.captures[base_slot].offset_us + base_point as i64;
        let mut report = Vec::new();
        for &(uid, point) in &marks[1..] {
            let Some(slot) = self.slot_by_uid(uid) else { continue };
            let offset = anchor - base_of(self, slot) - point as i64;
            self.project.captures[slot].offset_us = offset;
            report.push(format!("{} {}", self.label(slot), fmt_offset(offset)));
        }
        self.dirty = true;
        self.update_shifts();
        // Land on the aligned event.
        let target = base_point + self.shift(base_slot);
        self.engine.seek(target);
        self.info(format!("Aligned to {}: {}", self.label(base_slot), report.join(", ")));
    }

    fn toggle_fold(&mut self) {
        if !self.playback.group_pgn {
            return;
        }
        let pgn = self.playback.on_group.or_else(|| self.sel_key.and_then(j1939::pgn_of));
        let Some(pgn) = pgn else { return };
        if !self.playback.folded.remove(&pgn) {
            self.playback.folded.insert(pgn);
        }
        self.playback.on_group = Some(pgn);
    }

    pub fn goto(&mut self, text: &str) -> Result<(), String> {
        match parse_time(text) {
            Some(TimeSpec::Absolute(us)) => self.engine.seek(us),
            Some(TimeSpec::Relative(d)) => self.engine.seek_by(d),
            None => return Err(format!("`{text}` is not a time (try 1:23.456, 83.5 or +5s)")),
        }
        Ok(())
    }

    // --------------------------------------------------------------- compare

    pub fn set_compare_by(&mut self, by: CompareBy) {
        self.compare.by = by;
        self.compare.dirty = true;
        self.compare.detail = None;
        self.info(match by {
            CompareBy::Id => "Comparing by full ID",
            CompareBy::Pgn => "Comparing by PGN",
        });
    }

    /// Where the cursor of the Compare view is among `rows` (indices into
    /// the table, as [`App::compare_rows`] gives them): on the row of the
    /// selected message, when the table shows one.
    pub fn compare_cursor(&self, rows: &[usize]) -> Option<usize> {
        let (key, table) = (self.sel_key?, self.compare.table.as_ref()?);
        rows.iter().position(|&i| table.rows[i].keys.contains(&key))
    }

    fn compare_cursor_row(&mut self) -> Option<cantilever_core::compare::CompareRow> {
        let rows = self.compare_rows();
        let at = self.compare_cursor(&rows)?;
        self.compare.table.as_ref().map(|table| table.rows[rows[at]].clone())
    }

    fn open_detail(&mut self) {
        let Some(row) = self.compare_cursor_row() else { return };
        let mut detail = DetailState {
            keys: row.keys.clone(),
            sel: BitSel::new(8, self.config.default_byte_order),
            details: Vec::new(),
            col_offset: 0,
            // Of a row that stands for several IDs, the one that is selected.
            member: row.keys.iter().position(|key| Some(*key) == self.sel_key).unwrap_or(0),
        };
        self.load_detail(&mut detail);
        self.compare.detail = Some(detail);
    }

    /// (Re)compute the per-capture details for the member key on display.
    pub fn load_detail(&self, detail: &mut DetailState) {
        let key = detail.keys[detail.member.min(detail.keys.len() - 1)];
        // Each capture is scanned on its own core: the scan visits every frame of the message.
        let captures: Vec<(usize, Arc<Capture>)> =
            self.ready_slots().into_iter().filter_map(|s| Some((s, self.capture(s)?.clone()))).collect();
        detail.details = captures.par_iter().map(|(s, c)| (*s, analysis::message_detail(c, key))).collect();
        let len = detail.details.iter().filter_map(|(_, d)| d.as_ref()).map(|d| d.max_len as usize).max().unwrap_or(1);
        detail.sel.len = len.max(1);
        detail.sel.byte = detail.sel.byte.min(detail.sel.len - 1);
        if detail.sel.anchor.is_some_and(|a| a.0 >= detail.sel.len) {
            detail.sel.clear();
        }
    }

    fn jump_to_playback(&mut self) {
        let Some(row) = self.compare_cursor_row() else { return };
        let key = row.first_key();
        let expr = match row.key {
            RowKey::Message(k) => format!("id:0x{}", k.id_hex()),
            RowKey::Pgn(p) => format!("pgn:0x{p:X}"),
        };
        if let Err(e) = self.set_filter(&expr) {
            self.error(e);
        }
        self.select_key(key);
        self.playback.on_group = None;
        if let Some(slot) = self.slot_with_key(key) {
            self.current = slot;
        }
        self.view = View::Playback;
        self.focus = Focus::Main(0);
        self.apply_mode();
    }

    /// The comparison table (as filtered and sorted) in CSV form.
    pub fn compare_csv(&mut self) -> String {
        let rows = self.compare_rows();
        let Some(table) = &self.compare.table else { return String::new() };
        let labels: Vec<String> = self.compare.table_slots.iter().map(|&s| self.label(s).to_string()).collect();
        let picked: Vec<_> = rows.iter().map(|&i| &table.rows[i]).collect();
        to_csv(picked, &labels, table.reference, |row| {
            let tags: BTreeSet<&str> = row
                .keys
                .iter()
                .filter_map(|k| self.project.annotation(*k))
                .flat_map(|m| m.tags.iter().map(String::as_str))
                .collect();
            (self.row_name(row), tags.into_iter().collect::<Vec<_>>().join(" "))
        })
    }

    fn copy_csv(&mut self) {
        let csv = self.compare_csv();
        let rows = csv.lines().count().saturating_sub(1);
        self.clipboard = Some(csv);
        self.info(format!("Copied {rows} rows as CSV (if nothing arrives, use :export compare <file>)"));
    }

    // ------------------------------------------------------------ annotation

    fn need_selection(&mut self) -> Option<MessageKey> {
        if self.sel_key.is_none() {
            self.info("Select a message first");
        }
        self.sel_key
    }

    /// What the Inspector's cursor moves through, in display order: the
    /// name, the tags and the description of the selected message, its
    /// signals and its notes.
    pub fn inspector_items(&self) -> Vec<InspectorItem> {
        let Some(key) = self.sel_key else { return Vec::new() };
        let mut items = vec![InspectorItem::Name, InspectorItem::Tags, InspectorItem::Description];
        if let Some(m) = self.project.annotation(key) {
            items.extend((0..m.signals.len()).map(InspectorItem::Signal));
            items.extend(m.byte_notes.keys().map(|s| InspectorItem::Note(*s)));
        }
        items
    }

    /// Where the Inspector's cursor starts for a message: on its first signal
    /// or note when it has any, which are what is gone to most, and on its
    /// name otherwise. The fields of the message itself are above that.
    fn inspector_home(&self) -> usize {
        let items = self.inspector_items();
        items.iter().position(|i| matches!(i, InspectorItem::Signal(_) | InspectorItem::Note(_))).unwrap_or(0)
    }

    /// The Inspector's cursor, as an index into [`App::inspector_items`] of
    /// the message that is selected now.
    pub fn inspector_cursor(&self) -> usize {
        let cursor = if self.inspector.key == self.sel_key { self.inspector.cursor } else { self.inspector_home() };
        cursor.min(self.inspector_items().len().saturating_sub(1))
    }

    /// Keep the Inspector's cursor on an item of the selected message: another
    /// message has items of its own, so the cursor starts over there.
    pub fn sync_inspector(&mut self) {
        let cursor = self.inspector_cursor();
        if self.inspector.key != self.sel_key {
            self.inspector.key = self.sel_key;
            self.inspector.scroll = 0;
        }
        self.inspector.cursor = cursor;
    }

    /// What an action refers to: the item under the Inspector's cursor, or
    /// the signal under the cursor of the Signals view.
    pub(crate) fn inspector_item(&self) -> Option<InspectorItem> {
        if self.view == View::Signals {
            return self.signals_signal().map(InspectorItem::Signal);
        }
        (self.focus == Focus::Inspector).then(|| self.inspector_items().get(self.inspector_cursor()).copied()).flatten()
    }

    fn edit_inspector_item(&mut self) {
        let Some(key) = self.sel_key else { return };
        match self.inspector_item() {
            Some(InspectorItem::Name) => self.open_rename(),
            Some(InspectorItem::Tags) => self.open_tag_picker(),
            Some(InspectorItem::Signal(i)) => self.open_signal_form(key, Some(i), None),
            Some(InspectorItem::Note(span)) => self.open_note(key, span),
            Some(InspectorItem::Description) | None => self.open_describe(),
        }
    }

    /// Delete what is under the Inspector's cursor: a signal, a note, the
    /// name or the description of the message, or the tags it carries (the
    /// tags themselves stay in the project).
    pub fn delete_inspector_item(&mut self) {
        let (Some(key), Some(item)) = (self.sel_key, self.inspector_item()) else { return };
        let id = key.id_hex();
        let ann = self.project.annotation(key);
        // What the undo step is called, and what is said about it.
        let (label, said) = match item {
            InspectorItem::Name => {
                if ann.is_none_or(|m| m.name.is_none()) {
                    self.info("This message has no name");
                    return;
                }
                ("remove name", Some(format!("Removed the name of 0x{id}")))
            }
            InspectorItem::Tags => {
                let tags: Vec<&str> = ann.into_iter().flat_map(|m| &m.tags).map(String::as_str).collect();
                match tags.as_slice() {
                    [] => {
                        self.info("This message carries no tags");
                        return;
                    }
                    [one] => ("remove tag", Some(format!("Removed the tag `{one}` from 0x{id}"))),
                    many => {
                        ("remove tags", Some(format!("Removed {} tags from 0x{id}: {}", many.len(), many.join(", "))))
                    }
                }
            }
            InspectorItem::Description => {
                if ann.is_none_or(|m| m.description.is_none()) {
                    self.info("This message has no description");
                    return;
                }
                ("remove description", Some(format!("Removed the description of 0x{id}")))
            }
            InspectorItem::Signal(_) | InspectorItem::Note(_) => ("delete", None),
        };
        let edit = Edit::message(&self.project, key, |m| match item {
            InspectorItem::Name => m.name = None,
            InspectorItem::Tags => m.tags.clear(),
            InspectorItem::Description => m.description = None,
            InspectorItem::Signal(i) if i < m.signals.len() => {
                m.signals.remove(i);
            }
            InspectorItem::Note(span) => {
                m.byte_notes.remove(&span);
            }
            InspectorItem::Signal(_) => {}
        });
        if self.commit(label, edit)
            && let Some(said) = said
        {
            let undo =
                self.keymap.hint(self.context(), Action::Undo).map(|k| format!(" ({k} undoes)")).unwrap_or_default();
            self.info(format!("{said}{undo}"));
        }
        self.sync_inspector();
    }

    /// Flip the export flag of the signal under the Inspector cursor.
    pub fn toggle_signal_export(&mut self) {
        let (Some(key), Some(InspectorItem::Signal(i))) = (self.sel_key, self.inspector_item()) else { return };
        let edit = Edit::message(&self.project, key, |m| {
            if let Some(s) = m.signals.get_mut(i) {
                s.export = !s.export;
            }
        });
        self.commit("toggle export", edit);
        self.warn_overlaps(key);
    }

    /// Tell the user when exported signals of `key` overlap.
    pub fn warn_overlaps(&mut self, key: MessageKey) {
        let Some(m) = self.project.annotation(key) else { return };
        let exported: Vec<SignalAnnotation> = m.signals.iter().filter(|s| s.export).cloned().collect();
        if let Some(&(a, b)) = signal::overlapping_pairs(&exported).first() {
            self.warn(format!(
                "`{}` and `{}` overlap: only one can be exported (e in the Inspector toggles export)",
                exported[a].name, exported[b].name
            ));
        }
    }

    pub fn open_tag_picker(&mut self) {
        let (keys, signal) = match (self.sel_key, self.inspector_item()) {
            (Some(key), Some(InspectorItem::Signal(i))) => (vec![key], Some(i)),
            // On the tags of the Inspector: those of the message it shows, whatever is marked.
            (Some(key), Some(InspectorItem::Tags)) => (vec![key], None),
            _ => (self.target_keys(), None),
        };
        if keys.is_empty() {
            self.info("Select a message first");
            return;
        }
        let has = |key: &MessageKey, tag: &str| -> bool {
            let Some(m) = self.project.annotation(*key) else { return false };
            match signal {
                Some(i) => m.signals.get(i).is_some_and(|s| s.tags.contains(tag)),
                None => m.tags.contains(tag),
            }
        };
        let items: Vec<PickItem> = self
            .project
            .tags
            .iter()
            .map(|t| {
                let n = keys.iter().filter(|k| has(k, &t.name)).count();
                let mark = if n == 0 {
                    Mark::Off
                } else if n == keys.len() {
                    Mark::On
                } else {
                    Mark::Partial
                };
                item(&t.name, t.description.clone().unwrap_or_default(), Some(t.colour), mark)
            })
            .collect();
        let title = match signal {
            Some(_) => "Tag signal".to_string(),
            None if keys.len() == 1 => format!("Tag 0x{}", keys[0].id_hex()),
            None => format!("Tag {} messages", keys.len()),
        };
        self.popups.push(Popup::Picker(Picker::new(
            &title,
            PickerKind::Tags { keys, signal },
            items,
            "type to search or name a new tag · Space toggle · Enter apply · Esc cancel\n\
             Del deletes the tag under the cursor from the project",
        )));
    }

    /// Ask whether to delete a tag from the project, saying how much carries it.
    pub fn ask_delete_tag(&mut self, name: &str) {
        let question = match self.project.tag_usage(name) {
            0 => format!("Delete the tag `{name}`? No message or signal carries it."),
            1 => format!("Delete the tag `{name}` and remove it from 1 place?"),
            n => format!("Delete the tag `{name}` and remove it from {n} places?"),
        };
        let undo = self.keymap.hint(self.context(), Action::Undo).unwrap_or_else(|| ":undo".to_string());
        self.popups.push(Popup::Confirm(Confirm {
            title: "Delete tag".into(),
            lines: vec![
                (LineKind::Normal, question),
                (LineKind::Dim, format!("Undo ({undo}) brings it back, wherever it was.")),
            ],
            options: vec![('y', "delete".into(), ConfirmAction::DeleteTag(name.to_string()))],
            scroll: 0,
        }));
    }

    pub fn open_rename(&mut self) {
        let Some(key) = self.need_selection() else { return };
        let current = self.project.name(key).unwrap_or("").to_string();
        self.popups.push(Popup::prompt(
            &format!("Name 0x{}", key.id_hex()),
            "letters, digits and _ ; empty clears the name",
            &current,
            PromptKind::Rename(key),
        ));
    }

    pub fn open_describe(&mut self) {
        let Some(key) = self.need_selection() else { return };
        match self.inspector_item() {
            Some(InspectorItem::Signal(index)) => {
                let Some(sig) = self.project.annotation(key).and_then(|m| m.signals.get(index)) else { return };
                let text = sig.description.clone().unwrap_or_default();
                let title = format!("Describe signal {}", sig.name);
                self.open_text(title, &text, Some(sig.confidence), TextTarget::Signal { key, index });
            }
            Some(InspectorItem::Note(span)) => self.open_note(key, span),
            Some(InspectorItem::Name | InspectorItem::Tags | InspectorItem::Description) | None => {
                let m = self.project.annotation(key);
                let text = m.and_then(|m| m.description.clone()).unwrap_or_default();
                let conf = m.map_or(Confidence::Unknown, |m| m.confidence);
                self.open_text(format!("Describe 0x{}", key.id_hex()), &text, Some(conf), TextTarget::Message(key));
            }
        }
    }

    pub fn open_text(&mut self, title: String, text: &str, confidence: Option<Confidence>, target: TextTarget) {
        let lines: Vec<String> =
            if text.is_empty() { vec![String::new()] } else { text.lines().map(str::to_string).collect() };
        let mut area = ratatui_textarea::TextArea::new(lines);
        area.set_cursor_line_style(ratatui::style::Style::new());
        area.move_cursor(ratatui_textarea::CursorMove::Bottom);
        area.move_cursor(ratatui_textarea::CursorMove::End);
        self.popups.push(Popup::Text(Box::new(TextEdit { title, area, confidence, conf_focus: false, target })));
    }

    pub fn open_note(&mut self, key: MessageKey, span: cantilever_core::project::BitSpan) {
        let current = self.project.annotation(key).and_then(|m| m.byte_notes.get(&span)).cloned().unwrap_or_default();
        self.popups.push(Popup::prompt(
            &format!("Note on {}", span.describe()),
            "empty removes the note",
            &current,
            PromptKind::Note { key, span },
        ));
    }

    fn open_transmitter(&mut self) {
        let keys = self.target_keys();
        if keys.is_empty() {
            self.info("Select a message first");
            return;
        }
        let current = self.project.annotation(keys[0]).and_then(|m| m.transmitter.clone());
        let mut items = vec![item("(none)", "clear the transmitter".into(), None, Mark::None)];
        items.extend(self.project.nodes.iter().map(|n| {
            let detail = match n.address {
                Some(a) => format!("address 0x{a:02X}"),
                None => String::new(),
            };
            let mark = if current.as_deref() == Some(n.name.as_str()) { Mark::On } else { Mark::None };
            item(&n.name, detail, None, mark)
        }));
        self.popups.push(Popup::Picker(Picker::new(
            "Transmitter",
            PickerKind::Transmitter { keys },
            items,
            "type to search or name a new node · Enter select · Esc cancel",
        )));
    }

    fn apply_to_pgn(&mut self) {
        let Some(key) = self.need_selection() else { return };
        if j1939::pgn_of(key).is_none() {
            self.info("Not a 29-bit ID: there is no PGN to apply to");
            return;
        }
        if self.project.annotation(key).is_none() {
            self.info("Annotate this message first");
            return;
        }
        let candidates: Vec<MessageKey> = self.all_keys().into_iter().collect();
        let edit = j1939::apply_to_pgn(&self.project, key, &candidates);
        let n = edit.as_ref().map_or(0, |e| e.keys().len());
        if self.commit("apply to PGN", edit) {
            self.info(format!("Copied the annotation to {n} other IDs with this PGN"));
        } else {
            self.info("No other IDs with this PGN (or they already match)");
        }
    }

    /// `S`: edit the signal under the cursor (of the Inspector or the
    /// Signals view), create one from the diff view's bit selection or a raw
    /// byte of the Signals view, or start a blank one.
    fn open_signal_action(&mut self) {
        let Some(key) = self.need_selection() else { return };
        if let Some(InspectorItem::Signal(i)) = self.inspector_item() {
            self.open_signal_form(key, Some(i), None);
            return;
        }
        if let (View::Signals, Some(SigRow::Byte(b))) = (self.view, self.signals_row()) {
            self.new_signal(key, (b * 8) as u16, 8, self.config.default_byte_order);
            return;
        }
        let from_detail = (self.view == View::Compare).then_some(self.compare.detail.as_ref()).flatten().map(|d| {
            let (start, length) = d.sel.range();
            (d.keys[d.member.min(d.keys.len() - 1)], start, length, d.sel.order)
        });
        match from_detail {
            Some((key, start, length, order)) => self.new_signal(key, start, length, order),
            None => self.new_signal(key, 0, 8, self.config.default_byte_order),
        }
    }

    /// Open the editor for a new signal over the given bits.
    pub fn new_signal(&mut self, key: MessageKey, start: u16, length: u16, order: ByteOrder) {
        let name = self.project.annotation(key).map_or("Signal".to_string(), |m| m.unique_signal_name("Signal"));
        let template = SignalAnnotation::new(name, start, length, order);
        self.open_signal_form(key, None, Some(template));
    }

    pub fn open_signal_form(&mut self, key: MessageKey, index: Option<usize>, template: Option<SignalAnnotation>) {
        let existing = index.and_then(|i| self.project.annotation(key).and_then(|m| m.signals.get(i)).cloned());
        let Some(sig) = existing.or(template) else { return };
        // Exact, so that a field left alone gives back the number it showed.
        let opt = |v: Option<f64>| v.map(signal::format_exact).unwrap_or_default();
        let dbc_start = signal::dbc_start_bit(sig.start_bit, sig.length, sig.byte_order).unwrap_or(sig.start_bit);
        let values: Vec<String> = sig.value_table.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let fields = vec![
            Field::text("name", "Name", &sig.name, "DBC identifier"),
            Field::text(
                "start",
                "Start bit",
                &dbc_start.to_string(),
                "DBC convention: LSB for Intel, MSB for Motorola",
            ),
            Field::text("length", "Length", &sig.length.to_string(), "bits, 1-64"),
            Field::choice(
                "order",
                "Byte order",
                &["Intel", "Motorola"],
                (sig.byte_order == ByteOrder::Motorola) as usize,
                "o or Space toggles (Alt-o from any field)",
            ),
            Field::choice(
                "type",
                "Type",
                &["unsigned", "signed", "float"],
                if sig.float { 2 } else { sig.signed as usize },
                "Space changes; a float is 8, 10, 12, 14, 16, 32 or 64 bits long",
            ),
            Field::text(
                "exponent",
                "Float exponent",
                &sig.exponent_bits.map(|e| e.to_string()).unwrap_or_default(),
                "bits of the exponent of a float shorter than 32 bits; empty means 5",
            ),
            Field::text("factor", "Factor", &signal::format_exact(sig.factor), ""),
            Field::text("offset", "Offset", &signal::format_exact(sig.offset), ""),
            Field::text("min", "Minimum", &opt(sig.min), "optional"),
            Field::text("max", "Maximum", &opt(sig.max), "optional"),
            Field::text("unit", "Unit", sig.unit.as_deref().unwrap_or(""), "optional"),
            Field::text("values", "Value table", &values.join(", "), "e.g. 0=Off, 1=On, 3=Fault"),
            Field::text(
                "mux",
                "Multiplex",
                &sig.multiplex.map(|m| m.to_string()).unwrap_or_default(),
                "empty, M (selector) or m<value>",
            ),
            Field::text("receivers", "Receivers", &sig.receivers.join(", "), "node names, comma separated"),
            Field::text("spn", "SPN", &sig.spn.map(|s| s.to_string()).unwrap_or_default(), "J1939, optional"),
            Field::choice(
                "confidence",
                "Confidence",
                &["Unknown", "Guess", "Likely", "Confirmed"],
                sig.confidence.index(),
                "",
            ),
            Field::flag("export", "Export", sig.export, "write this signal to DBC"),
            Field::text(
                "description",
                "Description",
                &sig.description.clone().unwrap_or_default().replace('\n', " "),
                "d in the Inspector edits multi-line text",
            ),
        ];
        let title = match index {
            Some(_) => format!("Edit signal · 0x{}", key.id_hex()),
            None => format!("New signal · 0x{}", key.id_hex()),
        };
        self.popups.push(Popup::Form(Form {
            title,
            kind: FormKind::Signal { key, index },
            fields,
            cursor: 0,
            error: None,
        }));
    }

    pub fn open_bits(&mut self) {
        let Some(key) = self.need_selection() else { return };
        let Some(slot) = self.slot_with_key(key) else {
            self.info("This message is not in any loaded capture");
            return;
        };
        let len = self.max_len(key).unwrap_or(8).max(1) as usize;
        let mut bits =
            Bits { key, slot, sel: BitSel::new(len, self.config.default_byte_order), suggestions: Vec::new(), sug: 0 };
        self.refresh_suggestions(&mut bits);
        self.popups.push(Popup::Bits(bits));
    }

    /// Recompute the quick-assist suggestions of a bit inspector.
    pub fn refresh_suggestions(&self, bits: &mut Bits) {
        let Some(cap) = self.capture(bits.slot) else { return };
        let covered = analysis::covered_bits(self.project.annotation(bits.key));
        let mut out = analysis::suggest(cap, bits.key, &covered);
        // Bits that behave differently in the reference (or another) capture.
        let other = self.reference_slot().filter(|&s| s != bits.slot).or_else(|| {
            self.ready_slots().into_iter().find(|&s| s != bits.slot && self.capture(s).unwrap().contains(bits.key))
        });
        if let (Some(mine), Some(theirs)) =
            (cap.stats(bits.key), other.and_then(|s| self.capture(s)).and_then(|c| c.stats(bits.key)))
        {
            let diff = analysis::differing_bits(mine, theirs).difference(&covered);
            if !diff.is_empty() {
                out.insert(0, analysis::Suggestion::Differs { bits: diff });
            }
        }
        bits.suggestions = out;
        bits.sug = bits.sug.min(bits.suggestions.len().saturating_sub(1));
    }

    // --------------------------------------------------------------- pickers

    pub fn open_captures(&mut self) {
        let items: Vec<PickItem> = (0..self.slots.len())
            .map(|i| {
                let cref = &self.project.captures[i];
                let detail = match &self.slots[i].state {
                    crate::app::SlotState::Loading(p) => format!("loading {:.0}%", p.fraction() * 100.0),
                    crate::app::SlotState::Failed { missing: true, .. } => "file not found — R relocates".to_string(),
                    crate::app::SlotState::Failed { error, .. } => format!("failed: {error}"),
                    crate::app::SlotState::Ready(c) => {
                        let mut d = format!(
                            "{} frames · {} IDs · {}",
                            crate::util::fmt_count(c.frames.len() as u64),
                            c.key_count(),
                            fmt_time(c.live_edge_us())
                        );
                        if let Some(live) = self.recording(i) {
                            d = format!("LIVE from {} · {d}", live.iface);
                        }
                        if cref.offset_us != 0 {
                            d.push_str(&format!(" · offset {}", fmt_offset(cref.offset_us)));
                        }
                        if let Some(b) = cref.bitrate {
                            d.push_str(&format!(" · {} kbit/s", b as f64 / 1000.0));
                        }
                        if self.reference_slot() == Some(i) {
                            d.push_str(" · reference");
                        }
                        d
                    }
                };
                let mark = if self.slots[i].selected { Mark::On } else { Mark::Off };
                item(&cref.label, detail, Some(cref.colour), mark)
            })
            .collect();
        let mut picker = Picker::new(
            "Captures",
            PickerKind::Captures,
            items,
            "Enter show · Space in/out of Stacked+Merged · a add · l live · e settings · r reload · R relocate · s split · * reference · i info · w write log · d remove",
        );
        picker.cursor = self.current.min(self.slots.len().saturating_sub(1));
        self.popups.push(Popup::Picker(picker));
    }

    pub fn open_capture_settings(&mut self, slot: usize) {
        let Some(cref) = self.project.captures.get(slot) else { return };
        let colours: Vec<&str> = Colour::NAMED.iter().map(|(n, _)| *n).collect();
        let colour_index = Colour::NAMED.iter().position(|(_, c)| *c == cref.colour).unwrap_or(5);
        let fields = vec![
            Field::text("label", "Label", &cref.label, "shown wherever the capture appears"),
            Field::choice("colour", "Colour", &colours, colour_index, "←/→ change"),
            Field::text("offset", "Time offset", &fmt_offset(cref.offset_us).replace(' ', ""), "e.g. -1.25s, +250ms"),
            Field::text(
                "bitrate",
                "Bitrate",
                &cref.bitrate.map(|b| b.to_string()).unwrap_or_default(),
                "bit/s for bus load, e.g. 500k; empty = unknown",
            ),
        ];
        let title = format!("Capture settings · {}", cref.path.display());
        let uid = self.slots[slot].uid;
        self.popups.push(Popup::Form(Form { title, kind: FormKind::Capture { uid }, fields, cursor: 0, error: None }));
    }

    pub fn open_bookmarks(&mut self) {
        let items: Vec<PickItem> = self
            .project
            .bookmarks
            .iter()
            .map(|b| item(&format!("{}  {}", fmt_time(b.ts_us), b.capture), b.note.clone(), None, Mark::None))
            .collect();
        self.popups.push(Popup::Picker(Picker::new(
            "Bookmarks",
            PickerKind::Bookmarks,
            items,
            "Enter jump · e edit note · d delete · Esc close",
        )));
    }

    pub fn open_filters(&mut self) {
        let items: Vec<PickItem> =
            self.project.saved_filters.iter().map(|f| item(&f.name, f.expr.clone(), None, Mark::None)).collect();
        self.popups.push(Popup::Picker(Picker::new(
            "Saved filters",
            PickerKind::Filters,
            items,
            "type to search · Enter apply · Del delete · Esc close",
        )));
    }

    pub fn open_tag_manager(&mut self) {
        let items: Vec<PickItem> = self
            .project
            .tags
            .iter()
            .map(|t| {
                let mut detail = format!("{} uses", self.project.tag_usage(&t.name));
                if let Some(d) = &t.description {
                    detail.push_str(&format!(" · {d}"));
                }
                item(&t.name, detail, Some(t.colour), Mark::None)
            })
            .collect();
        self.popups.push(Popup::Picker(Picker::new(
            "Tags",
            PickerKind::TagManager,
            items,
            "n new · r rename (onto an existing name = merge) · c colour · e description · d delete · Esc close",
        )));
    }

    pub fn open_nodes(&mut self) {
        let items: Vec<PickItem> = self
            .project
            .nodes
            .iter()
            .map(|n| {
                let mut parts = Vec::new();
                if let Some(a) = n.address {
                    parts.push(format!("address 0x{a:02X}"));
                }
                if let Some(name) = n.j1939_name {
                    parts.push(j1939::Name(name).summary());
                }
                let uses = self.project.messages.values().filter(|m| m.transmitter.as_deref() == Some(&n.name)).count();
                parts.push(format!("transmits {uses}"));
                if let Some(d) = &n.description {
                    parts.push(d.clone());
                }
                item(&n.name, parts.join(" · "), None, Mark::None)
            })
            .collect();
        self.popups.push(Popup::Picker(Picker::new(
            "Nodes",
            PickerKind::Nodes,
            items,
            "e description · d delete · Esc close",
        )));
    }

    pub fn open_colour_picker(&mut self, target: ColourTarget) {
        let items: Vec<PickItem> =
            Colour::NAMED.iter().map(|(n, c)| item(n, String::new(), Some(*c), Mark::None)).collect();
        self.popups.push(Popup::Picker(Picker::new(
            "Colour",
            PickerKind::Colour(target),
            items,
            "Enter choose · Esc cancel",
        )));
    }

    // ---------------------------------------------------------- export/import

    pub fn open_export_form(&mut self) {
        let s = &self.project.dbc_settings;
        let (scope_index, tag) = match &s.scope {
            ExportScope::Annotated => (0, String::new()),
            ExportScope::Tagged(t) => (1, t.clone()),
            ExportScope::Filter(_) => (2, String::new()),
        };
        let output = s
            .output
            .clone()
            .unwrap_or_else(|| {
                let base = self.project_path.clone().unwrap_or_else(|| self.default_project_path());
                let name =
                    base.file_name().map(|n| n.to_string_lossy().replace(".cantilever.toml", "")).unwrap_or_default();
                base.with_file_name(format!("{}.dbc", if name.is_empty() { "export".to_string() } else { name }))
            })
            .to_string_lossy()
            .into_owned();
        let encoding = match s.encoding {
            DbcEncoding::Auto => 0,
            DbcEncoding::Utf8 => 1,
            DbcEncoding::Cp1252 => 2,
        };
        let fields = vec![
            Field::choice(
                "scope",
                "Messages",
                &["all annotated", "tagged with…", "matching current filter"],
                scope_index,
                "←/→ change",
            ),
            Field::text("tag", "Tag", &tag, "used when Messages = tagged with…"),
            Field::flag("guesses", "Include guesses", s.include_guesses, "items with confidence Guess"),
            Field::flag("stubs", "Unannotated stubs", s.include_stubs, "observed messages without annotations"),
            Field::flag("cycle", "Cycle times", s.emit_cycle_time, "GenMsgCycleTime from the observed period"),
            Field::choice(
                "encoding",
                "Encoding",
                &["auto", "utf-8", "cp1252"],
                encoding,
                "auto = Windows-1252 when possible",
            ),
            Field::path("output", "Output file", &output, "Tab completes"),
        ];
        self.popups.push(Popup::Form(Form {
            title: "Export DBC".into(),
            kind: FormKind::Export,
            fields,
            cursor: 6,
            error: None,
        }));
    }

    /// Keys matching a filter expression, judged on stats of the first capture that has each key.
    fn keys_matching(&self, filter: &Filter) -> BTreeSet<MessageKey> {
        self.all_keys()
            .into_iter()
            .filter(|&key| {
                let slot = self.slot_with_key(key);
                let stats = slot.and_then(|s| self.capture(s)).and_then(|c| c.stats(key));
                let ctx = FilterContext {
                    key,
                    annotation: self.project.annotation(key),
                    changing: stats.map(|s| !s.is_static()),
                    rate_hz: stats.map(|s| s.rate_hz()),
                    count: stats.map(|s| s.count),
                    dlc: stats.map(|s| s.max_len),
                    capture: slot.map(|s| self.label(s)),
                    ..Default::default()
                };
                filter.matches(&ctx)
            })
            .collect()
    }

    /// Run the export with the project's settings.
    pub fn run_export(&self) -> Result<cantilever_dbc::Exported, Box<cantilever_dbc::ExportReport>> {
        let caps: Vec<_> = self.slots.iter().filter_map(|s| s.capture()).collect();
        let refs: Vec<&cantilever_core::Capture> = caps.iter().map(|c| c.as_ref()).collect();
        let observed = observe(&refs);
        let matches = match &self.project.dbc_settings.scope {
            ExportScope::Filter(expr) => Filter::parse(expr).ok().map(|f| self.keys_matching(&f)),
            _ => None,
        };
        export(&ExportInput { project: &self.project, observed: &observed, filter_matches: matches.as_ref() })
    }

    /// Export to `path`, showing errors or asking about warnings as needed.
    pub fn export_dbc(&mut self, path: &Path) {
        match self.run_export() {
            Err(report) => {
                let mut lines = vec![(LineKind::Heading, "Nothing was written. Fix these first:".to_string())];
                lines.extend(report.errors().map(|i| (LineKind::Error, i.to_string())));
                lines.extend(report.warnings().map(|i| (LineKind::Warn, i.to_string())));
                self.popups.push(Popup::info("Export failed", lines));
            }
            Ok(out) => {
                let summary = out.report.summary();
                let notes: Vec<(LineKind, String)> =
                    out.report
                        .warnings()
                        .map(|i| (LineKind::Warn, i.to_string()))
                        .chain(
                            out.report.renames.iter().map(|r| {
                                (LineKind::Normal, format!("{} `{}` is written as `{}`", r.what, r.from, r.to))
                            }),
                        )
                        .collect();
                let action = ConfirmAction::WriteExport { path: path.to_path_buf(), bytes: out.bytes, summary };
                if notes.is_empty() {
                    self.confirm(action);
                } else {
                    let mut lines =
                        vec![(LineKind::Heading, format!("Export to {}: {}", path.display(), out.report.summary()))];
                    lines.extend(notes);
                    self.popups.push(Popup::Confirm(Confirm {
                        title: "Export warnings".into(),
                        lines,
                        options: vec![('w', "write anyway".into(), action)],
                        scroll: 0,
                    }));
                }
            }
        }
    }

    /// Carry out a confirmed action.
    pub fn confirm(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::Nothing => {}
            ConfirmAction::Quit => self.quit = true,
            ConfirmAction::SaveAndQuit => match self.project_path.clone() {
                Some(path) => match self.save_project(&path) {
                    Ok(()) => self.quit = true,
                    Err(e) => self.error(format!("Save failed: {e}")),
                },
                None => self.open_save_as(true),
            },
            ConfirmAction::RecoverAutosave => match self.recover_autosave() {
                Ok(()) => self.info("Recovered the autosaved project (not yet saved)"),
                Err(e) => self.error(format!("Recovery failed: {e}")),
            },
            ConfirmAction::DiscardAutosave => {
                let _ = std::fs::remove_file(self.autosave_file());
            }
            ConfirmAction::OpenProject { project, files } => {
                if let Err(e) = self.open_session(Some(project), files, true) {
                    self.error(e);
                }
            }
            ConfirmAction::WriteExport { path, bytes, summary } => {
                match cantilever_core::project::write_atomic(&path, &bytes) {
                    Ok(()) => self.info(format!("Exported {summary} to {}", path.display())),
                    Err(e) => self.error(format!("Cannot write {}: {e}", path.display())),
                }
            }
            ConfirmAction::RemoveCapture(uid) => {
                // A capture that is being recorded is finished first: its file is whole
                // (and when nothing was heard, there is no capture left to remove).
                if let Some(slot) = self.slot_by_uid(uid).filter(|&slot| self.is_recording(slot)) {
                    self.stop_live(slot, None);
                }
                if let Some(slot) = self.slot_by_uid(uid) {
                    self.remove_capture(slot);
                }
            }
            ConfirmAction::StopLive => self.stop_all_live(),
            ConfirmAction::StopLiveOf(uid) => {
                if let Some(slot) = self.slot_by_uid(uid) {
                    self.stop_live(slot, None);
                }
            }
            ConfirmAction::DeleteTag(name) => {
                let uses = self.project.tag_usage(&name);
                let edit = Edit::diff(&self.project, |p| p.delete_tag(&name));
                if self.commit("delete tag", edit) {
                    // A tag picker that is open no longer offers it, and so cannot bring it back.
                    for popup in &mut self.popups {
                        if let Popup::Picker(p) = popup
                            && matches!(p.kind, PickerKind::Tags { .. })
                        {
                            p.items.retain(|i| i.label != name);
                            p.refilter();
                        }
                    }
                    self.info(match uses {
                        0 => format!("Deleted the tag `{name}`"),
                        1 => format!("Deleted the tag `{name}` and removed it from 1 place"),
                        n => format!("Deleted the tag `{name}` and removed it from {n} places"),
                    });
                }
            }
            ConfirmAction::MergeDtcs { file, table, skipped, replace } => {
                self.merge_dtcs(&file, &table, &skipped, replace);
            }
            ConfirmAction::DeleteNode(name) => {
                let edit = Edit::diff(&self.project, |p| {
                    p.nodes.retain(|n| n.name != name);
                    for m in p.messages.values_mut() {
                        if m.transmitter.as_deref() == Some(name.as_str()) {
                            m.transmitter = None;
                        }
                        for s in &mut m.signals {
                            s.receivers.retain(|r| *r != name);
                        }
                    }
                });
                self.commit("delete node", edit);
            }
        }
    }

    /// Parse a DBC file with the project's import settings.
    pub fn read_dbc(&self, path: &Path) -> Result<cantilever_dbc::Imported, String> {
        read_dbc(path, &self.project.dbc_settings.name_pattern)
    }

    /// Read a DBC and merge it, asking about conflicts.
    pub fn import_dbc(&mut self, path: &Path) -> Result<(), String> {
        let imported = self.read_dbc(path)?;
        self.queue_imports(vec![(path.to_path_buf(), imported)]);
        Ok(())
    }

    /// Merge parsed DBC files into the project, in order.
    pub fn queue_imports(&mut self, imports: Vec<(PathBuf, cantilever_dbc::Imported)>) {
        self.pending_imports.extend(imports);
        self.advance_imports();
    }

    /// Merge the queued DBC files until one of them needs a decision. Each
    /// merge is planned against the project the previous one left behind, so
    /// the queue waits while a merge review (or any question that may replace
    /// the project, such as recovering an autosave) is open.
    pub fn advance_imports(&mut self) {
        while !self.popups.iter().any(|p| matches!(p, Popup::Merge(_) | Popup::Confirm(_))) {
            let Some((path, imported)) = self.pending_imports.pop_front() else { break };
            let plan = merge::plan(&self.project, &imported);
            if plan.conflicts.is_empty() {
                self.finish_import(&path, &imported, &plan, &[]);
            } else {
                let resolutions = vec![Resolution::KeepMine; plan.conflicts.len()];
                self.popups.push(Popup::Merge(Box::new(Merge { path, imported, plan, resolutions, cursor: 0 })));
            }
        }
    }

    pub fn finish_import(
        &mut self,
        path: &Path,
        imported: &cantilever_dbc::Imported,
        plan: &cantilever_dbc::MergePlan,
        resolutions: &[Resolution],
    ) {
        let edit = merge::apply(&self.project, imported, plan, resolutions);
        let changed = self.commit("import DBC", edit);
        let mut summary = format!(
            "Imported {}: {} new, {} completed, {} unchanged, {} conflicts resolved",
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            plan.added.len(),
            plan.filled.len(),
            plan.unchanged,
            plan.conflicts.len()
        );
        if imported.protocol == Some(Protocol::J1939) && self.project.protocol == Protocol::Raw {
            self.project.protocol = Protocol::J1939;
            self.playback.j1939_columns = true;
            self.dirty = true;
            self.filter_gen += 1;
            summary.push_str("; protocol set to J1939");
        }
        if !changed {
            summary.push_str(" (nothing to change)");
        }
        if imported.warnings.is_empty() {
            self.info(summary);
        } else {
            let mut lines = vec![(LineKind::Heading, summary)];
            lines.extend(imported.warnings.iter().map(|w| (LineKind::Warn, w.clone())));
            self.popups.push(Popup::info("Import notes", lines));
        }
    }

    // ------------------------------------------------------------------ help

    /// Open the help on the tab of the view it is asked for in; in the
    /// Inspector, where what is done is annotating, on that.
    pub fn open_help(&mut self) {
        let origin = self.context();
        let tab = if self.focus == Focus::Inspector { help::ANNOTATE } else { help::tab_of(origin) };
        self.open_help_on(tab, "");
    }

    /// Open the help on the tab called `tab`, searching it for `words` when
    /// there are any.
    pub fn open_help_on(&mut self, tab: &str, words: &str) {
        let mut help = Help::new(&self.keymap, self.context(), tab);
        help.query.set(words.trim());
        self.popups.push(Popup::Help(Box::new(help)));
    }

    // -------------------------------------------------------------- commands

    /// Resolve a capture argument: a 1-based number or a label.
    fn capture_arg(&self, arg: Option<&str>) -> Result<usize, String> {
        let Some(arg) = arg else {
            return if self.current < self.slots.len() { Ok(self.current) } else { Err("no capture is open".into()) };
        };
        if let Ok(n) = arg.parse::<usize>()
            && n >= 1
            && n <= self.slots.len()
        {
            return Ok(n - 1);
        }
        self.project
            .captures
            .iter()
            .position(|c| c.label == arg)
            .ok_or_else(|| format!("no capture `{arg}` (use its number 1-{} or its label)", self.slots.len()))
    }

    /// Execute a `:` command.
    pub fn run_command(&mut self, line: &str) -> Result<(), String> {
        let line = line.trim().trim_start_matches(':').trim();
        if line.is_empty() {
            return Ok(());
        }
        let (cmd, rest) = match line.split_once(char::is_whitespace) {
            Some((c, r)) => (c, r.trim()),
            None => (line, ""),
        };
        let args: Vec<&str> = rest.split_whitespace().collect();
        let need = |n: usize, usage: &str| -> Result<(), String> {
            if args.len() < n { Err(format!("usage: :{usage}")) } else { Ok(()) }
        };
        match cmd {
            "w" | "write" => {
                if rest.is_empty() {
                    self.save();
                } else {
                    self.save_project(&expand_home(rest)).map_err(|e| e.to_string())?;
                    self.info(format!("Saved {rest}"));
                }
            }
            "q" | "quit" => self.request_quit(),
            "q!" => self.quit = true,
            "wq" | "x" => self.confirm(ConfirmAction::SaveAndQuit),
            "open" | "add" | "o" => {
                need(1, "open <file>...")?;
                let files: Vec<PathBuf> = args.iter().map(|a| expand_home(a)).collect();
                self.open_files(&files)?;
            }
            "project" | "e" | "edit" => {
                need(1, "project <file>")?;
                self.open_session(Some(expand_home(rest)), Vec::new(), false)?;
            }
            "live" => match args.first().copied() {
                Some("stop") if self.live_slots().is_empty() => return Err("nothing is being captured".into()),
                Some("stop") => self.stop_all_live(),
                interface => self.open_live(interface),
            },
            "close" => {
                let slot = self.capture_arg(args.first().copied())?;
                self.remove_capture(slot);
            }
            "reload" => {
                let slot = self.capture_arg(args.first().copied())?;
                self.reload_capture(slot);
            }
            "split-iface" => {
                let slot = self.capture_arg(args.first().copied())?;
                self.split_interfaces(slot)?;
            }
            "offset" => {
                need(2, "offset <capture> <time>   e.g. :offset 2 -1.25s")?;
                let slot = self.capture_arg(Some(args[0]))?;
                let offset = parse_offset(args[1]).ok_or_else(|| format!("`{}` is not a time offset", args[1]))?;
                self.project.captures[slot].offset_us = offset;
                self.dirty = true;
                self.update_shifts();
                self.info(format!("{} offset {}", self.label(slot), fmt_offset(offset)));
            }
            "align" => {
                let align = match args.first().copied() {
                    Some("first") | Some("first-frame") => TimeAlign::FirstFrame,
                    Some("absolute") | Some("abs") => TimeAlign::Absolute,
                    _ => return Err("usage: :align first|absolute".into()),
                };
                self.set_time_align(align);
            }
            "bitrate" => {
                need(2, "bitrate <capture> <rate>   e.g. :bitrate 1 500k")?;
                let slot = self.capture_arg(Some(args[0]))?;
                let rate = parse_bitrate(args[1]).ok_or_else(|| format!("`{}` is not a bitrate", args[1]))?;
                self.project.captures[slot].bitrate = Some(rate);
                self.dirty = true;
            }
            "label" => {
                need(2, "label <capture> <name>")?;
                let slot = self.capture_arg(Some(args[0]))?;
                self.rename_capture(slot, args[1])?;
            }
            "goto" | "g" => {
                need(1, "goto <time>")?;
                self.goto(rest)?;
            }
            "speed" => {
                need(1, "speed <factor|max>")?;
                let index = if args[0] == "max" {
                    cantilever_core::playback::SPEEDS.len()
                } else {
                    let want: f64 =
                        args[0].trim_start_matches('x').parse().map_err(|_| "usage: :speed <factor|max>")?;
                    cantilever_core::playback::SPEEDS
                        .iter()
                        .position(|s| (*s - want).abs() < 1e-9)
                        .ok_or("available speeds: 0.01 0.1 0.25 0.5 1 2 5 10 50 100 max")?
                };
                self.engine.set_speed_index(index);
            }
            "stop" => self.engine.stop(),
            "loop" => self.dispatch(Action::ToggleLoop),
            "filter" | "f" => match args.first().copied() {
                Some("save") => {
                    need(2, "filter save <name>")?;
                    let name = args[1].to_string();
                    let expr = self.filter.source().to_string();
                    if expr.is_empty() {
                        return Err("there is no filter to save".into());
                    }
                    self.project.saved_filters.retain(|f| f.name != name);
                    self.project.saved_filters.push(SavedFilter { name: name.clone(), expr });
                    self.dirty = true;
                    self.info(format!("Saved filter `{name}`"));
                }
                Some("load") => {
                    need(2, "filter load <name>")?;
                    let expr = self
                        .project
                        .saved_filters
                        .iter()
                        .find(|f| f.name == args[1])
                        .map(|f| f.expr.clone())
                        .ok_or_else(|| format!("no saved filter `{}`", args[1]))?;
                    self.set_filter(&expr)?;
                }
                Some("delete") => {
                    need(2, "filter delete <name>")?;
                    let before = self.project.saved_filters.len();
                    self.project.saved_filters.retain(|f| f.name != args[1]);
                    if self.project.saved_filters.len() == before {
                        return Err(format!("no saved filter `{}`", args[1]));
                    }
                    self.dirty = true;
                }
                _ => self.set_filter(rest)?,
            },
            "filters" => self.open_filters(),
            "tags" => self.open_tag_manager(),
            "nodes" => self.open_nodes(),
            "bookmarks" => self.open_bookmarks(),
            "name" => {
                let key = self.sel_key.ok_or("select a message first")?;
                self.rename_message(key, rest)?;
            }
            "tag" => {
                need(1, "tag <tag>")?;
                self.toggle_tag_command(args[0])?;
            }
            "export" => match args.first().copied() {
                Some("dbc") => {
                    let path = match args.get(1) {
                        Some(p) => {
                            // Remember where exports go, like the dialog does.
                            let p = expand_home(p);
                            let abs = std::path::absolute(&p).unwrap_or(p);
                            if self.project.dbc_settings.output.as_ref() != Some(&abs) {
                                self.project.dbc_settings.output = Some(abs.clone());
                                self.dirty = true;
                            }
                            abs
                        }
                        None => self.project.dbc_settings.output.clone().ok_or("usage: :export dbc <file>")?,
                    };
                    self.export_dbc(&path);
                }
                Some("compare") => {
                    need(2, "export compare <file.csv>")?;
                    let csv = self.compare_csv();
                    std::fs::write(expand_home(args[1]), &csv).map_err(|e| format!("{}: {e}", args[1]))?;
                    self.info(format!("Wrote {} rows to {}", csv.lines().count().saturating_sub(1), args[1]));
                }
                Some("log") => {
                    need(2, "export log <file>")?;
                    self.export_log(self.current, &expand_home(args[1]))?;
                }
                Some("dtc") => {
                    need(2, "export dtc <file.csv>")?;
                    self.export_dtcs(&expand_home(args[1]))?;
                }
                _ => {
                    return Err("usage: :export dbc [file] | compare <file.csv> | log <file> | dtc <file.csv>".into());
                }
            },
            "import" => match (args.first().copied(), args.get(1)) {
                (Some("dbc"), Some(file)) => self.import_dbc(&expand_home(file))?,
                (Some("dtc"), Some(file)) => self.import_dtcs(&expand_home(file))?,
                _ => return Err("usage: :import dbc <file> | dtc <file.csv>".into()),
            },
            "graph" => {
                self.sel_key.ok_or("select a message first")?;
                let kind = match args.first().copied() {
                    Some("auto") => None,
                    Some(name) => {
                        Some(GraphKind::from_name(name).ok_or("usage: :graph line|histogram|waterfall|auto")?)
                    }
                    None => return Err("usage: :graph line|histogram|waterfall|auto".into()),
                };
                self.set_graph(kind);
            }
            "protocol" => {
                let protocol = match args.first().copied() {
                    Some("raw") => Protocol::Raw,
                    Some("j1939") | Some("J1939") => Protocol::J1939,
                    _ => return Err("usage: :protocol raw|j1939".into()),
                };
                self.set_protocol(protocol);
            }
            "compare-by" => {
                let by = match args.first().copied() {
                    Some("id") => CompareBy::Id,
                    Some("pgn") => CompareBy::Pgn,
                    _ => return Err("usage: :compare-by id|pgn".into()),
                };
                self.set_compare_by(by);
            }
            "names" => {
                need(1, "names <file.csv>")?;
                self.load_names(&expand_home(rest))?;
            }
            "apply-names" => self.apply_names(args.first().copied() == Some("all"))?,
            "j1939-nodes" => self.nodes_from_claims()?,
            "claims" => self.show_claims()?,
            "tp" => {
                self.playback.collapse_tp = match args.first().copied() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("usage: :tp on|off".into()),
                };
                self.filter_gen += 1;
            }
            "errors" => self.show_errors(self.current)?,
            "set" => {
                need(2, "set <option> <value>")?;
                self.set_option(args[0], args[1])?;
            }
            "undo" | "u" => self.undo(),
            "redo" => self.redo(),
            "help" | "h" if rest.is_empty() => self.open_help(),
            "help" | "h" => self.open_help_on(help::tab_of(self.context()), rest),
            other => return Err(format!("unknown command `{other}` (:help lists them)")),
        }
        Ok(())
    }

    pub fn set_protocol(&mut self, protocol: Protocol) {
        if self.project.protocol != protocol {
            self.project.protocol = protocol;
            self.dirty = true;
            self.filter_gen += 1;
        }
        self.playback.j1939_columns = protocol == Protocol::J1939;
        self.info(match protocol {
            Protocol::J1939 => "Protocol: J1939 — J toggles PGN/SA/DA columns, G groups by PGN",
            Protocol::Raw => "Protocol: raw CAN",
        });
    }

    pub fn rename_capture(&mut self, slot: usize, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("the label cannot be empty".into());
        }
        if self.project.captures.iter().enumerate().any(|(i, c)| i != slot && c.label == name) {
            return Err(format!("another capture is already called `{name}`"));
        }
        let old = std::mem::replace(&mut self.project.captures[slot].label, name.to_string());
        for b in &mut self.project.bookmarks {
            if b.capture == old {
                b.capture = name.to_string();
            }
        }
        self.dirty = true;
        self.filter_gen += 1;
        Ok(())
    }

    /// Set (or with an empty name, clear) a message name.
    pub fn rename_message(&mut self, key: MessageKey, name: &str) -> Result<(), String> {
        let name = name.trim();
        if !name.is_empty() && !cantilever_core::project::is_valid_identifier(name) {
            return Err(format!(
                "`{name}` is not a valid DBC identifier; try `{}`",
                cantilever_core::project::sanitize_identifier(name)
            ));
        }
        let clash =
            !name.is_empty() && self.project.messages.iter().any(|(k, m)| *k != key && m.name.as_deref() == Some(name));
        let edit = Edit::message(&self.project, key, |m| m.name = (!name.is_empty()).then(|| name.to_string()));
        self.commit("rename", edit);
        if clash {
            self.warn(format!("Another message is already named `{name}`; exports will rename one of them"));
        } else if name.len() > cantilever_core::project::MAX_IDENTIFIER_LEN {
            self.warn("Names longer than 32 characters are truncated by some DBC tools");
        }
        Ok(())
    }

    fn toggle_tag_command(&mut self, tag: &str) -> Result<(), String> {
        validate_tag(tag)?;
        let keys = self.target_keys();
        if keys.is_empty() {
            return Err("select a message first".into());
        }
        let all_have = keys.iter().all(|k| self.project.annotation(*k).is_some_and(|m| m.tags.contains(tag)));
        let edit = Edit::diff(&self.project, |p| {
            p.ensure_tag(tag);
            for k in &keys {
                let m = p.messages.entry(*k).or_default();
                if all_have {
                    m.tags.remove(tag);
                } else {
                    m.tags.insert(tag.to_string());
                }
            }
        });
        self.commit("tag", edit);
        Ok(())
    }

    /// Write a capture as a candump log. Large captures are written on a
    /// worker thread; either way the file only appears once it is complete.
    pub(crate) fn export_log(&mut self, slot: usize, path: &Path) -> Result<(), String> {
        let cap = self.capture(slot).cloned().ok_or("the capture is not loaded")?;
        let path = path.to_path_buf();
        let frames = cap.frames.len();
        let background = frames > self.sync_limit;
        let write = move || -> Result<String, String> {
            let fail = |e: std::io::Error| format!("{}: {e}", path.display());
            let mut partial = path.clone().into_os_string();
            partial.push(".part");
            let partial = PathBuf::from(partial);
            let file = std::fs::File::create(&partial).map_err(fail)?;
            let written = cap
                .write_log(std::io::BufWriter::with_capacity(1 << 20, file))
                .and_then(|()| std::fs::rename(&partial, &path));
            if let Err(e) = written {
                let _ = std::fs::remove_file(&partial);
                return Err(fail(e));
            }
            Ok(format!("Wrote {} frames to {}", crate::util::fmt_count(cap.frames.len() as u64), path.display()))
        };
        if background {
            self.info(format!("Writing {} frames in the background…", crate::util::fmt_count(frames as u64)));
            self.spawn_writer(write);
        } else {
            let done = write()?;
            self.info(done);
        }
        Ok(())
    }

    pub fn load_names(&mut self, path: &Path) -> Result<(), String> {
        let table = NameTable::load(path)?;
        let summary = format!("Loaded {} PGN names and SPNs for {} PGNs", table.pgns.len(), table.spns.len());
        self.names = Some(table);
        self.project.j1939_names = Some(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        self.dirty = true;
        self.info(format!("{summary} — :apply-names labels messages from it"));
        Ok(())
    }

    fn apply_names(&mut self, all: bool) -> Result<(), String> {
        let table = self.names.clone().ok_or("load a name table first (:names <file.csv>)")?;
        let keys: Vec<MessageKey> = if all { self.all_keys().into_iter().collect() } else { self.target_keys() };
        if keys.is_empty() {
            return Err("select a message first (or use :apply-names all)".into());
        }
        let mut work = self.project.clone();
        let mut changed = 0;
        for key in keys {
            if let Some(edit) = table.apply(&work, key) {
                edit.apply(&mut work, true);
                changed += 1;
            }
        }
        let edit = Edit::diff(&self.project, |p| p.messages = work.messages.clone());
        self.commit("apply names", edit);
        self.info(format!("Labelled {changed} messages from the name table"));
        Ok(())
    }

    fn collect_claims(&mut self) -> std::collections::BTreeMap<u8, j1939::Name> {
        let mut claims = std::collections::BTreeMap::new();
        for slot in self.ready_slots() {
            if let Some(a) = self.j1939(slot) {
                claims.extend(a.claims.iter().map(|(k, v)| (*k, *v)));
            }
        }
        claims
    }

    fn nodes_from_claims(&mut self) -> Result<(), String> {
        let claims = self.collect_claims();
        if claims.is_empty() {
            return Err("no address claims (PGN 0xEE00) in the loaded captures".into());
        }
        let keys: Vec<MessageKey> = self.all_keys().into_iter().collect();
        let edit = j1939::nodes_from_claims(&self.project, &claims, &keys);
        if self.commit("nodes from address claims", edit) {
            self.info(format!("Created or updated nodes for {} claimed addresses", claims.len()));
        } else {
            self.info("Nodes already match the address claims");
        }
        Ok(())
    }

    fn show_claims(&mut self) -> Result<(), String> {
        let claims = self.collect_claims();
        let mut lines = Vec::new();
        if claims.is_empty() {
            lines.push((LineKind::Dim, "No address claims (PGN 0xEE00) in the loaded captures.".to_string()));
        }
        for (sa, name) in &claims {
            let node = self.project.nodes.iter().find(|n| n.address == Some(*sa)).map(|n| n.name.clone());
            lines.push((
                LineKind::Normal,
                format!(
                    "SA 0x{sa:02X}  NAME 0x{:016X}  {}{}",
                    name.0,
                    name.summary(),
                    node.map(|n| format!("  → node {n}")).unwrap_or_default()
                ),
            ));
        }
        let mut sessions = 0;
        let mut incomplete = 0;
        for slot in self.ready_slots() {
            if let Some(a) = self.j1939(slot) {
                sessions += a.messages.len();
                incomplete += a.incomplete_sessions;
            }
        }
        lines.push((
            LineKind::Dim,
            format!("Transport protocol: {sessions} reassembled messages, {incomplete} incomplete sessions"),
        ));
        lines.push((LineKind::Dim, ":j1939-nodes creates nodes from these claims".to_string()));
        self.popups.push(Popup::info("J1939 address claims", lines));
        Ok(())
    }

    /// List the malformed lines of the capture in `slot`.
    pub(crate) fn show_errors(&mut self, slot: usize) -> Result<(), String> {
        let cap = self.capture(slot).cloned().ok_or("no capture is loaded")?;
        let mut lines = vec![(
            LineKind::Heading,
            format!(
                "{}: {} lines, {} frames, {} malformed lines",
                cap.path.display(),
                cap.line_count,
                cap.frames.len(),
                cap.parse_error_count
            ),
        )];
        lines.extend(cap.parse_errors.iter().map(|e| (LineKind::Normal, e.to_string())));
        if cap.parse_error_count as usize > cap.parse_errors.len() {
            lines.push((
                LineKind::Dim,
                format!("… and {} more", cap.parse_error_count as usize - cap.parse_errors.len()),
            ));
        }
        if cap.parse_error_count == 0 {
            lines.push((LineKind::Dim, "No malformed lines.".to_string()));
        }
        self.popups.push(Popup::info("Parse errors", lines));
        Ok(())
    }

    fn set_option(&mut self, option: &str, value: &str) -> Result<(), String> {
        match option {
            "theme" => {
                let mode = match value {
                    "truecolor" | "truecolour" => crate::theme::ColourMode::TrueColour,
                    "256" => crate::theme::ColourMode::Indexed,
                    "mono" => crate::theme::ColourMode::Mono,
                    _ => return Err("themes: truecolor, 256, mono".into()),
                };
                self.theme = crate::theme::Theme::new(mode);
            }
            "fps" => {
                let fps: u32 = value.parse().ok().filter(|f| (1..=240).contains(f)).ok_or("fps must be 1-240")?;
                self.config.fps = fps;
            }
            "rate-threshold" => {
                let p: f64 = value
                    .parse()
                    .ok()
                    .filter(|p: &f64| *p > 0.0)
                    .ok_or("rate-threshold must be a positive percentage")?;
                self.config.rate_change_percent = p;
            }
            "byte-order" => {
                self.config.default_byte_order = match value {
                    "intel" => ByteOrder::Intel,
                    "motorola" => ByteOrder::Motorola,
                    _ => return Err("byte-order: intel or motorola".into()),
                };
            }
            other => return Err(format!("unknown option `{other}` (theme, fps, rate-threshold, byte-order)")),
        }
        Ok(())
    }

    /// Completions for the command line.
    pub fn complete_command(&self, text: &str) -> Vec<String> {
        if text.contains(char::is_whitespace) {
            return Vec::new();
        }
        let mut names: Vec<String> = commands()
            .flat_map(|(c, _)| c.split(" / ").map(|s| s.split_whitespace().next().unwrap_or("").to_string()))
            .filter(|c| c.starts_with(text))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Whether playback state suggests the transport should keep ticking.
    pub fn is_playing(&self) -> bool {
        self.engine.state() == PlayState::Playing
    }

    pub fn status_kind(&self) -> Option<StatusKind> {
        self.status.as_ref().map(|s| s.kind)
    }
}

/// An entry of the Inspector's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorItem {
    /// The name of the message.
    Name,
    /// The tags of the message.
    Tags,
    /// The description of the message.
    Description,
    Signal(usize),
    Note(cantilever_core::project::BitSpan),
}

/// Parse a DBC file whose unnamed messages follow `name_pattern`.
fn read_dbc(path: &Path, name_pattern: &str) -> Result<cantilever_dbc::Imported, String> {
    let opts = ImportOptions { name_pattern: name_pattern.to_string() };
    cantilever_dbc::import_file(path, &opts).map_err(|e| match e {
        // The I/O error names the file itself.
        cantilever_dbc::ImportError::Io { .. } => e.to_string(),
        _ => format!("{}: {e}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()),
    })
}

/// Tags must work as filter terms and as DBC attribute list entries.
pub fn validate_tag(tag: &str) -> Result<(), String> {
    if tag.is_empty() {
        return Err("the tag name is empty".into());
    }
    if tag.len() > 32 {
        return Err("tag names are limited to 32 characters".into());
    }
    if let Some(bad) = tag.chars().find(|c| c.is_whitespace() || matches!(c, ',' | '"' | '|' | '(' | ')' | ':')) {
        return Err(format!("tag names cannot contain `{bad}`"));
    }
    if tag.starts_with('-') || tag.starts_with('!') {
        return Err("tag names cannot start with - or !".into());
    }
    Ok(())
}
