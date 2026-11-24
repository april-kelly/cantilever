//! Annotations: tags, names, descriptions, notes, signals, undo.

mod common;

use cantilever::app::Focus;
use cantilever_core::MessageKey;
use cantilever_core::project::{BitSpan, ByteOrder, Confidence};
use common::Harness;

const ENGINE: MessageKey = MessageKey::standard(0x0C9);
const BRAKE: MessageKey = MessageKey::standard(0x1A0);
const STATIC: MessageKey = MessageKey::standard(0x3E8);

fn brake_capture() -> Harness {
    let mut h = Harness::with(120, 40, &["brake.log", "idle.log"]);
    h.app.sel_key = Some(BRAKE);
    // The Inspector is where annotations are read back; it is hidden until asked for.
    // It opens with the keys: Esc gives them back to the table and leaves it pinned.
    h.keys("i esc");
    h
}

#[test]
fn tagging_creates_and_toggles_tags() {
    let mut h = brake_capture();
    h.keys("t");
    let s = h.screen();
    assert!(s.contains("Tag 0x1A0") && s.contains("Nothing here yet"), "{s}");
    h.text("brake").keys("enter");
    assert!(h.app.popups.is_empty());
    assert!(h.app.project.tag("brake").is_some());
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.contains("brake"));
    assert!(h.app.dirty);
    let s = h.screen();
    let row = s.lines().find(|l| l.contains(" 1A0 ")).unwrap();
    assert!(row.contains("brake"), "tag chip in the table: {row}");
    assert!(s.contains("tags: brake"), "and in the Inspector\n{s}");

    // Second tag via fuzzy search of existing ones plus a new one.
    h.keys("t").text("todo").keys("enter");
    h.keys("t");
    let s = h.screen();
    assert!(s.contains("[x] ● brake") && s.contains("[x] ● todo"), "{s}");
    // Typing narrows the list and says what Enter would do with the text.
    h.text("bra");
    let s = h.screen();
    assert!(!s.contains("● todo") && s.contains("Enter adds new tag `bra`"), "{s}");
    // Space toggles the highlighted tag; after that Enter just applies.
    h.keys("space enter");
    let tags: Vec<&str> = h.app.project.annotation(BRAKE).unwrap().tags.iter().map(String::as_str).collect();
    assert_eq!(tags, vec!["todo"]);
    // Escape cancels pending toggles.
    h.keys("t down space esc");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().tags.len(), 1);

    // Each apply is one undo step.
    h.keys("u");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().tags.len(), 2);
    h.keys("u u");
    assert!(h.app.project.annotation(BRAKE).is_none());
    assert!(h.app.project.tags.is_empty(), "undo also removes the tag definitions it created");
    h.keys("ctrl-r");
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.contains("brake"));
    assert!(h.status().contains("Redid: tag"), "{}", h.status());

    // Invalid tag names are refused with a reason.
    h.keys("t").text("two,parts").keys("enter");
    assert!(h.status().contains("cannot contain `,`"), "{}", h.status());
    assert_eq!(h.app.popups.len(), 1);
    h.keys("esc");
    h.command("tag engine");
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.contains("engine"));
    h.command("tag engine");
    assert!(!h.app.project.annotation(BRAKE).unwrap().tags.contains("engine"), ":tag toggles");
}

#[test]
fn marking_rows_tags_many_messages_at_once() {
    let mut h = brake_capture();
    h.app.sel_key = Some(ENGINE);
    h.keys("V V");
    assert_eq!(h.app.marked.len(), 2);
    let s = h.screen();
    assert_eq!(s.matches('✓').count(), 2, "{s}");
    assert!(s.contains("2 marked"), "{s}");
    h.keys("t");
    assert!(h.screen().contains("Tag 2 messages"));
    h.text("powertrain").keys("enter");
    assert!(h.app.project.annotation(ENGINE).unwrap().tags.contains("powertrain"));
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.contains("powertrain"));
    assert!(h.app.marked.is_empty(), "marks clear after the bulk action");
    // One undo removes the tag from both.
    h.keys("u");
    assert!(h.app.project.messages.is_empty());
    // Partial state is shown as [-] and left alone unless toggled.
    h.app.sel_key = Some(ENGINE);
    h.keys("t").text("a").keys("enter V V t");
    assert!(h.screen().contains("[-] ● a"), "{}", h.screen());
    h.keys("enter");
    assert!(h.app.project.annotation(ENGINE).unwrap().tags.contains("a"));
    assert!(h.app.project.annotation(BRAKE).is_none());
    // Esc clears marks.
    h.keys("V esc");
    assert!(h.app.marked.is_empty());
}

