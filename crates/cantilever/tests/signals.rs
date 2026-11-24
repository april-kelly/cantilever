//! The Signals view: plotting the signals of a message and reshaping them
//! one key at a time.

mod common;

use std::path::PathBuf;

use cantilever::app::View;
use cantilever::input;
use cantilever::popup::Popup;
use cantilever::signals::{GraphKind, SigRow};
use cantilever_core::MessageKey;
use cantilever_core::project::{ByteOrder, MessageAnnotation, SignalAnnotation};
use common::Harness;
use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

const ENGINE: MessageKey = MessageKey::standard(0x0C9);
const BRAKE: MessageKey = MessageKey::standard(0x1A0);
const LAMP: MessageKey = MessageKey::standard(0x2F0);
const STATIC: MessageKey = MessageKey::standard(0x3E8);

/// The Signals view of the brake message, 120 columns wide: the text beside
/// each lane then takes 41 columns and the graph the 77 after them.
fn brake_signals() -> Harness {
    let mut h = Harness::with(120, 34, &["brake.log", "idle.log"]);
    h.app.sel_key = Some(BRAKE);
    h.keys("3");
    h
}

const GRAPH: std::ops::Range<usize> = 42..119;

/// The signals of a message as `name start|length order kind`, in project order.
fn signals(h: &Harness, key: MessageKey) -> Vec<String> {
    let Some(m) = h.app.project.annotation(key) else { return Vec::new() };
    m.signals
        .iter()
        .map(|s| {
            let order = if s.byte_order == ByteOrder::Intel { "intel" } else { "motorola" };
            format!("{} {}|{} {order} {}", s.name, s.start_bit, s.length, s.kind().name())
        })
        .collect()
}

/// The screen line of a row, by the name shown beside its lane.
fn row_line(h: &mut Harness, name: &str) -> String {
    let s = h.screen();
    // After the frame, the cursor mark and the overlap mark.
    let wanted = format!("{name} ");
    s.lines()
        .find(|l| l.starts_with('┃') && l.chars().skip(3).collect::<String>().starts_with(&wanted))
        .unwrap_or_else(|| panic!("no lane for `{name}`\n{s}"))
        .to_string()
}

/// What is drawn in the lane of a row.
fn lane(h: &mut Harness, name: &str) -> String {
    row_line(h, name).chars().skip(GRAPH.start).take(GRAPH.len()).collect()
}

/// The line under the payload that spells out the row under the cursor.
fn detail(h: &mut Harness) -> String {
    h.screen().lines().nth(5).unwrap().trim_matches(['│', ' ']).to_string()
}

/// The row the view begins with: whose frames are plotted.
fn header(h: &mut Harness) -> String {
    h.screen().lines().nth(1).unwrap().trim().to_string()
}

/// Put the cursor on a row.
fn select(h: &mut Harness, row: SigRow) {
    let rows = h.app.signal_rows();
    h.app.signals.cursor = rows.iter().position(|r| *r == row).unwrap_or_else(|| panic!("no row {row:?} in {rows:?}"));
}

fn title(h: &mut Harness) -> String {
    h.screen().lines().find(|l| l.starts_with('┏')).unwrap().to_string()
}

fn mouse(h: &mut Harness, kind: MouseEventKind, column: u16, row: u16) {
    input::handle_event(&mut h.app, Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }));
}

/// A scratch directory holding one log made of `lines`.
struct Log(PathBuf);

