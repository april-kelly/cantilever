//! Actions and configurable key bindings for the main views.
//!
//! Popups (dialogs, editors) use fixed keys; everything else goes through
//! the [`Keymap`], which users can override in the config file.

use std::collections::HashMap;
use std::fmt;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

macro_rules! actions {
    ($($variant:ident => $name:literal, $desc:literal;)*) => {
        /// Something the user can ask the application to do from a main view.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Action {
            $($variant,)*
        }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$variant,)*];

            /// Name used in the config file.
            pub fn name(self) -> &'static str {
                match self {
                    $(Action::$variant => $name,)*
                }
            }

            /// Short description for the help overlay.
            pub fn describe(self) -> &'static str {
                match self {
                    $(Action::$variant => $desc,)*
                }
            }

            pub fn from_name(name: &str) -> Option<Action> {
                match name {
                    $($name => Some(Action::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

actions! {
    Quit => "quit", "Quit (asks if there are unsaved changes)";
    Help => "help", "Show the keys and commands, by subject and to search";
    Save => "save", "Save the project";
    ViewCapture => "view-capture", "Switch to the Capture view";
    ViewPlayback => "view-playback", "Switch to the Playback view";
    ViewCompare => "view-compare", "Switch to the Compare view";
    ViewSignals => "view-signals", "Switch to the Signals view";
    ViewDtc => "view-dtc", "Switch to the DTC view: J1939 trouble codes";
    FocusNext => "focus-next", "Focus the next pane";
    FocusPrev => "focus-prev", "Focus the previous pane";
    Open => "open", "Open captures or a project, or import a DBC";
    Live => "live", "Capture live from a CAN interface, or stop capturing";
    Export => "export", "Export DBC";
    Filter => "filter", "Edit the filter";
    Command => "command", "Open the command line";
    ToggleInspector => "toggle-inspector", "Show or hide the Inspector";
    CaptureSelector => "captures", "Choose and manage captures";
    CaptureToggle => "capture-toggle", "Take the capture in or out of Stacked and Merged";
    CaptureSettings => "capture-settings", "Label, colour, time offset and bitrate of the capture";
    CaptureReload => "capture-reload", "Read the capture from its file again";
    CaptureRelocate => "capture-relocate", "Point the capture at a file that has moved";
    CaptureSplit => "capture-split", "Split the capture into one per interface";
    CaptureInfo => "capture-info", "Show its malformed lines, or why it did not load";
    CaptureExport => "capture-export", "Write the capture to a candump log";
    CaptureRemove => "capture-remove", "Remove the capture from the project";
    ToggleTimeAlign => "time-align", "Start all captures at 0, or keep their real start times";
    Undo => "undo", "Undo the last annotation edit";
    Redo => "redo", "Redo";
    Cancel => "cancel", "Clear marks and messages";
    Up => "up", "Move up";
    Down => "down", "Move down";
    PageUp => "page-up", "Move up one page";
    PageDown => "page-down", "Move down one page";
    Top => "top", "Jump to the first row";
    Bottom => "bottom", "Jump to the last row";
    Activate => "activate", "Open the Inspector / message detail";
    Tag => "tag", "Tag the selected message(s)";
    Rename => "rename", "Name the selected message";
    Describe => "describe", "Edit the description";
    SignalEditor => "signal", "Add or edit a signal";
    BitInspector => "bits", "Open the bit inspector";
    SetTransmitter => "transmitter", "Set the transmitting node";
    ToggleMark => "mark", "Mark rows for bulk tagging";
    ApplyToPgn => "apply-to-pgn", "Copy the annotation to every ID with this PGN";
    ToggleJ1939 => "j1939-columns", "Show or hide J1939 columns";
    GroupByPgn => "group-pgn", "Group / compare by PGN";
    SignalAdd => "signal-add", "Add a signal after this one (or from this byte)";
    SignalDuplicate => "signal-duplicate", "Copy the signal in place, to try another reading";
    SignalDelete => "signal-delete", "Delete the signal";
    SignalSplit => "signal-split", "Split into one-bit flags";
    SignalLeft => "signal-left", "Move the signal one bit left";
    SignalRight => "signal-right", "Move the signal one bit right";
    SignalUp => "signal-up", "Move the signal one byte earlier";
    SignalDown => "signal-down", "Move the signal one byte later";
    SignalNarrow => "signal-narrow", "One bit narrower";
    SignalWiden => "signal-widen", "One bit wider";
    SignalNarrowByte => "signal-narrow-byte", "Narrower, to the byte";
    SignalWidenByte => "signal-widen-byte", "Wider, to the byte";
    SignalOrder => "signal-order", "Swap Intel / Motorola byte order";
    SignalType => "signal-type", "Next type: uint, int, float, bit";
    SignalTypeBack => "signal-type-back", "Previous type";
    SignalExponentWiden => "signal-exponent-widen", "A float's exponent one bit wider (below 32 bits)";
    SignalExponentNarrow => "signal-exponent-narrow", "A float's exponent one bit narrower";
    SignalScale => "signal-scale", "Set the scale factor";
    SignalOffset => "signal-offset", "Set the offset";
    SignalUnit => "signal-unit", "Set the unit";
    SignalRename => "signal-rename", "Name the signal";
    SignalExport => "signal-export", "Toggle whether the signal is exported";
    DtcEdit => "dtc-edit", "Edit the name and the description of the trouble code";
    DtcAdd => "dtc-add", "Add a trouble code, or the name of an SPN, by hand";
    DtcDelete => "dtc-delete", "Delete what is defined for the trouble code";
    DtcImport => "dtc-import", "Import trouble codes and SPN names from a CSV file";
    DtcExport => "dtc-export", "Write the trouble codes to a CSV file";
    DtcScope => "dtc-scope", "Show or hide the codes that are defined but not reported";
    GraphType => "graph", "Next graph: line, histogram, waterfall";
    ZoomIn => "zoom-in", "Zoom the time axis in around the playhead";
    ZoomOut => "zoom-out", "Zoom the time axis out";
    ToggleRaw => "raw-bytes", "Show or hide the bytes no signal covers";
    TogglePlay => "play-pause", "Play or pause";
    Stop => "stop", "Stop and rewind";
    SpeedUp => "speed-up", "Faster";
    SpeedDown => "speed-down", "Slower";
    SpeedReset => "speed-reset", "Back to 1x";
    SeekBack => "seek-back", "Seek 1 s back";
    SeekFwd => "seek-forward", "Seek 1 s forward";
    SeekBackBig => "seek-back-10", "Seek 10 s back";
    SeekFwdBig => "seek-forward-10", "Seek 10 s forward";
    SeekStart => "seek-start", "Seek to the start";
    SeekEnd => "seek-end", "Seek to the end";
    GotoTime => "goto", "Go to a time";
    StepBack => "step-back", "Step one frame back";
    StepFwd => "step-forward", "Step one frame forward";
    StepKeyBack => "step-id-back", "Step to the previous frame of this ID";
    StepKeyFwd => "step-id-forward", "Step to the next frame of this ID";
    AddBookmark => "bookmark", "Bookmark the playhead";
    NextBookmark => "next-bookmark", "Jump to the next bookmark";
    PrevBookmark => "prev-bookmark", "Jump to the previous bookmark";
    ToggleLoop => "loop", "Toggle looping";
    ToggleTrace => "trace", "Switch between Monitor and Trace";
    Follow => "follow", "Follow the playhead again (Trace)";
    CycleSort => "sort", "Cycle the sort column";
    ReverseSort => "sort-reverse", "Reverse the sort order";
    ToggleStatic => "hide-static", "Hide IDs whose payload never changes";
    ToggleBinary => "binary", "Show payload bytes in binary";
    CycleMode => "mode", "Cycle Single / Stacked / Merged";
    AlignEvent => "align", "Mark this moment to align captures on";
    ToggleFold => "fold", "Fold or unfold a PGN group";
    NextCapture => "next-capture", "Show the next capture";
    PrevCapture => "prev-capture", "Show the previous capture";
    SetReference => "reference", "Make this capture the reference";
    CyclePreset => "preset", "Cycle the preset filters";
    JumpToPlayback => "to-playback", "Show this message in Playback";
    CopyCsv => "copy-csv", "Copy the table as CSV";
    ColumnLeft => "column-left", "Previous capture column";
    ColumnRight => "column-right", "Next capture column";
}

impl Action {
    /// Whether the action is done to a message (or lays messages out), and
    /// so has nothing to work on in the Capture view, which shows none.
    pub fn needs_message(self) -> bool {
        use Action::*;
        matches!(
            self,
            Tag | Rename
                | Describe
                | SignalEditor
                | BitInspector
                | SetTransmitter
                | ToggleMark
                | ApplyToPgn
                | ToggleJ1939
                | GroupByPgn
                | Filter
                | ToggleInspector
        )
    }

    /// Whether the action is done to the selected message, or goes to look
    /// at it closely. Whoever does that has chosen the message, also when
    /// the cursor was on it from the start.
    pub fn uses_selection(self) -> bool {
        use Action::*;
        matches!(
            self,
            Activate
                | ToggleInspector
                | Tag
                | Rename
                | Describe
                | SignalEditor
                | BitInspector
                | SetTransmitter
                | ToggleMark
                | ApplyToPgn
                | ViewSignals
                | StepKeyBack
                | StepKeyFwd
        )
    }

    /// Whether the action has nothing to work on in the view whose keys are
    /// those of `context`: what is done to a message, where the view shows
    /// captures or trouble codes. (A trouble code can be named, described
    /// and searched for, so those keys mean that there.)
    pub fn has_no_target_in(self, context: Context) -> bool {
        match context {
            Context::Capture => self.needs_message(),
            Context::Dtc => self.needs_message() && !matches!(self, Action::Rename | Action::Describe | Action::Filter),
            _ => false,
        }
    }
}

/// Where a binding applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Context {
    Global,
    Capture,
    Playback,
    Compare,
    Signals,
    Dtc,
}

impl Context {
    pub fn name(self) -> &'static str {
        match self {
            Context::Global => "global",
            Context::Capture => "capture",
            Context::Playback => "playback",
            Context::Compare => "compare",
            Context::Signals => "signals",
            Context::Dtc => "dtc",
        }
    }

    pub fn from_name(s: &str) -> Option<Context> {
        match s {
            "global" => Some(Context::Global),
            "capture" => Some(Context::Capture),
            "playback" => Some(Context::Playback),
            "compare" => Some(Context::Compare),
            "signals" => Some(Context::Signals),
            "dtc" => Some(Context::Dtc),
            _ => None,
        }
    }
}

/// A key press with modifiers, normalised so equal presses compare equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub code: KeyCode,
    pub mods: KeyModifiers,
}

impl Chord {
    pub fn new(code: KeyCode, mods: KeyModifiers) -> Self {
        let mut mods = mods & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        let code = match code {
            // Shift-Tab arrives as BackTab on most terminals.
            KeyCode::BackTab => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            KeyCode::Tab if mods.contains(KeyModifiers::SHIFT) => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            // The character itself already says whether shift was held.
            KeyCode::Char(c) => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::Char(c)
            }
            other => other,
        };
        Self { code, mods }
    }

    pub fn from_event(ev: &KeyEvent) -> Self {
        Self::new(ev.code, ev.modifiers)
    }

    pub const fn plain(code: KeyCode) -> Self {
        Self { code, mods: KeyModifiers::NONE }
    }

    /// Parse a key description such as `g`, `G`, `space`, `ctrl-s`, `shift-left` or `f5`.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let mut mods = KeyModifiers::NONE;
        let mut rest = text.trim();
        if rest.is_empty() {
            return Err("empty key".into());
        }
        loop {
            let lower = rest.to_ascii_lowercase();
            // A lone "-" or a trailing "-" is the minus key itself.
            let (prefix, flag) = if lower.starts_with("ctrl-") && rest.len() > 5 {
                (5, KeyModifiers::CONTROL)
            } else if lower.starts_with("alt-") && rest.len() > 4 {
                (4, KeyModifiers::ALT)
            } else if lower.starts_with("shift-") && rest.len() > 6 {
                (6, KeyModifiers::SHIFT)
            } else {
                break;
            };
            mods |= flag;
            rest = &rest[prefix..];
        }
        let lower = rest.to_ascii_lowercase();
        let code = match lower.as_str() {
            "space" => KeyCode::Char(' '),
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" => KeyCode::Tab,
            "backtab" => KeyCode::BackTab,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "backspace" => KeyCode::Backspace,
            _ => {
                let mut chars = rest.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => KeyCode::Char(c),
                    _ => match lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                        Some(n) if (1..=24).contains(&n) => KeyCode::F(n),
                        _ => return Err(format!("unknown key `{text}`")),
                    },
                }
            }
        };
        Ok(Chord::new(code, mods))
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods.contains(KeyModifiers::CONTROL) {
            f.write_str("Ctrl-")?;
        }
        if self.mods.contains(KeyModifiers::ALT) {
            f.write_str("Alt-")?;
        }
        if self.mods.contains(KeyModifiers::SHIFT) {
            f.write_str("Shift-")?;
        }
        match self.code {
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Enter => f.write_str("Enter"),
            KeyCode::Esc => f.write_str("Esc"),
            KeyCode::Tab => f.write_str("Tab"),
            KeyCode::BackTab => f.write_str("Shift-Tab"),
            KeyCode::Up => f.write_str("↑"),
            KeyCode::Down => f.write_str("↓"),
            KeyCode::Left => f.write_str("←"),
            KeyCode::Right => f.write_str("→"),
            KeyCode::Home => f.write_str("Home"),
            KeyCode::End => f.write_str("End"),
            KeyCode::PageUp => f.write_str("PgUp"),
            KeyCode::PageDown => f.write_str("PgDn"),
            KeyCode::Delete => f.write_str("Del"),
            KeyCode::Insert => f.write_str("Ins"),
            KeyCode::Backspace => f.write_str("Backspace"),
            KeyCode::F(n) => write!(f, "F{n}"),
            other => write!(f, "{other:?}"),
        }
    }
}