#[test]
fn naming_validates_identifiers() {
    let mut h = brake_capture();
    h.keys("n").text("BrakeStatus").keys("enter");
    assert_eq!(h.app.project.name(BRAKE), Some("BrakeStatus"));
    let s = h.screen();
    assert!(s.lines().any(|l| l.contains(" 1A0 ") && l.contains("BrakeStatus")), "{s}");
    assert!(s.contains("0x1A0 BrakeStatus"), "{s}");

    // Invalid characters: a sanitised suggestion is filled in and accepted with a second Enter.
    h.keys("n ctrl-u").text("brake status!").keys("enter");
    let s = h.screen();
    assert!(s.contains("is not a valid DBC identifier") && s.contains("brake_status"), "{s}");
    assert_eq!(h.app.project.name(BRAKE), Some("BrakeStatus"), "not applied yet");
    h.keys("enter");
    assert_eq!(h.app.project.name(BRAKE), Some("brake_status"));

    // Duplicate names are allowed but flagged; an empty name clears it.
    h.app.sel_key = Some(ENGINE);
    h.command("name brake_status");
    assert!(h.status().contains("already named"), "{}", h.status());
    h.keys("n ctrl-u enter");
    assert_eq!(h.app.project.name(ENGINE), None);
    assert!(h.app.project.annotation(ENGINE).is_none(), "an empty annotation is dropped");
    h.command("name 9lives");
    assert!(h.status().contains("try `_9lives`"), "{}", h.status());
}