impl Log {
    fn new(name: &str, lines: &[String]) -> Log {
        let dir = std::env::temp_dir().join(format!("cantilever-it-signals-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("made.log"), lines.join("\n") + "\n").unwrap();
        Log(dir)
    }

    fn open(&self, width: u16, height: u16) -> Harness {
        let mut h = Harness::new(width, height);
        h.app.add_capture_path(&self.0.join("made.log"), None);
        h.app.wait_for_loads();
        h.app.dirty = false;
        h.app.status = None;
        h
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_view_shows_the_selected_message() {
    // Nothing selected: the view says where a message comes from, and every key is harmless.
    let mut h = Harness::new(120, 34);
    h.keys("3");
    assert_eq!(h.app.view, View::Signals);
    let s = h.screen();
    assert!(s.lines().next().unwrap().contains(" 3 Signals "), "{s}");
    assert!(s.contains("No message selected.") && s.contains("Playback (1) or Compare (2)"), "{s}");
    h.keys("a c x b H L J K - + [ ] o t T s O U n e g z Z r enter d up down tab esc");
    assert!(h.app.popups.is_empty() && !h.app.dirty, "{}", h.status());

    // From Playback: the message under the cursor.
    let mut h = Harness::with(120, 34, &["brake.log", "idle.log"]);
    h.keys("down 3");
    assert_eq!((h.app.view, h.app.sel_key), (View::Signals, Some(BRAKE)));
    let s = h.screen();
    assert!(s.contains("0x1A0 · 8 bytes · first payload · 250 frames · 50.0 Hz"), "{s}");
    assert!(s.contains("Line (auto) · 0 signals + 4 bytes without one"), "{s}");
    // Whose frames these are is said where Playback says it, and what stretch of them on the graph.
    assert_eq!(s.lines().nth(1).unwrap().trim(), "Capture: ● brake ▾ 1 of 2 with this message ({ } switch)");
    assert!(s.contains(" 00:00.000 – 00:04.998 ┓"), "{s}");
    assert!(!s.contains("Inspector"), "the graph has the whole width\n{s}");
    // The bytes that change are there to be shaped; the constant ones are not.
    for byte in [0, 1, 3, 7] {
        row_line(&mut h, &format!("byte {byte}"));
    }
    assert!(!s.contains(" byte 2 ") && !s.contains(" byte 5 "), "{s}");
    assert!(detail(&mut h).starts_with("byte 0 · no signal yet · = 0x00"), "{}", detail(&mut h));
    assert!(s.lines().last().unwrap().contains("a add") && s.lines().last().unwrap().contains("g graph"), "{s}");
    assert!(s.contains("Transport"), "{s}");

    // The other views are a key away, and the view remembers its place.
    h.keys("down down 1");
    assert_eq!(h.app.view, View::Playback);
    h.keys("3");
    assert_eq!(h.app.signals.cursor, 2);
    assert!(detail(&mut h).starts_with("byte 3"), "{}", detail(&mut h));
    // From Compare: its cursor row, also from inside the message diff.
    h.keys("2 down 3");
    let key = h.app.sel_key.unwrap();
    assert!(h.screen().contains(&format!(" 0x{} ", key.id_hex())), "{}", h.screen());
    assert_eq!(h.app.signals.cursor, 0, "another message, a fresh cursor");
    h.keys("2 enter 3");
    assert_eq!(h.app.view, View::Signals);
    h.keys("2");
    assert!(h.app.compare.detail.is_some(), "the diff is still open behind it");

    // Help and hints know the view: the help opens on its tab.
    h.keys("esc 3 ?");
    let Some(cantilever::popup::Popup::Help(help)) = h.app.popups.last() else { panic!("no help") };
    let tab = &help.tabs[help.tab];
    assert_eq!(tab.title, "Signals");
    let said: Vec<(&str, &str)> =
        tab.sections.iter().flat_map(|s| &s.entries).map(|e| (e.keys.as_str(), e.text.as_str())).collect();
    assert!(said.contains(&("t", "Next type: uint, int, float, bit")), "{said:#?}");
    assert!(said.contains(&("f", "A float's exponent one bit wider (below 32 bits)")), "{said:#?}");
    assert!(
        said.contains(&("Backspace", "Stop and rewind"))
            && said.contains(&("J Shift-↓", "Move the signal one byte later"))
    );
    let s = h.screen();
    assert!(s.contains("Position and width") && s.contains("Next graph: line, histogram, waterfall"), "{s}");
    h.keys("esc");
    // Tab has no other pane to go to, and i no Inspector to show.
    h.keys("tab i");
    assert!(!h.app.inspector.visible);
    h.keys("x");
    assert!(h.status().contains("Nothing to delete"), "x reached the view, not the Inspector: {}", h.status());
}

#[test]
fn shaping_a_signal_one_key_at_a_time() {
    let mut h = brake_signals();
    // The pedal byte: scale, unit and name, each typed once. The first of them makes it a signal.
    h.keys("down s");
    assert!(h.screen().contains("Scale of Signal"), "{}", h.screen());
    h.text("0.4").keys("enter U").text("%").keys("enter n ctrl-u").text("PedalPos").keys("enter");
    assert_eq!(signals(&h, BRAKE), ["PedalPos 8|8 intel uint"]);
    let sig = h.app.project.annotation(BRAKE).unwrap().signals[0].clone();
    assert_eq!((sig.factor, sig.unit.as_deref(), sig.export), (0.4, Some("%"), true));
    assert!(h.app.dirty);
    assert_eq!(detail(&mut h), "PedalPos · start 8 · 8 bits · Intel · uint · scale 0.4 · offset 0 · unit % · = 0 %");
    h.app.engine.seek(3_000_000);
    assert!(detail(&mut h).ends_with("= 72 %"), "0xB4 × 0.4: {}", detail(&mut h));
    assert!(h.screen().contains("payload at 00:03.000"), "{}", h.screen());
    assert!(h.screen().contains("  = 72 %"), "beside the lane as well\n{}", h.screen());
    h.keys("O").text("-10").keys("enter");
    assert!(detail(&mut h).contains("offset -10 · unit % · = 62 %"), "{}", detail(&mut h));
    h.keys("u");
    assert!(h.status().contains("Undid: offset"), "{}", h.status());

    let shape = |h: &Harness| {
        let s = &h.app.project.annotation(BRAKE).unwrap().signals[0];
        (s.start_bit, s.length)
    };
    // Width: a bit at a time, or to the byte. The start stays where it is.
    h.keys("+");
    assert_eq!(shape(&h), (8, 9));
    h.keys("]");
    assert_eq!(shape(&h), (8, 16));
    h.keys("]");
    assert_eq!(shape(&h), (8, 24));
    h.keys("- =");
    assert_eq!(shape(&h), (8, 24), "- then = is where it was");
    h.keys("[ [");
    assert_eq!(shape(&h), (8, 8));
    h.keys("[");
    assert_eq!(shape(&h), (8, 8));
    assert!(h.status().contains("a byte is as narrow as this key goes"), "{}", h.status());
    h.keys("- - - - - - -");
    assert_eq!(signals(&h, BRAKE), ["PedalPos 8|1 intel bit"]);
    h.keys("-");
    assert!(h.status().contains("one bit is as narrow"), "{}", h.status());
    h.keys("] ] ] ] ] ] ]");
    assert_eq!(shape(&h), (8, 56));
    h.keys("]");
    assert_eq!(shape(&h), (8, 56));
    assert!(h.status().contains("past the end of the 8-byte payload"), "{}", h.status());
    h.keys("[ [ [ [ [ [");
    assert_eq!(shape(&h), (8, 8));

    // Position: bytes with J and K (or Shift-arrows), bits with H and L.
    h.keys("J");
    assert_eq!(shape(&h), (16, 8));
    h.keys("shift-up K");
    assert_eq!(shape(&h), (0, 8));
    h.keys("K");
    assert!(h.status().contains("edge of the payload"), "{}", h.status());
    h.keys("L");
    assert_eq!(shape(&h), (0, 8), "an Intel signal at bit 0 has nothing to its right");
    h.keys("H");
    assert_eq!(shape(&h), (1, 8));
    h.keys("shift-right");
    assert_eq!(shape(&h), (0, 8));
    h.keys("J J J J J J J");
    assert_eq!(shape(&h), (56, 8));
    h.keys("shift-down");
    assert_eq!(shape(&h), (56, 8));
    assert!(h.status().contains("past the end"), "{}", h.status());
    h.keys("K K K K K K");
    assert_eq!(shape(&h), (8, 8));

    // Byte order: the same two bytes read the other way round.
    h.keys("]");
    assert!(detail(&mut h).ends_with("= 72 %"), "B4 00 little-endian is 180: {}", detail(&mut h));
    h.keys("o");
    assert_eq!(signals(&h, BRAKE), ["PedalPos 16|16 motorola uint"]);
    assert!(detail(&mut h).contains("start 15 · 16 bits · Motorola"), "{}", detail(&mut h));
    assert!(detail(&mut h).ends_with("= 18432 %"), "B4 00 big-endian is 46080: {}", detail(&mut h));
    h.keys("o");
    assert_eq!(signals(&h, BRAKE), ["PedalPos 8|16 intel uint"]);

    // Every step was one undo step.
    let mut steps = 0;
    while h.app.project.annotation(BRAKE).is_some() {
        h.keys("u");
        steps += 1;
        assert!(steps < 100);
    }
    assert!(steps > 40, "{steps}");
    row_line(&mut h, "byte 1");
    assert!(h.screen().contains("  = 0xB4"), "the byte is a candidate again\n{}", h.screen());
    h.keys("ctrl-r");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|8 intel uint"]);
}

#[test]
fn types_cycle_and_remember_the_width() {
    let mut h = brake_signals();
    h.keys("down ]");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel uint"]);
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel int"]);
    assert!(h.status().contains("Type: int"), "{}", h.status());
    // The same 16 bits can be a float (half precision); a flag is one bit.
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel float"]);
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|1 intel bit"]);
    // Back at the integers, the 16 bits it had are back too.
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel uint"]);
    // And the other way round, where the float comes after the flag.
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|1 intel bit"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel float"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|16 intel int"]);
    // The same 32 bits as an integer and as a float.
    h.keys("] ] t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|32 intel float"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|32 intel int"]);
    // No float is 24 bits wide: it takes the next width that one can be, and the
    // integer gets its 24 bits back, also by way of the flag.
    h.keys("[ t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|32 intel float"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|24 intel int"]);
    h.keys("t t");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|1 intel bit"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|32 intel float"]);

    // - and + go through the widths a float can have, [ and ] through those that are whole bytes.
    h.keys("K");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|32 intel float"]);
    h.keys("+");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|64 intel float"]);
    h.keys("+");
    assert!(h.status().contains("64 bits is as wide as a signal gets"), "{}", h.status());
    h.keys("[");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|32 intel float"]);
    for width in [16, 14, 12, 10, 8] {
        h.keys("-");
        assert_eq!(signals(&h, BRAKE), [format!("Signal 0|{width} intel float")]);
    }
    h.keys("-");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|8 intel float"]);
    assert!(h.status().contains("8 bits is as narrow as a float gets"), "{}", h.status());
    h.keys("+");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|10 intel float"]);
    for width in [16, 32, 64] {
        h.keys("]");
        assert_eq!(signals(&h, BRAKE), [format!("Signal 0|{width} intel float")]);
    }
    for width in [32, 16, 8] {
        h.keys("[");
        assert_eq!(signals(&h, BRAKE), [format!("Signal 0|{width} intel float")]);
    }
    h.keys("[");
    assert!(h.status().contains("8 bits is as narrow as a float gets"), "{}", h.status());
    h.keys("] ] J J J J");
    assert_eq!(signals(&h, BRAKE), ["Signal 32|32 intel float"]);
    h.keys("]");
    assert_eq!(signals(&h, BRAKE), ["Signal 32|32 intel float"]);
    assert!(h.status().contains("past the end"), "{}", h.status());
    // A float that became a flag is the same float again afterwards.
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 32|1 intel bit"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 32|32 intel float"]);

    // The last byte of the payload can be a float as well.
    h.keys("T [ [ [ J J J");
    assert_eq!(signals(&h, BRAKE), ["Signal 56|8 intel int"]);
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 56|8 intel float"]);
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 56|8 intel int"]);
    // Twenty bits up to the end would need 32 as a float, and there is no room: the cycle skips it.
    h.keys("K L L L L ] + + + +");
    assert_eq!(signals(&h, BRAKE), ["Signal 44|20 intel int"]);
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 44|1 intel bit"]);
    assert!(h.status().contains("Type: bit"), "{}", h.status());
    h.keys("T");
    assert_eq!(signals(&h, BRAKE), ["Signal 44|20 intel int"]);

    // Motorola: the most significant bit is what stays in place.
    h.keys("- - - - [ H H H H K K K K K T o");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|8 motorola uint"]);
    h.keys("] t t");
    assert_eq!(signals(&h, BRAKE), ["Signal 16|16 motorola float"]);
    assert!(
        detail(&mut h).contains("start 15 · 16 bits · Motorola · float · 5-bit exponent · scale 1"),
        "{}",
        detail(&mut h)
    );
    h.keys("]");
    assert_eq!(signals(&h, BRAKE), ["Signal 32|32 motorola float"]);
    assert!(detail(&mut h).contains("start 15 · 32 bits · Motorola · float · scale 1"), "{}", detail(&mut h));
    h.keys("t");
    assert_eq!(signals(&h, BRAKE), ["Signal 15|1 motorola bit"]);
}

#[test]
fn flags_get_a_waterfall() {
    let mut h = brake_signals();
    assert_eq!(h.app.graph_kind(), GraphKind::Line);
    // Byte 0 as eight flags, in one key.
    h.keys("b");
    assert!(h.status().contains("Split into 8 flags"), "{}", h.status());
    let names: Vec<String> = signals(&h, BRAKE);
    assert_eq!(names.len(), 8);
    assert_eq!((names[0].as_str(), names[7].as_str()), ("B0_7 7|1 intel bit", "B0_0 0|1 intel bit"));
    // Mostly flags now: the graph is a waterfall without being asked.
    assert_eq!(h.app.graph_kind(), GraphKind::Waterfall);
    assert!(title(&mut h).contains("Waterfall (auto) · 8 signals + 3 bytes without one"), "{}", title(&mut h));
    // The pedal switch: clear, set from 1.5 s to 4 s, clear again.
    let pressed = lane(&mut h, "B0_0");
    let set = pressed.chars().filter(|c| *c == '█').count();
    assert!((34..=42).contains(&set), "half of 77 columns: {set}\n{pressed}");
    assert!(pressed.starts_with("▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁") && pressed.ends_with("▁▁▁▁▁▁▁▁▁▁▁▁"), "{pressed}");
    assert_eq!(pressed.trim_matches('▁').trim_matches('▒').trim_matches('█'), "", "one stretch: {pressed}");
    assert_eq!(lane(&mut h, "B0_7"), "▁".repeat(77), "a flag that is never set");
    // Other bytes ride along as bars.
    let counter = lane(&mut h, "byte 3");
    assert!(counter.starts_with('▁') && counter.ends_with('█'), "{counter}");
    h.app.engine.seek(3_000_000);
    assert!(row_line(&mut h, "B0_0").chars().take(GRAPH.start).collect::<String>().trim_end().ends_with(" 1"));

    // g goes round the graphs; a choice is kept for the message it was made for.
    h.keys("g");
    assert!(h.status().contains("Graph: line"), "{}", h.status());
    assert!(title(&mut h).contains("┏ Line · 8 signals"), "{}", title(&mut h));
    h.keys("g");
    assert!(title(&mut h).contains("┏ Histogram · 8 signals"), "{}", title(&mut h));
    h.keys("1 home up 3");
    assert_eq!(h.app.sel_key, Some(ENGINE));
    assert!(title(&mut h).contains("Line (auto)"), "{}", title(&mut h));
    h.keys("1 down 3");
    assert_eq!(h.app.graph_kind(), GraphKind::Histogram);
    h.keys("g");
    assert!(title(&mut h).contains("┏ Waterfall · 8 signals"), "chosen, so not marked automatic: {}", title(&mut h));
    // The command line says it in words.
    h.command("graph line");
    assert_eq!(h.app.graph_kind(), GraphKind::Line);
    h.command("graph auto");
    assert!(h.status().contains("Graph: waterfall (automatic)"), "{}", h.status());
    assert!(title(&mut h).contains("Waterfall (auto)"), "{}", title(&mut h));
    h.command("graph pie");
    assert!(h.status().contains("usage: :graph line|histogram|waterfall|auto"), "{}", h.status());

    // Signals that are not flags tip the balance back once they are the majority.
    for flag in (0..8).rev() {
        select(&mut h, SigRow::Signal(flag));
        h.keys("x");
    }
    assert!(signals(&h, BRAKE).is_empty());
    h.keys("a");
    assert!(title(&mut h).contains("Line (auto) · 1 signal + 3 bytes"), "{}", title(&mut h));
    h.keys("down - - - - - - -");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|8 intel uint", "Signal_2 8|1 intel bit"]);
    assert!(title(&mut h).contains("Line (auto)"), "half and half is not mostly flags: {}", title(&mut h));
    h.keys("a");
    assert!(title(&mut h).contains("Waterfall (auto) · 3 signals"), "{}", title(&mut h));

    // Splitting a named signal numbers its flags by significance.
    let mut h = brake_signals();
    h.keys("down n ctrl-u").text("Pedal").keys("enter - - - - o b");
    // Narrowed to its low nibble, which reads the same in either byte order.
    assert_eq!(
        signals(&h, BRAKE),
        [
            "Pedal_3 11|1 motorola bit",
            "Pedal_2 10|1 motorola bit",
            "Pedal_1 9|1 motorola bit",
            "Pedal_0 8|1 motorola bit"
        ]
    );
    h.keys("b");
    assert!(h.status().contains("One bit cannot be split"), "{}", h.status());
    h.keys("u");
    assert_eq!(signals(&h, BRAKE), ["Pedal 8|4 motorola uint"]);
}

#[test]
fn adding_copying_and_deleting() {
    let mut h = brake_signals();
    // a on a byte makes it a signal; a on a signal adds the next one like it.
    h.keys("a");
    assert!(h.status().contains("Byte 0 is a signal now"), "{}", h.status());
    h.keys("s").text("0.5").keys("enter a");
    assert!(h.status().contains("Added Signal_2"), "{}", h.status());
    h.keys("a");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|8 intel uint", "Signal_2 8|8 intel uint", "Signal_3 16|8 intel uint"]);
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!((m.signals[1].factor, m.signals[2].factor), (0.5, 0.5), "the scale comes along");
    assert_eq!(h.app.signals.cursor, 2, "the cursor is on what was added");
    // The next one skips what is taken.
    h.keys("up up a");
    assert_eq!(signals(&h, BRAKE)[3], "Signal_4 24|8 intel uint");

    // c copies in place, as another reading of the same bits that is kept out of exports.
    h.keys("c");
    assert_eq!(signals(&h, BRAKE)[4], "Signal_5 24|8 intel uint");
    assert!(!h.app.project.annotation(BRAKE).unwrap().signals[4].export);
    assert!(detail(&mut h).starts_with("Signal_5 ") && detail(&mut h).ends_with("not exported"), "{}", detail(&mut h));
    h.keys("t");
    assert_eq!(signals(&h, BRAKE)[3..], ["Signal_4 24|8 intel uint", "Signal_5 24|8 intel int"]);
    // Both exported: they clash, and the view says so on both.
    h.keys("e");
    assert!(h.status().contains("Exported"), "{}", h.status());
    assert!(detail(&mut h).ends_with("overlaps Signal_4"), "{}", detail(&mut h));
    assert!(row_line(&mut h, "Signal_4").starts_with("┃ !") && row_line(&mut h, "Signal_5").starts_with("┃▸!"));
    h.keys("e");
    assert!(!row_line(&mut h, "Signal_4").contains('!'));

    // x deletes; undo brings back.
    h.keys("x");
    assert!(h.status().contains("Deleted Signal_5"), "{}", h.status());
    assert_eq!(signals(&h, BRAKE).len(), 4);
    h.keys("u");
    assert_eq!(signals(&h, BRAKE).len(), 5);
    h.keys("delete");
    assert_eq!(signals(&h, BRAKE).len(), 4);
    assert!(detail(&mut h).starts_with("byte 7") || detail(&mut h).starts_with("Signal"), "{}", detail(&mut h));

    // No room after the last byte.
    select(&mut h, SigRow::Byte(7));
    h.keys("a a");
    assert!(h.status().contains("No free bits after"), "{}", h.status());
    h.keys("c");
    assert!(h.status().contains("copy to experiment with"), "{}", h.status());

    // r hides the bytes without a signal.
    let before = h.app.signal_rows().len();
    h.keys("r");
    assert!(h.app.signal_rows().len() < before || before == signals(&h, BRAKE).len());
    assert!(!title(&mut h).contains("without one"), "{}", title(&mut h));
    h.keys("r");
    assert_eq!(h.app.signal_rows().len(), before);

    // A message whose payload never changes has nothing to suggest, but a adds a signal anyway.
    let mut h = Harness::with(120, 34, &["brake.log"]);
    h.app.sel_key = Some(STATIC);
    h.keys("3");
    assert!(h.screen().contains("no byte of the payload changes"), "{}", h.screen());
    h.keys("t");
    assert!(h.status().contains("No signal here yet: a adds one"), "{}", h.status());
    h.keys("a a a a");
    assert_eq!(signals(&h, STATIC).len(), 4);
    h.keys("a");
    assert!(h.status().contains("No free bits after"), "{}", h.status());
    let s = h.screen();
    assert_eq!(s.lines().filter(|l| l.contains(&"⠒".repeat(77))).count(), 4, "four flat lines\n{s}");
}

#[test]
fn graphs_follow_the_playhead_and_zoom() {
    let mut h = brake_signals();
    h.keys("b");
    // The marker under the lanes stands at the playhead.
    let marker = |h: &mut Harness| {
        let s = h.screen();
        let line = s.lines().find(|l| l.contains('▲')).unwrap_or_else(|| panic!("no marker\n{s}")).to_string();
        line.chars().position(|c| c == '▲').unwrap()
    };
    assert_eq!(marker(&mut h), GRAPH.start);
    h.app.engine.seek(2_499_000);
    assert_eq!(marker(&mut h), GRAPH.start + 38, "the middle of 77 columns");
    h.keys("end");
    assert_eq!(marker(&mut h), GRAPH.end - 1);
    // Seeking and stepping work as in Playback.
    h.keys("home right");
    assert_eq!(h.app.engine.playhead_us(), 1_000_000);
    h.keys("left .");
    assert!(h.app.engine.playhead_us() > 0);
    h.keys("backspace >");
    let first = h.app.engine.playhead_us();
    assert!(first > 0 && first < 40_000, "the first frame of this message: {first}");
    h.keys("space");
    assert!(h.app.is_playing());
    h.keys("space");

    // Zooming halves the stretch of time around the playhead.
    h.app.engine.seek(2_500_000);
    let whole = lane(&mut h, "B0_0");
    h.keys("z");
    assert!(h.status().contains("Zoom x2"), "{}", h.status());
    // 2.5 s around the playhead, to the column.
    let t = title(&mut h);
    assert!(t.contains(" 00:01.2") && t.contains(" – 00:03.7") && t.ends_with("· x2 ┓"), "{t}");
    let zoomed = lane(&mut h, "B0_0");
    assert_ne!(whole, zoomed);
    assert!(
        zoomed.starts_with('▁') && zoomed.ends_with('█'),
        "the press at 1.5 s is in view, the release is not: {zoomed}"
    );
    assert!(h.screen().contains("125 frames"), "{}", h.screen());
    // The window goes with the playhead.
    h.app.engine.seek(4_500_000);
    assert!(title(&mut h).contains("– 00:04.998 · x2"), "{}", title(&mut h));
    assert!(lane(&mut h, "B0_0").ends_with('▁'));
    h.keys("z z z z z");
    assert_eq!(h.app.signals.zoom, 6);
    h.keys("z");
    assert!(h.status().contains("as close as the graph zooms"), "{}", h.status());
    h.keys("Z");
    assert_eq!(h.app.signals.zoom, 5);
    h.keys("esc");
    assert_eq!(h.app.signals.zoom, 0);
    assert!(!title(&mut h).contains(" x"), "{}", title(&mut h));
    h.keys("Z");
    assert!(h.status().contains("already shows the whole capture"), "{}", h.status());

    // The line graph: the same switch as a square wave, with its range beside it.
    h.keys("g");
    let s = h.screen();
    let braille = |l: &str| l.chars().filter(|c| ('\u{2801}'..='\u{28FF}').contains(c)).count();
    assert!(s.lines().filter(|l| braille(l) > 20).count() >= 6, "{s}");
    select(&mut h, SigRow::Signal(7));
    let s = h.screen();
    let wave = s.lines().skip_while(|l| !l.starts_with("┃▸ B0_0")).take(3).collect::<Vec<_>>().join("\n");
    assert!(wave.contains('⡏') && wave.contains('⢹') && wave.contains("⣀⣀⣀"), "up, along the top, down\n{wave}");
    // The histogram counts values instead: two bars for a flag, and where the current value falls.
    h.keys("g");
    let s = h.screen();
    assert!(s.contains("250 values"), "{s}");
    let axis = s.lines().find(|l| l.contains("250 values")).unwrap();
    assert!(axis.contains("0 ─") && axis.contains("─ 1") && axis.contains('▲'), "{axis}");
    assert!(!s.contains("x2") && s.contains("● brake"), "{s}");

    // Mouse: a click on a lane selects its row, a click in a graph over time seeks.
    h.keys("g");
    h.screen();
    let (plot, start, end) = h.app.layout.plot.expect("a graph over time");
    let duration = h.app.capture(0).unwrap().duration_us;
    assert_eq!((plot.x as usize, plot.width as usize, start, end), (GRAPH.start, GRAPH.len(), 0, duration));
    let lanes = h.app.layout.lanes.clone();
    assert_eq!(lanes.len(), 11);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), 5, lanes[2].0.y);
    assert_eq!(h.app.signals.cursor, 2);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), plot.x + 38, lanes[4].0.y);
    assert_eq!(h.app.signals.cursor, 4);
    let at = h.app.engine.playhead_us();
    assert!((2_450_000..2_550_000).contains(&at), "{at}");
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), plot.x, lanes[4].0.y);
    assert!(h.app.engine.playhead_us() < 70_000);
    mouse(&mut h, MouseEventKind::ScrollDown, 5, lanes[0].0.y);
    assert_eq!(h.app.signals.cursor, 7);
    // The transport bar and the tabs answer as in Playback.
    let bar = h.app.layout.scrubber;
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), bar.x + bar.width - 1, bar.y);
    assert_eq!(h.app.engine.playhead_us(), duration);
    let tab = |h: &Harness, view: View| h.app.layout.tabs.iter().find(|(_, v)| *v == view).expect("a tab").0;
    let playback = tab(&h, View::Playback);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), playback.x + 1, playback.y);
    assert_eq!(h.app.view, View::Playback);
    h.screen();
    let tab = tab(&h, View::Signals);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), tab.x + 1, tab.y);
    assert_eq!(h.app.view, View::Signals);
}

