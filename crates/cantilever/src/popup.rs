//! Dialog state: everything that opens on top of the main views.
//!
//! Key handling for dialogs lives in `popup_keys.rs`; this module holds the
//! data and the constructors.

use std::path::PathBuf;

use cantilever_core::analysis::Suggestion;
use cantilever_core::dtc::DtcTable;
use cantilever_core::frame::MessageKey;
use cantilever_core::project::{BitSpan, Colour, Confidence, DtcId};
use cantilever_dbc::{Imported, MergePlan, Resolution};
use cantilever_socketcan::{CanInterface, Secret, Step};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};
use ratatui_textarea::TextArea;

use crate::help::Help;
use crate::signals::{SigRow, SignalField};
use crate::ui::bits::BitSel;
use crate::widgets::TextInput;

/// How a line of an [`Info`] dialog is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Normal,
    Heading,
    Dim,
    Error,
    Warn,
}

/// A scrollable read-only text dialog (reports, error lists).
pub struct Info {
    pub title: String,
    pub lines: Vec<(LineKind, String)>,
    pub scroll: usize,
}

/// What a confirmation dialog does when an option is chosen.
#[derive(Clone, Debug, PartialEq)]
pub enum ConfirmAction {
    Nothing,
    Quit,
    SaveAndQuit,
    RecoverAutosave,
    DiscardAutosave,
    /// Replace the session, unsaved changes included, with `project`, then open `files`.
    OpenProject {
        project: PathBuf,
        files: Vec<PathBuf>,
    },
    WriteExport {
        path: PathBuf,
        bytes: Vec<u8>,
        summary: String,
    },
    RemoveCapture(u64),
    DeleteTag(String),
    DeleteNode(String),
    /// End every recording that is in progress.
    StopLive,
    /// End the recording of one capture, by its slot uid.
    StopLiveOf(u64),
    /// Merge a table of trouble codes that was read from `file` into the
    /// project; where the two differ, `replace` takes the table's word.
    MergeDtcs {
        file: String,
        table: DtcTable,
        skipped: Vec<String>,
        replace: bool,
    },
}

pub struct Confirm {
    pub title: String,
    pub lines: Vec<(LineKind, String)>,
    /// `(key, label, action)`; Esc always cancels.
    pub options: Vec<(char, String, ConfirmAction)>,
    pub scroll: usize,
}

/// What a single-line prompt is for.
#[derive(Clone, Debug, PartialEq)]
pub enum PromptKind {
    Command,
    Filter,
    Rename(MessageKey),
    GotoTime,
    BookmarkNote,
    EditBookmark(usize),
    OpenCapture,
    OpenProject,
    SaveProjectAs {
        then_quit: bool,
    },
    ImportDbc,
    NamesCsv,
    Relocate(u64),
    ExportCsv,
    ExportLog(u64),
    SaveFilter,
    NewTag,
    RenameTag(String),
    Note {
        key: MessageKey,
        span: BitSpan,
    },
    /// One property of a row of the Signals view.
    Signal {
        key: MessageKey,
        row: SigRow,
        field: SignalField,
    },
    /// What a J1939 SPN stands for, as trouble codes name it.
    SpnName(u32),
    ImportDtc,
    ExportDtc,
    /// Words to narrow the list of the DTC view down to.
    DtcFind,
}

impl PromptKind {
    /// Whether Tab completes file-system paths.
    pub fn is_path(&self) -> bool {
        matches!(
            self,
            PromptKind::OpenCapture
                | PromptKind::OpenProject
                | PromptKind::SaveProjectAs { .. }
                | PromptKind::ImportDbc
                | PromptKind::NamesCsv
                | PromptKind::Relocate(_)
                | PromptKind::ExportCsv
                | PromptKind::ExportLog(_)
                | PromptKind::ImportDtc
                | PromptKind::ExportDtc
        )
    }
}

/// Where a prompt is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Center,
    /// On the status line, like an editor command line.
    Bottom,
    /// In the filter row of the header.
    Header,
}

pub struct Prompt {
    pub title: String,
    pub hint: String,
    pub input: TextInput,
    pub kind: PromptKind,
    pub error: Option<String>,
    pub place: Place,
    /// Candidates from the last Tab press.
    pub completions: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Not a toggle item.
    None,
    On,
    Off,
    /// On for some of the targets.
    Partial,
}