#[test]
fn describing_with_confidence() {
    let mut h = brake_capture();
    h.keys("d");
    let s = h.screen();
    assert!(s.contains("Describe 0x1A0") && s.contains("Confidence:") && s.contains("Ctrl-S save"), "{s}");
    h.text("Changes when the pedal is pressed.").keys("enter").text("Byte 3 unknown.");
    // Digits typed into the text stay text; Alt-digit sets the confidence.
    h.text(" 1234").keys("alt-3 ctrl-s");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.description.as_deref(), Some("Changes when the pedal is pressed.\nByte 3 unknown. 1234"));
    assert_eq!(m.confidence, Confidence::Likely);
    let s = h.screen();
    assert!(s.contains("confidence: Likely") && s.contains("description: Changes when the"), "{s}");

    // Tab moves to the confidence row where plain digits work; Enter saves from there.
    h.keys("d tab 4 enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().confidence, Confidence::Confirmed);
    h.keys("d tab left left enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().confidence, Confidence::Guess);
    // Esc discards edits.
    h.keys("d").text("junk").keys("esc");
    assert!(!h.app.project.annotation(BRAKE).unwrap().description.as_ref().unwrap().contains("junk"));
    // Clearing the text removes the description.
    h.keys("u u u");
    assert!(h.app.project.annotation(BRAKE).is_none());
}

#[test]
fn transmitter_nodes() {
    let mut h = brake_capture();
    h.keys("N");
    assert!(h.screen().contains("Transmitter"));
    h.text("ABS").keys("enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().transmitter.as_deref(), Some("ABS"));
    assert!(h.app.project.node("ABS").is_some());
    assert!(h.screen().contains("tx: ABS"));
    // Existing nodes are offered; "(none)" clears.
    h.app.sel_key = Some(ENGINE);
    h.keys("N");
    assert!(h.screen().contains("ABS"));
    h.text("AB").keys("enter");
    assert_eq!(h.app.project.annotation(ENGINE).unwrap().transmitter.as_deref(), Some("ABS"));
    h.keys("N enter");
    assert!(h.app.project.annotation(ENGINE).is_none());
    // Names must be identifiers.
    h.keys("N").text("my node").keys("enter");
    assert!(h.status().contains("must be DBC identifiers"), "{}", h.status());
    h.keys("enter");
    assert_eq!(h.app.project.annotation(ENGINE).unwrap().transmitter.as_deref(), Some("my_node"));
    // Node manager: describe and delete.
    h.command("nodes");
    let s = h.screen();
    assert!(s.contains("Nodes") && s.contains("transmits 1"), "{s}");
    h.keys("e").text("Brake controller").keys("ctrl-s");
    assert_eq!(h.app.project.node("ABS").unwrap().description.as_deref(), Some("Brake controller"));
    h.keys("d y esc");
    assert!(h.app.project.node("ABS").is_none());
    assert_eq!(h.app.project.annotation(BRAKE).and_then(|m| m.transmitter.clone()), None);
}

#[test]
fn bit_inspector_creates_signals_and_notes() {
    let mut h = brake_capture();
    h.keys("g").text("3").keys("enter B");
    let s = h.screen();
    assert!(s.contains("Bits · 0x1A0") && s.contains("7 6 5 4 3 2 1 0"), "{s}");
    // Live payload at the playhead: pedal fully pressed (0xB4 = 180).
    assert!(s.contains(" 1 B4  1 0 1 1 0 1 0 0"), "{s}");
    // Quick-assist: counter in byte 3, checksum in byte 7, constant bytes, bits that differ from idle.
    assert!(s.contains("8-bit counter at byte 3 bit 0"), "{s}");
    assert!(s.contains("byte 7 looks like a checksum"), "{s}");
    assert!(s.contains("activity differs from reference: bit 0, byte 1"), "{s}");

    // Select byte 1 as a whole byte and make it a signal.
    h.keys("down V");
    assert!(h.screen().contains("selection: 8 bits · Intel 8|8 · raw 180 (0xB4)"), "{}", h.screen());
    h.keys("S");
    let s = h.screen();
    assert!(s.contains("New signal · 0x1A0") && s.contains("Intel = 180 (raw 180)"), "{s}");
    h.keys("ctrl-u").text("PedalPos");
    for _ in 0..6 {
        h.keys("down");
    }
    h.keys("ctrl-u").text("0.5").keys("down down down down ctrl-u").text("%").keys("enter");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.signals.len(), 1);
    let sig = &m.signals[0];
    assert_eq!((sig.name.as_str(), sig.start_bit, sig.length, sig.byte_order), ("PedalPos", 8, 8, ByteOrder::Intel));
    assert_eq!((sig.factor, sig.unit.as_deref()), (0.5, Some("%")));
    // Back in the bit inspector the signal is listed with its live value.
    let s = h.screen();
    assert!(s.contains("PedalPos") && s.contains("8|8@1+") && s.contains("= 90 %"), "{s}");
    assert_eq!(h.app.popups.len(), 1);

    // Accept the counter suggestion (Tab cycles to it).
    let before = h.app.project.annotation(BRAKE).unwrap().signals.len();
    h.keys("tab");
    for _ in 0..4 {
        if h.screen().contains("▸ 8-bit counter") {
            break;
        }
        h.keys("tab");
    }
    h.keys("a");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.signals.len(), before + 1);
    assert_eq!((m.signals[1].name.as_str(), m.signals[1].start_bit, m.signals[1].length), ("Counter", 24, 8));
    assert_eq!(m.signals[1].confidence, Confidence::Guess);
    let Some(cantilever::popup::Popup::Bits(bits)) = h.app.popups.last() else { panic!("bit inspector closed") };
    assert!(
        !bits.suggestions.iter().any(|s| s.describe().contains("counter at byte 3")),
        "accepted suggestions disappear: {:?}",
        bits.suggestions
    );

    // A note on a bit range (bits 2..=0 of byte 0), then delete the signal under the cursor.
    h.keys("esc");
    h.keys("B right right right right right v right right d").text("status flags?").keys("enter");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.byte_notes.get(&BitSpan::bits(0, 2)).map(String::as_str), Some("status flags?"));
    h.keys("down x");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 1, "PedalPos deleted");
    h.keys("u");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 2);
    h.keys("esc");
    assert!(h.app.popups.is_empty());
}