#[test]
fn prompts_check_what_is_typed() {
    let mut h = brake_signals();
    h.keys("down s").text("0").keys("enter");
    assert!(h.screen().contains("the scale is a number other than 0"), "{}", h.screen());
    assert!(h.app.project.annotation(BRAKE).is_none(), "nothing was made of the byte");
    h.keys("ctrl-u").text("1/256").keys("enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].factor, 0.00390625);
    // The prompt shows the number exactly, so Enter on it changes nothing.
    h.keys("s");
    let Some(Popup::Prompt(p)) = h.app.popups.last() else { panic!("no prompt") };
    assert_eq!(p.input.value(), "0.00390625");
    h.keys("enter u");
    assert!(h.app.project.annotation(BRAKE).is_none(), "one undo step in all");
    h.keys("ctrl-r s ctrl-u enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].factor, 1.0, "empty means none");

    h.keys("O").text("warm").keys("enter");
    assert!(h.screen().contains("the offset is a number such as -40"), "{}", h.screen());
    h.keys("ctrl-u").text("-40").keys("enter U").text("  deg  C ").keys("enter");
    let sig = h.app.project.annotation(BRAKE).unwrap().signals[0].clone();
    assert_eq!((sig.offset, sig.unit.as_deref()), (-40.0, Some("deg C")));
    h.keys("U ctrl-u enter O ctrl-u enter");
    let sig = h.app.project.annotation(BRAKE).unwrap().signals[0].clone();
    assert_eq!((sig.offset, sig.unit), (0.0, None));

    // Names are DBC identifiers, unique within the message; a fix is offered.
    h.keys("n ctrl-u").text("2 fast").keys("enter");
    assert!(h.screen().contains("cannot start with a digit"), "{}", h.screen());
    h.keys("enter");
    assert_eq!(signals(&h, BRAKE), ["_2_fast 8|8 intel uint"]);
    h.keys("up a n ctrl-u").text("_2_fast").keys("enter");
    assert!(h.screen().contains("already has a signal named `_2_fast`"), "{}", h.screen());
    // Esc leaves everything alone, also a byte that is not a signal yet.
    h.keys("esc");
    assert_eq!(signals(&h, BRAKE), ["_2_fast 8|8 intel uint", "Signal 0|8 intel uint"]);
    select(&mut h, SigRow::Byte(3));
    h.keys("U").text("x").keys("esc");
    assert_eq!(signals(&h, BRAKE).len(), 2);

    // The full editor and the description are a key away, for signals and for bytes.
    select(&mut h, SigRow::Signal(0));
    h.keys("enter");
    assert!(h.screen().contains("Edit signal · 0x1A0"), "{}", h.screen());
    h.keys("esc d");
    assert!(h.screen().contains("Describe signal _2_fast"), "{}", h.screen());
    h.text("pedal?").keys("ctrl-s");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].description.as_deref(), Some("pedal?"));
    select(&mut h, SigRow::Byte(3));
    h.keys("S");
    let s = h.screen();
    assert!(s.contains("New signal · 0x1A0"), "{s}");
    let start = s.lines().find(|l| l.contains("Start bit")).unwrap();
    assert!(start.contains(" 24 "), "byte 3: {start}");
    h.keys("esc B");
    assert!(h.screen().contains("Bits"), "{}", h.screen());
    h.keys("esc");
    assert!(h.app.popups.is_empty());
}