#[derive(Clone, Debug)]
pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub colour: Option<Colour>,
    pub mark: Mark,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColourTarget {
    Tag(String),
    Capture(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickerKind {
    /// Toggle tags on messages, or on one signal of the first key.
    Tags {
        keys: Vec<MessageKey>,
        signal: Option<usize>,
    },
    Transmitter {
        keys: Vec<MessageKey>,
    },
    Captures,
    Bookmarks,
    Filters,
    TagManager,
    Nodes,
    Colour(ColourTarget),
}

impl PickerKind {
    /// Whether typing filters the list (otherwise letters are commands).
    pub fn typing(&self) -> bool {
        matches!(self, PickerKind::Tags { .. } | PickerKind::Transmitter { .. } | PickerKind::Filters)
    }
}

/// A list dialog with optional fuzzy filtering.
pub struct Picker {
    pub title: String,
    pub kind: PickerKind,
    pub input: TextInput,
    pub items: Vec<PickItem>,
    /// Indices into `items` that match the query, best first.
    pub filtered: Vec<usize>,
    pub cursor: usize,
    pub hint: String,
    /// The user toggled something by hand, so Enter only applies the toggles.
    pub touched: bool,
}

impl Picker {
    pub fn new(title: &str, kind: PickerKind, items: Vec<PickItem>, hint: &str) -> Picker {
        let mut p = Picker {
            title: title.to_string(),
            kind,
            input: TextInput::default(),
            filtered: Vec::new(),
            items,
            cursor: 0,
            hint: hint.to_string(),
            touched: false,
        };
        p.refilter();
        p
    }

    /// Recompute `filtered` from the query.
    pub fn refilter(&mut self) {
        let query = self.input.value();
        if query.trim().is_empty() || !self.kind.typing() {
            self.filtered = (0..self.items.len()).collect();
        } else {
            let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
            let pattern = Pattern::parse(query.trim(), CaseMatching::Ignore, Normalization::Smart);
            let mut buf = Vec::new();
            let mut scored: Vec<(u32, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    pattern.score(Utf32Str::new(&item.label, &mut buf), &mut matcher).map(|s| (s, i))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            self.filtered = scored.into_iter().map(|(_, i)| i).collect();
        }
        self.cursor = self.cursor.min(self.filtered.len().saturating_sub(1));
    }

    /// The highlighted item's index into `items`.
    pub fn current(&self) -> Option<usize> {
        self.filtered.get(self.cursor).copied()
    }

    /// Text that Enter would turn into a new item, if any.
    pub fn creates(&self) -> Option<String> {
        let q = self.input.value().trim().to_string();
        let can_create = matches!(self.kind, PickerKind::Tags { .. }) && !self.touched;
        (can_create && !q.is_empty() && self.exact().is_none()).then_some(q)
    }

    /// Whether the query names an item exactly.
    pub fn exact(&self) -> Option<usize> {
        let q = self.input.value();
        self.items.iter().position(|i| i.label == q.trim())
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let n = self.filtered.len();
        if n == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as isize + delta).clamp(0, n as isize - 1) as usize;
    }
}

/// What a multi-line text dialog edits.
#[derive(Clone, Debug, PartialEq)]
pub enum TextTarget {
    Message(MessageKey),
    Signal {
        key: MessageKey,
        index: usize,
    },
    Tag(String),
    Node(String),
    /// The description of a trouble code.
    Dtc(DtcId),
}

pub struct TextEdit {
    pub title: String,
    pub area: TextArea<'static>,
    /// Confidence selector, where the target has one.
    pub confidence: Option<Confidence>,
    /// The confidence row (rather than the text) has the focus.
    pub conf_focus: bool,
    pub target: TextTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(TextInput),
    /// Text with Tab completion of paths.
    Path(TextInput),
    Choice(Vec<String>, usize),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub id: &'static str,
    pub label: &'static str,
    pub value: FieldValue,
    pub hint: &'static str,
}

impl Field {
    pub fn text(id: &'static str, label: &'static str, value: &str, hint: &'static str) -> Field {
        Field { id, label, value: FieldValue::Text(TextInput::new(value)), hint }
    }

    pub fn path(id: &'static str, label: &'static str, value: &str, hint: &'static str) -> Field {
        Field { id, label, value: FieldValue::Path(TextInput::new(value)), hint }
    }

    pub fn choice(id: &'static str, label: &'static str, options: &[&str], index: usize, hint: &'static str) -> Field {
        Field { id, label, value: FieldValue::Choice(options.iter().map(|s| s.to_string()).collect(), index), hint }
    }

    pub fn flag(id: &'static str, label: &'static str, value: bool, hint: &'static str) -> Field {
        Field { id, label, value: FieldValue::Bool(value), hint }
    }
}

/// What the live capture dialog knows besides what its fields say.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LiveSetup {
    /// The CAN interfaces found, in the order the Interface field offers them.
    pub interfaces: Vec<CanInterface>,
    /// Why none could be looked for, when that failed.
    pub problem: Option<String>,
    /// The recording the dialog proposed, to tell a name the user chose from one it did not.
    pub suggested: String,
    /// While the interface is being set up in the background: which attempt that is.
    pub busy: Option<u64>,
    /// The commands of that attempt, to say what `sudo` is asked to run.
    pub steps: Vec<Step>,
    /// App clock when interfaces were last looked for.
    pub scanned: std::time::Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormKind {
    /// Edit signal `index` of `key`, or create one when `index` is `None`.
    Signal {
        key: MessageKey,
        index: Option<usize>,
    },
    Capture {
        uid: u64,
    },
    Export,
    /// Choose and set up a CAN interface to capture from.
    Live(Box<LiveSetup>),
    /// Edit what is known of the trouble code `id`, or add one when it is `None`.
    Dtc {
        id: Option<DtcId>,
    },
}

/// A dialog with several labelled fields.
pub struct Form {
    pub title: String,
    pub kind: FormKind,
    pub fields: Vec<Field>,
    pub cursor: usize,
    pub error: Option<String>,
}

impl Form {
    pub fn field(&self, id: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }

    /// Trimmed text of a text or path field.
    pub fn text(&self, id: &str) -> String {
        match self.field(id).map(|f| &f.value) {
            Some(FieldValue::Text(t) | FieldValue::Path(t)) => t.value().trim().to_string(),
            _ => String::new(),
        }
    }

    pub fn choice(&self, id: &str) -> usize {
        match self.field(id).map(|f| &f.value) {
            Some(FieldValue::Choice(_, i)) => *i,
            _ => 0,
        }
    }

    pub fn flag(&self, id: &str) -> bool {
        matches!(self.field(id).map(|f| &f.value), Some(FieldValue::Bool(true)))
    }

    pub fn set_text(&mut self, id: &str, value: &str) {
        if let Some(f) = self.fields.iter_mut().find(|f| f.id == id)
            && let FieldValue::Text(t) | FieldValue::Path(t) = &mut f.value
        {
            t.set(value);
        }
    }

    pub fn toggle_choice(&mut self, id: &str) {
        if let Some(f) = self.fields.iter_mut().find(|f| f.id == id)
            && let FieldValue::Choice(options, i) = &mut f.value
        {
            *i = (*i + 1) % options.len().max(1);
        }
    }

    pub fn focus(&mut self, id: &str) {
        if let Some(i) = self.fields.iter().position(|f| f.id == id) {
            self.cursor = i;
        }
    }
}

/// The bit inspector.
pub struct Bits {
    pub key: MessageKey,
    /// Slot whose capture provides payloads and statistics.
    pub slot: usize,
    pub sel: BitSel,
    pub suggestions: Vec<Suggestion>,
    /// Highlighted suggestion.
    pub sug: usize,
}

/// Review of a DBC import before it is applied.
pub struct Merge {
    pub path: PathBuf,
    pub imported: Imported,
    pub plan: MergePlan,
    pub resolutions: Vec<Resolution>,
    pub cursor: usize,
}

/// Where `sudo` talks to the user before it sets up an interface: what it
/// says is shown, and what it asks (a password, as a rule) is typed here.
pub struct SecretPrompt {
    pub title: String,
    /// What is about to happen, above everything else.
    pub lines: Vec<(LineKind, String)>,
    /// What `sudo` said last, in its own words; the newest is the last.
    pub said: Vec<String>,
    /// What it asked last, in its own words; nothing as long as it has not asked.
    pub question: Option<String>,
    /// It waits for an answer right now.
    pub asked: bool,
    pub input: Secret,
    /// An answer given before it asked: handed over when it does.
    pub ready: Option<Secret>,
    /// An answer was handed over, and `sudo` has not reacted to it yet.
    pub sent: bool,
    pub error: Option<String>,
    /// The attempt of the live capture dialog this belongs to.
    pub ticket: u64,
}

impl SecretPrompt {
    /// How many lines of what `sudo` said are kept on display.
    pub const SAID: usize = 3;
}

pub enum Popup {
    /// The keys and commands, by subject and to search.
    Help(Box<Help>),
    Info(Info),
    Confirm(Confirm),
    Prompt(Prompt),
    Picker(Picker),
    Text(Box<TextEdit>),
    Form(Form),
    Bits(Bits),
    Merge(Box<Merge>),
    Secret(Box<SecretPrompt>),
}

impl Popup {
    pub fn info(title: &str, lines: Vec<(LineKind, String)>) -> Popup {
        Popup::Info(Info { title: title.to_string(), lines, scroll: 0 })
    }

    pub fn prompt(title: &str, hint: &str, initial: &str, kind: PromptKind) -> Popup {
        let place = match kind {
            PromptKind::Command => Place::Bottom,
            PromptKind::Filter => Place::Header,
            _ => Place::Center,
        };
        Popup::Prompt(Prompt {
            title: title.to_string(),
            hint: hint.to_string(),
            input: TextInput::new(initial),
            kind,
            error: None,
            place,
            completions: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> PickItem {
        PickItem { label: label.to_string(), detail: String::new(), colour: None, mark: Mark::Off }
    }

    #[test]
    fn picker_fuzzy_filtering() {
        let items = vec![item("brake"), item("engine"), item("ignore"), item("unknown-periodic")];
        let mut p = Picker::new("Tags", PickerKind::Tags { keys: vec![], signal: None }, items, "");
        assert_eq!(p.filtered, vec![0, 1, 2, 3]);
        for c in "eng".chars() {
            p.input.insert_str(&c.to_string());
        }
        p.refilter();
        assert_eq!(p.filtered.first(), Some(&1));
        assert!(!p.filtered.contains(&0));
        assert_eq!(p.exact(), None);
        p.input.set("ENGINE");
        p.refilter();
        assert_eq!(p.current(), Some(1), "matching ignores case");
        p.input.set("engine");
        assert_eq!(p.exact(), Some(1));
        p.input.set("zzz");
        p.refilter();
        assert!(p.filtered.is_empty());
        assert_eq!(p.current(), None);
        p.move_cursor(3);
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn picker_cursor_clamps() {
        let mut p = Picker::new("Captures", PickerKind::Captures, vec![item("a"), item("b"), item("c")], "");
        p.move_cursor(-5);
        assert_eq!(p.cursor, 0);
        p.move_cursor(10);
        assert_eq!(p.cursor, 2);
        // Command pickers ignore the query.
        p.input.set("zzz");
        p.refilter();
        assert_eq!(p.filtered.len(), 3);
    }

    #[test]
    fn form_accessors() {
        let mut f = Form {
            title: "t".into(),
            kind: FormKind::Export,
            fields: vec![
                Field::text("name", "Name", " Speed ", ""),
                Field::choice("order", "Order", &["Intel", "Motorola"], 0, ""),
                Field::flag("signed", "Signed", true, ""),
                Field::path("out", "Output", "/tmp/x.dbc", ""),
            ],
            cursor: 0,
            error: None,
        };
        assert_eq!(f.text("name"), "Speed");
        assert_eq!(f.text("out"), "/tmp/x.dbc");
        assert_eq!(f.choice("order"), 0);
        f.toggle_choice("order");
        assert_eq!(f.choice("order"), 1);
        f.toggle_choice("order");
        assert_eq!(f.choice("order"), 0);
        assert!(f.flag("signed"));
        assert!(!f.flag("missing"));
        assert_eq!(f.text("missing"), "");
        f.set_text("name", "Rpm");
        assert_eq!(f.text("name"), "Rpm");
        f.focus("signed");
        assert_eq!(f.cursor, 2);
    }

    #[test]
    fn prompt_placement() {
        let place = |k: PromptKind| match Popup::prompt("t", "", "", k) {
            Popup::Prompt(p) => p.place,
            _ => unreachable!(),
        };
        assert_eq!(place(PromptKind::Command), Place::Bottom);
        assert_eq!(place(PromptKind::Filter), Place::Header);
        assert_eq!(place(PromptKind::GotoTime), Place::Center);
        assert!(PromptKind::OpenCapture.is_path());
        assert!(!PromptKind::GotoTime.is_path());
    }
}
