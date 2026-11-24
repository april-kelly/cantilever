//! What the help dialog says and how it is found in: the keys and commands
//! by subject, each subject a tab, and a search over all of them.
//!
//! The keys are read from the [`Keymap`] when the dialog opens, so that it
//! shows the bindings in force. Which keys belong to which subject is the
//! table at the end of this module; a binding the table does not know (one
//! made in the config file, for an action that has no key in that view by
//! default) is listed under the view it was made for all the same.

use crate::actions::COMMAND_GROUPS;
use crate::keymap::{Action, Chord, Context, Keymap};
use crate::ui::inspector::wrap;
use crate::widgets::TextInput;

/// One line of the help: keys, and what they do.
#[derive(Clone, Debug, PartialEq)]
pub struct HelpEntry {
    /// The keys as they are shown; empty for a line that is only words.
    pub keys: String,
    /// The same as chords, where the keys are bindings: to find a key by pressing its name.
    pub chords: Vec<Chord>,
    pub text: String,
    /// It does not apply in the view the help was opened from.
    pub off: bool,
    /// More to search in: the name the action has in the config file.
    name: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HelpSection {
    pub title: String,
    pub entries: Vec<HelpEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HelpTab {
    pub title: &'static str,
    /// Its sections stand side by side where there is room for two columns.
    pub columns: bool,
    pub sections: Vec<HelpSection>,
}

/// Where the search found something: tab, section and entry.
pub type Found = (usize, usize, usize);

/// A row of the help as it is laid out for a width.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Blank,
    Heading(String),
    /// Keys and words. The rows a long text goes on in have no keys.
    Entry {
        keys: String,
        text: String,
        off: bool,
    },
    /// Words on their own.
    Text(String),
}

/// A column of the help: its rows, and the room the keys in them are given.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub rows: Vec<Row>,
    pub key_w: usize,
}

/// What is on display, laid out: one or two columns, each `column_w` wide.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub columns: Vec<Column>,
    pub column_w: usize,
}

impl Page {
    /// Rows of the longest column.
    pub fn height(&self) -> usize {
        self.columns.iter().map(|c| c.rows.len()).max().unwrap_or(0)
    }
}

/// Columns between two columns of the help.
pub const GUTTER: usize = 3;
/// Narrowest a help is laid out in two columns.
const TWO_COLUMNS_FROM: usize = 100;

/// The help dialog.
pub struct Help {
    pub tabs: Vec<HelpTab>,
    /// The tab on display.
    pub tab: usize,
    /// First row on display, of the tab or of what the search found.
    pub scroll: usize,
    /// What is searched for; nothing is while it is empty.
    pub query: TextInput,
    /// The search field has the keys.
    pub typing: bool,
    /// Rows of a page, as it was last drawn.
    pub page: usize,
}

impl Help {
    /// The help as it is opened from a view whose keys are those of
    /// `origin`, on the tab called `tab` (or the first).
    pub fn new(keymap: &Keymap, origin: Context, tab: &str) -> Help {
        let tabs = build(keymap, origin);
        let tab = tabs.iter().position(|t| t.title == tab).unwrap_or(0);
        Help { tabs, tab, scroll: 0, query: TextInput::default(), typing: false, page: 10 }
    }

    /// Whether what is on display is what a search found.
    pub fn searching(&self) -> bool {
        !self.query.value().trim().is_empty()
    }

    /// Go `delta` tabs on, around the ends. A search that is showing is left for it.
    pub fn turn(&mut self, delta: isize) {
        let n = self.tabs.len().max(1) as isize;
        self.tab = (self.tab as isize + delta).rem_euclid(n) as usize;
        self.query.set("");
        self.typing = false;
        self.scroll = 0;
    }

    /// The entry at a place the search found.
    pub fn entry(&self, (tab, section, entry): Found) -> &HelpEntry {
        &self.tabs[tab].sections[section].entries[entry]
    }

    /// What the search finds, best first.
    ///
    /// A query that names a key (`G`, `ctrl-s`, `space`) finds what that key
    /// does, wherever it does something: those come first, and for a single
    /// character they are all there is, since one letter is in nearly every
    /// line. Otherwise every word of the query has to be in the line, its
    /// keys, or the titles it stands under, in any case.
    pub fn found(&self) -> Vec<Found> {
        let query = self.query.value();
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let chord = Chord::parse(query).ok();
        let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
        let (mut by_key, mut by_words) = (Vec::new(), Vec::new());
        for (t, tab) in self.tabs.iter().enumerate() {
            for (s, section) in tab.sections.iter().enumerate() {
                for (e, entry) in section.entries.iter().enumerate() {
                    // Keys that are not bindings are found by how they are written.
                    let written = entry.keys.split([' ', '/']).any(|key| !key.is_empty() && key == query);
                    if chord.is_some_and(|c| entry.chords.contains(&c)) || written {
                        by_key.push((t, s, e));
                        continue;
                    }
                    let hay = format!("{} {} {} {} {}", entry.keys, entry.text, entry.name, section.title, tab.title)
                        .to_lowercase();
                    if words.iter().all(|word| hay.contains(word.as_str())) {
                        by_words.push((t, s, e));
                    }
                }
            }
        }
        if query.chars().count() > 1 || by_key.is_empty() {
            by_key.extend(by_words);
        }
        by_key
    }

    /// What is on display, laid out for `width` columns.
    pub fn layout(&self, width: usize) -> Page {
        if self.searching() {
            return self.found_page(width);
        }
        let Some(tab) = self.tabs.get(self.tab) else {
            return Page { columns: vec![Column { rows: Vec::new(), key_w: 0 }], column_w: width };
        };
        let two = tab.columns && width >= TWO_COLUMNS_FROM;
        let column_w = if two { (width - GUTTER) / 2 } else { width };
        // Long usages (the commands) get the room they need where there is one column.
        let most = if two { 20 } else { 38 };
        let column = |sections: &[HelpSection]| {
            let key_w = key_width(sections.iter().flat_map(|s| &s.entries), column_w, most);
            let blocks = sections.iter().map(|s| section_rows(&s.title, &s.entries, key_w, column_w)).collect();
            Column { rows: join(blocks), key_w }
        };
        if !two {
            return Page { columns: vec![column(&tab.sections)], column_w };
        }
        // The first column takes sections until it holds half of the rows.
        // Each column then gives its keys the room its own sections ask for.
        let all = key_width(tab.sections.iter().flat_map(|s| &s.entries), column_w, most);
        let heights: Vec<usize> =
            tab.sections.iter().map(|s| section_rows(&s.title, &s.entries, all, column_w).len() + 1).collect();
        let total: usize = heights.iter().sum();
        let mut first = 0;
        let mut taken = 0;
        for &rows in &heights {
            if first > 0 && (taken + rows) * 2 > total + rows {
                break;
            }
            taken += rows;
            first += 1;
        }
        let (left, right) = tab.sections.split_at(first);
        Page { columns: vec![column(left), column(right)], column_w }
    }

