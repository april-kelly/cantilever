//! Live capture: recording a CAN interface as it happens.
//!
//! A recording is a capture like any other, except that it grows: frames
//! read by [`cantilever_socketcan`] are appended to it on every tick, and it
//! is written to a candump log as it arrives, so that it is an ordinary
//! capture file once it is stopped (and if cantilever is not there to stop
//! it). This module holds the session behind such a capture and the dialog
//! that chooses and sets up the interface.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use cantilever_core::Capture;
use cantilever_core::capture::{CaptureId, FrameBatch, default_label};
use cantilever_core::project::{CaptureRef, Colour, TimeAlign};
use cantilever_socketcan::{
    ApplyError, Asker, CanInterface, LiveEvent, LiveFeed, Secret, Setting, Settings, Step, fmt_sample_point, setup,
};

use crate::app::{App, SlotState, View, WorkerMsg};
use crate::keymap::Action;
use crate::popup::{
    Confirm, ConfirmAction, Field, FieldValue, Form, FormKind, LineKind, LiveSetup, Popup, SecretPrompt,
};
use crate::rows::TraceIndex;
use crate::util::{absolute_clean, expand_home, fmt_count, fmt_time, is_dbc, is_project, parse_bitrate};

/// The reader behind a capture that is being recorded.
pub struct LiveSession {
    /// The interface that is read.
    pub iface: String,
    feed: LiveFeed,
    /// Frames lost so far because they arrived faster than they were read.
    pub dropped: u64,
    /// The interface is down at the moment.
    pub down: bool,
    /// Why the recording is no longer being written, if it is not.
    pub record_error: Option<String>,
}

/// An attempt to set up an interface that is under way on a worker thread.
pub(crate) struct LiveJob {
    pub ticket: u64,
    /// Stops it.
    pub cancel: Arc<AtomicBool>,
    /// Takes what the user answers when `sudo` asks something.
    pub answers: Sender<Secret>,
}

/// Stands between the `sudo` of an attempt and the dialog: what it says and
/// asks is sent to the dialog, and what is answered there is handed to it.
struct Relay {
    ticket: u64,
    tell: Sender<WorkerMsg>,
    answers: Receiver<Secret>,
}

impl Asker for Relay {
    fn said(&mut self, line: &str) {
        let _ = self.tell.send(WorkerMsg::SudoSaid { ticket: self.ticket, line: line.to_string() });
    }

    fn asked(&mut self, question: &str, again: bool) {
        let _ = self.tell.send(WorkerMsg::SudoAsked { ticket: self.ticket, question: question.to_string(), again });
    }

    fn answer(&mut self) -> Option<Secret> {
        self.answers.try_recv().ok()
    }
}

/// How often a comparison that includes a recording is brought up to date.
const COMPARE_EVERY: Duration = Duration::from_millis(500);
/// How often the dialog looks for interfaces while there is none to offer.
const RESCAN_EVERY: Duration = Duration::from_millis(1500);

/// A sample point as people write it: a part of the bit time (`0.875`) or
/// a percentage (`87.5%`, `87.5`). In thousandths.
pub fn parse_sample_point(text: &str) -> Option<u16> {
    let text = text.trim();
    let (number, percent) = match text.strip_suffix('%') {
        Some(n) => (n.trim(), true),
        None => (text, false),
    };
    let value: f64 = number.parse().ok()?;
    let part = if percent || value > 1.0 { value / 100.0 } else { value };
    (part > 0.0 && part < 1.0).then(|| (part * 1000.0).round() as u16).filter(|p| (1..=999).contains(p))
}

/// What the live capture dialog asks for, once its fields make sense.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveRequest {
    pub iface: CanInterface,
    /// How the interface should be set; `None` when it has nothing to set.
    pub want: Option<Settings>,
    /// The commands that bring it there: none when it is there already.
    pub steps: Vec<Step>,
}

