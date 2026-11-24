//! The DTC view: the J1939 trouble codes the captures have ECUs reporting,
//! what is known of each, and tables of codes coming in and going out.
//!
//! A row is a trouble code (an SPN and a failure mode) as one ECU reports
//! it in one capture, with what it is doing at the playhead; codes that are
//! defined in the project and that no capture on display reports are rows
//! too. What a code means is kept in the project on two levels: the name of
//! the SPN, which every code of that SPN goes by, and the name and the
//! description of the code itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cantilever_core::dtc::{self, DtcTable, Episode, Lamps, Listing, Seen, TableRow, one_line, parse_number};
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::{J1939Id, TpRole};
use cantilever_core::project::{DtcId, MAX_FMI, MAX_SPN, write_atomic};
use cantilever_core::undo::Edit;

use crate::app::{App, Focus, View};
use crate::keymap::Action;
use crate::popup::{Confirm, ConfirmAction, Field, Form, FormKind, LineKind, Popup, PromptKind, TextTarget};
use crate::util::fmt_time;

/// What a trouble code is doing at the playhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DtcState {
    /// The ECU lists it as active.
    Active,
    /// It lists it as pending: detected, not confirmed.
    Pending,
    /// It lists it as permanent.
    Permanent,
    /// It has listed it before and does not list it as any of those now.
    Inactive,
    /// The capture has it reported, later than where the playhead is.
    NotYet,
    /// No capture on display reports it: it is in the list because it is defined.
    Defined,
}

/// The states that go by a single word, which a search may ask for.
const STATES: [DtcState; 5] =
    [DtcState::Active, DtcState::Pending, DtcState::Permanent, DtcState::Inactive, DtcState::Defined];

impl DtcState {
    pub fn label(self) -> &'static str {
        match self {
            DtcState::Active => "active",
            DtcState::Pending => "pending",
            DtcState::Permanent => "permanent",
            DtcState::Inactive => "inactive",
            DtcState::NotYet => "not yet",
            DtcState::Defined => "defined",
        }
    }

    /// The mark in front of the label.
    pub fn mark(self) -> &'static str {
        match self {
            DtcState::Active => "●",
            DtcState::Pending => "◐",
            DtcState::Permanent => "■",
            DtcState::Inactive => "○",
            DtcState::NotYet | DtcState::Defined => "·",
        }
    }

    /// Whether the ECU has the code in one of its lists at the playhead.
    pub fn is_listed(self) -> bool {
        matches!(self, DtcState::Active | DtcState::Pending | DtcState::Permanent)
    }
}

/// What the rows of the DTC view are ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DtcSort {
    /// By ECU, the codes of each by SPN.
    #[default]
    Ecu,
    Spn,
    /// What is active first.
    State,
    /// In the order in which the codes were first reported.
    First,
}

impl DtcSort {
    pub const ALL: [DtcSort; 4] = [DtcSort::Ecu, DtcSort::Spn, DtcSort::State, DtcSort::First];

    pub fn name(self) -> &'static str {
        match self {
            DtcSort::Ecu => "ECU",
            DtcSort::Spn => "SPN",
            DtcSort::State => "state",
            DtcSort::First => "first seen",
        }
    }
}

/// Which row of the DTC view a row is, whatever the order of the rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DtcRowKey {
    /// The capture that has the code reported, as a slot uid, and the source
    /// address of the ECU that reports it; `None` for a code that is in the
    /// list because it is defined.
    pub reported: Option<(u64, u8)>,
    pub id: DtcId,
}

/// A row of the DTC view.
#[derive(Clone, Debug, PartialEq)]
pub struct DtcRow {
    pub key: DtcRowKey,
    /// The slot of the capture that has it reported.
    pub slot: Option<usize>,
    pub state: DtcState,
    /// Capture-local times of the first and the last message that listed it.
    pub first_ts_us: u64,
    pub last_ts_us: u64,
    /// Messages that listed it.
    pub reports: u32,
    /// Occurrence count as last reported by the playhead (or as first
    /// reported, where that is yet to come).
    pub count: Option<u8>,
    /// The ECU set the conversion method bit: the SPN may be laid out another way.
    pub cm: bool,
    /// The lamps of the ECU at the playhead, while it lists the code.
    pub lamps: Option<Lamps>,
    /// When it was listed, and how.
    pub episodes: Vec<Episode>,
}