#[test]
fn floats_decode_and_plot() {
    // A message carrying an IEEE 754 single that climbs by 0.5, then one frame that is not a number.
    let mut lines: Vec<String> = (0..50u32)
        .map(|i| {
            let bytes = (i as f32 * 0.5).to_le_bytes();
            format!(
                "(1700000000.{:06}) can0 200#{:02X}{:02X}{:02X}{:02X}",
                i * 20_000,
                bytes[0],
                bytes[1],
                bytes[2],
                bytes[3]
            )
        })
        .collect();
    lines.push("(1700000001.000000) can0 200#0000C07F".to_string());
    let log = Log::new("float", &lines);
    let key = MessageKey::standard(0x200);
    let mut h = log.open(120, 34);
    h.app.sel_key = Some(key);
    h.keys("3");
    assert!(h.screen().contains("0x200 · 4 bytes"), "{}", h.screen());
    // The two high bytes change; as bytes they mean little.
    assert_eq!(h.app.signal_rows().len(), 2);
    // Byte 2, moved to the start of the payload and read as a float: of that byte, then of all four.
    h.keys("K K t t");
    assert_eq!(signals(&h, key), ["Signal 0|8 intel float"]);
    h.keys("] ]");
    assert_eq!(signals(&h, key), ["Signal 0|32 intel float"]);
    h.app.engine.seek(980_000);
    assert!(
        detail(&mut h).contains("32 bits · Intel · float") && detail(&mut h).ends_with("= 24.5"),
        "{}",
        detail(&mut h)
    );
    // The lane climbs from 0 to 24.5, and says so beside it.
    let s = h.screen();
    let top = s.lines().find(|l| l.contains(" Signal ")).unwrap();
    assert!(top.contains(" 24.5 "), "{top}");
    assert!(s.contains("51 frames · 1 not numbers"), "{s}");
    h.keys("end");
    assert!(detail(&mut h).ends_with("= NaN"), "{}", detail(&mut h));
    // Read as an integer, the same 32 bits are something else entirely.
    h.keys("T");
    assert_eq!(signals(&h, key), ["Signal 0|32 intel int"]);
    assert!(detail(&mut h).ends_with("= 2143289344"), "{}", detail(&mut h));
    h.keys("t ]");
    assert!(h.status().contains("past the end of the 4-byte payload"), "{}", h.status());
    // The histogram of a float spreads over its range.
    h.keys("g");
    let s = h.screen();
    assert!(s.contains("50 values · 1 not numbers"), "{s}");
    let axis = s.lines().find(|l| l.contains("50 values")).unwrap();
    assert!(axis.contains("0 ─") && axis.contains("─ 24.5"), "{axis}");

    // The project keeps the type, and the DBC export declares it.
    let file = log.0.join("f.cantilever.toml");
    h.command(&format!("w {}", file.display()));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("float = true") && !text.contains("signed"), "{text}");
    let mut again = Harness::new(120, 34);
    again.app.open_project(&file).unwrap();
    again.app.wait_for_loads();
    assert!(again.app.project.annotation(key).unwrap().signals[0].float);
    let dbc = log.0.join("f.dbc");
    again.command(&format!("export dbc {}", dbc.display()));
    let text = std::fs::read_to_string(&dbc).unwrap();
    assert!(text.contains("SG_ Signal : 0|32@1- (1,0)") && text.contains("SIG_VALTYPE_ 512 Signal : 1;"), "{text}");
    // The signal editor has the type as well, and insists on a width that is a float's.
    again.app.sel_key = Some(key);
    again.keys("3 enter");
    let s = again.screen();
    assert!(s.contains("Type") && s.contains("float"), "{s}");
    again.keys("down down ctrl-u").text("20").keys("enter");
    assert!(again.screen().contains("a float is 8, 10, 12, 14, 16, 32 or 64 bits long"), "{}", again.screen());
    again.keys("esc 1");
    again.app.sel_key = Some(key);
    again.keys("enter");
    assert!(again.screen().contains("0|32@1- float"), "the Inspector names the type\n{}", again.screen());
}

