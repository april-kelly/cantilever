//! The Capture view: the captures of the project and the CAN interfaces of
//! the machine, with what can be done to either.
//!
//! Getting traffic into a session is done here in one place: opening files,
//! recording from an interface, and looking after the captures there are
//! (which one is shown, which take part in Stacked and Merged, where they
//! sit on the timeline, where their files are). All of it can also be done
//! from the other views, by `:` commands and in the capture list (`C`),
//! which share what is in this module; the view shows it at once.

use std::time::Duration;

use cantilever_core::project::TimeAlign;
use cantilever_socketcan::CanInterface;

use crate::app::{App, DisplayMode, Focus, SlotState, View};
use crate::keymap::Action;
use crate::popup::{Confirm, ConfirmAction, LineKind, Popup, PromptKind};

/// The pane of the Capture view that lists the captures, as a focus index.
pub const PANE_CAPTURES: usize = 0;
/// The pane that lists the CAN interfaces.
pub const PANE_INTERFACES: usize = 1;

/// How often the interfaces are looked at again while the view shows them:
/// an adapter that is plugged in or set up elsewhere then appears by itself.
const INTERFACES_EVERY: Duration = Duration::from_secs(2);

/// State of the Capture view.
#[derive(Default)]
pub struct CaptureUi {
    /// Capture under the cursor, as a slot.
    pub cursor: usize,
    /// First row of the capture table on screen.
    pub scroll: usize,
    /// Interface under the cursor of the interface list.
    pub iface: usize,
    /// The CAN interfaces of the machine, as they were when last looked at.
    pub interfaces: Vec<CanInterface>,
    /// Why they could not be looked at, when that failed.
    pub problem: Option<String>,
    /// App clock when they were last looked at; `None` asks for another look.
    pub(crate) scanned: Option<Duration>,
}

impl App {
    /// Show the Capture view, with the cursor on the capture the other views show.
    pub fn enter_capture(&mut self) {
        self.view = View::Capture;
        self.focus = Focus::Main(PANE_CAPTURES);
        self.capture_ui.cursor = self.current.min(self.slots.len().saturating_sub(1));
        self.scan_interfaces();
    }

    /// Whether the interface list of the Capture view has the focus.
    pub fn on_interfaces(&self) -> bool {
        self.view == View::Capture && self.focus == Focus::Main(PANE_INTERFACES)
    }

    /// The capture a capture action refers to: the one under the cursor of
    /// the Capture view, and in the other views the one on display.
    pub fn capture_target(&self) -> Option<usize> {
        let slot = if self.view == View::Capture { self.capture_ui.cursor } else { self.current };
        // The cursor may be past the end until the next draw puts it back.
        (!self.slots.is_empty()).then(|| slot.min(self.slots.len() - 1))
    }

    /// The same, saying why not when there is none to act on.
    pub(crate) fn need_capture(&mut self) -> Option<usize> {
        if self.on_interfaces() {
            let tab = self.keymap.hint(self.context(), Action::FocusNext).unwrap_or_else(|| "Tab".to_string());
            self.info(format!("That is done to a capture: {tab} goes to the list of them"));
            return None;
        }
        let slot = self.capture_target();
        if slot.is_none() {
            self.info("No capture is open yet");
        }
        slot
    }

    /// The interface under the cursor of the interface list.
    pub fn interface_under_cursor(&self) -> Option<&CanInterface> {
        self.capture_ui.interfaces.get(self.capture_ui.iface)
    }