/// Read the dialog's fields. An error names the field it is about.
pub fn live_request(f: &Form) -> Result<LiveRequest, (&'static str, String)> {
    let none = || ("iface", "there is no CAN interface to capture from (Ctrl-r looks again)".to_string());
    let FormKind::Live(setup) = &f.kind else { return Err(none()) };
    let iface = setup.interfaces.get(f.choice("iface")).cloned().ok_or_else(none)?;
    let want = if iface.configurable {
        let bitrate = match f.text("bitrate").as_str() {
            "" => return Err(("bitrate", "enter the bitrate of the bus, such as 250k or 500000".into())),
            text => parse_bitrate(text).ok_or(("bitrate", format!("`{text}` is not a bitrate: try 250k or 500000")))?,
        };
        let sample_point =
            match f.text("sample").as_str() {
                "" => None,
                text => Some(parse_sample_point(text).ok_or((
                    "sample",
                    format!("`{text}` is not a sample point: try 0.875 or 87.5%, or leave it empty"),
                ))?),
            };
        let data_bitrate = match (f.flag("fd"), f.text("dbitrate").as_str()) {
            (false, _) => None,
            (true, "") => return Err(("dbitrate", "CAN FD needs the bitrate of its data phase, such as 2M".into())),
            (true, text) => {
                Some(parse_bitrate(text).ok_or(("dbitrate", format!("`{text}` is not a bitrate: try 2M or 2000000")))?)
            }
        };
        let want = Settings { bitrate, sample_point, listen_only: f.flag("listen"), data_bitrate };
        setup::check(&iface, &want).map_err(|(which, why)| {
            let field = match which {
                Setting::Bitrate => "bitrate",
                Setting::ListenOnly => "listen",
                Setting::Fd => "fd",
                Setting::DataBitrate => "dbitrate",
            };
            (field, why)
        })?;
        Some(want)
    } else {
        None
    };
    let steps = setup::plan(&iface, want.as_ref());
    Ok(LiveRequest { iface, want, steps })
}

/// The live capture dialog among the open ones, if it is open.
fn live_form(popups: &[Popup]) -> Option<usize> {
    popups.iter().rposition(|p| matches!(p, Popup::Form(f) if matches!(f.kind, FormKind::Live(_))))
}

impl App {
    // -------------------------------------------------------------- sessions

    /// Slots whose capture is being recorded.
    pub fn live_slots(&self) -> Vec<usize> {
        (0..self.slots.len()).filter(|&s| self.slots[s].live.is_some()).collect()
    }

    /// Whether the capture in `slot` is being recorded.
    pub fn is_recording(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(|s| s.live.is_some())
    }

    /// The session recording the capture in `slot`.
    pub fn recording(&self, slot: usize) -> Option<&LiveSession> {
        self.slots.get(slot).and_then(|s| s.live.as_ref())
    }

    /// Add a capture that records what `feed` hears on `iface` to `record`,
    /// show it, and follow it. Returns its slot.
    pub fn start_capture(&mut self, iface: &str, record: &Path, bitrate: Option<u32>, feed: LiveFeed) -> usize {
        let label = self.project.unique_label(&default_label(record));
        let colour = Colour::auto(self.project.captures.len());
        let mut slot = self.new_slot(SlotState::Failed { error: String::new(), missing: false });
        let capture = Capture::live(CaptureId(slot.uid as u32), &label, record.to_path_buf(), iface);
        slot.state = SlotState::Ready(Arc::new(capture));
        slot.live = Some(LiveSession { iface: iface.to_string(), feed, dropped: 0, down: false, record_error: None });
        self.project.captures.push(CaptureRef {
            path: record.to_path_buf(),
            label,
            colour,
            offset_us: 0,
            iface: None,
            bitrate,
            sha256: None,
        });
        self.slots.push(slot);
        let index = self.slots.len() - 1;
        self.current = index;
        self.current_pinned = true;
        // In the Capture view: the cursor is on the new capture, and the interface is seen to be read.
        self.capture_ui.cursor = index;
        self.capture_ui.scanned = None;
        self.last_live_iface = Some(iface.to_string());
        self.rebuild_engine();
        self.follow_live();
        index
    }

    /// Put the playhead where the newest frames arrive, and keep it there.
    pub fn follow_live(&mut self) {
        self.engine.seek(u64::MAX);
        self.engine.play();
        for t in &mut self.playback.traces {
            t.follow = true;
            t.cursor = 0;
        }
    }