/// The half-precision bit pattern of a number that half precision holds exactly.
fn half_bits(v: f32) -> u16 {
    if v == 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let (sign, exponent, fraction) = (bits >> 31, (bits >> 23 & 0xFF) as i32 - 127, bits & 0x7F_FFFF);
    assert!((-14..=15).contains(&exponent) && fraction & 0x1FFF == 0, "{v} is no half-precision number");
    (sign << 15 | ((exponent + 15) as u32) << 10 | fraction >> 13) as u16
}

#[test]
fn short_floats_and_their_exponents() {
    assert_eq!([half_bits(1.0), half_bits(-2.0), half_bits(3.25), half_bits(0.25)], [0x3C00, 0xC000, 0x4280, 0x3400]);
    // A number that climbs by a quarter, as a half-precision float in bytes 0-1 and cut
    // to its leading 12 bits in bytes 2-3, whose top four bits are something else.
    let lines: Vec<String> = (0..40u32)
        .map(|i| {
            let half = half_bits(i as f32 * 0.25);
            let short = half >> 4 | 0xA000;
            format!("(1700000000.{:06}) can0 300#{:04X}{:04X}", i * 20_000, half.swap_bytes(), short.swap_bytes())
        })
        .collect();
    let log = Log::new("short-float", &lines);
    let key = MessageKey::standard(0x300);
    let mut h = log.open(120, 34);
    h.app.sel_key = Some(key);
    h.keys("3");
    assert!(h.screen().contains("0x300 · 4 bytes"), "{}", h.screen());
    let exponent = |h: &Harness, i: usize| h.app.project.annotation(key).unwrap().signals[i].exponent_bits;

    // Bytes 0-1 as they are: half precision, which the line under the payload spells out.
    h.keys("] t t");
    assert_eq!(signals(&h, key), ["Signal 0|16 intel float"]);
    h.app.engine.seek(260_000);
    assert_eq!(
        detail(&mut h),
        "Signal · start 0 · 16 bits · Intel · float · 5-bit exponent · scale 1 · offset 0 · unit — · = 3.25"
    );
    // The lane climbs to 9.75.
    let s = h.screen();
    assert!(s.lines().any(|l| l.contains(" Signal ") && l.contains(" 9.75 ")), "{s}");
    // f gives the exponent a bit of the fraction: 0x4280 is then 1.25 * 2^2.
    h.keys("f");
    assert_eq!(h.status(), "Float: 6-bit exponent, 9-bit fraction");
    assert_eq!(exponent(&h, 0), Some(6));
    assert!(detail(&mut h).contains("float · 6-bit exponent") && detail(&mut h).ends_with("= 5"), "{}", detail(&mut h));
    // F gives it back, and the usual split needs no saying in the project.
    h.keys("F");
    assert_eq!(h.status(), "Float: 5-bit exponent, 10-bit fraction (IEEE half precision)");
    assert_eq!(exponent(&h, 0), None);
    assert!(detail(&mut h).ends_with("= 3.25"), "{}", detail(&mut h));
    // Two bits are the least an exponent can have, eleven the most.
    h.keys("F F F");
    assert_eq!((exponent(&h, 0), h.status().as_str()), (Some(2), "Float: 2-bit exponent, 13-bit fraction"));
    h.keys("F");
    assert_eq!(h.status(), "the exponent of a 16-bit float has 2 to 11 bits");
    assert_eq!(exponent(&h, 0), Some(2));
    for _ in 0..9 {
        h.keys("f");
    }
    assert_eq!((exponent(&h, 0), h.status().as_str()), (Some(11), "Float: 11-bit exponent, 4-bit fraction"));
    h.keys("f");
    assert_eq!(h.status(), "the exponent of a 16-bit float has 2 to 11 bits");
    // A narrower float has less room for one, and keeps what fits.
    h.keys("-");
    assert_eq!((signals(&h, key)[0].as_str(), exponent(&h, 0)), ("Signal 0|14 intel float", Some(11)));
    h.keys("-");
    assert_eq!((signals(&h, key)[0].as_str(), exponent(&h, 0)), ("Signal 0|12 intel float", Some(10)));
    h.keys("- -");
    assert_eq!((signals(&h, key)[0].as_str(), exponent(&h, 0)), ("Signal 0|8 intel float", Some(6)));
    assert!(detail(&mut h).contains("8 bits · Intel · float · 6-bit exponent"), "{}", detail(&mut h));
    // Every step was one edit (3 + 9 exponents, 4 widths): undone, the half-precision float is back.
    for _ in 0..15 {
        h.keys("u");
    }
    assert_eq!((signals(&h, key)[0].as_str(), exponent(&h, 0)), ("Signal 0|16 intel float", Some(4)));
    h.keys("u");
    assert_eq!((signals(&h, key)[0].as_str(), exponent(&h, 0)), ("Signal 0|16 intel float", None));
    h.app.engine.seek(260_000);
    assert!(detail(&mut h).ends_with("= 3.25"), "{}", detail(&mut h));

    // The low 12 bits of bytes 2-3 hold the same number with four fraction bits fewer.
    select(&mut h, SigRow::Byte(2));
    h.keys("+ + + + t t");
    let short = signals(&h, key)[1].clone();
    assert!(short.ends_with(" 16|12 intel float"), "{short}");
    assert!(
        detail(&mut h).contains("start 16 · 12 bits · Intel · float · 5-bit exponent")
            && detail(&mut h).ends_with("= 3.25"),
        "{}",
        detail(&mut h)
    );
    // Both lanes climb to 9.75.
    let s = h.screen();
    assert_eq!(s.lines().filter(|l| l.starts_with('┃') && l.contains(" 9.75 ")).count(), 2, "{s}");
    // With another exponent the same bits are another number; the project keeps the choice.
    h.keys("F");
    assert_eq!((exponent(&h, 1), h.status().as_str()), (Some(4), "Float: 4-bit exponent, 7-bit fraction"));
    assert!(detail(&mut h).ends_with("= 2.625"), "0x428 is then 1.3125 * 2^1: {}", detail(&mut h));
    let file = log.0.join("short.cantilever.toml");
    h.command(&format!("w {}", file.display()));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("length = 12\nfloat = true\nexponent_bits = 4\n"), "{text}");
    assert_eq!((text.matches("float = true").count(), text.matches("exponent_bits").count()), (2, 1), "{text}");
    let mut again = Harness::new(120, 34);
    again.app.open_project(&file).unwrap();
    again.app.wait_for_loads();
    let reopened = &again.app.project.annotation(key).unwrap().signals;
    assert_eq!(
        reopened.iter().map(|s| (s.length, s.float, s.exponent_bits)).collect::<Vec<_>>(),
        [(16, true, None), (12, true, Some(4))]
    );

    // A DBC file has no such floats: the export says so and leaves them out.
    let dbc = log.0.join("short.dbc");
    again.command(&format!("export dbc {}", dbc.display()));
    let s = again.screen();
    assert!(s.contains("Export warnings") && s.contains("1 messages, 0"), "{s}");
    for name in ["Signal", "Signal_2"] {
        assert!(s.contains(&format!("warning: 0x300 {name}: DBC files have floats of 32 and 64 bits only")), "{s}");
    }
    again.keys("w");
    let written = std::fs::read_to_string(&dbc).unwrap();
    assert!(written.contains("\nBO_ 768 "), "{written}");
    // The message is there without them (the header names both keywords, so look at whole lines).
    assert!(written.lines().all(|l| !l.starts_with(" SG_ ") && !l.starts_with("SIG_VALTYPE_ ")), "{written}");

    // The Inspector marks the exponent that is not the usual one, and the editor has a field for it.
    again.app.sel_key = Some(key);
    again.keys("enter");
    let s = again.screen();
    assert!(s.contains("0|16@1- float ") && s.contains("16|12@1- float e4"), "{s}");
    again.keys("3 down enter");
    let s = again.screen();
    let field = s.lines().find(|l| l.contains("Float exponent")).unwrap_or_else(|| panic!("no exponent field\n{s}"));
    assert!(field.contains("Float exponent    4 "), "{field}");
    again.keys("down down down down down ctrl-u").text("11").keys("enter");
    assert!(again.screen().contains("the exponent of a 12-bit float has 2 to 10 bits"), "{}", again.screen());
    again.keys("ctrl-u").text("6").keys("enter");
    assert!(again.app.popups.is_empty(), "{}", again.screen());
    assert_eq!(again.app.project.annotation(key).unwrap().signals[1].exponent_bits, Some(6));
    assert!(detail(&mut again).contains("12 bits · Intel · float · 6-bit exponent"), "{}", detail(&mut again));
}