/// Default bindings: (context, key, action).
const DEFAULTS: &[(Context, &str, Action)] = {
    use Action::*;
    use Context::*;
    &[
        (Global, "q", Quit),
        (Global, "?", Help),
        (Global, "ctrl-s", Save),
        (Global, "0", ViewCapture),
        (Global, "1", ViewPlayback),
        (Global, "2", ViewCompare),
        (Global, "3", ViewSignals),
        (Global, "4", ViewDtc),
        (Global, "tab", FocusNext),
        (Global, "backtab", FocusPrev),
        (Global, "o", Open),
        (Global, "L", Live),
        (Global, "E", Export),
        (Global, "/", Filter),
        (Global, ":", Command),
        (Global, "i", ToggleInspector),
        (Global, "C", CaptureSelector),
        (Global, "u", Undo),
        (Global, "ctrl-r", Redo),
        (Global, "esc", Cancel),
        (Global, "up", Up),
        (Global, "k", Up),
        (Global, "down", Down),
        (Global, "j", Down),
        (Global, "pageup", PageUp),
        (Global, "pagedown", PageDown),
        (Global, "enter", Activate),
        (Global, "t", Tag),
        (Global, "n", Rename),
        (Global, "d", Describe),
        (Global, "S", SignalEditor),
        (Global, "B", BitInspector),
        (Global, "N", SetTransmitter),
        (Global, "V", ToggleMark),
        (Global, "P", ApplyToPgn),
        (Global, "J", ToggleJ1939),
        (Global, "G", GroupByPgn),
        (Global, "space", TogglePlay),
        // Capture: the keys of the capture list (C), on the capture under the cursor.
        (Capture, "space", CaptureToggle),
        (Capture, "c", CycleMode),
        (Capture, "e", CaptureSettings),
        (Capture, "r", CaptureReload),
        (Capture, "R", CaptureRelocate),
        (Capture, "s", CaptureSplit),
        (Capture, "*", SetReference),
        (Capture, "i", CaptureInfo),
        (Capture, "w", CaptureExport),
        (Capture, "d", CaptureRemove),
        (Capture, "delete", CaptureRemove),
        (Capture, "t", ToggleTimeAlign),
        (Capture, "home", Top),
        (Capture, "end", Bottom),
        (Playback, "backspace", Stop),
        (Playback, "]", SpeedUp),
        (Playback, "[", SpeedDown),
        (Playback, "=", SpeedReset),
        (Playback, "left", SeekBack),
        (Playback, "right", SeekFwd),
        (Playback, "shift-left", SeekBackBig),
        (Playback, "shift-right", SeekFwdBig),
        (Playback, "home", SeekStart),
        (Playback, "end", SeekEnd),
        (Playback, "g", GotoTime),
        (Playback, ",", StepBack),
        (Playback, ".", StepFwd),
        (Playback, "<", StepKeyBack),
        (Playback, ">", StepKeyFwd),
        (Playback, "m", AddBookmark),
        (Playback, "'", NextBookmark),
        (Playback, "\"", PrevBookmark),
        (Playback, "l", ToggleLoop),
        (Playback, "v", ToggleTrace),
        (Playback, "f", Follow),
        (Playback, "s", CycleSort),
        (Playback, "r", ReverseSort),
        (Playback, "x", ToggleStatic),
        (Playback, "b", ToggleBinary),
        (Playback, "c", CycleMode),
        (Playback, "A", AlignEvent),
        (Playback, "z", ToggleFold),
        (Playback, "}", NextCapture),
        (Playback, "{", PrevCapture),
        (Compare, "R", SetReference),
        (Compare, "F", CyclePreset),
        (Compare, "p", JumpToPlayback),
        (Compare, "y", CopyCsv),
        (Compare, "s", CycleSort),
        (Compare, "r", ReverseSort),
        (Compare, "left", ColumnLeft),
        (Compare, "h", ColumnLeft),
        (Compare, "right", ColumnRight),
        (Compare, "l", ColumnRight),
        (Compare, "home", Top),
        (Compare, "end", Bottom),
        // Signals: lower case and - + work in bits, upper case and [ ] in bytes.
        (Signals, "a", SignalAdd),
        (Signals, "c", SignalDuplicate),
        (Signals, "x", SignalDelete),
        (Signals, "delete", SignalDelete),
        (Signals, "b", SignalSplit),
        (Signals, "H", SignalLeft),
        (Signals, "shift-left", SignalLeft),
        (Signals, "L", SignalRight),
        (Signals, "shift-right", SignalRight),
        (Signals, "K", SignalUp),
        (Signals, "shift-up", SignalUp),
        (Signals, "J", SignalDown),
        (Signals, "shift-down", SignalDown),
        (Signals, "-", SignalNarrow),
        (Signals, "+", SignalWiden),
        (Signals, "=", SignalWiden),
        (Signals, "[", SignalNarrowByte),
        (Signals, "]", SignalWidenByte),
        (Signals, "o", SignalOrder),
        (Signals, "t", SignalType),
        (Signals, "T", SignalTypeBack),
        (Signals, "f", SignalExponentWiden),
        (Signals, "F", SignalExponentNarrow),
        (Signals, "s", SignalScale),
        (Signals, "O", SignalOffset),
        (Signals, "U", SignalUnit),
        (Signals, "n", SignalRename),
        (Signals, "e", SignalExport),
        (Signals, "g", GraphType),
        (Signals, "z", ZoomIn),
        (Signals, "Z", ZoomOut),
        (Signals, "r", ToggleRaw),
        (Signals, "left", SeekBack),
        (Signals, "right", SeekFwd),
        (Signals, "home", SeekStart),
        (Signals, "end", SeekEnd),
        (Signals, ",", StepBack),
        (Signals, ".", StepFwd),
        (Signals, "<", StepKeyBack),
        (Signals, ">", StepKeyFwd),
        (Signals, "backspace", Stop),
        (Signals, "}", NextCapture),
        (Signals, "{", PrevCapture),
        // DTC: n, d, / and Enter do to a trouble code what they do to a message elsewhere.
        (Dtc, "e", DtcEdit),
        (Dtc, "a", DtcAdd),
        (Dtc, "x", DtcDelete),
        (Dtc, "delete", DtcDelete),
        (Dtc, "I", DtcImport),
        (Dtc, "w", DtcExport),
        (Dtc, "y", CopyCsv),
        (Dtc, "v", DtcScope),
        (Dtc, "s", CycleSort),
        (Dtc, "r", ReverseSort),
        (Dtc, "p", JumpToPlayback),
        (Dtc, "<", StepKeyBack),
        (Dtc, ">", StepKeyFwd),
        (Dtc, "left", SeekBack),
        (Dtc, "right", SeekFwd),
        (Dtc, "shift-left", SeekBackBig),
        (Dtc, "shift-right", SeekFwdBig),
        (Dtc, "backspace", Stop),
        (Dtc, "home", Top),
        (Dtc, "end", Bottom),
        (Dtc, "}", NextCapture),
        (Dtc, "{", PrevCapture),
        (Dtc, "c", CycleMode),
    ]
};