#[test]
fn motorola_selection_and_byte_order_preview() {
    let mut h = Harness::with(120, 40, &["idle.log"]);
    h.app.sel_key = Some(ENGINE);
    // RPM*4 is big-endian in bytes 0-1.
    h.keys("g").text("1").keys("enter B V down o");
    let s = h.screen();
    assert!(s.contains("selection: 16 bits · Motorola 7|16"), "{s}");
    h.keys("S");
    let s = h.screen();
    assert!(s.contains("Motorola = ") && s.contains("Intel = "), "both interpretations are previewed\n{s}");
    let sample = h.app.sample_payload(ENGINE).unwrap();
    let be = u16::from_be_bytes([sample[0], sample[1]]);
    let le = u16::from_le_bytes([sample[0], sample[1]]);
    assert!(s.contains(&format!("Motorola = {be} (raw {be})")), "{s}");
    assert!(!s.contains(&format!("Intel = {le}")) || be == le, "the Intel preview keeps the LSB, so it differs");
    assert!(s.contains("Start bit         7"), "DBC start bit of a Motorola field is its MSB\n{s}");
    // Toggling the order in the form keeps the same two bytes.
    h.keys("alt-o");
    let s = h.screen();
    assert!(s.contains("Start bit         0"), "{s}");
    assert!(s.contains(&format!("Intel = {le} (raw {le})")), "{s}");
    h.keys("alt-o ctrl-u").text("Rpm4").keys("enter esc");
    let sig = &h.app.project.annotation(ENGINE).unwrap().signals[0];
    assert_eq!((sig.start_bit, sig.length, sig.byte_order), (8, 16, ByteOrder::Motorola));
    // The monitor decodes it.
    let s = h.screen();
    assert!(s.contains(&format!("Rpm4={be}")), "{s}");
}

#[test]
fn signal_editor_validation() {
    let mut h = brake_capture();
    h.keys("S");
    assert!(h.screen().contains("New signal"));
    // Bad name: sanitised suggestion.
    h.keys("ctrl-u").text("pedal pos").keys("enter");
    let s = h.screen();
    assert!(s.contains("names use letters, digits and _") && s.contains("pedal_pos"), "{s}");
    // Does not fit the 8-byte payload; the offending field gets the focus.
    h.keys("down ctrl-u").text("60").keys("down ctrl-u").text("16").keys("enter");
    assert!(h.screen().contains("do not fit in the 8-byte payload"), "{}", h.screen());
    h.keys("ctrl-u").text("8").keys("down ctrl-u").text("70").keys("enter");
    assert!(h.screen().contains("length must be between 1 and 64"), "{}", h.screen());
    h.keys("ctrl-u").text("8").keys("enter");
    assert!(h.app.popups.is_empty());
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].name, "pedal_pos");

    // Same name again is refused; overlapping bits are allowed but flagged.
    h.keys("S ctrl-u").text("pedal_pos").keys("down ctrl-u").text("8").keys("enter");
    assert!(h.screen().contains("already has a signal named"), "{}", h.screen());
    // The name field has the focus after the error.
    h.keys("ctrl-u").text("Other").keys("enter");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 2);
    assert!(h.status().contains("overlap: only one can be exported"), "{}", h.status());
    // Esc cancels.
    h.keys("S esc");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 2);
}