#[test]
fn an_exponent_is_a_short_floats_to_choose() {
    let mut h = brake_signals();
    // A byte that is not a signal yet stays one: only a float has an exponent.
    h.keys("down f");
    assert_eq!(h.status(), "only a float has an exponent to change: t changes the type");
    assert!(signals(&h, BRAKE).is_empty());
    h.keys("t F");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|8 intel int"]);
    assert_eq!(h.status(), "only a float has an exponent to change: t changes the type");
    // Single and double precision are what they are.
    h.keys("] ] ] t f");
    assert_eq!(signals(&h, BRAKE), ["Signal 8|32 intel float"]);
    assert_eq!(h.status(), "a 32-bit float is IEEE single precision: its exponent always has 8 bits");
    h.keys("K + F");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|64 intel float"]);
    assert_eq!(h.status(), "a 64-bit float is IEEE double precision: its exponent always has 11 bits");
    // Twelve bits with a 4-bit exponent; the next signal added after it is read the same way.
    h.keys("- - - - F a");
    assert_eq!(signals(&h, BRAKE), ["Signal 0|12 intel float", "Signal_2 12|12 intel float"]);
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.signals.iter().map(|s| s.exponent_bits).collect::<Vec<_>>(), [Some(4), Some(4)]);
    // As an integer it has no exponent, and as a float again the usual one.
    h.keys("T");
    assert_eq!(signals(&h, BRAKE)[1], "Signal_2 12|12 intel int");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[1].exponent_bits, None);
    h.keys("t");
    assert_eq!(signals(&h, BRAKE)[1], "Signal_2 12|12 intel float");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[1].exponent_bits, None);
    assert!(detail(&mut h).contains("12 bits · Intel · float · 5-bit exponent"), "{}", detail(&mut h));

    // A float of a width no float has, as only a file written by hand can hold: it reads
    // as nothing, says what it needs, and - or + give it a width that a float does have.
    let mut h = brake_signals();
    let mut odd = SignalAnnotation::new("Odd", 0, 20, ByteOrder::Intel);
    odd.float = true;
    h.app.project.messages.insert(BRAKE, MessageAnnotation { signals: vec![odd], ..Default::default() });
    h.keys("3");
    assert!(detail(&mut h).contains("20 bits · Intel · float · scale 1") && detail(&mut h).ends_with("= —"));
    h.keys("f");
    assert_eq!(h.status(), "a float is 8, 10, 12, 14, 16, 32 or 64 bits wide: - and + change the width");
    h.keys("-");
    assert_eq!(signals(&h, BRAKE)[0], "Odd 0|16 intel float");
    h.keys("u +");
    assert_eq!(signals(&h, BRAKE)[0], "Odd 0|32 intel float");
    assert!(!detail(&mut h).ends_with("= —"), "{}", detail(&mut h));
}