    /// The slot whose capture is being recorded from `iface`.
    pub fn recording_of(&self, iface: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.live.as_ref().is_some_and(|live| live.iface == iface))
    }

    // -------------------------------------------------------------- captures

    /// Make the capture in `slot` the one on display. Returns whether it could be.
    pub fn show_capture(&mut self, slot: usize) -> bool {
        if !self.slots.get(slot).is_some_and(|s| s.is_ready()) {
            self.info("That capture is not loaded");
            return false;
        }
        self.current = slot;
        self.current_pinned = true;
        self.apply_mode();
        true
    }

    /// Enter in the Capture view: see the capture under the cursor in
    /// Playback, or capture from the interface under it.
    pub(crate) fn activate_capture_view(&mut self) {
        if self.on_interfaces() {
            self.activate_interface();
            return;
        }
        let Some(slot) = self.need_capture() else { return };
        if self.show_capture(slot) {
            self.view = View::Playback;
            let strip = self.strips().iter().position(|strip| strip.contains(&slot)).unwrap_or(0);
            self.focus = Focus::Main(strip);
        }
    }

    /// Take the capture in `slot` in or out of the Stacked and Merged displays.
    pub fn toggle_capture(&mut self, slot: usize) {
        let Some(s) = self.slots.get_mut(slot) else { return };
        s.selected = !s.selected;
        let taking_part = s.selected;
        self.apply_mode();
        // Said in so many words: the mark alone does not say what it is for.
        let which = match self.playback.mode {
            DisplayMode::Single => "Stacked and Merged",
            mode => mode.name(),
        };
        let label = self.label(slot).to_string();
        self.info(match taking_part {
            true => format!("{label} takes part in {which}"),
            false => format!("{label} is left out of {which}"),
        });
    }

    /// Ask where the file of the capture in `slot` is now.
    pub fn ask_relocate(&mut self, slot: usize) {
        let Some(cref) = self.project.captures.get(slot) else { return };
        let path = cref.path.to_string_lossy().into_owned();
        self.popups.push(Popup::prompt(
            "Relocate capture",
            "new location of the log file; Tab completes",
            &path,
            PromptKind::Relocate(self.slots[slot].uid),
        ));
    }

    /// Make the capture in `slot` the one the Compare view measures the others against.
    pub fn set_reference(&mut self, slot: usize) {
        let Some(s) = self.slots.get(slot) else { return };
        self.compare.reference = Some(s.uid);
        self.compare.dirty = true;
        self.info(format!("Reference capture: {}", self.label(slot)));
    }

    /// The capture the Compare view measures the others against: the one
    /// that was chosen, or the first.
    pub fn effective_reference(&self) -> Option<usize> {
        self.reference_slot().or_else(|| self.ready_slots().first().copied())
    }

    /// Show what went wrong reading the capture in `slot`: its malformed
    /// lines, or why it did not load at all.
    pub fn capture_info(&mut self, slot: usize) {
        match self.slots.get(slot).map(|s| &s.state) {
            Some(SlotState::Ready(_)) => {
                if let Err(e) = self.show_errors(slot) {
                    self.error(e);
                }
            }
            Some(SlotState::Failed { error, .. }) => {
                let lines = vec![(LineKind::Error, error.clone())];
                self.popups.push(Popup::info("Load error", lines));
            }
            Some(SlotState::Loading(_)) => self.info(format!("{} is still being read", self.label(slot))),
            None => {}
        }
    }

    /// Ask for a file to write the capture in `slot` to, as a candump log.
    pub fn ask_export_log(&mut self, slot: usize) {
        if self.capture(slot).is_none() {
            self.info("That capture is not loaded");
            return;
        }
        // Next to the capture, under a name that is not the capture's own.
        let cref = &self.project.captures[slot];
        let dir = cref.path.parent().map(|p| format!("{}/", p.display())).unwrap_or_default();
        self.popups.push(Popup::prompt(
            &format!("Write {} to a candump log", cref.label),
            "a new file; Tab completes paths",
            &format!("{dir}{}-copy.log", cref.label),
            PromptKind::ExportLog(self.slots[slot].uid),
        ));
    }

    /// Ask whether to remove the capture in `slot` from the project.
    pub fn ask_remove_capture(&mut self, slot: usize) {
        if slot >= self.slots.len() {
            return;
        }
        let label = self.label(slot);
        let question = match self.recording(slot) {
            Some(live) => {
                format!("Stop capturing {} and remove `{label}` from the project? (Its log is kept.)", live.iface)
            }
            None => format!("Remove `{label}` from the project? (The log file is not touched.)"),
        };
        self.popups.push(Popup::Confirm(Confirm {
            title: "Remove capture".into(),
            lines: vec![(LineKind::Normal, question)],
            options: vec![('y', "remove".into(), ConfirmAction::RemoveCapture(self.slots[slot].uid))],
            scroll: 0,
        }));
    }

    /// Lay the captures on the timeline by their first frames or by their
    /// real start times.
    pub fn set_time_align(&mut self, align: TimeAlign) {
        if self.project.time_align != align {
            self.project.time_align = align;
            self.dirty = true;
            self.update_shifts();
        }
        self.info(match align {
            TimeAlign::FirstFrame => "Timeline: every capture starts at 0",
            TimeAlign::Absolute => "Timeline: captures keep their real start times",
        });
    }

    pub fn toggle_time_align(&mut self) {
        self.set_time_align(match self.project.time_align {
            TimeAlign::FirstFrame => TimeAlign::Absolute,
            TimeAlign::Absolute => TimeAlign::FirstFrame,
        });
    }

    // ------------------------------------------------------------ interfaces

    /// Look at the machine's CAN interfaces again, for the interface list.
    pub fn scan_interfaces(&mut self) {
        let found = self.can.interfaces();
        let ui = &mut self.capture_ui;
        let selected = ui.interfaces.get(ui.iface).map(|i| i.name.clone());
        match found {
            Ok(list) => (ui.interfaces, ui.problem) = (list, None),
            Err(e) => (ui.interfaces, ui.problem) = (Vec::new(), Some(e)),
        }
        // The cursor stays on the interface it was on, wherever that is listed now.
        let kept = selected.and_then(|name| ui.interfaces.iter().position(|i| i.name == name));
        ui.iface = kept.unwrap_or(ui.iface).min(ui.interfaces.len().saturating_sub(1));
        ui.scanned = Some(self.clock);
    }

    /// While the Capture view shows the interfaces, keep them up to date.
    pub(crate) fn capture_view_tick(&mut self) {
        // A dialog on top looks for itself (the live capture dialog), or does not care.
        if self.view != View::Capture || !self.popups.is_empty() {
            return;
        }
        if self.capture_ui.scanned.is_none_or(|at| self.clock.saturating_sub(at) >= INTERFACES_EVERY) {
            self.scan_interfaces();
        }
    }

    /// Enter on an interface: capture from it, or ask whether to end the
    /// capture that is being recorded from it.
    fn activate_interface(&mut self) {
        let Some(name) = self.interface_under_cursor().map(|i| i.name.clone()) else {
            // None is listed: the dialog says why, and keeps looking.
            self.open_live(None);
            return;
        };
        match self.recording_of(&name) {
            Some(slot) => self.ask_stop_live(slot),
            None => self.open_live(Some(&name)),
        }
    }

    /// Ask whether to end the recording in `slot`, and only that one.
    pub fn ask_stop_live(&mut self, slot: usize) {
        let (Some(capture), Some(live)) = (self.capture(slot), self.recording(slot)) else { return };
        let lines = vec![
            (
                LineKind::Normal,
                format!(
                    "{}: {} frames in {} so far, from {}, recorded to {}",
                    self.label(slot),
                    crate::util::fmt_count(capture.frames.len() as u64),
                    crate::util::fmt_time(capture.live_edge_us()),
                    live.iface,
                    self.project.captures[slot].path.display()
                ),
            ),
            (LineKind::Dim, "Stopping ends the recording; the capture stays open.".to_string()),
        ];
        self.popups.push(Popup::Confirm(Confirm {
            title: format!("Capture of {}", live.iface),
            lines,
            options: vec![('s', "stop capturing".into(), ConfirmAction::StopLiveOf(self.slots[slot].uid))],
            scroll: 0,
        }));
    }
}