#[test]
fn inspector_edits_signals_and_notes() {
    let mut h = brake_capture();
    h.keys("S ctrl-u").text("A").keys("enter S ctrl-u").text("B").keys("down ctrl-u").text("4").keys("enter");
    h.command("filter");
    h.keys("enter");
    assert_eq!(h.app.focus, Focus::Inspector);
    let s = h.screen();
    assert!(s.contains("Signals (2)") && s.contains("▸ A 0|8@1+"), "{s}");
    // Toggle export on the overlapping alternative.
    h.keys("down e");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert!(!m.signals[1].export);
    assert!(h.screen().contains("(not exported)"));
    // Tag and describe the signal under the cursor.
    h.keys("t").text("analog").keys("enter");
    assert!(h.app.project.annotation(BRAKE).unwrap().signals[1].tags.contains("analog"));
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.is_empty(), "the message itself is not tagged");
    h.keys("d").text("alternative reading").keys("alt-2 ctrl-s");
    let sig = &h.app.project.annotation(BRAKE).unwrap().signals[1];
    assert_eq!(sig.description.as_deref(), Some("alternative reading"));
    assert_eq!(sig.confidence, Confidence::Guess);
    // Enter edits; the form keeps tags and description it does not show in full.
    h.keys("enter ctrl-u").text("B2").keys("enter");
    let sig = &h.app.project.annotation(BRAKE).unwrap().signals[1];
    assert_eq!(sig.name, "B2");
    assert!(sig.tags.contains("analog"));
    // Delete, then undo brings it back.
    h.keys("x");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 1);
    h.keys("u");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 2);
    h.keys("esc");
    assert_eq!(h.app.focus, Focus::Main(0));
}

/// The rows of the Inspector, without its border.
fn inspector(h: &mut Harness) -> Vec<String> {
    let screen = h.screen();
    let at = screen.lines().position(|l| l.contains(" Inspector ")).unwrap_or_else(|| panic!("no Inspector\n{screen}"));
    // The panel is the last thing on its rows: between its two borders.
    let rows = screen.lines().skip(at + 1).filter_map(|l| {
        let mut ends = l.rmatch_indices(['│', '┃']);
        let (close, open) = (ends.next()?.0, ends.next()?.0);
        Some(l[open..close].chars().skip(1).collect::<String>().trim_end().to_string())
    });
    rows.collect()
}