    /// What the search found, each run of lines under the titles it is from.
    fn found_page(&self, width: usize) -> Page {
        let found = self.found();
        let key_w = key_width(found.iter().map(|&at| self.entry(at)), width, 38);
        let mut rows = Vec::new();
        let mut under: Option<(usize, usize)> = None;
        for &(tab, section, entry) in &found {
            if under != Some((tab, section)) {
                if under.is_some() {
                    rows.push(Row::Blank);
                }
                under = Some((tab, section));
                rows.push(Row::Heading(format!(
                    "{} · {}",
                    self.tabs[tab].title, self.tabs[tab].sections[section].title
                )));
            }
            entry_rows(self.entry((tab, section, entry)), key_w, width, &mut rows);
        }
        if found.is_empty() {
            rows.push(Row::Text(format!("Nothing in the help has `{}`.", self.query.value().trim())));
            rows.push(Row::Text(
                "Fewer or shorter words find more; a key is found by its name, such as G or ctrl-s.".into(),
            ));
        }
        Page { columns: vec![Column { rows, key_w }], column_w: width }
    }
}

/// Columns for the keys of `entries` in a column `width` wide: as many as
/// the longest takes, within limits that leave the words their room.
fn key_width<'a>(entries: impl Iterator<Item = &'a HelpEntry>, width: usize, most: usize) -> usize {
    let longest = entries.map(|e| e.keys.chars().count()).max().unwrap_or(0);
    longest.clamp(6, most).min(width / 2)
}

fn join(blocks: Vec<Vec<Row>>) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for block in blocks {
        if !rows.is_empty() {
            rows.push(Row::Blank);
        }
        rows.extend(block);
    }
    rows
}

/// The rows of one entry: its words wrapped to what the keys leave of `width`.
fn entry_rows(entry: &HelpEntry, key_w: usize, width: usize, rows: &mut Vec<Row>) {
    let text_w = width.saturating_sub(key_w + 2).max(8);
    let mut lines = wrap(&entry.text, text_w);
    if lines.is_empty() {
        lines.push(String::new());
    }
    for (i, text) in lines.into_iter().enumerate() {
        let keys = if i == 0 { entry.keys.clone() } else { String::new() };
        rows.push(Row::Entry { keys, text, off: entry.off });
    }
}

fn section_rows(title: &str, entries: &[HelpEntry], key_w: usize, width: usize) -> Vec<Row> {
    let mut rows = vec![Row::Heading(title.to_string())];
    for entry in entries {
        entry_rows(entry, key_w, width, &mut rows);
    }
    rows
}

/// What a view is called in a sentence.
fn view_name(context: Context) -> &'static str {
    match context {
        Context::Capture => "the Capture view",
        Context::Playback => "Playback",
        Context::Compare => "Compare",
        Context::Signals => "the Signals view",
        Context::Dtc => "the DTC view",
        Context::Global => "this view",
    }
}

/// Keys as they are listed: the ones that are a single character first.
fn keys_text(chords: &[Chord]) -> String {
    let mut names: Vec<String> = chords.iter().map(|k| k.to_string()).collect();
    names.sort_by_key(|name| name.chars().count() > 1);
    names.join(" ")
}

/// `text` beginning with a capital, as every line of the help does.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The line of the help for `action` as it is bound in `context`, or none
/// when no key is bound to it there.
///
/// A key that works everywhere works in a view only where the view has not
/// taken it for something else: in a tab about one view (`scope`) only the
/// keys that work there are shown. A tab about no view in particular shows
/// them as they work in the view the help was opened from, `origin`, and
/// says so when they do not work there at all.
fn bound(
    keymap: &Keymap,
    context: Context,
    action: Action,
    words: Option<&'static str>,
    scope: Option<Context>,
    origin: Context,
) -> Option<HelpEntry> {
    let mut chords = keymap.keys_for(context, action);
    let mut text = words.unwrap_or(action.describe()).to_string();
    let mut off = false;
    if context == Context::Global {
        let here = scope.unwrap_or(origin);
        let working: Vec<Chord> = chords.iter().copied().filter(|k| keymap.lookup(here, *k) == Some(action)).collect();
        // The Capture view and the DTC view have no message for what is done to a message.
        let no_message = action.has_no_target_in(here);
        match (scope, working.is_empty() || no_message) {
            (Some(_), true) => chords.clear(),
            (None, true) => {
                off = !chords.is_empty();
                text.push_str(&format!(" (not in {})", view_name(origin)));
            }
            (_, false) => chords = working,
        }
        // Keys the view has for the same thing besides (bound in the config file) come first.
        if let Some(view) = scope.filter(|_| !no_message) {
            chords.splice(0..0, keymap.keys_for(view, action));
        }
    }
    (!chords.is_empty()).then(|| HelpEntry { keys: keys_text(&chords), chords, text, off, name: action.name() })
}

fn fixed(keys: &str, text: &str) -> HelpEntry {
    HelpEntry { keys: keys.to_string(), chords: Vec::new(), text: capitalised(text), off: false, name: "" }
}