impl DtcRow {
    /// Source address of the ECU that reports it.
    pub fn sa(&self) -> Option<u8> {
        self.key.reported.map(|(_, sa)| sa)
    }
}

/// Where the name of an SPN comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpnSource {
    /// It was given in the project, for the trouble codes.
    Project,
    /// A signal of this message carries the SPN.
    Signal(MessageKey),
    /// The J1939 name table has it.
    NameTable,
}

/// The names SPNs go by, each with where it is from.
pub type SpnNames = BTreeMap<u32, (String, SpnSource)>;

/// State of the DTC view.
#[derive(Default)]
pub struct DtcUi {
    /// The row under the cursor.
    pub cursor: Option<DtcRowKey>,
    /// Where in the list that was, to stay there when the row goes away.
    at: usize,
    /// First row on screen.
    pub scroll: usize,
    pub sort: DtcSort,
    pub reverse: bool,
    /// Codes that are defined and that no capture on display reports are left out.
    pub reported_only: bool,
    /// Words the rows are narrowed down to.
    pub query: String,
}

/// The file name of a path, for messages.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl App {
    /// Show the DTC view.
    pub fn enter_dtc(&mut self) {
        self.view = View::Dtc;
        self.focus = Focus::Main(0);
    }

    /// The name of the node (ECU) with source address `sa`.
    pub fn ecu_name(&self, sa: u8) -> Option<&str> {
        self.project.nodes.iter().find(|n| n.address == Some(sa)).map(|n| n.name.as_str())
    }

    /// What every SPN that has a name is called: by the project first, else
    /// by a signal that carries the SPN, else by the J1939 name table.
    pub fn spn_names(&self) -> SpnNames {
        let mut names = SpnNames::new();
        for def in self.names.iter().flat_map(|table| table.spns.values()).flatten() {
            names.entry(def.spn).or_insert_with(|| (def.name.clone(), SpnSource::NameTable));
        }
        for (key, message) in &self.project.messages {
            for signal in &message.signals {
                if let Some(spn) = signal.spn {
                    names.insert(spn, (signal.name.clone(), SpnSource::Signal(*key)));
                }
            }
        }
        for (spn, name) in &self.project.spn_names {
            names.insert(*spn, (name.clone(), SpnSource::Project));
        }
        names
    }

    /// What a trouble code is called in a line, and whether that is a name
    /// of its own (rather than that of its SPN).
    pub fn dtc_name(&self, id: DtcId, names: &SpnNames) -> Option<(String, bool)> {
        if let Some(name) = self.project.dtc(id).and_then(|def| def.name.clone()) {
            return Some((name, true));
        }
        names.get(&id.spn).map(|(name, _)| (name.clone(), false))
    }

    /// The rows of the DTC view as it shows them: narrowed down and in order.
    pub fn dtc_rows(&mut self) -> Vec<DtcRow> {
        let mut rows = Vec::new();
        let mut reported: BTreeSet<DtcId> = BTreeSet::new();
        let slots = if self.is_j1939() { self.active_slots() } else { Vec::new() };
        for slot in slots {
            let Some(found) = self.dtcs(slot) else { continue };
            let uid = self.slots[slot].uid;
            let now = self.local_playhead(slot);
            let mut by_code: BTreeMap<(u8, DtcId), Vec<&Episode>> = BTreeMap::new();
            for episode in &found.episodes {
                by_code.entry((episode.sa, episode.id())).or_default().push(episode);
            }
            for ((sa, id), episodes) in by_code {
                reported.insert(id);
                // The list that has it at the playhead, the one that says most first.
                let listing = [Listing::Active, Listing::Pending, Listing::Permanent]
                    .into_iter()
                    .find_map(|l| episodes.iter().find(|e| e.dm.listing() == l && e.listed_at(now)));
                let begun: Vec<&&Episode> = episodes.iter().filter(|e| e.first_ts_us <= now).collect();
                let state = match listing.map(|e| e.dm.listing()) {
                    Some(Listing::Active) => DtcState::Active,
                    Some(Listing::Pending) => DtcState::Pending,
                    Some(_) => DtcState::Permanent,
                    None if begun.is_empty() => DtcState::NotYet,
                    None => DtcState::Inactive,
                };
                let latest = begun.last().map_or(episodes[0], |e| **e);
                rows.push(DtcRow {
                    key: DtcRowKey { reported: Some((uid, sa)), id },
                    slot: Some(slot),
                    state,
                    first_ts_us: episodes.iter().map(|e| e.first_ts_us).min().unwrap_or(0),
                    last_ts_us: episodes.iter().map(|e| e.last_ts_us).max().unwrap_or(0),
                    reports: episodes.iter().map(|e| e.reports).sum(),
                    count: if begun.is_empty() { latest.count_first } else { latest.count_last },
                    cm: episodes.iter().any(|e| e.cm),
                    lamps: listing.and_then(|e| found.senders.get(&(sa, e.dm))).and_then(|sender| sender.lamps_at(now)),
                    episodes: episodes.into_iter().cloned().collect(),
                });
            }
        }
        if !self.dtc_ui.reported_only {
            for &id in self.project.dtcs.keys().filter(|id| !reported.contains(id)) {
                rows.push(DtcRow {
                    key: DtcRowKey { reported: None, id },
                    slot: None,
                    state: DtcState::Defined,
                    first_ts_us: 0,
                    last_ts_us: 0,
                    reports: 0,
                    count: None,
                    cm: false,
                    lamps: None,
                    episodes: Vec::new(),
                });
            }
        }

        let words: Vec<String> = self.dtc_ui.query.to_lowercase().split_whitespace().map(str::to_string).collect();
        if !words.is_empty() {
            let names = self.spn_names();
            rows.retain(|row| {
                let id = row.key.id;
                let def = self.project.dtc(id);
                let mut hay = format!("spn {} fmi {} {} {}", id.spn, id.fmi, dtc::fmi_text(id.fmi), row.state.label());
                for text in [def.and_then(|d| d.name.as_deref()), def.and_then(|d| d.description.as_deref())] {
                    hay.push_str(&format!(" {}", text.unwrap_or_default()));
                }
                if let Some((name, _)) = names.get(&id.spn) {
                    hay.push_str(&format!(" {name}"));
                }
                if let Some(sa) = row.sa() {
                    hay.push_str(&format!(" {sa:02x} 0x{sa:02x} {}", self.ecu_name(sa).unwrap_or_default()));
                }
                if let Some(slot) = row.slot {
                    hay.push_str(&format!(" {}", self.label(slot)));
                }
                let hay = hay.to_lowercase();
                // A word that is a state is that state and no other: `active` is not in `inactive`.
                words.iter().all(|word| match STATES.iter().find(|state| state.label() == word) {
                    Some(state) => row.state == *state,
                    None => hay.contains(word.as_str()),
                })
            });
        }

        // Codes that are only defined come after those that are reported,
        // except where the order is that of the SPNs.
        let place = |row: &DtcRow| (row.slot.is_none(), row.slot, row.sa(), row.key.id);
        let first = |row: &DtcRow| row.slot.map(|slot| row.first_ts_us + self.shift(slot));
        match self.dtc_ui.sort {
            DtcSort::Ecu => rows.sort_by_key(place),
            DtcSort::Spn => rows.sort_by_key(|row| (row.key.id, row.slot, row.sa())),
            DtcSort::State => rows.sort_by_key(|row| (row.state, place(row))),
            DtcSort::First => rows.sort_by_key(|row| (row.slot.is_none(), first(row), place(row))),
        }
        if self.dtc_ui.reverse {
            rows.reverse();
        }
        rows
    }

    /// Keep the cursor of the DTC view on a row: the one it is on, or where
    /// that one was when it is gone. Returns the index of its row.
    pub fn sync_dtc(&mut self, rows: &[DtcRow]) -> Option<usize> {
        let ui = &mut self.dtc_ui;
        let found = ui.cursor.and_then(|key| rows.iter().position(|row| row.key == key));
        let at = found.unwrap_or(ui.at).min(rows.len().saturating_sub(1));
        ui.at = at;
        ui.cursor = rows.get(at).map(|row| row.key);
        ui.cursor.map(|_| at)
    }

    /// Move the cursor of the DTC view by `delta` rows.
    pub fn move_dtc_cursor(&mut self, delta: isize) {
        let rows = self.dtc_rows();
        let Some(at) = self.sync_dtc(&rows) else { return };
        let next = (at as isize + delta).clamp(0, rows.len() as isize - 1) as usize;
        self.dtc_ui.at = next;
        self.dtc_ui.cursor = Some(rows[next].key);
    }

    /// The row under the cursor, saying so when there is none.
    fn dtc_target(&mut self) -> Option<DtcRow> {
        let mut rows = self.dtc_rows();
        let at = self.sync_dtc(&rows);
        if at.is_none() {
            let add = self.keymap.hint(self.context(), Action::DtcAdd).unwrap_or_default();
            self.info(format!("No trouble code here: {add} adds one"));
        }
        at.map(|at| rows.swap_remove(at))
    }

    /// Put the cursor on a row of the code `id`, showing the codes that are
    /// only defined again if it is one of those.
    fn show_dtc(&mut self, id: DtcId) {
        for attempt in 0..2 {
            let rows = self.dtc_rows();
            if let Some(at) = rows.iter().position(|row| row.key.id == id) {
                self.dtc_ui.at = at;
                self.dtc_ui.cursor = Some(rows[at].key);
                return;
            }
            // It is there and not shown: whatever narrows the list down is taken off.
            if attempt == 0 && self.project.dtc(id).is_some() {
                self.dtc_ui.reported_only = false;
                self.dtc_ui.query.clear();
            }
        }
    }

    // --------------------------------------------------------------- the list

    pub fn cycle_dtc_sort(&mut self) {
        let at = DtcSort::ALL.iter().position(|sort| *sort == self.dtc_ui.sort).unwrap_or(0);
        self.dtc_ui.sort = DtcSort::ALL[(at + 1) % DtcSort::ALL.len()];
        self.dtc_ui.reverse = false;
        self.info(format!("Sorted by {}", self.dtc_ui.sort.name()));
    }

    pub fn toggle_dtc_scope(&mut self) {
        self.dtc_ui.reported_only = !self.dtc_ui.reported_only;
        self.info(match self.dtc_ui.reported_only {
            true => "Showing the codes the captures on display report",
            false => "Showing every code: those that are only defined, too",
        });
    }

    /// Ask for words to narrow the list down to.
    pub fn open_dtc_find(&mut self) {
        let current = self.dtc_ui.query.clone();
        self.popups.push(Popup::prompt(
            "Find trouble codes",
            "words and numbers: an SPN, a name, an ECU, a state such as active; empty shows all",
            &current,
            PromptKind::DtcFind,
        ));
    }

    pub fn set_dtc_query(&mut self, text: &str) {
        self.dtc_ui.query = text.trim().to_string();
        self.dtc_ui.scroll = 0;
        let rows = self.dtc_rows();
        if !self.dtc_ui.query.is_empty() {
            self.info(format!("{} with `{}`", plural(rows.len(), "code", "codes"), self.dtc_ui.query));
        }
    }

    // ---------------------------------------------------------------- editing

    /// Open the editor of the code under the cursor.
    pub fn edit_dtc(&mut self) {
        if let Some(row) = self.dtc_target() {
            self.open_dtc_form(Some(row.key.id));
        }
    }

    /// Open the editor of a trouble code: of `id`, or of one to be added.
    pub fn open_dtc_form(&mut self, id: Option<DtcId>) {
        let def = id.and_then(|id| self.project.dtc(id));
        let text = |value: Option<&String>| value.map(|v| v.replace('\n', " ")).unwrap_or_default();
        let mut fields = Vec::new();
        if id.is_none() {
            fields.push(Field::text("spn", "SPN", "", "1 to 524287; 0x… is read as hexadecimal"));
            fields.push(Field::text("fmi", "FMI", "", "failure mode, 0 to 31; empty to name the SPN and nothing else"));
        }
        let spn_name = id.and_then(|id| self.project.spn_name(id.spn)).unwrap_or_default();
        fields.extend([
            Field::text("spn_name", "SPN name", spn_name, "what the SPN stands for: every code of the SPN goes by it"),
            Field::text(
                "name",
                "Code name",
                &text(def.and_then(|d| d.name.as_ref())),
                "this code in a line; empty shows the SPN name and the failure mode",
            ),
            Field::text(
                "description",
                "Description",
                &text(def.and_then(|d| d.description.as_ref())),
                "what is known of this code; d in the list edits multi-line text",
            ),
        ]);
        let title = match id {
            Some(id) => format!("Trouble code · {id} · {}", dtc::fmi_text(id.fmi)),
            None => "Add a trouble code".to_string(),
        };
        // Editing goes to what the code itself is called; adding starts with its numbers.
        let cursor = if id.is_some() { 1 } else { 0 };
        self.popups.push(Popup::Form(Form { title, kind: FormKind::Dtc { id }, fields, cursor, error: None }));
    }

    /// Take what the editor of a trouble code says.
    pub(crate) fn accept_dtc(&mut self, f: &mut Form, id: Option<DtcId>) -> Result<(), String> {
        let (spn, fmi) = match id {
            Some(id) => (id.spn, Some(id.fmi)),
            None => {
                let spn = parse_number(&f.text("spn")).filter(|spn| (1..=MAX_SPN).contains(spn));
                let Some(spn) = spn else {
                    f.focus("spn");
                    return Err(format!("the SPN is a number from 1 to {MAX_SPN}"));
                };
                let fmi = match f.text("fmi").as_str() {
                    "" => None,
                    text => match parse_number(text).filter(|fmi| *fmi <= MAX_FMI as u32) {
                        Some(fmi) => Some(fmi as u8),
                        None => {
                            f.focus("fmi");
                            return Err(format!("the FMI is a number from 0 to {MAX_FMI}, or left empty"));
                        }
                    },
                };
                (spn, fmi)
            }
        };
        let (spn_name, name, description) =
            (one_line(&f.text("spn_name")), one_line(&f.text("name")), f.text("description"));
        let Some(fmi) = fmi else {
            // The SPN alone: it has a name and nothing else.
            if !name.is_empty() || !description.is_empty() {
                f.focus("fmi");
                return Err("a code name and a description are those of one code: say which FMI".into());
            }
            if spn_name.is_empty() {
                f.focus("spn_name");
                return Err("give the SPN a name, or an FMI to define one of its codes".into());
            }
            if self.name_spn(spn, &spn_name) {
                self.info(format!("SPN {spn} is `{spn_name}`"));
            }
            return Ok(());
        };
        let code = DtcId::new(spn, fmi);
        let adding = id.is_none();
        let before = self.project.dtc(code).cloned().unwrap_or_default();
        // A one-line edit keeps a multi-line description unless the text changed.
        let unchanged = before.description.as_ref().is_some_and(|d| d.replace('\n', " ") == description);
        let edit = Edit::diff(&self.project, |p| {
            // A field left empty when adding says nothing: only an edit takes a name away.
            if !adding || !spn_name.is_empty() {
                p.set_spn_name(spn, &spn_name);
            }
            p.edit_dtc(code, |def| {
                if !adding || !name.is_empty() {
                    def.name = (!name.is_empty()).then(|| name.clone());
                }
                if !unchanged && (!adding || !description.is_empty()) {
                    def.description = (!description.is_empty()).then(|| description.clone());
                }
            });
        });
        let changed = self.commit(if adding { "add trouble code" } else { "edit trouble code" }, edit);
        if adding && self.project.dtc(code).is_none() {
            // Nothing was said of it: there is no entry to show.
            f.focus("name");
            return Err(format!("say something of {code}: a name or a description"));
        }
        self.show_dtc(code);
        if changed {
            self.info(format!("{code} saved"));
        }
        Ok(())
    }

    /// Name an SPN for the trouble codes; with an empty name it goes back
    /// to what a signal or the name table calls it. Returns whether that
    /// changed anything.
    pub fn name_spn(&mut self, spn: u32, name: &str) -> bool {
        let name = one_line(name);
        let edit = Edit::diff(&self.project, |p| p.set_spn_name(spn, &name));
        self.commit("name SPN", edit)
    }

    /// Ask what the SPN of the code under the cursor stands for.
    pub fn open_spn_name(&mut self) {
        let Some(row) = self.dtc_target() else { return };
        let spn = row.key.id.spn;
        let current = self.project.spn_name(spn).unwrap_or_default().to_string();
        // What it goes by when the project does not say.
        let other = self.spn_names().remove(&spn).filter(|(_, source)| *source != SpnSource::Project);
        let hint = match other {
            Some((name, SpnSource::Signal(key))) if current.is_empty() => {
                format!("it goes by the name of a signal of 0x{}: {name}. A name given here goes first", key.id_hex())
            }
            Some((name, _)) if current.is_empty() => {
                format!("the name table calls it {name}. A name given here goes first")
            }
            _ => "what the SPN stands for, whatever the failure mode; empty clears the name".to_string(),
        };
        self.popups.push(Popup::prompt(&format!("Name SPN {spn}"), &hint, &current, PromptKind::SpnName(spn)));
    }

    /// Open the multi-line description of the code under the cursor.
    pub fn open_dtc_describe(&mut self) {
        let Some(row) = self.dtc_target() else { return };
        let id = row.key.id;
        let text = self.project.dtc(id).and_then(|def| def.description.clone()).unwrap_or_default();
        self.open_text(format!("Describe {id}"), &text, None, TextTarget::Dtc(id));
    }

    /// Delete what is defined for the code under the cursor: its name and
    /// its description. The name of its SPN is another matter.
    pub fn delete_dtc(&mut self) {
        let Some(row) = self.dtc_target() else { return };
        let id = row.key.id;
        if self.project.dtc(id).is_none() {
            let name = self.keymap.hint(self.context(), Action::Rename).unwrap_or_default();
            self.info(match self.project.spn_name(id.spn) {
                Some(_) => {
                    format!("Nothing is defined for {id} itself: its name is that of the SPN ({name} changes it)")
                }
                None => format!("Nothing is defined for {id}"),
            });
            return;
        }
        let edit = Edit::diff(&self.project, |p| {
            p.dtcs.remove(&id);
        });
        if self.commit("delete trouble code", edit) {
            let undo =
                self.keymap.hint(self.context(), Action::Undo).map(|k| format!(" ({k} undoes)")).unwrap_or_default();
            self.info(format!("Deleted what was defined for {id}{undo}"));
        }
    }

    // ----------------------------------------------------------------- tables

    /// The directory dialogs about files start in: that of the project, or
    /// of the capture that was opened last.
    fn working_dir(&self) -> String {
        let dir = match &self.project_path {
            Some(project) => project.parent(),
            None => self.project.captures.last().and_then(|c| c.path.parent()),
        };
        dir.filter(|d| !d.as_os_str().is_empty()).map(|d| format!("{}/", d.display())).unwrap_or_default()
    }

    /// Ask for a table of trouble codes to import.
    pub fn ask_import_dtcs(&mut self) {
        let dir = self.working_dir();
        self.popups.push(Popup::prompt(
            "Import trouble codes",
            "a CSV table whose first row names its columns: spn, fmi, name, description (also spn_name).\n\
             A row without an FMI names its SPN. Tab completes.",
            &dir,
            PromptKind::ImportDtc,
        ));
    }

    /// Read a table of trouble codes and merge it into the project, asking
    /// first where the two say different things.
    pub fn import_dtcs(&mut self, path: &Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (text, _) = cantilever_dbc::encoding::decode_auto(&bytes);
        let file = file_name(path);
        let read = dtc::read_table(&text).map_err(|e| format!("{file}: {e}"))?;
        let mut table = read.table;
        // A name the SPN goes by already, from a signal or the name table, is not written down again.
        let known = self.spn_names();
        table.spn_names.retain(|spn, name| {
            !known.get(spn).is_some_and(|(known, source)| *source != SpnSource::Project && known == name)
        });
        let plan = dtc::plan_merge(&self.project, &table);
        if plan.differences.is_empty() {
            self.merge_dtcs(&file, &table, &read.skipped, false);
            return Ok(());
        }
        let n = plan.differences.len();
        let mut lines = vec![(
            LineKind::Heading,
            format!("{file} says {} differently from the project:", plural(n, "thing", "things")),
        )];
        const SHOWN: usize = 8;
        for d in plan.differences.iter().take(SHOWN) {
            lines.push((LineKind::Normal, format!("{}: `{}` here, `{}` in the file", d.what, d.mine, d.theirs)));
        }
        if n > SHOWN {
            lines.push((LineKind::Dim, format!("… and {} more", n - SHOWN)));
        }
        lines.push((LineKind::Dim, "Either way what the project lacks is added. Esc imports nothing.".to_string()));
        let action = |replace| ConfirmAction::MergeDtcs {
            file: file.clone(),
            table: table.clone(),
            skipped: read.skipped.clone(),
            replace,
        };
        self.popups.push(Popup::Confirm(Confirm {
            title: "Import trouble codes".into(),
            lines,
            options: vec![('f', "take the file's".into(), action(true)), ('m', "keep mine".into(), action(false))],
            scroll: 0,
        }));
        Ok(())
    }

    /// Merge a table that was read into the project, as one undo step.
    pub fn merge_dtcs(&mut self, file: &str, table: &DtcTable, skipped: &[String], replace: bool) {
        let plan = dtc::plan_merge(&self.project, table);
        let changed = self.commit("import trouble codes", dtc::merge_table(&self.project, table, replace));
        let mut summary = format!(
            "Imported {file}: {} and {} new, {} completed, {} unchanged",
            plural(plan.new_codes, "code", "codes"),
            plural(plan.new_names, "SPN name", "SPN names"),
            plan.filled,
            plan.unchanged
        );
        match (plan.differences.len(), replace) {
            (0, _) => {}
            (n, true) => summary.push_str(&format!(", {n} replaced")),
            (n, false) => summary.push_str(&format!(", {n} kept as they were")),
        }
        if !changed {
            summary.push_str(" (nothing to change)");
        }
        if skipped.is_empty() {
            self.info(summary);
            return;
        }
        const SHOWN: usize = 40;
        let mut lines = vec![
            (LineKind::Heading, summary),
            (LineKind::Normal, format!("{} of the file left out:", plural(skipped.len(), "row", "rows"))),
        ];
        lines.extend(skipped.iter().take(SHOWN).map(|why| (LineKind::Warn, why.clone())));
        if skipped.len() > SHOWN {
            lines.push((LineKind::Dim, format!("… and {} more", skipped.len() - SHOWN)));
        }
        self.popups.push(Popup::info("Import notes", lines));
    }

    /// Everything there is to say about trouble codes, as rows of a table:
    /// what is defined, and what every loaded capture has reported.
    pub fn dtc_table_rows(&mut self) -> Vec<TableRow> {
        let names = self.spn_names();
        let spn_name = |spn: u32| names.get(&spn).map(|(name, _)| name.clone()).unwrap_or_default();
        // What the captures have of each code, by capture and ECU.
        let mut seen: BTreeMap<DtcId, Vec<Seen>> = BTreeMap::new();
        let slots = if self.is_j1939() { self.ready_slots() } else { Vec::new() };
        for slot in slots {
            let Some(found) = self.dtcs(slot) else { continue };
            let mut by_code: BTreeMap<(DtcId, u8), Vec<&Episode>> = BTreeMap::new();
            for episode in &found.episodes {
                by_code.entry((episode.id(), episode.sa)).or_default().push(episode);
            }
            for ((id, sa), episodes) in by_code {
                let mut listed: Vec<&str> = Vec::new();
                for text in episodes.iter().map(|e| e.dm.listing_text()) {
                    if !listed.contains(&text) {
                        listed.push(text);
                    }
                }
                let last = episodes[episodes.len() - 1];
                seen.entry(id).or_default().push(Seen {
                    capture: self.label(slot).to_string(),
                    sa,
                    ecu_name: self.ecu_name(sa).unwrap_or_default().to_string(),
                    listed_as: listed.join(" + "),
                    count: last.count_last,
                    first_ts_us: episodes.iter().map(|e| e.first_ts_us).min().unwrap_or(0),
                    last_ts_us: episodes.iter().map(|e| e.last_ts_us).max().unwrap_or(0),
                    reports: episodes.iter().map(|e| e.reports).sum(),
                    lamps: last.lamps.describe(),
                });
            }
        }
        let codes: BTreeSet<DtcId> = self.project.dtcs.keys().chain(seen.keys()).copied().collect();
        let mut rows = Vec::new();
        // An SPN that has a name and no code to carry it has a row of its own, so that the name is kept.
        let with_codes: BTreeSet<u32> = codes.iter().map(|id| id.spn).collect();
        for (spn, name) in self.project.spn_names.iter().filter(|(spn, _)| !with_codes.contains(spn)) {
            rows.push(TableRow { spn: *spn, spn_name: name.clone(), ..Default::default() });
        }
        for id in codes {
            let def = self.project.dtc(id).cloned().unwrap_or_default();
            let row = |seen: Option<Seen>| TableRow {
                spn: id.spn,
                fmi: Some(id.fmi),
                spn_name: spn_name(id.spn),
                name: def.name.clone().unwrap_or_default(),
                description: def.description.clone().unwrap_or_default(),
                seen,
            };
            match seen.remove(&id) {
                Some(sightings) => rows.extend(sightings.into_iter().map(|s| row(Some(s)))),
                None => rows.push(row(None)),
            }
        }
        rows.sort_by_key(|row| (row.spn, row.fmi));
        rows
    }

    /// The same as CSV: a table that [`App::import_dtcs`] reads back.
    pub fn dtc_csv(&mut self) -> String {
        dtc::write_table(&self.dtc_table_rows())
    }

    /// Ask for a file to write the trouble codes to.
    pub fn ask_export_dtcs(&mut self) {
        let name = match &self.project_path {
            Some(project) => format!("{}-dtc.csv", file_name(project).replace(".cantilever.toml", "")),
            None => "trouble-codes.csv".to_string(),
        };
        let default = format!("{}{name}", self.working_dir());
        self.popups.push(Popup::prompt(
            "Write the trouble codes to a CSV file",
            "what is defined and what the loaded captures report; Tab completes paths",
            &default,
            PromptKind::ExportDtc,
        ));
    }

    /// Write the trouble codes to `path` as CSV.
    pub fn export_dtcs(&mut self, path: &Path) -> Result<(), String> {
        let mut path: PathBuf = path.to_path_buf();
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        let rows = self.dtc_table_rows();
        write_atomic(&path, dtc::write_table(&rows).as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        self.info(format!("Wrote {} to {}", plural(rows.len(), "row", "rows"), path.display()));
        Ok(())
    }

    /// Hand the table to the clipboard.
    pub fn copy_dtc_csv(&mut self) {
        let rows = self.dtc_table_rows();
        let export = self.keymap.hint(self.context(), Action::DtcExport).unwrap_or_default();
        self.info(format!(
            "Copied {} as CSV (if nothing arrives, {export} writes a file)",
            plural(rows.len(), "row", "rows")
        ));
        self.clipboard = Some(dtc::write_table(&rows));
    }

    // ------------------------------------------------------------- navigation

    /// Go to where the code under the cursor next (or last) appears in a
    /// list of its ECU, or is gone from one.
    pub fn step_dtc_change(&mut self, forward: bool) {
        let Some(row) = self.dtc_target() else { return };
        let id = row.key.id;
        let Some(slot) = row.slot else {
            self.info(format!("No capture on display reports {id}: there is nowhere to go"));
            return;
        };
        let shift = self.shift(slot);
        let mut changes: Vec<(u64, String)> = Vec::new();
        for e in &row.episodes {
            let listed = e.dm.listing_text();
            let from = e.first_ts_us + shift;
            changes.push((from, format!("listed as {listed} from {}", fmt_time(from))));
            if let Some((ts, _)) = e.ended {
                changes.push((ts + shift, format!("no longer listed as {listed} from {}", fmt_time(ts + shift))));
            }
        }
        changes.sort();
        let now = self.engine.playhead_us();
        let target = match forward {
            true => changes.iter().find(|(ts, _)| *ts > now),
            false => changes.iter().rev().find(|(ts, _)| *ts < now),
        };
        match target {
            Some((ts, what)) => {
                self.engine.seek(*ts);
                self.info(format!("{id}: {what}"));
            }
            None if forward => self.info(format!("{id} does not change after this")),
            None => self.info(format!("{id} does not change before this")),
        }
    }

    /// Show the diagnostic message that lists the code under the cursor in
    /// Playback, filtered down to that message of that ECU.
    pub fn dtc_to_playback(&mut self) {
        let Some(row) = self.dtc_target() else { return };
        let id = row.key.id;
        let (Some(slot), Some(sa)) = (row.slot, row.sa()) else {
            self.info(format!("No capture on display reports {id}: there is no message to show"));
            return;
        };
        // The list that has it at the playhead, or the first that ever had it.
        let now = self.local_playhead(slot);
        let Some(episode) = row.episodes.iter().find(|e| e.listed_at(now)).or(row.episodes.first()) else { return };
        let pgn = episode.dm.pgn();
        let Some(frame) = self.capture(slot).and_then(|c| c.frames.get(episode.first_frame as usize).copied()) else {
            return;
        };
        // A list of several codes came in a transport session: the Trace has it as one entry.
        let session = self.j1939(slot).and_then(|tp| match tp.role(episode.first_frame) {
            TpRole::Final(m) => tp.messages.get(m as usize).map(|message| message.virtual_key()),
            _ => None,
        });
        let direct = J1939Id::from_can_id(frame.key.id).pgn == pgn;
        if let Err(e) = self.set_filter(&format!("pgn:0x{pgn:X} sa:0x{sa:02X}")) {
            self.error(e);
        }
        self.select_key(if direct { frame.key } else { session.unwrap_or(frame.key) });
        self.playback.on_group = None;
        if !direct {
            self.playback.trace = true;
        }
        self.current = slot;
        self.current_pinned = true;
        self.view = View::Playback;
        self.focus = Focus::Main(0);
        self.apply_mode();
        if now < episode.first_ts_us {
            self.engine.seek(episode.first_ts_us + self.shift(slot));
        }
        self.info(format!("{}: the {} of ECU {sa:02X}, which lists {id}", self.label(slot), episode.dm.name()));
    }
}