#[test]
fn inspector_shows_and_edits_name_tags_and_description() {
    let mut h = brake_capture();
    // The three fields are there before they say anything, where they can be gone to.
    let rows = inspector(&mut h);
    assert_eq!(&rows[..3], ["   0x1A0 (unnamed)", "   tags: (none)", "   description: (none)"], "{rows:#?}");
    // Enter goes to the Inspector: with nothing to edit below them, the cursor starts on the first, the name.
    h.keys("enter");
    assert_eq!(h.app.focus, Focus::Inspector);
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 (unnamed)");
    assert!(h.screen().lines().last().unwrap().contains("Enter name the message"), "{}", h.screen());
    // The tags are the next field.
    h.keys("down");
    assert_eq!(inspector(&mut h)[..2], ["   0x1A0 (unnamed)", " ▸ tags: (none)"]);
    assert!(h.screen().lines().last().unwrap().contains("Enter choose tags"), "{}", h.screen());
    // Enter on them chooses tags, for the message the Inspector shows.
    h.keys("enter");
    assert!(h.screen().contains("Tag 0x1A0"), "{}", h.screen());
    h.text("brake").keys("enter");
    assert_eq!(inspector(&mut h)[1], " ▸ tags: brake");
    h.keys("enter").text("pedal").keys("enter");
    assert_eq!(inspector(&mut h)[1], " ▸ tags: brake pedal");
    assert_eq!(h.app.focus, Focus::Inspector, "the dialog gives the focus back");

    // The description is the next field: Enter writes it.
    h.keys("down");
    assert_eq!(inspector(&mut h)[2], " ▸ description: (none)");
    assert!(h.screen().lines().last().unwrap().contains("Enter edit the description"), "{}", h.screen());
    h.keys("enter");
    assert!(h.screen().contains("Describe 0x1A0"), "{}", h.screen());
    h.text("Changes when the pedal is pressed.").keys("enter").text("Byte 3 unknown.").keys("alt-3 ctrl-s");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(m.description.as_deref(), Some("Changes when the pedal is pressed.\nByte 3 unknown."));
    // It is shown in full under its label, however long, the cursor on all of it.
    let rows = inspector(&mut h);
    assert_eq!(
        &rows[2..6],
        [" ▸ description: Changes when the", "     pedal is pressed.", "     Byte 3 unknown.", "   confidence: Likely",],
        "{rows:#?}"
    );
    // Enter again edits what is there.
    h.keys("enter").text(" Really.").keys("ctrl-s");
    assert!(h.app.project.annotation(BRAKE).unwrap().description.as_deref().unwrap().ends_with("unknown. Really."));
    // d and t do the same from either field.
    h.keys("up d");
    assert!(h.screen().contains("Describe 0x1A0"), "{}", h.screen());
    h.keys("esc down t");
    assert!(h.screen().contains("Tag 0x1A0"), "{}", h.screen());
    h.keys("esc");

    // The name is the first field: Enter on it names the message.
    h.keys("up up enter");
    assert!(h.screen().contains("Name 0x1A0"), "{}", h.screen());
    // What is no identifier is refused where it is typed, with one that is to take or to change.
    h.text("Brake Status").keys("enter");
    assert!(h.screen().contains("`Brake Status` is not a valid DBC identifier"), "{}", h.screen());
    h.keys("enter");
    assert_eq!(h.app.project.name(BRAKE), Some("Brake_Status"));
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 Brake_Status");
    assert_eq!(h.app.focus, Focus::Inspector, "the dialog gives the focus back");
    // Enter again changes the name that is there; n does the same from any field.
    h.keys("enter ctrl-u").text("Brake").keys("enter");
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 Brake");
    h.keys("down n").text("Status").keys("enter");
    assert_eq!(inspector(&mut h)[..2], ["   0x1A0 BrakeStatus", " ▸ tags: brake pedal"]);
    // x on the name takes it away, as one step to undo.
    h.keys("up x");
    assert_eq!(h.app.project.name(BRAKE), None);
    assert_eq!(h.status(), "Removed the name of 0x1A0 (u undoes)");
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 (unnamed)");
    h.keys("x");
    assert_eq!(h.status(), "This message has no name");
    h.keys("u");
    assert_eq!(h.status(), "Undid: remove name");
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 BrakeStatus");
    h.keys("down down");

    // x removes what the cursor is on: the description, or the tags from the message.
    h.keys("x");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().description, None);
    assert_eq!(h.status(), "Removed the description of 0x1A0 (u undoes)");
    assert_eq!(inspector(&mut h)[2], " ▸ description: (none)");
    h.keys("x");
    assert_eq!(h.status(), "This message has no description");
    h.keys("up delete");
    assert!(h.app.project.annotation(BRAKE).unwrap().tags.is_empty());
    assert_eq!(h.status(), "Removed 2 tags from 0x1A0: brake, pedal (u undoes)");
    assert!(h.app.project.tag("brake").is_some() && h.app.project.tag("pedal").is_some(), "the tags themselves stay");
    h.keys("x");
    assert_eq!(h.status(), "This message carries no tags");
    // Each of these is one step to undo.
    h.keys("u");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().tags.len(), 2);
    assert_eq!(h.status(), "Undid: remove tags");
    h.keys("u");
    assert!(h.app.project.annotation(BRAKE).unwrap().description.is_some());
    assert_eq!(h.status(), "Undid: remove description");
    h.command("tag pedal");
    h.keys("x");
    assert_eq!(h.status(), "Removed the tag `brake` from 0x1A0 (u undoes)");

    // With signals the cursor starts on the first of them, as it always did; the fields are above it.
    h.keys("esc S ctrl-u").text("A").keys("enter enter");
    let rows = inspector(&mut h);
    assert!(rows.contains(&" ▸ A 0|8@1+".to_string()), "{rows:#?}");
    // There t and d are the signal's.
    h.keys("t");
    assert!(h.screen().contains("Tag signal"), "{}", h.screen());
    h.keys("esc up");
    assert!(inspector(&mut h)[2].starts_with(" ▸ description: Changes"), "{:#?}", inspector(&mut h));
    h.keys("up");
    assert_eq!(inspector(&mut h)[1], " ▸ tags: (none)");
    h.keys("up up");
    assert_eq!(inspector(&mut h)[0], " ▸ 0x1A0 BrakeStatus", "no further than the first field");
    // Another message has fields of its own: the cursor starts over.
    h.keys("esc up enter");
    assert_eq!(h.app.sel_key, Some(ENGINE));
    assert_eq!(inspector(&mut h)[..2], [" ▸ 0x0C9 (unnamed)", "   tags: (none)"]);
    // Marked rows are for tagging many messages at once; in the Inspector the tags are those of the one it shows.
    h.keys("esc V V enter down enter");
    assert!(h.screen().contains("Tag 0x2F0"), "{}", h.screen());
    h.keys("esc esc t");
    assert!(h.screen().contains("Tag 2 messages"), "{}", h.screen());
    h.keys("esc esc");

    // Many tags and a long description are wrapped to the panel, not cut off.
    h.app.sel_key = Some(BRAKE);
    for tag in ["powertrain", "unknown-periodic", "todo", "chassis", "checked-twice"] {
        h.command(&format!("tag {tag}"));
    }
    let rows = inspector(&mut h);
    let tags: Vec<&String> = rows.iter().skip(1).take_while(|r| !r.contains("description:")).collect();
    assert!(tags.len() > 1 && tags.iter().all(|r| r.chars().count() <= 36), "{tags:#?}");
    let all = tags.iter().map(|r| r.trim().trim_start_matches("tags: ")).collect::<Vec<_>>().join(" ");
    assert_eq!(all, "chassis checked-twice powertrain todo unknown-periodic");
}