/// The tabs of the help, with the keys `keymap` binds, as they are for a
/// view whose keys are those of `origin`.
pub fn build(keymap: &Keymap, origin: Context) -> Vec<HelpTab> {
    let mut tabs: Vec<HelpTab> = Vec::new();
    for def in TABS {
        let mut sections = Vec::new();
        for section in def.sections {
            let entries: Vec<HelpEntry> = section
                .items
                .iter()
                .filter_map(|item| match *item {
                    Item::Bind(context, action) => bound(keymap, context, action, None, def.scope, origin),
                    Item::As(context, action, words) => bound(keymap, context, action, Some(words), def.scope, origin),
                    Item::Fixed(keys, text) => Some(fixed(keys, text)),
                })
                .collect();
            if !entries.is_empty() {
                sections.push(HelpSection { title: section.title.to_string(), entries });
            }
        }
        // Keys bound in the config file that the table has no place for.
        let context = def.scope.unwrap_or(Context::Global);
        if def.scope.is_some() || def.title == GENERAL {
            let others: Vec<HelpEntry> = Action::ALL
                .iter()
                .filter(|&&action| !is_placed(context, action))
                .filter_map(|&action| bound(keymap, context, action, None, None, origin))
                .collect();
            if !others.is_empty() {
                sections.push(HelpSection { title: "Other keys".to_string(), entries: others });
            }
        }
        tabs.push(HelpTab { title: def.title, columns: def.columns, sections });
    }
    let commands = COMMAND_GROUPS
        .iter()
        .map(|(title, commands)| HelpSection {
            title: title.to_string(),
            entries: commands.iter().map(|(usage, about)| fixed(&format!(":{usage}"), about)).collect(),
        })
        .chain([HelpSection {
            title: "Typing them".to_string(),
            entries: vec![
                fixed("Tab", "complete the command, or the file name after it"),
                fixed("Enter / Esc", "run it / leave it"),
                fixed("1, 2 … or a label", "name a capture: by its number in the Capture view, or by its label"),
            ],
        }])
        .collect();
    tabs.push(HelpTab { title: COMMANDS, columns: false, sections: commands });
    tabs
}

/// Whether the table has a line for `action` as bound in `context`: one
/// for that binding, or, in the tab about that view, one for the keys the
/// action has everywhere, which lists the view's own keys for it as well.
fn is_placed(context: Context, action: Action) -> bool {
    TABS.iter().any(|tab| {
        let about_view = tab.scope == Some(context);
        tab.sections.iter().flat_map(|section| section.items).any(|item| match *item {
            Item::Bind(c, a) | Item::As(c, a, _) => {
                a == action && (c == context || (about_view && c == Context::Global))
            }
            Item::Fixed(..) => false,
        })
    })
}

/// The tab the help opens on from a view whose keys are those of `context`.
pub fn tab_of(context: Context) -> &'static str {
    match context {
        Context::Global => GENERAL,
        Context::Capture => CAPTURE,
        Context::Playback => PLAYBACK,
        Context::Compare => COMPARE,
        Context::Signals => SIGNALS,
        Context::Dtc => DTC,
    }
}

pub const GENERAL: &str = "General";
pub const CAPTURE: &str = "Capture";
pub const PLAYBACK: &str = "Playback";
pub const ANNOTATE: &str = "Annotate";
pub const COMPARE: &str = "Compare";
pub const SIGNALS: &str = "Signals";
pub const DTC: &str = "DTC";
pub const FILTER: &str = "Filter";
pub const COMMANDS: &str = "Commands";

// ------------------------------------------------------------------ the table