#[test]
fn long_payloads_other_captures_and_no_capture_at_all() {
    // A 64-byte CAN FD message in which byte 40 counts.
    let lines: Vec<String> = (0..30u32)
        .map(|i| {
            let mut data = [0u8; 64];
            data[40] = i as u8;
            let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
            format!("(1700000000.{:06}) can0 300##1{hex}", i * 10_000)
        })
        .collect();
    let log = Log::new("fd", &lines);
    let key = MessageKey::standard(0x300).with_fd(true);
    let mut h = log.open(100, 30);
    h.app.sel_key = Some(key);
    h.keys("3");
    let s = h.screen();
    assert!(s.contains("64 bytes"), "{s}");
    // The payload scrolls to the byte under the cursor.
    let bytes = s.lines().nth(3).unwrap();
    assert!(bytes.contains(" 40 ") && !bytes.contains(" 0  00"), "{bytes}");
    let bits = s.lines().nth(4).unwrap();
    assert!(bits.contains('‹') && bits.contains('›'), "{bits}");
    h.keys("] J J J");
    assert_eq!(signals(&h, key), ["Signal 344|16 intel uint"]);
    assert!(h.screen().lines().nth(3).unwrap().contains(" 43 "), "{}", h.screen());
    for _ in 0..30 {
        h.keys("J");
    }
    assert_eq!(signals(&h, key), ["Signal 496|16 intel uint"], "stops at the last two bytes");

    // { and } go through the captures that have the message.
    let mut h = brake_signals();
    assert_eq!(header(&mut h), "Capture: ● brake ▾ 1 of 2 with this message ({ } switch)");
    h.keys("}");
    assert!(h.status().contains("Capture: idle"), "{}", h.status());
    assert_eq!(header(&mut h), "Capture: ● idle ▾ 2 of 2 with this message ({ } switch)");
    let t = title(&mut h);
    assert!(t.contains("2 bytes without one"), "the pedal never moves there: {t}");
    h.keys("{");
    assert!(header(&mut h).starts_with("Capture: ● brake "));
    h.keys("1");
    h.app.sel_key = Some(LAMP);
    h.keys("3 }");
    assert!(h.status().contains("No other capture has this message"), "{}", h.status());

    // Annotated but in no capture: nothing to plot, everything to edit.
    let mut h = Harness::new(120, 34);
    let key = MessageKey::standard(0x555);
    let mut m = MessageAnnotation { name: Some("Ghost".into()), dlc: Some(4), ..Default::default() };
    m.signals.push(SignalAnnotation::new("Speed", 0, 16, ByteOrder::Intel));
    m.signals.push(SignalAnnotation::new("Flag", 16, 1, ByteOrder::Intel));
    h.app.project.messages.insert(key, m);
    h.app.sel_key = Some(key);
    h.keys("3");
    let s = h.screen();
    assert!(s.contains("0x555 Ghost · 4 bytes · not in a loaded capture"), "{s}");
    assert!(
        s.contains("not in any loaded capture: nothing to plot") && s.contains("Speed") && s.contains("Flag"),
        "{s}"
    );
    h.keys("] ]");
    assert_eq!(signals(&h, key)[0], "Speed 0|32 intel uint");
    h.keys("]");
    assert!(h.status().contains("past the end of the 4-byte payload"), "{}", h.status());
    h.keys("down t");
    assert_eq!(signals(&h, key)[1], "Flag 16|8 intel uint");
    h.keys("}");
    assert!(h.status().contains("not in any loaded capture"), "{}", h.status());
}