#[test]
fn tags_are_deleted_where_they_are_chosen() {
    let mut h = brake_capture();
    // A tag that was mistyped is on the message and in the project.
    h.keys("t").text("brkae").keys("enter t").text("brake").keys("enter");
    h.app.sel_key = Some(ENGINE);
    h.keys("t").text("brake").keys("enter");
    h.app.sel_key = Some(BRAKE);
    assert_eq!(h.app.project.tags.len(), 2);
    // Del in the list of tags deletes the one under the cursor, after saying what that takes along.
    h.keys("t");
    let s = h.screen();
    assert!(s.contains("[x] ● brkae") && s.contains("Del deletes the tag under the cursor from the project"), "{s}");
    h.keys("delete");
    let s = h.screen();
    assert!(s.contains("Delete the tag `brkae` and remove it from 1 place?") && s.contains("[y] delete"), "{s}");
    // Esc keeps it.
    h.keys("esc");
    assert!(h.app.project.tag("brkae").is_some() && h.app.popups.len() == 1);
    h.keys("delete y");
    assert!(h.app.project.tag("brkae").is_none());
    assert_eq!(h.status(), "Deleted the tag `brkae` and removed it from 1 place");
    assert!(!h.app.project.annotation(BRAKE).unwrap().tags.contains("brkae"));
    // The list is still open, without it, and what was ticked in it is as it was.
    let s = h.screen();
    assert!(s.contains("Tag 0x1A0") && s.contains("[x] ● brake") && !s.contains("● brkae"), "{s}");
    // Applying the list does not bring the tag back.
    h.keys("enter");
    assert!(h.app.popups.is_empty() && h.app.project.tag("brkae").is_none());
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().tags.len(), 1);

    // A tag in use elsewhere is removed from everything that carries it, and says from how much.
    h.keys("t delete");
    assert!(h.screen().contains("Delete the tag `brake` and remove it from 2 places?"), "{}", h.screen());
    h.keys("y esc");
    assert!(h.app.project.tags.is_empty() && h.app.project.messages.is_empty());
    assert_eq!(h.status(), "Deleted the tag `brake` and removed it from 2 places");
    // Deleting is one step to undo, and undoing brings back every use.
    h.keys("u");
    assert_eq!(h.app.project.tag_usage("brake"), 2);
    assert_eq!(h.status(), "Undid: delete tag");
    // A tag nothing carries any more is said to be so.
    h.keys("t space enter");
    h.app.sel_key = Some(ENGINE);
    h.keys("t space enter");
    assert_eq!(h.app.project.tag_usage("brake"), 0);
    h.keys("t delete");
    assert!(h.screen().contains("Delete the tag `brake`? No message or signal carries it."), "{}", h.screen());
    h.keys("y");
    assert_eq!(h.status(), "Deleted the tag `brake`");
    assert!(h.screen().contains("Nothing here yet"), "{}", h.screen());
    // With nothing under the cursor there is nothing to delete, and text can be typed as before.
    h.keys("delete").text("new").keys("enter");
    assert!(h.app.project.annotation(ENGINE).unwrap().tags.contains("new"));

    // The same for the tags of a signal, chosen in the Inspector.
    h.keys("S ctrl-u").text("Rpm").keys("enter enter t").text("fast").keys("enter");
    assert!(h.app.project.annotation(ENGINE).unwrap().signals[0].tags.contains("fast"));
    h.keys("t");
    assert!(h.screen().contains("Tag signal"), "{}", h.screen());
    h.keys("down delete y enter");
    assert!(h.app.project.tag("fast").is_none());
    assert!(h.app.project.annotation(ENGINE).unwrap().signals[0].tags.is_empty());
}