    /// Take in what the readers have heard since the last tick.
    pub(crate) fn poll_live(&mut self) {
        let mut grew = false;
        for slot in (0..self.slots.len()).rev() {
            let Some(mut live) = self.slots[slot].live.take() else { continue };
            let (taken, ended) = self.drain_live(slot, &mut live);
            grew |= taken > 0;
            self.slots[slot].live = Some(live);
            let full = self.capture(slot).is_some_and(|c| c.truncated);
            if let Some(why) = ended {
                self.stop_live(slot, Some(why));
            } else if full {
                self.stop_live(slot, Some("the capture is as large as one can be".into()));
            }
        }
        if grew && self.clock.saturating_sub(self.live_compared) >= COMPARE_EVERY {
            // What the Compare view shows of a recording is a moment ago at most.
            self.live_compared = self.clock;
            self.compare.dirty = true;
            if self.view == View::Compare
                && let Some(mut detail) = self.compare.detail.take()
            {
                self.load_detail(&mut detail);
                self.compare.detail = Some(detail);
            }
        }
    }

    /// Append what `live` has heard to the capture in `slot`. Returns how
    /// many frames that were, and why reading ended if it did.
    fn drain_live(&mut self, slot: usize, live: &mut LiveSession) -> (usize, Option<String>) {
        let mut batches: Vec<FrameBatch> = Vec::new();
        let mut until_us = 0;
        let mut ended = None;
        while let Some(event) = live.feed.next() {
            match event {
                LiveEvent::Heard { frames, until_us: until } => {
                    until_us = until_us.max(until);
                    if !frames.is_empty() {
                        live.down = false;
                        batches.push(frames);
                    }
                }
                LiveEvent::Dropped(total) => {
                    if live.dropped == 0 {
                        self.warn(format!(
                            "{}: frames are arriving faster than they are read, and some were lost",
                            live.iface
                        ));
                    }
                    live.dropped = total;
                }
                LiveEvent::Down => {
                    live.down = true;
                    self.warn(format!("{} went down: the capture goes on when it is back up", live.iface));
                }
                LiveEvent::Up => {
                    live.down = false;
                    self.info(format!("{} is up again", live.iface));
                }
                LiveEvent::RecordFailed(why) => {
                    self.error(format!(
                        "The recording of {} can no longer be written ({why}); :export log <file> saves what is here",
                        live.iface
                    ));
                    live.record_error = Some(why);
                }
                LiveEvent::Ended(why) => {
                    ended = Some(why);
                    break;
                }
            }
        }
        let source = self.source(slot);
        let SlotState::Ready(capture) = &mut self.slots[slot].state else { return (0, ended) };
        let was_empty = capture.frames.is_empty();
        let grow = |capture: &mut Capture| {
            let taken: usize = batches.iter().map(|batch| capture.append(batch)).sum();
            capture.heard_until(until_us);
            taken
        };
        let taken = match source {
            Some(source) => self.engine.grow(source, capture, grow),
            None => grow(Arc::make_mut(capture)),
        };
        if was_empty && taken > 0 {
            // There is something to keep now, and a start time to line captures up by.
            self.dirty = true;
            if self.project.time_align == TimeAlign::Absolute {
                self.update_shifts();
            }
        }
        if taken > 0 && self.sel_key.is_none() && slot == self.current {
            self.auto_sel = self.capture(slot).and_then(|c| c.keys().first().copied());
            self.sel_key = self.auto_sel;
        }
        (taken, ended)
    }