#[test]
fn the_cursor_and_the_playhead_are_marked() {
    use ratatui::style::Modifier;
    // The test theme has no colours: selections are reversed, the playhead column underlined.
    let mut h = brake_signals();
    h.keys("down a ]");
    h.app.engine.seek(2_499_000);
    h.screen();
    let buf = h.terminal.backend().buffer().clone();
    let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
    // The payload ribbon: the sixteen bits of the signal (bytes 1 and 2) stand out, their neighbours do not.
    let bits = |byte: u16| 8 + byte * 9..16 + byte * 9;
    assert!(bits(1).chain(bits(2)).all(|x| reversed(x, 4)), "the signal's bits");
    assert!(bits(0).chain(bits(3)).all(|x| !reversed(x, 4)), "other bytes");
    // The lane of the row under the cursor is marked beside the graph.
    let lanes = h.app.layout.lanes.clone();
    let (cursor, _) = lanes[h.app.signals.cursor];
    assert_eq!(buf[(cursor.x, cursor.y)].symbol(), "▸");
    assert!(reversed(cursor.x + 3, cursor.y) && !reversed(lanes[0].0.x + 3, lanes[0].0.y));
    // The playhead: a column through every lane, and a mark on the axis below.
    let x = (GRAPH.start + 38) as u16;
    for (lane, _) in &lanes {
        for y in lane.y..lane.bottom() {
            assert!(buf[(x, y)].modifier.contains(Modifier::UNDERLINED), "playhead at row {y}");
            assert!(!buf[(x + 1, y)].modifier.contains(Modifier::UNDERLINED));
        }
    }
    let (plot, ..) = h.app.layout.plot.expect("a graph over time");
    assert_eq!(buf[(x, plot.bottom() - 1)].symbol(), "▲");
    // The histogram has no playhead to draw.
    h.keys("g");
    h.screen();
    assert!(h.app.layout.plot.is_none());
    let buf = h.terminal.backend().buffer().clone();
    let lane = h.app.layout.lanes[0].0;
    assert!((lane.x..lane.right()).all(|x| !buf[(x, lane.y)].modifier.contains(Modifier::UNDERLINED)));
}

#[test]
fn every_size_draws() {
    for (w, hgt) in [(40, 10), (41, 12), (60, 14), (64, 17), (66, 18), (80, 24), (98, 30), (100, 30), (200, 60)] {
        let mut h = Harness::with(w, hgt, &["brake.log", "idle.log"]);
        h.app.sel_key = Some(BRAKE);
        h.keys("3");
        for keys in [
            "b", "g", "g", "g", "down", "]", "o", "t", "t", "z", "space", "c", "a", "pagedown", "pageup", "r", "r",
            "x", "u", "esc", "s", "esc", "?", "esc", "}", "end", "2", "3",
        ] {
            h.keys(keys).tick(40);
            let s = h.screen();
            assert!(s.lines().all(|l| l.chars().count() <= w as usize), "{w}x{hgt} after {keys}\n{s}");
        }
    }
    // Rows that do not fit scroll with the cursor.
    let mut h = Harness::with(100, 20, &["brake.log"]);
    h.app.sel_key = Some(BRAKE);
    h.keys("3 b g");
    assert_eq!(h.app.graph_kind(), GraphKind::Line);
    let s = h.screen();
    assert!(s.contains("rows 1-2 of 11"), "{s}");
    h.keys("pagedown");
    assert_eq!(h.app.signals.cursor, 2);
    select(&mut h, SigRow::Byte(7));
    assert!(h.screen().contains("rows 10-11 of 11"), "{}", h.screen());
}