/// Key bindings for the main views.
#[derive(Clone, Debug)]
pub struct Keymap {
    map: HashMap<(Context, Chord), Action>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut map = HashMap::new();
        for &(ctx, key, action) in DEFAULTS {
            let chord = Chord::parse(key).expect("default bindings are valid");
            let previous = map.insert((ctx, chord), action);
            debug_assert!(previous.is_none(), "duplicate default binding {key} in {ctx:?}");
        }
        Self { map }
    }
}

impl Keymap {
    /// Apply overrides from the config file: `key = "action"` per context.
    /// The action `none` removes a binding.
    pub fn with_overrides(overrides: &[(String, String, String)]) -> Result<Keymap, String> {
        let mut keymap = Keymap::default();
        for (ctx, key, action) in overrides {
            let context = Context::from_name(ctx).ok_or_else(|| {
                format!("unknown key context `{ctx}` (expected global, capture, playback, compare, signals or dtc)")
            })?;
            let chord = Chord::parse(key)?;
            if action == "none" {
                keymap.map.remove(&(context, chord));
                continue;
            }
            let action =
                Action::from_name(action).ok_or_else(|| format!("unknown action `{action}` for key `{key}`"))?;
            keymap.map.insert((context, chord), action);
        }
        Ok(keymap)
    }