    /// End the recording in `slot`: the reader stops, what it had still
    /// heard is taken in, and the capture is one like any other. `why` is
    /// set when reading ended by itself.
    pub fn stop_live(&mut self, slot: usize, why: Option<String>) {
        let Some(mut live) = self.slots.get_mut(slot).and_then(|s| s.live.take()) else { return };
        self.capture_ui.scanned = None;
        let following = self.engine.is_following();
        // The reader finishes the file before it is gone.
        live.feed.stop();
        self.drain_live(slot, &mut live);
        let source = self.source(slot);
        if let SlotState::Ready(capture) = &mut self.slots[slot].state {
            match source {
                Some(source) => self.engine.grow(source, capture, Capture::seal),
                None => Arc::make_mut(capture).seal(),
            }
        }
        // What was kept up with the recording is rebuilt once from the whole of it.
        self.slots[slot].trace = TraceIndex::default();
        self.slots[slot].j1939 = None;
        self.slots[slot].dtc = None;
        self.compare.dirty = true;
        self.filter_gen += 1;
        // Playback that was following has nothing left to follow: it stops where the capture ends.
        if following && !self.engine.has_live_source() {
            self.engine.seek(u64::MAX);
            self.engine.pause();
        }

        let iface = live.iface.as_str();
        let Some(capture) = self.capture(slot).cloned() else { return };
        let path = self.project.captures[slot].path.clone();
        if capture.frames.is_empty() {
            // Nothing to keep: neither the capture nor the file that was begun for it.
            let dirty = self.dirty;
            self.remove_capture(slot);
            self.dirty = dirty;
            if std::fs::metadata(&path).is_ok_and(|m| m.len() == 0) {
                let _ = std::fs::remove_file(&path);
            }
            match why {
                Some(why) => self.error(format!("The capture of {iface} ended before anything was heard: {why}")),
                None => self.warn(format!(
                    "Nothing was heard on {iface}, so there is no capture to keep — is the bitrate right?"
                )),
            }
            return;
        }
        let mut text = format!(
            "{}: {} frames, {} IDs in {}",
            self.label(slot),
            fmt_count(capture.frames.len() as u64),
            capture.key_count(),
            fmt_time(capture.duration_us)
        );
        if live.dropped > 0 {
            text.push_str(&format!(", {} lost", fmt_count(live.dropped)));
        }
        match &live.record_error {
            None => text.push_str(&format!(" — recorded to {}", path.display())),
            Some(_) => text.push_str(" — the recording is incomplete: :export log <file> writes all of it"),
        }
        match why {
            Some(why) => self.error(format!("The capture of {iface} ended: {why}. {text}")),
            None if live.dropped > 0 || live.record_error.is_some() => self.warn(format!("Stopped. {text}")),
            None => self.info(format!("Stopped. {text}")),
        }
    }

    /// End every recording.
    pub fn stop_all_live(&mut self) {
        for slot in self.live_slots().into_iter().rev() {
            self.stop_live(slot, None);
        }
    }

    /// The key for live capture: begin one, or ask whether to end the one that runs.
    pub fn live_key(&mut self) {
        let live = self.live_slots();
        if live.is_empty() {
            // From the interface list: the interface under its cursor.
            let wanted = self.interface_under_cursor().filter(|_| self.on_interfaces()).map(|i| i.name.clone());
            self.open_live(wanted.as_deref());
            return;
        }
        let mut lines = Vec::new();
        for &slot in &live {
            let (Some(capture), Some(session)) = (self.capture(slot), self.recording(slot)) else { continue };
            lines.push((
                LineKind::Normal,
                format!(
                    "{}: {} frames in {} so far, from {}, recorded to {}",
                    self.label(slot),
                    fmt_count(capture.frames.len() as u64),
                    fmt_time(capture.live_edge_us()),
                    session.iface,
                    self.project.captures[slot].path.display()
                ),
            ));
        }
        lines
            .push((LineKind::Dim, "Stopping ends the recording; the capture stays open. :live starts another.".into()));
        self.popups.push(Popup::Confirm(Confirm {
            title: "Live capture".into(),
            lines,
            options: vec![('s', "stop capturing".into(), ConfirmAction::StopLive)],
            scroll: 0,
        }));
    }

    // ---------------------------------------------------------------- dialog

    /// A file to record `iface` to that does not exist yet: next to the
    /// project, or in the working directory.
    fn suggest_record(&self, iface: &str) -> String {
        let cwd = std::env::current_dir().unwrap_or_default();
        let dir = match &self.project_path {
            Some(p) => cantilever_core::project::project_dir(p),
            None => cwd.clone(),
        };
        let taken = |name: &str| {
            dir.join(name).exists() || self.project.captures.iter().any(|c| c.label == default_label(Path::new(name)))
        };
        let name = std::iter::once(format!("{iface}.log"))
            .chain((2..).map(|n| format!("{iface}-{n}.log")))
            .find(|name| !taken(name))
            .unwrap_or_default();
        // As short as it can be said: relative paths start at the working directory.
        if dir == cwd { name } else { dir.join(name).to_string_lossy().into_owned() }
    }