enum Item {
    /// The keys bound to an action in a context, in the action's own words.
    Bind(Context, Action),
    /// The same in other words: what the action comes to in this place.
    As(Context, Action, &'static str),
    /// Keys that are not bindings (those of a dialog), or an example and what it means.
    Fixed(&'static str, &'static str),
}

struct SectionDef {
    title: &'static str,
    items: &'static [Item],
}

struct TabDef {
    title: &'static str,
    /// The view the tab is about, when it is about one.
    scope: Option<Context>,
    columns: bool,
    sections: &'static [SectionDef],
}

use Action::*;
use Context::{
    Capture as InCapture, Compare as InCompare, Dtc as InDtc, Global, Playback as InPlayback, Signals as InSignals,
};
use Item::{As, Bind, Fixed};

const TABS: &[TabDef] = &[
    TabDef {
        title: GENERAL,
        scope: None,
        columns: true,
        sections: &[
            SectionDef {
                title: "The session",
                items: &[
                    Bind(Global, Help),
                    Bind(Global, Open),
                    Bind(Global, Save),
                    Bind(Global, Export),
                    Bind(Global, Undo),
                    Bind(Global, Redo),
                    Bind(Global, Command),
                    Bind(Global, Filter),
                    Bind(Global, Quit),
                ],
            },
            SectionDef {
                title: "Moving in a table",
                items: &[
                    Bind(Global, Up),
                    Bind(Global, Down),
                    Bind(Global, PageUp),
                    Bind(Global, PageDown),
                    As(
                        Global,
                        Activate,
                        "Open what the cursor is on: the Inspector, a message diff, a signal, a capture",
                    ),
                    Fixed("mouse", "a click selects, the wheel scrolls, a click or a drag on the timeline seeks"),
                ],
            },
            SectionDef {
                title: "Views and panes",
                items: &[
                    Bind(Global, ViewCapture),
                    Bind(Global, ViewPlayback),
                    Bind(Global, ViewCompare),
                    Bind(Global, ViewSignals),
                    Bind(Global, ViewDtc),
                    Bind(Global, FocusNext),
                    Bind(Global, FocusPrev),
                    Bind(Global, ToggleInspector),
                    As(Global, Cancel, "Step back: leave a pane or a diff, then clear marks and messages"),
                ],
            },
            SectionDef {
                title: "In a dialog",
                items: &[
                    Fixed("Enter / Esc", "accept / cancel"),
                    Fixed("↑ ↓", "the fields of a form, the rows of a list"),
                    Fixed("Space / ← →", "tick a box, change a choice"),
                    Fixed("Tab", "complete a file name; the next field"),
                    Fixed("Ctrl-a / Ctrl-e", "to the start / the end of the text"),
                    Fixed("Ctrl-u / Ctrl-k", "delete to the start / the end of the text"),
                    Fixed("Ctrl-w", "delete the word before the cursor"),
                ],
            },
            SectionDef {
                title: "This help",
                items: &[
                    Fixed("/", "search all of it; a key is found by its name, such as G or ctrl-s"),
                    Fixed("← →", "the tab before / after"),
                    Fixed("↑ ↓ PgUp PgDn", "scroll"),
                    Fixed("Esc", "leave the search, then the help"),
                    Fixed("config.toml", "keys can be changed in ~/.config/cantilever/config.toml"),
                ],
            },
        ],
    },
    TabDef {
        title: CAPTURE,
        scope: Some(InCapture),
        columns: true,
        sections: &[
            SectionDef {
                title: "Getting captures (from every view)",
                items: &[
                    As(Global, Open, "Open capture files (also a project, or DBC files to import)"),
                    Bind(Global, Live),
                    As(Global, ViewCapture, "The Capture view: the captures there are, and the CAN interfaces"),
                    Bind(Global, CaptureSelector),
                ],
            },
            SectionDef {
                title: "Capture view: the capture under the cursor",
                items: &[
                    As(Global, Activate, "Show it in Playback"),
                    Bind(InCapture, CaptureToggle),
                    Bind(InCapture, CaptureSettings),
                    Bind(InCapture, SetReference),
                    Bind(InCapture, CaptureReload),
                    Bind(InCapture, CaptureRelocate),
                    Bind(InCapture, CaptureSplit),
                    Bind(InCapture, CaptureInfo),
                    Bind(InCapture, CaptureExport),
                    Bind(InCapture, CaptureRemove),
                ],
            },
            SectionDef {
                title: "Capture view: all of them",
                items: &[
                    Bind(InCapture, CycleMode),
                    Bind(InCapture, ToggleTimeAlign),
                    Bind(InCapture, Top),
                    Bind(InCapture, Bottom),
                    As(Global, FocusNext, "Between the captures and the CAN interfaces"),
                ],
            },
            SectionDef {
                title: "Capture view: the CAN interfaces",
                items: &[
                    Fixed(
                        "Enter",
                        "capture from the interface under the cursor, or stop the capture that is recorded from it",
                    ),
                    Fixed("Esc", "back to the captures"),
                ],
            },
            SectionDef {
                title: "Live capture dialog",
                items: &[
                    Fixed("← →", "another interface, on the first field"),
                    Fixed("↑ ↓", "the fields: bitrate, sample point, listen only, CAN FD, the file to record to"),
                    Fixed(
                        "Enter",
                        "set the interface up if it needs it (through sudo where that takes root), and start",
                    ),
                    Fixed("Ctrl-r / F5", "look at the interfaces again"),
                    Fixed("Esc", "cancel, or stop waiting for the set-up"),
                ],
            },
            SectionDef {
                title: "Capture list (the dialog)",
                items: &[
                    Fixed("Enter / Space", "show the capture / take it in or out of Stacked and Merged"),
                    Fixed("a / l", "add files / capture live"),
                    Fixed("e / c", "settings / colour"),
                    Fixed("r / R", "reload / relocate"),
                    Fixed("s / *", "split by interface / make it the reference"),
                    Fixed("i / w", "what went wrong reading it / write it to a candump log"),
                    Fixed("d / Del", "remove it from the project"),
                ],
            },
        ],
    },
    TabDef {
        title: PLAYBACK,
        scope: Some(InPlayback),
        columns: true,
        sections: &[
            SectionDef {
                title: "Transport",
                items: &[
                    Bind(Global, TogglePlay),
                    Bind(InPlayback, Stop),
                    Bind(InPlayback, SpeedDown),
                    Bind(InPlayback, SpeedUp),
                    Bind(InPlayback, SpeedReset),
                    Bind(InPlayback, ToggleLoop),
                ],
            },
            SectionDef {
                title: "Seeking and stepping",
                items: &[
                    Bind(InPlayback, SeekBack),
                    Bind(InPlayback, SeekFwd),
                    Bind(InPlayback, SeekBackBig),
                    Bind(InPlayback, SeekFwdBig),
                    Bind(InPlayback, SeekStart),
                    Bind(InPlayback, SeekEnd),
                    Bind(InPlayback, GotoTime),
                    Bind(InPlayback, StepBack),
                    Bind(InPlayback, StepFwd),
                    Bind(InPlayback, StepKeyBack),
                    Bind(InPlayback, StepKeyFwd),
                ],
            },
            SectionDef {
                title: "Bookmarks",
                items: &[Bind(InPlayback, AddBookmark), Bind(InPlayback, NextBookmark), Bind(InPlayback, PrevBookmark)],
            },
            SectionDef {
                title: "Monitor and Trace",
                items: &[
                    Bind(InPlayback, ToggleTrace),
                    Bind(InPlayback, Follow),
                    Bind(InPlayback, CycleSort),
                    Bind(InPlayback, ReverseSort),
                    Bind(InPlayback, ToggleStatic),
                    Bind(InPlayback, ToggleBinary),
                    As(Global, Activate, "Go to the Inspector, for the selected message"),
                ],
            },
            SectionDef {
                title: "Several captures",
                items: &[
                    Bind(InPlayback, CycleMode),
                    Bind(InPlayback, NextCapture),
                    Bind(InPlayback, PrevCapture),
                    Bind(InPlayback, AlignEvent),
                    As(Global, FocusNext, "The next strip (Stacked), then the Inspector"),
                ],
            },
            SectionDef {
                title: "J1939",
                items: &[
                    Bind(Global, ToggleJ1939),
                    As(Global, GroupByPgn, "Group the rows by PGN"),
                    Bind(InPlayback, ToggleFold),
                ],
            },
        ],
    },
    TabDef {
        title: ANNOTATE,
        scope: None,
        columns: true,
        sections: &[
            SectionDef {
                title: "The selected message",
                items: &[
                    Bind(Global, Tag),
                    Bind(Global, Rename),
                    Bind(Global, Describe),
                    Bind(Global, SetTransmitter),
                    Bind(Global, SignalEditor),
                    Bind(Global, BitInspector),
                    Bind(Global, ToggleMark),
                    Bind(Global, ApplyToPgn),
                ],
            },
            SectionDef {
                title: "Inspector",
                items: &[
                    Fixed("i / Enter", "open it beside the view and go to it / go to it from a message in Playback"),
                    Fixed("↑ ↓", "the name, the tags and the description of the message, its signals, its notes"),
                    Fixed(
                        "Enter",
                        "edit what the cursor is on: name the message, choose tags, write the description, edit the \
                         signal or note",
                    ),
                    Fixed("t", "the tags of the message, or of the signal under the cursor"),
                    Fixed("d", "describe the message, or the signal under the cursor"),
                    Fixed("e", "whether the signal is exported"),
                    Fixed(
                        "x / Del",
                        "delete the signal or note; remove the name, the description, or the tags from the message",
                    ),
                    Fixed("Esc / Tab / i", "back to the table / the same / and close it"),
                ],
            },
            SectionDef {
                title: "Choosing tags",
                items: &[
                    Fixed("type", "search the tags, or name a new one"),
                    Fixed("Space", "tick or untick the tag under the cursor"),
                    Fixed("Enter", "apply: the ticked tags are on the message, the others are not"),
                    Fixed("Del", "delete the tag from the project, wherever it is used"),
                    Fixed(":tags", "all tags: rename, merge, recolour, describe and delete them"),
                ],
            },
            SectionDef {
                title: "Describing",
                items: &[
                    Fixed("Ctrl-s / Esc", "save / discard"),
                    Fixed("Tab", "to the confidence and back"),
                    Fixed("Alt-1 … Alt-4", "confidence: Unknown, Guess, Likely, Confirmed"),
                ],
            },
            SectionDef {
                title: "Bit inspector",
                items: &[
                    Fixed("← → ↑ ↓ / h j k l", "move the bit cursor"),
                    Fixed("v / V", "select bits / whole bytes"),
                    Fixed("o", "read the selection as Intel or Motorola"),
                    Fixed("S / Enter", "a signal of the selection, or edit the signal under the cursor"),
                    Fixed("d", "a note on the selection"),
                    Fixed("x", "delete the signal or note under the cursor"),
                    Fixed("Tab / a", "the next suggestion / accept it"),
                    Fixed("c", "payloads from the next capture"),
                    Fixed("Space , . < >", "play, and step by frame or by frame of this ID, while inspecting"),
                    Fixed("u / Ctrl-r", "undo / redo"),
                ],
            },
            SectionDef {
                title: "Signal editor",
                items: &[
                    Fixed("↑ ↓ / Tab", "the fields"),
                    Fixed("Space / ← →", "change a choice"),
                    Fixed("Alt-o", "the other byte order, over the same bytes"),
                    Fixed("Enter / Esc", "save / cancel"),
                ],
            },
        ],
    },
    TabDef {
        title: COMPARE,
        scope: Some(InCompare),
        columns: true,
        sections: &[
            SectionDef {
                title: "The table",
                items: &[
                    As(Global, Activate, "Open the message diff of the row"),
                    Bind(InCompare, CycleSort),
                    Bind(InCompare, ReverseSort),
                    Bind(InCompare, CyclePreset),
                    As(Global, GroupByPgn, "Match rows by PGN, or by full ID again"),
                    Bind(InCompare, Top),
                    Bind(InCompare, Bottom),
                ],
            },
            SectionDef {
                title: "Captures",
                items: &[Bind(InCompare, ColumnLeft), Bind(InCompare, ColumnRight), Bind(InCompare, SetReference)],
            },
            SectionDef {
                title: "Taking it elsewhere",
                items: &[
                    Bind(InCompare, JumpToPlayback),
                    Bind(InCompare, CopyCsv),
                    As(Global, ViewSignals, "The Signals view for the message of the row"),
                ],
            },
            SectionDef {
                title: "Message diff",
                items: &[
                    Fixed("← → ↑ ↓", "move the bit cursor, which all captures share"),
                    Fixed("v / V", "select bits / whole bytes"),
                    Fixed("o", "read the selection as Intel or Motorola"),
                    Fixed("S", "a signal over the selected bits"),
                    Fixed("d", "a note on the selected bits"),
                    Fixed("B", "the bit inspector for this message"),
                    Fixed("{ }", "scroll the capture columns"),
                    Fixed("Tab", "the next ID of the row, where rows are matched by PGN"),
                    Fixed("Esc", "back to the table"),
                ],
            },
        ],
    },
    TabDef {
        title: SIGNALS,
        scope: Some(InSignals),
        columns: true,
        sections: &[
            SectionDef {
                title: "Rows",
                items: &[
                    As(Global, Up, "The row above: a signal, or a byte without one"),
                    As(Global, Down, "The row below (any change to a byte makes it a signal)"),
                    Bind(InSignals, SignalAdd),
                    Bind(InSignals, SignalDuplicate),
                    Bind(InSignals, SignalSplit),
                    Bind(InSignals, SignalDelete),
                    Bind(InSignals, SignalExport),
                    Bind(InSignals, SignalRename),
                ],
            },
            SectionDef {
                title: "Position and width",
                items: &[
                    Bind(InSignals, SignalLeft),
                    Bind(InSignals, SignalRight),
                    Bind(InSignals, SignalUp),
                    Bind(InSignals, SignalDown),
                    Bind(InSignals, SignalNarrow),
                    Bind(InSignals, SignalWiden),
                    Bind(InSignals, SignalNarrowByte),
                    Bind(InSignals, SignalWidenByte),
                    Bind(InSignals, SignalOrder),
                ],
            },
            SectionDef {
                title: "Type and scale",
                items: &[
                    Bind(InSignals, SignalType),
                    Bind(InSignals, SignalTypeBack),
                    Bind(InSignals, SignalExponentWiden),
                    Bind(InSignals, SignalExponentNarrow),
                    Bind(InSignals, SignalScale),
                    Bind(InSignals, SignalOffset),
                    Bind(InSignals, SignalUnit),
                ],
            },
            SectionDef {
                title: "The graph",
                items: &[
                    Bind(InSignals, GraphType),
                    Bind(InSignals, ZoomIn),
                    Bind(InSignals, ZoomOut),
                    As(Global, Cancel, "Show the whole capture again"),
                    Bind(InSignals, ToggleRaw),
                    As(InSignals, NextCapture, "Plot the next capture that has the message"),
                    As(InSignals, PrevCapture, "Plot the one before"),
                ],
            },
            SectionDef {
                title: "Playback",
                items: &[
                    Bind(Global, TogglePlay),
                    Bind(InSignals, Stop),
                    Bind(InSignals, SeekBack),
                    Bind(InSignals, SeekFwd),
                    Bind(InSignals, SeekStart),
                    Bind(InSignals, SeekEnd),
                    Bind(InSignals, StepBack),
                    Bind(InSignals, StepFwd),
                    Bind(InSignals, StepKeyBack),
                    Bind(InSignals, StepKeyFwd),
                ],
            },
            SectionDef {
                title: "More of a signal",
                items: &[
                    As(Global, Activate, "Every property of the signal, in one dialog"),
                    As(Global, SignalEditor, "The same; on a byte without a signal, a new one"),
                    As(Global, Describe, "Describe the signal"),
                    As(Global, BitInspector, "The bit inspector: select bits there, and make a signal of them"),
                    As(Global, Undo, "Undo: every change here is one step"),
                    As(Global, Redo, "Redo"),
                ],
            },
        ],
    },
    TabDef {
        title: DTC,
        scope: Some(InDtc),
        columns: true,
        sections: &[
            SectionDef {
                title: "The list of trouble codes",
                items: &[
                    As(Global, ViewDtc, "The DTC view: the J1939 trouble codes the captures report, and those defined"),
                    As(InDtc, CycleSort, "Sort by ECU, by SPN, by state, or by when the codes were first reported"),
                    Bind(InDtc, ReverseSort),
                    Bind(InDtc, DtcScope),
                    As(Global, Filter, "Find codes by words and numbers: an SPN, a name, an ECU, a state"),
                    As(Global, Cancel, "Show all codes again"),
                    Bind(InDtc, Top),
                    Bind(InDtc, Bottom),
                ],
            },
            SectionDef {
                title: "What a code means",
                items: &[
                    As(Global, Rename, "Name the SPN: what it stands for, whatever the failure mode"),
                    As(Global, Activate, "Edit the code: its own name, its description, the name of its SPN"),
                    As(InDtc, DtcEdit, "The same"),
                    As(Global, Describe, "Describe the code, in as many lines as it takes"),
                    Bind(InDtc, DtcAdd),
                    Bind(InDtc, DtcDelete),
                ],
            },
            SectionDef {
                title: "Tables of codes",
                items: &[
                    Bind(InDtc, DtcImport),
                    Bind(InDtc, DtcExport),
                    As(InDtc, CopyCsv, "Copy the same table as CSV"),
                    Fixed(":import dtc", "import a table from any view; :export dtc writes one"),
                    Fixed(
                        "CSV",
                        "the first row of a table names its columns: spn, fmi, name, description (also spn_name). A \
                         row without an FMI names its SPN",
                    ),
                ],
            },
            SectionDef {
                title: "In the capture",
                items: &[
                    As(
                        InDtc,
                        StepKeyFwd,
                        "Go to where the code next appears in a list of its ECU, or is gone from one",
                    ),
                    As(InDtc, StepKeyBack, "Go to the change before"),
                    As(InDtc, JumpToPlayback, "Show the diagnostic message that lists the code in Playback"),
                    Bind(Global, TogglePlay),
                    Bind(InDtc, Stop),
                    Bind(InDtc, SeekBack),
                    Bind(InDtc, SeekFwd),
                    Bind(InDtc, SeekBackBig),
                    Bind(InDtc, SeekFwdBig),
                    As(InDtc, NextCapture, "Read the codes of the next capture"),
                    As(InDtc, PrevCapture, "Read those of the capture before"),
                    As(InDtc, CycleMode, "Single, Stacked or Merged: one capture, or all that take part"),
                ],
            },
            SectionDef {
                title: "The states, at the playhead",
                items: &[
                    Fixed("● active", "the ECU lists the code as active (DM1, DM12)"),
                    Fixed("◐ pending", "it lists it as pending (DM6, DM27): detected, not confirmed"),
                    Fixed("■ permanent", "it lists it as permanent (DM28)"),
                    Fixed("○ inactive", "it listed it before, or lists it as previously active (DM2, DM23)"),
                    Fixed("· not yet", "the capture has it reported, later than where the playhead is"),
                    Fixed("· defined", "no capture on display reports it: it is in the list because it is defined"),
                ],
            },
        ],
    },
    TabDef {
        title: FILTER,
        scope: None,
        columns: true,
        sections: &[
            SectionDef {
                title: "The filter",
                items: &[
                    As(Global, Filter, "Edit the filter of Monitor, Trace and Compare; an empty one shows everything"),
                    Fixed(":filter save <name>", "keep the filter in the project; :filters lists the kept ones"),
                ],
            },
            SectionDef {
                title: "Identifiers",
                items: &[
                    Fixed("id:1A0", "one ID; the number is hexadecimal, with or without 0x"),
                    Fixed("id:0x100-0x1FF", "a range of IDs"),
                    Fixed("ext  std  fd", "29-bit IDs, 11-bit IDs, CAN FD frames"),
                ],
            },
            SectionDef {
                title: "What is known",
                items: &[
                    Fixed("tag:brake", "messages that carry the tag"),
                    Fixed("named  unnamed", "with a name, without one"),
                    Fixed("annotated", "with anything noted about them"),
                    Fixed("conf:guess", "by confidence: unknown, guess, likely, confirmed"),
                    Fixed("\"free text\"", "in names, descriptions, signal names and notes; a word needs no quotes"),
                ],
            },
            SectionDef {
                title: "Traffic",
                items: &[
                    Fixed("changing  static", "the payload changes, or never does"),
                    Fixed("rate>10", "frames per second: > >= < <= = !="),
                    Fixed("count<100  dlc:8", "number of frames, payload length"),
                    Fixed("iface:can1", "seen on the interface"),
                    Fixed("capture:idle", "in the capture with that label"),
                ],
            },
            SectionDef {
                title: "Payload",
                items: &[
                    Fixed("data[1]&0x80", "a bit of byte 1 is set (the byte and the mask have bits in common)"),
                    Fixed("data[0]=0x10", "byte 0 is that value; also > >= < <= !="),
                ],
            },
            SectionDef {
                title: "J1939",
                items: &[
                    Fixed("pgn:0xFEF1", "by PGN: a number or a range, decimal unless it starts with 0x"),
                    Fixed("sa:0x00  da:0xFF", "source address, destination address"),
                    Fixed("prio:<4", "priority"),
                ],
            },
            SectionDef {
                title: "Putting terms together",
                items: &[
                    Fixed("a b", "both: terms side by side all have to hold"),
                    Fixed("a | b", "either"),
                    Fixed("-a  !a", "not"),
                    Fixed("( )", "group"),
                ],
            },
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn help(origin: Context, tab: &str) -> Help {
        Help::new(&Keymap::default(), origin, tab)
    }

    fn search(h: &mut Help, query: &str) -> Vec<(String, String, String)> {
        h.query.set(query);
        h.found()
            .into_iter()
            .map(|at| (h.tabs[at.0].title.to_string(), h.entry(at).keys.clone(), h.entry(at).text.clone()))
            .collect()
    }

    #[test]
    fn every_default_binding_has_its_line() {
        let keymap = Keymap::default();
        for context in
            [Context::Global, Context::Capture, Context::Playback, Context::Compare, Context::Signals, Context::Dtc]
        {
            for &action in Action::ALL {
                if !keymap.keys_for(context, action).is_empty() {
                    assert!(is_placed(context, action), "{action:?} as bound in {context:?} is not in the help");
                }
            }
        }
        // And so there is nothing left over to list apart.
        for origin in [Context::Capture, Context::Playback, Context::Compare, Context::Signals, Context::Dtc] {
            for tab in build(&keymap, origin) {
                assert!(tab.sections.iter().all(|s| s.title != "Other keys" && !s.entries.is_empty()), "{}", tab.title);
            }
        }
        // Every action there is can be found in it.
        let h = help(Context::Playback, PLAYBACK);
        for &action in Action::ALL {
            let named =
                h.tabs.iter().flat_map(|t| &t.sections).flat_map(|s| &s.entries).any(|e| e.name == action.name());
            assert!(named, "{action:?} is nowhere in the help");
        }
    }

    #[test]
    fn a_tab_about_a_view_shows_the_keys_that_work_there() {
        let line = |h: &Help, tab: &str, action: Action| -> Option<HelpEntry> {
            let tab = h.tabs.iter().find(|t| t.title == tab).unwrap();
            tab.sections.iter().flat_map(|s| &s.entries).find(|e| e.name == action.name()).cloned()
        };
        let h = help(Context::Playback, PLAYBACK);
        assert_eq!(line(&h, PLAYBACK, Action::Stop).unwrap().keys, "Backspace");
        assert_eq!(line(&h, SIGNALS, Action::SignalDown).unwrap().keys, "J Shift-↓");
        assert_eq!(line(&h, CAPTURE, Action::CaptureRemove).unwrap().keys, "d Del");
        assert_eq!(line(&h, PLAYBACK, Action::TogglePlay).unwrap().keys, "Space");
        // From Playback every key of the general tabs works.
        assert!(h.tabs.iter().flat_map(|t| &t.sections).flat_map(|s| &s.entries).all(|e| !e.off));
        let tag = line(&h, ANNOTATE, Action::Tag).unwrap();
        assert_eq!((tag.keys.as_str(), tag.text.as_str()), ("t", "Tag the selected message(s)"));

        // The Signals view uses t, n and o itself: the help opened there says so.
        let h = help(Context::Signals, SIGNALS);
        let tag = line(&h, ANNOTATE, Action::Tag).unwrap();
        assert!(tag.off && tag.text.ends_with("(not in the Signals view)"), "{tag:?}");
        assert!(line(&h, GENERAL, Action::Open).unwrap().off);
        assert!(!line(&h, ANNOTATE, Action::Describe).unwrap().off, "d works there");
        assert!(!line(&h, GENERAL, Action::Undo).unwrap().off);
        // The Capture view has no message to tag or name, whatever the keys are.
        let h = help(Context::Capture, CAPTURE);
        for action in [Action::Tag, Action::Rename, Action::BitInspector] {
            assert!(line(&h, ANNOTATE, action).unwrap().off, "{action:?}");
        }
        assert!(!line(&h, GENERAL, Action::Open).unwrap().off);
        // The DTC view has none either, but there the keys that name and describe do that to a trouble code.
        let h = help(Context::Dtc, DTC);
        assert!(line(&h, ANNOTATE, Action::Tag).unwrap().text.ends_with("(not in the DTC view)"));
        assert!(line(&h, GENERAL, Action::ToggleInspector).unwrap().off);
        assert!(!line(&h, ANNOTATE, Action::Rename).unwrap().off && !line(&h, GENERAL, Action::Filter).unwrap().off);
        let name = line(&h, DTC, Action::Rename).unwrap();
        assert_eq!((name.keys.as_str(), name.text.starts_with("Name the SPN")), ("n", true));
        assert_eq!(line(&h, DTC, Action::DtcDelete).unwrap().keys, "x Del");
        assert_eq!(line(&h, DTC, Action::StepKeyFwd).unwrap().keys, ">");

        // Bindings of one's own are shown: in place of the default, and where the table has no place for them.
        let o = |c: &str, k: &str, a: &str| (c.to_string(), k.to_string(), a.to_string());
        let keymap = Keymap::with_overrides(&[
            o("playback", "backspace", "none"),
            o("playback", "f9", "stop"),
            o("compare", "w", "save"),
            o("global", "q", "none"),
        ])
        .unwrap();
        let h = Help::new(&keymap, Context::Playback, PLAYBACK);
        assert_eq!(line(&h, PLAYBACK, Action::Stop).unwrap().keys, "F9");
        assert!(line(&h, GENERAL, Action::Quit).is_none(), "no key, no line");
        let compare = h.tabs.iter().find(|t| t.title == COMPARE).unwrap();
        let other = compare.sections.iter().find(|s| s.title == "Other keys").expect("a section for it");
        assert_eq!((other.entries[0].keys.as_str(), other.entries[0].text.as_str()), ("w", "Save the project"));
        // A key a view is given for what a key does everywhere stands beside that key, in the view's tab.
        let keymap =
            Keymap::with_overrides(&[o("playback", "p", "play-pause"), o("signals", "space", "none")]).unwrap();
        let h = Help::new(&keymap, Context::Playback, PLAYBACK);
        assert_eq!(line(&h, PLAYBACK, Action::TogglePlay).unwrap().keys, "p Space");
        assert_eq!(line(&h, SIGNALS, Action::TogglePlay).unwrap().keys, "Space");
        assert!(h.tabs.iter().all(|t| t.sections.iter().all(|s| s.title != "Other keys")));
    }

    #[test]
    fn opening_tab_follows_the_view() {
        for (context, tab) in [
            (Context::Capture, CAPTURE),
            (Context::Playback, PLAYBACK),
            (Context::Compare, COMPARE),
            (Context::Signals, SIGNALS),
            (Context::Dtc, DTC),
        ] {
            let h = help(context, tab_of(context));
            assert_eq!(h.tabs[h.tab].title, tab);
        }
        assert_eq!(help(Context::Playback, "no such tab").tab, 0);
        let titles: Vec<&str> = help(Context::Playback, PLAYBACK).tabs.iter().map(|t| t.title).collect();
        assert_eq!(titles, [GENERAL, CAPTURE, PLAYBACK, ANNOTATE, COMPARE, SIGNALS, DTC, FILTER, COMMANDS]);
    }

    #[test]
    fn searching_finds_words_and_keys() {
        let mut h = help(Context::Playback, PLAYBACK);
        assert!(h.found().is_empty() && !h.searching());
        // Words, in any case and any order, in the line or the titles above it.
        let found = search(&mut h, "bookmark");
        assert!(found.len() >= 4, "{found:?}");
        assert!(found.iter().any(|(tab, keys, _)| tab == PLAYBACK && keys == "m"), "{found:?}");
        assert!(found.iter().any(|(tab, keys, _)| tab == COMMANDS && keys == ":bookmarks"), "{found:?}");
        assert_eq!(search(&mut h, "BOOKMARK"), found);
        let found = search(&mut h, "reference capture");
        assert!(found.iter().any(|(tab, keys, _)| tab == COMPARE && keys == "R"), "{found:?}");
        assert!(found.iter().any(|(tab, keys, _)| tab == CAPTURE && keys == "*"), "{found:?}");
        assert!(search(&mut h, "capture reference").len() == found.len());
        // The name an action has in the config file finds it too.
        assert!(search(&mut h, "play-pause").iter().any(|(_, keys, _)| keys == "Space"));
        // Commands and filter terms are in it.
        assert!(search(&mut h, "split-iface").iter().any(|(tab, ..)| tab == COMMANDS));
        assert!(search(&mut h, "pgn:").iter().any(|(tab, ..)| tab == FILTER));
        assert!(search(&mut h, "zzz").is_empty() && h.searching());

        // A key is found by its name: what it does, everywhere it does something, and nothing else.
        let found = search(&mut h, "G");
        assert!(
            !found.is_empty() && found.iter().all(|(_, keys, _)| keys.split([' ', '/']).any(|k| k == "G")),
            "{found:?}"
        );
        let found = search(&mut h, "g");
        assert!(found.iter().any(|(tab, _, text)| tab == PLAYBACK && text == "Go to a time"), "{found:?}");
        assert!(found.iter().any(|(tab, _, text)| tab == SIGNALS && text.starts_with("Next graph")), "{found:?}");
        assert!(found.iter().all(|(_, keys, _)| keys.contains('g')), "{found:?}");
        // Named the way the config file names it, or the way it is shown.
        for name in ["ctrl-s", "Ctrl-s"] {
            let found = search(&mut h, name);
            assert_eq!(found[0], (GENERAL.to_string(), "Ctrl-s".to_string(), "Save the project".to_string()), "{name}");
        }
        let found = search(&mut h, "space");
        assert_eq!(found[0].1, "Space");
        assert!(found.len() > 1, "and the lines that only speak of it: {found:?}");
        // A key of a dialog, which is not a binding, by how it is written.
        assert!(search(&mut h, "V").iter().any(|(tab, _, text)| tab == ANNOTATE && text.contains("whole bytes")));
        assert!(
            h.tabs
                .iter()
                .flat_map(|t| &t.sections)
                .flat_map(|s| &s.entries)
                .all(|e| { e.text.chars().next().is_some_and(|c| !c.is_lowercase()) })
        );
        // A single character that names no key is searched for like any text.
        assert!(!search(&mut h, "é").iter().any(|_| true));
    }

    #[test]
    fn layout_wraps_and_makes_columns() {
        let mut h = help(Context::Playback, PLAYBACK);
        // Wide: two columns of about the same height, every section whole in one of them.
        let page = h.layout(112);
        assert_eq!((page.columns.len(), page.column_w), (2, 54));
        let (left, right) = (page.columns[0].rows.len(), page.columns[1].rows.len());
        assert!(left.abs_diff(right) <= 12 && left > 10 && right > 10, "{left} / {right}");
        assert_eq!(page.height(), left.max(right));
        assert!(page.columns.iter().all(|c| matches!(c.rows[0], Row::Heading(_))));
        // The keys of a column have the room the longest of them takes there.
        assert_eq!((page.columns[0].key_w, page.columns[1].key_w), (9, 6));
        let headings = |page: &Page| -> Vec<String> {
            page.columns
                .iter()
                .flat_map(|c| &c.rows)
                .filter_map(|row| match row {
                    Row::Heading(title) => Some(title.clone()),
                    _ => None,
                })
                .collect()
        };
        let titles: Vec<String> = h.tabs[h.tab].sections.iter().map(|s| s.title.clone()).collect();
        assert_eq!(headings(&page), titles);
        // Narrow: one column, and words that do not fit go on in the next row, under the words.
        let page = h.layout(40);
        assert_eq!((page.columns.len(), page.column_w), (1, 40));
        let Column { rows, key_w } = &page.columns[0];
        let at = rows
            .iter()
            .position(|r| matches!(r, Row::Entry { text, .. } if text.starts_with("Step to the previous")))
            .unwrap();
        assert!(matches!(&rows[at + 1], Row::Entry { keys, .. } if keys.is_empty()), "{:?}", &rows[at..at + 2]);
        for row in rows {
            if let Row::Entry { text, .. } = row {
                assert!(key_w + 2 + text.chars().count() <= 40, "{row:?}");
            }
        }
        // The commands are one column at any width: their usages are long.
        h.turn(6);
        assert_eq!(h.tabs[h.tab].title, COMMANDS);
        assert_eq!(h.layout(130).columns.len(), 1);
        h.turn(1);
        assert_eq!(h.tabs[h.tab].title, GENERAL, "around the end");
        h.turn(-1);
        assert_eq!(h.tabs[h.tab].title, COMMANDS);

        // What a search found is one column, under the titles the lines are from.
        h.query.set("bookmark");
        let page = h.layout(112);
        assert_eq!(page.columns.len(), 1);
        assert!(headings(&page).contains(&"Playback · Bookmarks".to_string()), "{:?}", headings(&page));
        h.query.set("zzz");
        assert!(matches!(&h.layout(112).columns[0].rows[0], Row::Text(text) if text.contains("`zzz`")));
        // Turning to a tab leaves the search.
        h.turn(1);
        assert!(!h.searching() && h.scroll == 0);
    }
}