    /// The action bound to `chord` in `context` (falling back to global bindings).
    pub fn lookup(&self, context: Context, chord: Chord) -> Option<Action> {
        self.map.get(&(context, chord)).or_else(|| self.map.get(&(Context::Global, chord))).copied()
    }

    /// Keys bound to `action` in exactly `context`, in a stable order.
    pub fn keys_for(&self, context: Context, action: Action) -> Vec<Chord> {
        let mut keys: Vec<Chord> =
            self.map.iter().filter(|((c, _), a)| *c == context && **a == action).map(|((_, k), _)| *k).collect();
        keys.sort_by_key(|k| k.to_string());
        keys
    }

    /// The first key bound to `action` in `context` or globally, for hints.
    pub fn hint(&self, context: Context, action: Action) -> Option<String> {
        self.keys_for(context, action).first().or(self.keys_for(Context::Global, action).first()).map(|k| k.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_round_trip_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for &a in Action::ALL {
            assert_eq!(Action::from_name(a.name()), Some(a));
            assert!(seen.insert(a.name()), "duplicate action name {}", a.name());
            assert!(!a.describe().is_empty());
        }
        assert_eq!(Action::from_name("nope"), None);
    }

    #[test]
    fn chord_parsing() {
        let p = |s: &str| Chord::parse(s).unwrap();
        assert_eq!(p("g"), Chord::plain(KeyCode::Char('g')));
        assert_eq!(p("G"), Chord::plain(KeyCode::Char('G')));
        assert_ne!(p("g"), p("G"));
        assert_eq!(p("space"), Chord::plain(KeyCode::Char(' ')));
        assert_eq!(p("ctrl-s"), Chord::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(p("Ctrl-Alt-x"), Chord::new(KeyCode::Char('x'), KeyModifiers::CONTROL | KeyModifiers::ALT));
        assert_eq!(p("shift-left"), Chord::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(p("shift-tab"), Chord::plain(KeyCode::BackTab));
        assert_eq!(p("f5"), Chord::plain(KeyCode::F(5)));
        assert_eq!(p("-"), Chord::plain(KeyCode::Char('-')));
        assert_eq!(p("ctrl--"), Chord::new(KeyCode::Char('-'), KeyModifiers::CONTROL));
        assert_eq!(p("f"), Chord::plain(KeyCode::Char('f')));
        for bad in ["", "ctrl-", "hello", "f99"] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn events_normalise_shift() {
        // Shift+g arrives as 'G' with the SHIFT flag on some terminals.
        let ev = KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT);
        assert_eq!(Chord::from_event(&ev), Chord::parse("G").unwrap());
        let ev = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(Chord::from_event(&ev), Chord::parse("shift-tab").unwrap());
        let ev = KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT);
        assert_eq!(Chord::from_event(&ev), Chord::parse("shift-left").unwrap());
    }

    #[test]
    fn defaults_and_context_fallback() {
        let km = Keymap::default();
        let key = |s: &str| Chord::parse(s).unwrap();
        assert_eq!(km.lookup(Context::Playback, key("space")), Some(Action::TogglePlay));
        assert_eq!(km.lookup(Context::Compare, key("q")), Some(Action::Quit));
        // `s` sorts in both views, `R` only means something in Compare.
        assert_eq!(km.lookup(Context::Playback, key("s")), Some(Action::CycleSort));
        assert_eq!(km.lookup(Context::Compare, key("R")), Some(Action::SetReference));
        assert_eq!(km.lookup(Context::Playback, key("R")), None);
        // Context bindings shadow global ones.
        assert_eq!(km.lookup(Context::Compare, key("l")), Some(Action::ColumnRight));
        assert_eq!(km.lookup(Context::Playback, key("l")), Some(Action::ToggleLoop));
        assert_eq!(km.hint(Context::Playback, Action::TogglePlay).as_deref(), Some("Space"));
        assert_eq!(km.hint(Context::Playback, Action::SeekBackBig).as_deref(), Some("Shift-←"));
        // A key a view uses for something of its own no longer does there what it does everywhere.
        let works = |ctx: Context, action: Action| {
            km.keys_for(Context::Global, action).iter().any(|k| km.lookup(ctx, *k) == Some(action))
        };
        assert!(works(Context::Playback, Action::Open) && works(Context::Playback, Action::Tag));
        assert!(!works(Context::Signals, Action::Open) && !works(Context::Signals, Action::Tag));
        assert!(works(Context::Signals, Action::Undo) && works(Context::Signals, Action::Help));
        let everywhere: Vec<Action> =
            Action::ALL.iter().copied().filter(|a| !km.keys_for(Context::Global, *a).is_empty()).collect();
        assert!(everywhere.iter().all(|a| works(Context::Compare, *a)), "Compare shadows no global key");
        // The keys of an action in a view come in a stable order, also those that mean something else elsewhere.
        let keys = |ctx: Context, action: Action| -> String {
            km.keys_for(ctx, action).iter().map(|k| k.to_string()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(keys(Context::Signals, Action::SignalDown), "J Shift-↓");
        assert_eq!(keys(Context::Signals, Action::SignalType), "t");
        // The Signals view reuses letters that mean something else elsewhere.
        assert_eq!(km.lookup(Context::Signals, key("o")), Some(Action::SignalOrder));
        assert_eq!(km.lookup(Context::Playback, key("o")), Some(Action::Open));
        assert_eq!(km.lookup(Context::Signals, key("J")), Some(Action::SignalDown));
        assert_eq!(km.lookup(Context::Signals, key("shift-down")), Some(Action::SignalDown));
        assert_eq!(km.lookup(Context::Signals, key("+")), km.lookup(Context::Signals, key("=")));
        assert_eq!(km.lookup(Context::Signals, key("u")), Some(Action::Undo), "undo stays one key away");
        assert_eq!(km.lookup(Context::Signals, key("space")), Some(Action::TogglePlay));
        assert_eq!(km.lookup(Context::Compare, key("3")), Some(Action::ViewSignals));
        assert_eq!(keys(Context::Playback, Action::StepFwd), ".");
        // 0 is the Capture view from everywhere, so stopping has a key of its own.
        for ctx in [Context::Capture, Context::Playback, Context::Compare, Context::Signals, Context::Dtc] {
            assert_eq!(km.lookup(ctx, key("0")), Some(Action::ViewCapture), "{ctx:?}");
            assert_eq!(km.lookup(ctx, key("4")), Some(Action::ViewDtc), "{ctx:?}");
        }
        assert_eq!(km.lookup(Context::Playback, key("backspace")), Some(Action::Stop));
        assert_eq!(km.lookup(Context::Signals, key("backspace")), Some(Action::Stop));
        // The Capture view has the keys of the capture list, and Space is one of them there.
        assert_eq!(km.lookup(Context::Capture, key("space")), Some(Action::CaptureToggle));
        assert_eq!(km.lookup(Context::Capture, key("d")), Some(Action::CaptureRemove));
        assert_eq!(km.lookup(Context::Capture, key("del")), Some(Action::CaptureRemove));
        assert_eq!(km.lookup(Context::Capture, key("L")), Some(Action::Live));
        assert_eq!(km.lookup(Context::Capture, key("o")), Some(Action::Open));
        assert_eq!(km.lookup(Context::Capture, key("c")), km.lookup(Context::Playback, key("c")));
        assert_eq!(Context::from_name("capture"), Some(Context::Capture));
        // The DTC view: the keys that name, describe and search a message do that to a trouble code there.
        for (k, action) in [("n", Action::Rename), ("d", Action::Describe), ("/", Action::Filter)] {
            assert_eq!(km.lookup(Context::Dtc, key(k)), Some(action));
            assert!(!action.has_no_target_in(Context::Dtc) && action.has_no_target_in(Context::Capture), "{k}");
        }
        assert!(Action::Tag.has_no_target_in(Context::Dtc) && Action::BitInspector.has_no_target_in(Context::Dtc));
        assert!(!Action::Tag.has_no_target_in(Context::Playback) && !Action::Open.has_no_target_in(Context::Dtc));
        assert_eq!(km.lookup(Context::Dtc, key("x")), Some(Action::DtcDelete));
        assert_eq!(km.lookup(Context::Dtc, key("space")), Some(Action::TogglePlay));
        assert_eq!(km.lookup(Context::Dtc, key(">")), km.lookup(Context::Playback, key(">")));
        assert_eq!(Context::from_name("dtc"), Some(Context::Dtc));
    }

    #[test]
    fn overrides() {
        let o = |c: &str, k: &str, a: &str| (c.to_string(), k.to_string(), a.to_string());
        let km = Keymap::with_overrides(&[
            o("playback", "p", "play-pause"),
            o("global", "q", "none"),
            o("global", "ctrl-q", "quit"),
        ])
        .unwrap();
        let key = |s: &str| Chord::parse(s).unwrap();
        assert_eq!(km.lookup(Context::Playback, key("p")), Some(Action::TogglePlay));
        assert_eq!(km.lookup(Context::Playback, key("q")), None);
        assert_eq!(km.lookup(Context::Compare, key("ctrl-q")), Some(Action::Quit));
        // The original binding stays unless removed.
        assert_eq!(km.lookup(Context::Playback, key("space")), Some(Action::TogglePlay));
        assert!(Keymap::with_overrides(&[o("nowhere", "p", "quit")]).unwrap_err().contains("unknown key context"));
        assert!(Keymap::with_overrides(&[o("global", "p", "fly")]).unwrap_err().contains("unknown action"));
        assert!(Keymap::with_overrides(&[o("global", "nokey", "quit")]).unwrap_err().contains("unknown key"));
    }
}