    /// Where the dialog says to record to, checked: a new file in a directory that exists.
    fn live_record(&self, f: &Form) -> Result<PathBuf, String> {
        let text = f.text("record");
        if text.is_empty() {
            return Err("enter a file to record to: the capture is written there as it arrives".into());
        }
        let mut path = expand_home(&text);
        if path.extension().is_none() {
            path.set_extension("log");
        }
        let path = absolute_clean(&path);
        if is_project(&path) || is_dbc(&path) {
            return Err("a recording is a candump log: give it a name that ends in .log".into());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if [".gz", ".zst", ".zstd"].iter().any(|packed| name.ends_with(packed)) {
            return Err("a recording is written as plain text as it arrives: give it a name that ends in .log".into());
        }
        if path.exists() {
            return Err(format!("{} already exists: a recording never replaces a file", path.display()));
        }
        if !path.parent().is_some_and(Path::is_dir) {
            return Err(format!("no such directory: {}", path.parent().unwrap_or(&path).display()));
        }
        Ok(path)
    }

    /// Open the dialog that sets up an interface and starts capturing from
    /// it, showing the interface `preselect` (or the one used last, or the
    /// first real one) as it is set now.
    pub fn open_live(&mut self, preselect: Option<&str>) {
        let (interfaces, problem) = match self.can.interfaces() {
            Ok(list) => (list, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let wanted = preselect.or(self.last_live_iface.as_deref());
        let chosen = wanted
            .and_then(|name| interfaces.iter().position(|i| i.name == name))
            .or_else(|| interfaces.iter().position(|i| i.configurable))
            .unwrap_or(0);
        let missing = preselect.filter(|name| !interfaces.iter().any(|i| i.name == *name)).map(|name| {
            let listed: Vec<&str> = interfaces.iter().map(|i| i.name.as_str()).collect();
            match listed.is_empty() {
                true => format!("there is no CAN interface `{name}`: `ip link` lists none at all"),
                false => format!("there is no CAN interface `{name}`: `ip link` lists {}", listed.join(", ")),
            }
        });
        let setup = LiveSetup { interfaces, problem, scanned: self.clock, ..Default::default() };
        let mut form = Form {
            title: "Live capture".into(),
            kind: FormKind::Live(Box::new(setup)),
            fields: Vec::new(),
            cursor: 0,
            error: missing,
        };
        self.fill_live_form(&mut form, chosen);
        self.popups.push(Popup::Form(form));
    }

    /// Lay out the dialog's fields for the interface at `index`, filled in
    /// with how that interface is set now. A recording the user named is kept.
    pub(crate) fn fill_live_form(&self, f: &mut Form, index: usize) {
        let named = f.text("record");
        let FormKind::Live(setup) = &f.kind else { return };
        let keep_name = !named.is_empty() && named != setup.suggested;
        let names: Vec<&str> = setup.interfaces.iter().map(|i| i.name.as_str()).collect();
        let mut fields = Vec::new();
        let mut suggested = String::new();
        match setup.interfaces.get(index) {
            None => fields.push(Field::choice("iface", "Interface", &["(none)"], 0, "Ctrl-r looks again")),
            Some(iface) => {
                fields.push(Field::choice("iface", "Interface", &names, index, "←/→ choose · Ctrl-r looks again"));
                if iface.configurable {
                    let rate = |r: Option<u32>| r.map(|r| r.to_string()).unwrap_or_default();
                    fields.push(Field::text(
                        "bitrate",
                        "Bitrate",
                        &rate(iface.bitrate),
                        "bit/s of the bus, e.g. 125k, 250k, 500k or 1M",
                    ));
                    fields.push(Field::text(
                        "sample",
                        "Sample point",
                        &iface.sample_point.map(fmt_sample_point).unwrap_or_default(),
                        "part of the bit time, e.g. 0.875 or 87.5%; empty leaves it to the driver",
                    ));
                    if iface.supports("LISTEN-ONLY") != Some(false) {
                        fields.push(Field::flag(
                            "listen",
                            "Listen only",
                            iface.listen_only,
                            "never transmit, not even the acknowledgement of a frame",
                        ));
                    }
                    if iface.supports_fd() != Some(false) {
                        fields.push(Field::flag(
                            "fd",
                            "CAN FD",
                            iface.fd,
                            "frames of up to 64 bytes, with a faster data phase",
                        ));
                        fields.push(Field::text(
                            "dbitrate",
                            "Data bitrate",
                            &rate(iface.data_bitrate),
                            "bit/s of the data phase, e.g. 2M; used when CAN FD is on",
                        ));
                    }
                }
                let record = if keep_name {
                    named
                } else {
                    suggested = self.suggest_record(&iface.name);
                    suggested.clone()
                };
                fields.push(Field::path(
                    "record",
                    "Record to",
                    &record,
                    "the capture is written here as it arrives, as a candump log; Tab completes",
                ));
            }
        }
        if let FormKind::Live(setup) = &mut f.kind
            && !keep_name
        {
            setup.suggested = suggested;
        }
        f.cursor = f.cursor.min(fields.len() - 1);
        f.fields = fields;
    }

    /// Look for interfaces again, keeping the one that was chosen if it is still there.
    pub(crate) fn rescan_live(&mut self, f: &mut Form) {
        let was = match &f.kind {
            FormKind::Live(setup) => setup.interfaces.get(f.choice("iface")).map(|i| i.name.clone()),
            _ => return,
        };
        let found = self.can.interfaces();
        let clock = self.clock;
        let FormKind::Live(setup) = &mut f.kind else { return };
        setup.scanned = clock;
        match found {
            Ok(list) => (setup.interfaces, setup.problem) = (list, None),
            Err(e) => (setup.interfaces, setup.problem) = (Vec::new(), Some(e)),
        }
        let index = was
            .and_then(|name| setup.interfaces.iter().position(|i| i.name == name))
            .or_else(|| setup.interfaces.iter().position(|i| i.configurable))
            .unwrap_or(0);
        f.error = None;
        self.fill_live_form(f, index);
    }

    /// While the dialog has no interface to offer, keep looking: one may be plugged in.
    pub(crate) fn live_dialog_tick(&mut self) {
        let waiting = matches!(self.popups.last(), Some(Popup::Form(f)) if matches!(&f.kind, FormKind::Live(s)
            if s.interfaces.is_empty() && s.busy.is_none() && self.clock.saturating_sub(s.scanned) >= RESCAN_EVERY));
        if waiting && let Some(Popup::Form(mut form)) = self.popups.pop() {
            let error = form.error.take();
            self.rescan_live(&mut form);
            // What was said about an interface that is not there stays until one is.
            if matches!(&form.kind, FormKind::Live(s) if s.interfaces.is_empty()) {
                form.error = error;
            }
            self.popups.push(Popup::Form(form));
        }
    }

    /// Enter in the dialog: start capturing if the interface is ready, or
    /// set it up first. Returns whether the dialog is done with.
    pub(crate) fn accept_live(&mut self, f: &mut Form) -> Result<bool, String> {
        if matches!(&f.kind, FormKind::Live(setup) if setup.busy.is_some()) {
            return Ok(false);
        }
        let request = match live_request(f) {
            Ok(request) => request,
            Err((field, message)) => {
                f.focus(field);
                return Err(message);
            }
        };
        let name = &request.iface.name;
        if self.slots.iter().any(|s| s.live.as_ref().is_some_and(|l| l.iface == *name)) {
            return Err(format!("{name} is already being captured"));
        }
        if let Err(e) = self.live_record(f) {
            f.focus("record");
            return Err(e);
        }
        if request.steps.is_empty() {
            self.begin_live(f)?;
            return Ok(true);
        }
        self.configure_live(f, request.steps);
        Ok(false)
    }

    /// Carry out `steps` in the background; the outcome comes back through
    /// [`live_configured`](Self::live_configured), and what `sudo` has to
    /// say on the way through [`sudo_said`](Self::sudo_said) and
    /// [`sudo_asked`](Self::sudo_asked).
    fn configure_live(&mut self, f: &mut Form, steps: Vec<Step>) {
        let FormKind::Live(setup) = &mut f.kind else { return };
        self.live_ticket += 1;
        let ticket = self.live_ticket;
        setup.busy = Some(ticket);
        setup.steps = steps.clone();
        f.error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let (answers, answered) = channel();
        self.live_job = Some(LiveJob { ticket, cancel: cancel.clone(), answers });
        let host = self.can.clone();
        let mut relay = Relay { ticket, tell: self.worker_tx.clone(), answers: answered };
        self.spawn_job(move || {
            let result = host.apply(&steps, &mut relay, &cancel);
            // An answer that was given and not asked for is wiped with this.
            drop(relay);
            // How the interface is set now, whatever became of the attempt.
            WorkerMsg::Configured { ticket, result, interfaces: host.interfaces() }
        });
    }

    /// Give up on the attempt `ticket`, if it is the one that runs.
    fn give_up_live(&mut self, ticket: u64) {
        if let Some(job) = self.live_job.take_if(|job| job.ticket == ticket) {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Stop waiting for an attempt to set up an interface.
    pub(crate) fn cancel_live_setup(&mut self, f: &mut Form) {
        if let FormKind::Live(setup) = &mut f.kind
            && let Some(ticket) = setup.busy.take()
        {
            self.give_up_live(ticket);
            f.error = Some("Stopped waiting. It may or may not have been set up: Ctrl-r shows how it is now.".into());
        }
    }

    /// An attempt to set up an interface has finished.
    pub(crate) fn live_configured(
        &mut self,
        ticket: u64,
        result: Result<(), ApplyError>,
        interfaces: Result<Vec<CanInterface>, String>,
    ) {
        self.live_job.take_if(|job| job.ticket == ticket);
        // However it went, the interface may be set otherwise now: the Capture view looks again.
        self.capture_ui.scanned = None;
        // sudo has no more to say. Whatever it, or what it asked on its
        // behalf, may have written past this program is drawn over.
        self.popups.retain(|p| !matches!(p, Popup::Secret(prompt) if prompt.ticket == ticket));
        self.repaint = true;
        let waiting =
            |p: &Popup| matches!(p, Popup::Form(f) if matches!(&f.kind, FormKind::Live(s) if s.busy == Some(ticket)));
        // The dialog was closed, or gave up on this attempt, in the meantime.
        let Some(at) = self.popups.iter().position(waiting) else { return };
        let Popup::Form(mut form) = self.popups.remove(at) else { return };
        let chosen = form.choice("iface");
        if let FormKind::Live(setup) = &mut form.kind {
            setup.busy = None;
            setup.scanned = self.clock;
            // The fields stay as they were typed; what they are compared with is how things are now.
            match interfaces {
                Ok(list) => {
                    let name = setup.interfaces.get(chosen).map(|i| i.name.clone());
                    let index = name.and_then(|n| list.iter().position(|i| i.name == n));
                    setup.interfaces = list;
                    let names: Vec<String> = setup.interfaces.iter().map(|i| i.name.clone()).collect();
                    match (index, form.fields.iter_mut().find(|field| field.id == "iface")) {
                        (Some(index), Some(field)) => field.value = FieldValue::Choice(names, index),
                        _ => {
                            self.fill_live_form(&mut form, 0);
                            form.error = Some("the interface is gone".into());
                            self.popups.insert(at.min(self.popups.len()), Popup::Form(form));
                            return;
                        }
                    }
                }
                Err(e) if result.is_ok() => {
                    // Done, as far as can be told, but not seen to be.
                    form.error = Some(format!(
                        "The commands ran, but how it is set now cannot be read ({e}). Ctrl-r looks again."
                    ));
                    self.popups.insert(at.min(self.popups.len()), Popup::Form(form));
                    return;
                }
                // What went wrong with the attempt is what there is to say.
                Err(_) => {}
            }
        }
        let keep = match result {
            Ok(()) => match self.begin_live(&form) {
                Ok(()) => false,
                Err(e) => {
                    form.error = Some(e);
                    true
                }
            },
            Err(ApplyError::Cancelled) => true,
            Err(e @ ApplyError::NoSudo) => {
                form.error = Some(format!("Not set up: {e}. Run the commands above as root, then press Ctrl-r."));
                true
            }
            Err(e) => {
                form.error = Some(e.to_string());
                true
            }
        };
        if keep {
            self.popups.insert(at.min(self.popups.len()), Popup::Form(form));
        }
    }

    /// The interface is ready: open it and start the capture.
    fn begin_live(&mut self, f: &Form) -> Result<(), String> {
        let FormKind::Live(setup) = &f.kind else { return Err("not the live capture dialog".into()) };
        let iface = setup.interfaces.get(f.choice("iface")).cloned().ok_or("the interface is gone")?;
        if !iface.up {
            return Err(format!("{} is still down ({})", iface.name, iface.summary()));
        }
        let record = self.live_record(f)?;
        let feed = self.can.open(&iface.name, &record)?;
        self.start_capture(&iface.name, &record, iface.bitrate.filter(|_| iface.configurable), feed);
        // Short enough to be read whole: where it goes, and how it ends.
        let file = record.file_name().unwrap_or(record.as_os_str()).to_string_lossy();
        let key = self.keymap.hint(self.context(), Action::Live).map(|k| format!(" — {k} stops")).unwrap_or_default();
        self.info(format!("Capturing {}, recording to {file}{key}", iface.name));
        Ok(())
    }

    // ------------------------------------------------------------------ sudo

    /// The dialog through which the `sudo` of attempt `ticket` talks to the
    /// user, opened over the live capture dialog if it is not there yet.
    /// `None` for an attempt nobody waits for any more.
    fn sudo_prompt(&mut self, ticket: u64) -> Option<&mut SecretPrompt> {
        if self.live_job.as_ref().is_none_or(|job| job.ticket != ticket) {
            return None;
        }
        let open = |p: &Popup| matches!(p, Popup::Secret(prompt) if prompt.ticket == ticket);
        let at = match self.popups.iter().position(open) {
            Some(at) => at,
            None => {
                let waiting = |p: &Popup| matches!(p, Popup::Form(f) if matches!(&f.kind, FormKind::Live(s) if s.busy == Some(ticket)));
                let form = self.popups.iter().position(waiting)?;
                let Popup::Form(f) = &self.popups[form] else { return None };
                let FormKind::Live(setup) = &f.kind else { return None };
                let name = setup.interfaces.get(f.choice("iface")).map_or("the interface", |i| i.name.as_str());
                let mut lines = vec![(
                    LineKind::Normal,
                    format!("Setting up {name} takes root. Once sudo knows it is you, it runs:"),
                )];
                lines.extend(setup.steps.iter().map(|step| (LineKind::Dim, format!("  {step}"))));
                let prompt = SecretPrompt {
                    title: "sudo".into(),
                    lines,
                    said: Vec::new(),
                    question: None,
                    asked: false,
                    input: Secret::new(),
                    ready: None,
                    sent: false,
                    error: None,
                    ticket,
                };
                self.popups.insert(form + 1, Popup::Secret(Box::new(prompt)));
                form + 1
            }
        };
        match &mut self.popups[at] {
            Popup::Secret(prompt) => Some(prompt),
            _ => None,
        }
    }

    /// `sudo` said something while it makes sure who is asking: show it.
    pub(crate) fn sudo_said(&mut self, ticket: u64, line: String) {
        if let Some(prompt) = self.sudo_prompt(ticket) {
            prompt.said.push(line);
            let old = prompt.said.len().saturating_sub(SecretPrompt::SAID);
            prompt.said.drain(..old);
            prompt.sent = false;
        }
    }

    /// `sudo` waits for an answer: ask the user, in its words. What was
    /// typed for it ahead of time is given to it now.
    pub(crate) fn sudo_asked(&mut self, ticket: u64, question: String, again: bool) {
        let Some(prompt) = self.sudo_prompt(ticket) else { return };
        prompt.question = Some(question);
        prompt.asked = true;
        prompt.sent = false;
        prompt.error = again.then(|| "sudo did not take that.".to_string());
        if let Some(ready) = prompt.ready.take() {
            self.sudo_answered(ticket, ready);
        }
    }

    /// The user answered what `sudo` asked: hand it over.
    pub(crate) fn sudo_answered(&mut self, ticket: u64, answer: Secret) {
        let given = self.live_job.as_ref().is_some_and(|job| job.ticket == ticket && job.answers.send(answer).is_ok());
        if let Some(prompt) = self.sudo_prompt(ticket) {
            prompt.asked = false;
            prompt.sent = given;
            prompt.error = None;
        }
    }

    /// The user will not answer `sudo`: the attempt is over, and the dialog
    /// says what else can be done.
    pub(crate) fn sudo_declined(&mut self, ticket: u64) {
        self.give_up_live(ticket);
        if let Some(at) = live_form(&self.popups)
            && let Popup::Form(form) = &mut self.popups[at]
            && let FormKind::Live(setup) = &mut form.kind
            && setup.busy == Some(ticket)
        {
            setup.busy = None;
            form.error =
                Some("Not set up. As root it can be: run the commands above yourself, then press Ctrl-r.".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_points_as_people_write_them() {
        for (text, permille) in
            [("0.875", 875), (".8", 800), ("87.5%", 875), ("87.5", 875), (" 75 % ", 750), ("0.5", 500), ("99.9", 999)]
        {
            assert_eq!(parse_sample_point(text), Some(permille), "{text}");
        }
        for bad in ["", "0", "1", "1.0", "100", "100%", "-0.5", "abc", "0.875x", "nan", "0.0001"] {
            assert_eq!(parse_sample_point(bad), None, "{bad}");
        }
    }
}