#[test]
fn tag_manager_renames_merges_recolours_deletes() {
    let mut h = brake_capture();
    h.command("tag brake");
    h.app.sel_key = Some(ENGINE);
    h.command("tag engine");
    h.app.sel_key = Some(STATIC);
    h.command("tag engine");
    h.command("filter tag:engine");
    h.command("filter save eng");
    h.command("filter");
    h.command("tags");
    let s = h.screen();
    assert!(s.contains("brake") && s.contains("1 uses") && s.contains("2 uses"), "{s}");
    // New tag.
    h.keys("n").text("ignore").keys("enter");
    assert!(h.app.project.tag("ignore").is_some());
    // Rename propagates to messages and saved filters.
    h.keys("down r ctrl-u").text("powertrain").keys("enter");
    assert!(h.app.project.tag("engine").is_none());
    assert_eq!(h.app.project.tag_usage("powertrain"), 2);
    assert_eq!(h.app.project.saved_filters[0].expr, "tag:powertrain");
    // Renaming onto an existing tag merges.
    h.keys("r ctrl-u").text("brake").keys("enter");
    assert!(h.app.project.tag("powertrain").is_none());
    assert_eq!(h.app.project.tag_usage("brake"), 3);
    assert!(h.status().contains("Merged `powertrain` into `brake`"), "{}", h.status());
    // Colour.
    h.keys("up c down down enter");
    assert_eq!(h.app.project.tag("brake").unwrap().colour.to_string(), "yellow");
    // Description.
    h.keys("e").text("Brake system").keys("ctrl-s");
    assert_eq!(h.app.project.tag("brake").unwrap().description.as_deref(), Some("Brake system"));
    // Delete asks first and removes every use.
    h.keys("d");
    assert!(h.screen().contains("remove it from 3 places"), "{}", h.screen());
    h.keys("y");
    assert!(h.app.project.tag("brake").is_none());
    assert!(h.app.project.messages.is_empty());
    h.keys("esc");
    // The whole session unwinds.
    for _ in 0..12 {
        h.keys("u");
    }
    assert!(h.app.project.tags.is_empty() && h.app.project.messages.is_empty());
}
