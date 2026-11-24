//! The DTC view: J1939 trouble codes read from diagnostic messages, what is
//! known of them, and tables of them coming in and going out.

mod common;

use std::sync::Arc;

use cantilever::app::{Focus, View};
use cantilever::dtc_view::{DtcSort, DtcState};
use cantilever::popup::{Form, Popup};
use cantilever_core::MessageKey;
use cantilever_core::project::DtcId;
use common::bench::Bench;
use common::{Harness, data};

const OIL_LOW: DtcId = DtcId { spn: 100, fmi: 1 };
const COOLANT_HIGH: DtcId = DtcId { spn: 110, fmi: 0 };
const SPEED_ERRATIC: DtcId = DtcId { spn: 190, fmi: 2 };
const TRAILER: DtcId = DtcId { spn: 520_200, fmi: 31 };

/// The sample with diagnostic messages, read as J1939, in the DTC view.
fn truck() -> Harness {
    let mut h = Harness::with(120, 34, &["dtc.log"]);
    h.command("protocol j1939");
    h.app.status = None;
    h.app.dirty = false;
    h.keys("4");
    h
}

/// The row of the table that has the code `id`.
fn row(h: &mut Harness, id: DtcId) -> String {
    let needle = format!(" {:>6} {:>3} ", id.spn, id.fmi);
    let screen = h.screen();
    screen.lines().find(|l| l.contains(&needle)).unwrap_or_else(|| panic!("no row for {id} in\n{screen}")).to_string()
}

/// What the rows say the codes are doing, in the order of the rows.
fn states(h: &mut Harness) -> Vec<(u32, DtcState)> {
    h.app.dtc_rows().iter().map(|row| (row.key.id.spn, row.state)).collect()
}

/// A row of the details under the table, by its label.
fn detail(h: &mut Harness, label: &str) -> String {
    let screen = h.screen();
    let start = format!("│ {label:<9}");
    let line = screen.lines().find(|l| l.starts_with(&start)).unwrap_or_else(|| panic!("no `{label}` in\n{screen}"));
    line.trim_start_matches(&start).trim_end_matches('│').trim().to_string()
}

fn form(h: &Harness) -> &Form {
    match h.app.popups.last() {
        Some(Popup::Form(f)) => f,
        _ => panic!("no form is open"),
    }
}

/// The code under the cursor.
fn cursor(h: &mut Harness) -> DtcId {
    let rows = h.app.dtc_rows();
    let at = h.app.sync_dtc(&rows).expect("a row under the cursor");
    rows[at].key.id
}

#[test]
fn codes_are_read_from_the_diagnostic_messages() {
    let mut h = truck();
    assert_eq!((h.app.view, h.app.focus), (View::Dtc, Focus::Main(0)));
    let s = h.screen();
    assert!(s.lines().next().unwrap().contains(" 4 DTC "), "{s}");
    // Before anything is played nothing has been reported yet: the rows say when it will be.
    assert!(s.lines().nth(1).unwrap().contains("3 ECUs report · 4 codes · 0 active at 00:00.000"), "{s}");
    assert!(s.contains("┏ Trouble codes · 4 "), "{s}");
    assert_eq!(states(&mut h), [100, 110, 190, 520_200].map(|spn| (spn, DtcState::NotYet)));
    let low = row(&mut h, OIL_LOW);
    assert!(low.contains("· not yet") && low.contains("below normal range (most severe)"), "{low}");
    assert!(low.contains(" 3       00:02.200 00:08.600"), "count, no lamps yet, first and last report: {low}");

    // The engine lists SPN 100 from 2.2 s, with the amber lamp.
    h.command("goto 2.5");
    assert_eq!(
        states(&mut h),
        [(100, DtcState::Active), (110, DtcState::NotYet), (190, DtcState::NotYet), (520_200, DtcState::Active)]
    );
    assert!(row(&mut h, OIL_LOW).contains("● active") && row(&mut h, OIL_LOW).contains(" ··A· "));
    assert!(row(&mut h, TRAILER).contains(" 0B ") && row(&mut h, TRAILER).contains(" ···P "), "{}", h.screen());
    assert!(h.screen().lines().nth(1).unwrap().contains("2 active at 00:02.500"));
    // From 4.3 s the list has two codes and arrives in a transport session: the red lamp is on too.
    h.command("goto 5.5");
    assert_eq!(states(&mut h)[..2], [(100, DtcState::Active), (110, DtcState::Active)]);
    assert!(row(&mut h, COOLANT_HIGH).contains(" ·RA· "), "{}", h.screen());
    assert!(row(&mut h, COOLANT_HIGH).contains(" 1 ·RA·  00:04.300 00:09.200"), "{}", h.screen());
    // At 7.2 s the first is gone from the list, and the lamp that is left flashes.
    h.command("goto 7.5");
    assert_eq!(states(&mut h)[..3], [(100, DtcState::Inactive), (110, DtcState::Active), (190, DtcState::NotYet)]);
    assert!(row(&mut h, OIL_LOW).contains("○ inactive") && row(&mut h, COOLANT_HIGH).contains(" ··a· "));
    // What the engine says was active before (DM2) is inactive, whether or not it was seen active.
    h.command("goto 9");
    assert_eq!(states(&mut h)[2], (190, DtcState::Inactive));
    assert!(h.screen().lines().nth(1).unwrap().contains("4 codes · 2 active at 00:09.000"));

    // Under the table: all there is to say about the code under the cursor.
    assert_eq!(cursor(&mut h), OIL_LOW);
    assert!(h.screen().contains("┌ SPN 100 FMI 1 · ECU 00 "), "{}", h.screen());
    assert_eq!(detail(&mut h, "Failure"), "FMI 1: below normal range (most severe)");
    assert_eq!(detail(&mut h, "SPN"), "not named: n says what SPN 100 stands for");
    assert_eq!(detail(&mut h, "ECU"), "00");
    assert_eq!(
        detail(&mut h, "Reports"),
        "DM2 previously active · at 00:08.600 · 1 message · count 3 · amber warning flashing fast"
    );
    assert!(h.screen().contains("DM1 active · 00:02.200 – 00:06.300 · 5 messages · count 3 · red stop on, amber"));
    h.command("goto 5.5");
    assert_eq!(detail(&mut h, "ECU"), "00 · its lamps now: red stop on, amber warning on");
    assert!(detail(&mut h, "Reports").starts_with("DM1 active · 00:02.200"), "the list that has it now comes first");
    h.keys("end");
    assert_eq!(cursor(&mut h), TRAILER);
    assert_eq!(
        detail(&mut h, "Reports"),
        "DM1 active · from 00:00.400 to the end · 10 messages · count 12 · protect on"
    );
    // ECUs go by the names of the nodes that have their addresses.
    h.command("j1939-nodes");
    assert!(row(&mut h, TRAILER).contains(" 0B ECU_0B "), "{}", h.screen());
    assert_eq!(detail(&mut h, "ECU"), "0B ECU_0B · its lamps now: protect on");

    // The playback keys work here: the states follow the playhead.
    h.keys("backspace");
    assert_eq!(states(&mut h)[3], (520_200, DtcState::NotYet));
    h.keys("right");
    assert_eq!(h.app.engine.playhead_us(), 1_000_000);
    assert_eq!(states(&mut h)[3], (520_200, DtcState::Active));
    h.keys("space");
    h.tick(2000);
    assert_eq!(states(&mut h)[0], (100, DtcState::Active));
}

#[test]
fn captures_without_codes_say_why() {
    // Read as raw CAN, a capture has no diagnostic messages to speak of.
    let mut h = Harness::with(110, 30, &["dtc.log"]);
    h.keys("4");
    let s = h.screen();
    assert!(s.contains("No trouble codes are read: the project takes its captures for raw CAN."), "{s}");
    assert!(s.contains(":protocol j1939 reads 29-bit IDs as J1939"), "{s}");
    assert!(s.lines().nth(1).unwrap().contains("raw CAN: no codes are read from the captures"), "{s}");
    h.command("protocol j1939");
    assert!(h.screen().contains("┏ Trouble codes · 4 "), "{}", h.screen());
    // J1939 without diagnostic messages.
    let mut h = Harness::with(110, 30, &["idle.log"]);
    h.command("protocol j1939");
    h.keys("4");
    let s = h.screen();
    assert!(s.contains("No trouble codes: no ECU in what is on display sends a diagnostic message."), "{s}");
    assert!(s.contains("a  add a code") && s.contains("I  import a table of codes"), "{s}");
    // Nothing at all.
    let mut h = Harness::new(110, 30);
    h.keys("4");
    assert!(h.screen().contains("No trouble codes: no capture is open, and none is defined."), "{}", h.screen());
    h.keys("enter n d x");
    assert_eq!(h.status(), "No trouble code here: a adds one");
    assert!(h.app.popups.is_empty());
    // An ECU that reports and lists nothing.
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(110, 30, &bench, "dtc-none");
    h.command("protocol j1939");
    h.keys("L enter 4");
    bench.hear("vcan0", &[(1000, 0x18FE_CA03, &[0, 0xFF, 0, 0, 0, 0, 0xFF, 0xFF])]);
    h.tick(50);
    let s = h.screen();
    assert!(s.contains("No trouble codes: the ECUs that report list none."), "{s}");
    assert!(s.lines().nth(1).unwrap().contains("1 ECU reports · 0 codes"), "{s}");
}

#[test]
fn a_capture_that_is_being_recorded_is_followed() {
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(120, 34, &bench, "dtc-live");
    h.command("protocol j1939");
    h.keys("L enter 4");
    let dm1 = |ms: u64, data: &'static [u8]| (ms * 1000, 0x18FE_CA00u32, data);
    bench.hear("vcan0", &[dm1(0, &[0, 0xFF, 0, 0, 0, 0, 0xFF, 0xFF])]);
    h.tick(50);
    assert!(states(&mut h).is_empty());
    // A fault appears while it is watched...
    bench.hear("vcan0", &[dm1(1000, &[0x04, 0xFF, 0x64, 0, 1, 3, 0xFF, 0xFF])]);
    h.tick(50);
    assert_eq!(states(&mut h), [(100, DtcState::Active)]);
    assert!(row(&mut h, OIL_LOW).contains("● active") && row(&mut h, OIL_LOW).contains(" ··A· "), "{}", h.screen());
    // ...and goes away again.
    bench.hear("vcan0", &[dm1(2000, &[0, 0xFF, 0, 0, 0, 0, 0xFF, 0xFF])]);
    h.tick(50);
    assert_eq!(states(&mut h), [(100, DtcState::Inactive)]);
    // Looking back, it is active where it was.
    h.command("goto 1.5");
    assert_eq!(states(&mut h), [(100, DtcState::Active)]);
    // It is the same code when it returns, and counted once more.
    h.keys("L s");
    assert!(h.app.live_slots().is_empty());
    assert_eq!(h.app.dtc_rows()[0].reports, 1);
}

#[test]
fn spns_and_codes_are_named_and_described() {
    let mut h = truck();
    h.command("goto 5.5");
    // n says what the SPN stands for: every code of the SPN goes by that.
    h.keys("n");
    assert!(h.screen().contains("Name SPN 100") && h.screen().contains("what the SPN stands for"), "{}", h.screen());
    h.text("Engine  oil pressure ").keys("enter");
    assert_eq!(h.app.project.spn_name(100), Some("Engine oil pressure"));
    assert!(row(&mut h, OIL_LOW).contains(" Engine oil pressure "), "{}", h.screen());
    assert_eq!(detail(&mut h, "SPN"), "Engine oil pressure");
    assert_eq!(detail(&mut h, "Name"), "none of its own: Enter gives the code one");
    assert!(h.app.dirty);

    // Enter edits the code: its own name and description, and the name of the SPN again.
    h.keys("enter");
    let f = form(&h);
    assert_eq!(f.title, "Trouble code · SPN 100 FMI 1 · below normal range (most severe)");
    assert_eq!(f.fields.iter().map(|x| x.label).collect::<Vec<_>>(), ["SPN name", "Code name", "Description"]);
    assert_eq!(
        (f.text("spn_name").as_str(), f.cursor),
        ("Engine oil pressure", 1),
        "the cursor is on the code's own name"
    );
    h.text("Oil pressure critically low").keys("down").text("Seen with the sender unplugged.").keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert_eq!(h.status(), "SPN 100 FMI 1 saved");
    let def = h.app.project.dtc(OIL_LOW).unwrap();
    assert_eq!(def.name.as_deref(), Some("Oil pressure critically low"));
    assert_eq!(def.description.as_deref(), Some("Seen with the sender unplugged."));
    // The row goes by the name of the code; the SPN keeps its own.
    assert!(row(&mut h, OIL_LOW).contains(" Oil pressure critically low "), "{}", h.screen());
    assert_eq!(detail(&mut h, "Name"), "Oil pressure critically low");
    assert_eq!(detail(&mut h, "SPN"), "Engine oil pressure");
    assert_eq!(detail(&mut h, "About"), "Seen with the sender unplugged.");
    // One edit is one step to undo.
    h.keys("u");
    assert!(h.app.project.dtc(OIL_LOW).is_none() && h.app.project.spn_name(100).is_some());
    h.keys("ctrl-r");
    assert!(h.app.project.dtc(OIL_LOW).is_some());

    // d writes the description in as many lines as it takes; e is Enter.
    h.keys("d");
    assert!(h.screen().contains("Describe SPN 100 FMI 1"), "{}", h.screen());
    h.keys("enter").text("The red lamp follows.").keys("ctrl-s");
    let text = h.app.project.dtc(OIL_LOW).unwrap().description.clone().unwrap();
    assert_eq!(text, "Seen with the sender unplugged.\nThe red lamp follows.");
    assert_eq!(detail(&mut h, "About"), "Seen with the sender unplugged.");
    assert!(h.screen().contains("│          The red lamp follows."), "{}", h.screen());
    // The form shows it in one line and keeps the lines unless the text is changed.
    h.keys("e");
    assert_eq!(form(&h).text("description"), "Seen with the sender unplugged. The red lamp follows.");
    h.keys("ctrl-u").text("Low oil").keys("enter");
    let def = h.app.project.dtc(OIL_LOW).unwrap();
    assert_eq!(
        (def.name.as_deref(), def.description.as_deref().map(|d| d.lines().count())),
        (Some("Low oil"), Some(2))
    );
    // A name taken away in the form is taken away: the row goes by the SPN again.
    h.keys("e ctrl-u enter");
    assert_eq!(h.app.project.dtc(OIL_LOW).unwrap().name, None);
    assert!(row(&mut h, OIL_LOW).contains(" Engine oil pressure "), "{}", h.screen());

    // x deletes what is defined for the code itself, and says what is not its own.
    h.keys("x");
    assert!(h.app.project.dtc(OIL_LOW).is_none());
    assert_eq!(h.status(), "Deleted what was defined for SPN 100 FMI 1 (u undoes)");
    assert!(row(&mut h, OIL_LOW).contains("● active"), "a code that is reported stays in the list");
    h.keys("x");
    assert_eq!(h.status(), "Nothing is defined for SPN 100 FMI 1 itself: its name is that of the SPN (n changes it)");
    h.keys("down x");
    assert_eq!(h.status(), "Nothing is defined for SPN 110 FMI 0");
    // An empty name gives the SPN back to whoever else names it.
    h.keys("up n ctrl-u enter");
    assert_eq!(h.app.project.spn_name(100), None);
    assert_eq!(detail(&mut h, "SPN"), "not named: n says what SPN 100 stands for");
}

#[test]
fn codes_are_added_by_hand() {
    let mut h = truck();
    h.keys("a");
    let f = form(&h);
    assert_eq!(f.title, "Add a trouble code");
    assert_eq!(f.fields.iter().map(|x| x.id).collect::<Vec<_>>(), ["spn", "fmi", "spn_name", "name", "description"]);
    // The numbers have to be ones a trouble code can carry.
    h.keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("the SPN is a number from 1 to 524287"));
    h.text("600000").keys("enter");
    assert!(form(&h).error.is_some());
    h.keys("ctrl-u").text("0x263").keys("down").text("40").keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("the FMI is a number from 0 to 31, or left empty"));
    assert_eq!(form(&h).cursor, 1, "the field at fault has the cursor");
    // Without an FMI the form names the SPN, and has to.
    h.keys("ctrl-u enter");
    assert_eq!(form(&h).error.as_deref(), Some("give the SPN a name, or an FMI to define one of its codes"));
    h.keys("down down").text("Stuck").keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("a code name and a description are those of one code: say which FMI"));
    h.keys("down down down ctrl-u up up").text("Brake light switch").keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert_eq!(
        (h.app.project.spn_name(611), h.status().as_str()),
        (Some("Brake light switch"), "SPN 611 is `Brake light switch`")
    );
    assert_eq!(h.app.project.dtcs.len(), 0, "a name is no code: the list is as it was");
    assert_eq!(h.app.dtc_rows().len(), 4);

    // A code that no capture reports is in the list because it is defined.
    h.keys("a").text("611").keys("down").text("3").keys("down down").text("Switch shorted to supply").keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    let stuck = DtcId::new(611, 3);
    assert_eq!(h.app.project.dtc(stuck).unwrap().name.as_deref(), Some("Switch shorted to supply"));
    assert_eq!(
        h.app.project.spn_name(611),
        Some("Brake light switch"),
        "an empty field takes nothing away when adding"
    );
    assert_eq!(cursor(&mut h), stuck, "the cursor goes to what was added");
    let line = row(&mut h, stuck);
    assert!(line.contains("· defined") && line.contains(" — ") && line.contains("Switch shorted to supply"), "{line}");
    assert_eq!(detail(&mut h, "Reports"), "no capture on display reports this code");
    assert_eq!(detail(&mut h, "SPN"), "Brake light switch");
    assert!(h.screen().lines().nth(1).unwrap().contains("1 defined only"), "{}", h.screen());
    // A code has to say something: a pair of numbers alone is no entry.
    h.keys("a").text("612").keys("down").text("4").keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("say something of SPN 612 FMI 4: a name or a description"));
    h.keys("esc");
    // Adding a code that is there fills in what is said and leaves the rest.
    h.keys("a").text("611").keys("down").text("3").keys("down down down").text("Seen once.").keys("enter");
    let def = h.app.project.dtc(stuck).unwrap();
    assert_eq!(
        (def.name.as_deref(), def.description.as_deref()),
        (Some("Switch shorted to supply"), Some("Seen once."))
    );

    // v leaves the codes out that are only defined, and brings them back.
    h.keys("v");
    assert_eq!(h.status(), "Showing the codes the captures on display report");
    assert_eq!(h.app.dtc_rows().len(), 4);
    assert!(h.screen().lines().nth(1).unwrap().contains("reported only"), "{}", h.screen());
    // What is added while they are hidden is shown all the same.
    h.keys("a").text("612").keys("down").text("4").keys("down down").text("Other switch").keys("enter");
    assert_eq!((h.app.dtc_ui.reported_only, h.app.dtc_rows().len()), (false, 6));
    // x on a code that is only defined takes it off the list; the cursor stays where it was.
    assert_eq!(cursor(&mut h), DtcId::new(612, 4));
    h.keys("up x");
    assert_eq!((h.app.dtc_rows().len(), cursor(&mut h)), (5, DtcId::new(612, 4)));
    h.keys("u");
    assert_eq!(h.app.dtc_rows().len(), 6);
    // A code that is reported and one that is not, with the same SPN, share its name.
    h.keys("a").text("100").keys("down").text("18").keys("down").text("Engine oil pressure").keys("down");
    h.text("Oil pressure low").keys("enter");
    assert!(row(&mut h, OIL_LOW).contains(" Engine oil pressure "), "{}", h.screen());
    assert!(row(&mut h, DtcId::new(100, 18)).contains("· defined"), "{}", h.screen());
}

#[test]
fn the_list_is_sorted_and_searched() {
    let mut h = truck();
    h.command("goto 7.5");
    h.app.project.set_spn_name(110, "Engine coolant temperature");
    h.app.project.edit_dtc(DtcId::new(84, 2), |d| d.name = Some("Speed sensor erratic".into()));
    let order = |h: &mut Harness| -> Vec<u32> { h.app.dtc_rows().iter().map(|row| row.key.id.spn).collect() };
    // By ECU, and what is only defined after what is reported.
    assert_eq!((h.app.dtc_ui.sort, order(&mut h)), (DtcSort::Ecu, vec![100, 110, 190, 520_200, 84]));
    h.keys("down down");
    assert_eq!(cursor(&mut h), SPEED_ERRATIC);
    // s sorts by another column; the cursor stays on its code.
    h.keys("s");
    assert_eq!((h.status().as_str(), order(&mut h)), ("Sorted by SPN", vec![84, 100, 110, 190, 520_200]));
    assert_eq!(cursor(&mut h), SPEED_ERRATIC);
    assert!(h.screen().lines().nth(1).unwrap().ends_with("sort: SPN"), "{}", h.screen());
    h.keys("s");
    // Active first, then what is inactive, then what is yet to come or only defined.
    assert_eq!((h.status().as_str(), order(&mut h)), ("Sorted by state", vec![110, 520_200, 100, 190, 84]));
    h.keys("r");
    assert_eq!(order(&mut h), [84, 190, 100, 520_200, 110]);
    assert!(h.screen().lines().nth(1).unwrap().ends_with("sort: state ↑"), "{}", h.screen());
    h.keys("s");
    assert_eq!((h.status().as_str(), order(&mut h)), ("Sorted by first seen", vec![520_200, 100, 110, 190, 84]));
    h.keys("s");
    assert_eq!(h.app.dtc_ui.sort, DtcSort::Ecu);
    assert_eq!(cursor(&mut h), SPEED_ERRATIC);

    // / narrows the list down to words and numbers, wherever they are.
    h.keys("/");
    assert!(h.screen().contains("Find trouble codes"), "{}", h.screen());
    h.text("coolant").keys("enter");
    assert_eq!((order(&mut h), h.status().as_str()), (vec![110], "1 code with `coolant`"));
    assert!(h.screen().lines().nth(1).unwrap().contains("find: coolant"), "{}", h.screen());
    assert_eq!(cursor(&mut h), COOLANT_HIGH);
    for (words, found) in [
        ("520200", vec![520_200]),
        ("fmi 31", vec![520_200]),
        ("0b", vec![520_200]),
        ("ACTIVE", vec![110, 520_200]),
        ("erratic", vec![190, 84]),
        ("speed sensor", vec![84]),
        ("defined", vec![84]),
        ("dtc", vec![100, 110, 190, 520_200]),
        ("nothing like it", vec![]),
    ] {
        h.keys("/ ctrl-u").text(words).keys("enter");
        assert_eq!(order(&mut h), found, "{words}");
    }
    assert!(h.screen().contains("No trouble code has `nothing like it`. (Esc shows all again.)"), "{}", h.screen());
    // Esc takes the search off.
    h.keys("esc");
    assert_eq!((order(&mut h).len(), h.status().as_str()), (5, "Showing all trouble codes again"));
    assert!(h.app.dtc_ui.query.is_empty());
}

#[test]
fn the_playhead_goes_to_where_a_code_changes() {
    let mut h = truck();
    // > goes to where the code under the cursor next appears in a list, or is gone from one.
    h.keys(">");
    assert_eq!(h.app.engine.playhead_us(), 2_200_000);
    assert_eq!(h.status(), "SPN 100 FMI 1: listed as active from 00:02.200");
    assert_eq!(states(&mut h)[0], (100, DtcState::Active));
    h.keys(">");
    assert_eq!(h.app.engine.playhead_us(), 7_200_000);
    assert_eq!(h.status(), "SPN 100 FMI 1: no longer listed as active from 00:07.200");
    assert_eq!(states(&mut h)[0], (100, DtcState::Inactive));
    h.keys(">");
    assert_eq!(h.status(), "SPN 100 FMI 1: listed as previously active from 00:08.600");
    h.keys(">");
    assert_eq!(
        (h.app.engine.playhead_us(), h.status().as_str()),
        (8_600_000, "SPN 100 FMI 1 does not change after this")
    );
    // < goes back the same way.
    h.keys("< <");
    assert_eq!(h.app.engine.playhead_us(), 2_200_000);
    h.keys("<");
    assert_eq!(h.status(), "SPN 100 FMI 1 does not change before this");
    // A code that is only defined has nowhere to go.
    h.app.project.edit_dtc(DtcId::new(84, 2), |d| d.name = Some("x".into()));
    h.keys("end >");
    assert_eq!(h.status(), "No capture on display reports SPN 84 FMI 2: there is nowhere to go");
    h.keys("p");
    assert_eq!(h.status(), "No capture on display reports SPN 84 FMI 2: there is no message to show");
    assert_eq!(h.app.view, View::Dtc);

    // p shows the diagnostic message that lists the code in Playback: that message of that ECU.
    h.keys("home down down down");
    assert_eq!(cursor(&mut h), TRAILER);
    h.keys("p");
    assert_eq!((h.app.view, h.app.filter.source()), (View::Playback, "pgn:0xFECA sa:0x0B"));
    assert_eq!(h.app.sel_key, Some(MessageKey::extended(0x18FE_CA0B)));
    assert_eq!(h.status(), "dtc: the DM1 of ECU 0B, which lists SPN 520200 FMI 31");
    h.app.status = None;
    let s = h.screen();
    assert!(s.contains("Messages (live state)") && s.contains("18FECA0B") && !s.contains("18FECA00"), "{s}");
    // A list of several codes came in a transport session: the Trace has it as one entry.
    h.command("filter");
    h.keys("4 home down");
    assert_eq!(cursor(&mut h), COOLANT_HIGH);
    h.keys("backspace p");
    assert_eq!((h.app.view, h.app.playback.trace), (View::Playback, true));
    assert_eq!(h.app.sel_key, Some(MessageKey::extended(0x1CFE_CA00)));
    assert_eq!(h.app.engine.playhead_us(), 4_300_000, "the playhead is brought to the first list that has it");
    h.app.status = None;
    let s = h.screen();
    assert!(s.contains("TP ×3") && s.contains("1CFECA00") && s.contains("14 FF 64 00 01 03 6E 00 00 01"), "{s}");
}

#[test]
fn spns_go_by_the_names_there_are() {
    let mut h = truck();
    h.command("goto 9");
    // The name table that names the signals of the PGNs names the SPNs of trouble codes too.
    h.command(&format!("names {}", data("j1939_names.csv").display()));
    assert!(row(&mut h, SPEED_ERRATIC).contains(" Engine Speed "), "{}", h.screen());
    h.keys("down down");
    assert_eq!(detail(&mut h, "SPN"), "Engine Speed (from the name table)");
    // A signal of the project that carries the SPN goes before the table.
    h.app.select_key(MessageKey::extended(0x0CF0_0400));
    h.command("apply-names");
    assert_eq!(detail(&mut h, "SPN"), "Engine_Speed (the name of a signal of 0x0CF00400)");
    // A name given for the trouble codes goes before both; the prompt says what it replaces.
    h.keys("n");
    assert!(h.screen().contains("it goes by the name of a signal of 0x0CF00400: Engine_Speed"), "{}", h.screen());
    h.text("Engine speed sensor").keys("enter");
    assert_eq!(detail(&mut h, "SPN"), "Engine speed sensor");
    assert!(row(&mut h, SPEED_ERRATIC).contains(" Engine speed sensor "), "{}", h.screen());
    h.keys("n ctrl-u enter");
    assert_eq!(detail(&mut h, "SPN"), "Engine_Speed (the name of a signal of 0x0CF00400)");
}

#[test]
fn tables_of_codes_come_in() {
    let mut h = truck();
    h.command("goto 5.5");
    // I asks for a table; what it says is added.
    h.keys("I");
    assert!(h.screen().contains("Import trouble codes") && h.screen().contains("spn, fmi, name, description"));
    h.keys("ctrl-u").text(&data("dtc_codes.csv").display().to_string()).keys("enter");
    assert_eq!(h.status(), "Imported dtc_codes.csv: 2 codes and 2 SPN names new, 0 completed, 0 unchanged");
    assert!(h.app.popups.is_empty());
    assert_eq!(h.app.project.spn_name(110), Some("Engine coolant temperature"));
    let low = h.app.project.dtc(OIL_LOW).unwrap();
    assert_eq!(low.name.as_deref(), Some("Oil pressure critically low"));
    assert_eq!(low.description.as_deref().map(|d| d.lines().count()), Some(2));
    assert!(row(&mut h, OIL_LOW).contains(" Oil pressure critically low "), "{}", h.screen());
    assert!(row(&mut h, COOLANT_HIGH).contains(" Engine coolant temperature "), "{}", h.screen());
    assert!(row(&mut h, TRAILER).contains(" Trailer brake warning "), "{}", h.screen());
    // The whole table is one step to undo.
    h.keys("u");
    assert!(h.app.project.dtcs.is_empty() && h.app.project.spn_names.is_empty());
    assert_eq!(h.status(), "Undid: import trouble codes");
    h.keys("ctrl-r");
    // Importing it again changes nothing.
    h.command(&format!("import dtc {}", data("dtc_codes.csv").display()));
    assert_eq!(
        h.status(),
        "Imported dtc_codes.csv: 0 codes and 0 SPN names new, 0 completed, 5 unchanged (nothing to change)"
    );

    // A table that says something else: nothing is replaced without asking.
    let dir = std::env::temp_dir().join(format!("cantilever-it-dtc-import-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let other = dir.join("vendor list.csv");
    std::fs::write(
        &other,
        "SPN;FMI;Meaning\r\n100;1;Oil pressure below shutdown limit\r\n100;;Oil pressure\r\n190;2;Speed signal erratic\r\n\
         engine faults;;\r\n190;99;Out of range\r\n",
    )
    .unwrap();
    h.keys("I ctrl-u").text(&other.display().to_string()).keys("enter");
    let s = h.screen();
    assert!(s.contains("vendor list.csv says 2 things differently from the project:"), "{s}");
    assert!(s.contains("SPN 100: `Engine oil pressure` here, `Oil pressure` in the file"), "{s}");
    assert!(s.contains("SPN 100 FMI 1 name: `Oil pressure critically low` here, `Oil pressure below"), "{s}");
    assert!(s.contains("[f] take the file's") && s.contains("[m] keep mine"), "{s}");
    // Esc imports nothing.
    h.keys("esc");
    assert!(h.app.project.dtc(SPEED_ERRATIC).is_none() && h.app.popups.is_empty());
    // Keeping mine adds what is new, and says what the file had that was no use.
    h.keys("I ctrl-u").text(&other.display().to_string()).keys("enter m");
    assert_eq!(h.app.project.spn_name(100), Some("Engine oil pressure"));
    assert_eq!(h.app.project.dtc(OIL_LOW).unwrap().name.as_deref(), Some("Oil pressure critically low"));
    assert_eq!(h.app.project.dtc(SPEED_ERRATIC).unwrap().name.as_deref(), Some("Speed signal erratic"));
    let s = h.screen();
    assert!(s.contains("Import notes"), "{s}");
    assert!(
        s.contains("Imported vendor list.csv: 1 code and 0 SPN names new, 0 completed, 0 unchanged, 2 kept as"),
        "{s}"
    );
    assert!(s.contains("2 rows of the file left out:"), "{s}");
    assert!(s.contains("line 5: `engine faults` is not an SPN") && s.contains("line 6: `99` is not an FMI"), "{s}");
    h.keys("esc");
    // Taking the file's replaces them, as one step.
    h.keys("I ctrl-u").text(&other.display().to_string()).keys("enter f esc");
    assert_eq!(h.app.project.spn_name(100), Some("Oil pressure"));
    assert_eq!(h.app.project.dtc(OIL_LOW).unwrap().name.as_deref(), Some("Oil pressure below shutdown limit"));
    assert!(h.app.project.dtc(OIL_LOW).unwrap().description.is_some(), "what the file does not mention stays");
    h.keys("u");
    assert_eq!(h.app.project.spn_name(100), Some("Engine oil pressure"));

    // What is no table, or not there, is said where the name was typed.
    std::fs::write(dir.join("empty.csv"), "").unwrap();
    std::fs::write(dir.join("other.csv"), "id,text\n1,x\n").unwrap();
    for (file, why) in [
        ("empty.csv", "empty.csv: the file is empty"),
        ("other.csv", "other.csv: no `spn` column"),
        ("absent.csv", "absent.csv: No such file"),
    ] {
        h.keys("I ctrl-u").text(&dir.join(file).display().to_string()).keys("enter");
        let error = match h.app.popups.last() {
            Some(Popup::Prompt(p)) => p.error.clone().unwrap_or_default(),
            _ => panic!("the prompt stays open: {}", h.screen()),
        };
        assert!(error.contains(why), "{file}: {error}");
        h.keys("esc");
    }
    assert!(h.command("import dtc").status().contains("usage: :import dbc <file> | dtc <file.csv>"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn tables_of_codes_go_out_and_come_back() {
    let dir = std::env::temp_dir().join(format!("cantilever-it-dtc-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = truck();
    h.command(&format!("import dtc {}", data("dtc_codes.csv").display()));
    h.command("j1939-nodes");
    h.app.project.set_spn_name(611, "Brake light switch");
    h.app.project.edit_dtc(DtcId::new(84, 2), |d| d.name = Some("Speed sensor, \"erratic\"".into()));
    // w writes what is defined and what the captures report, and proposes a file for it.
    h.app.project_path = Some(dir.join("truck.cantilever.toml"));
    h.keys("w");
    let proposed = match h.app.popups.last() {
        Some(Popup::Prompt(p)) => p.input.value(),
        _ => panic!("no prompt: {}", h.screen()),
    };
    assert_eq!(proposed, dir.join("truck-dtc.csv").display().to_string());
    h.keys("enter");
    assert_eq!(h.status(), format!("Wrote 6 rows to {}", dir.join("truck-dtc.csv").display()));
    let text = std::fs::read_to_string(dir.join("truck-dtc.csv")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "spn,fmi,spn_name,name,description,failure_mode,capture,ecu,ecu_name,listed_as,occurrence_count,\
         first_seen_s,last_seen_s,reports,lamps"
    );
    // In the order of the SPNs: a code that is only defined, one that is reported, an SPN that is only named.
    assert_eq!(lines[1], "84,2,,\"Speed sensor, \"\"erratic\"\"\",,\"erratic, intermittent or incorrect\",,,,,,,,,");
    assert_eq!(
        format!("{}\n{}", lines[2], lines[3]),
        "100,1,Engine oil pressure,Oil pressure critically low,\"Seen with the sender unplugged.\n\
         The red lamp follows a few seconds later.\",below normal range (most severe),dtc,0x00,ECU_00,\
         active + previously active,3,2.200000,8.600000,6,amber warning flashing fast"
    );
    assert_eq!(
        lines[4],
        "110,0,Engine coolant temperature,,,above normal range (most severe),dtc,0x00,ECU_00,active,1,4.300000,\
         9.200000,6,amber warning flashing fast"
    );
    assert!(
        lines[5].starts_with("190,2,,,,\"erratic, intermittent or incorrect\",dtc,0x00,ECU_00,previously active,1,")
    );
    assert!(lines[6].starts_with("611,,Brake light switch,,,,"), "{}", lines[6]);
    assert!(
        lines[7].starts_with("520200,31,,Trailer brake warning,,condition exists,dtc,0x0B,ECU_0B,active,12,0.400000,")
    );
    assert_eq!(lines.len(), 8);
    // y hands the same table to the clipboard.
    h.keys("y");
    assert_eq!(h.app.clipboard.as_deref(), Some(text.as_str()));
    assert_eq!(h.status(), "Copied 6 rows as CSV (if nothing arrives, w writes a file)");

    // The file reads back into a project that knows nothing: the same definitions, and no more.
    let mut fresh = truck();
    fresh.command(&format!("import dtc {}", dir.join("truck-dtc.csv").display()));
    assert_eq!(
        fresh.status(),
        "Imported truck-dtc.csv: 3 codes and 3 SPN names new, 0 completed, 0 unchanged",
        "{}",
        fresh.screen()
    );
    assert_eq!(fresh.app.project.dtcs, h.app.project.dtcs);
    assert_eq!(fresh.app.project.spn_names, h.app.project.spn_names);
    // And the project file keeps them, in a form a person can read.
    let project = dir.join("truck.cantilever.toml");
    h.command(&format!("w {}", project.display()));
    let saved = std::fs::read_to_string(&project).unwrap();
    for needle in [
        "[spn]\n100 = \"Engine oil pressure\"\n110 = \"Engine coolant temperature\"\n611 = \"Brake light switch\"\n",
        "[dtc.84.2]\nname = 'Speed sensor, \"erratic\"'\n",
        "[dtc.100.1]\nname = \"Oil pressure critically low\"\n",
        "[dtc.520200.31]\nname = \"Trailer brake warning\"\n",
    ] {
        assert!(saved.contains(needle), "missing `{needle}` in\n{saved}");
    }
    let mut again = Harness::new(120, 34);
    again.app.open_project(&project).unwrap();
    again.app.wait_for_loads();
    assert_eq!(again.app.project.dtcs, h.app.project.dtcs);
    again.keys("4");
    assert!(row(&mut again, TRAILER).contains(" Trailer brake warning "), "{}", again.screen());

    // :export dtc writes from any view, and adds the extension a table has.
    h.keys("1");
    h.command(&format!("export dtc {}", dir.join("again").display()));
    assert_eq!(std::fs::read_to_string(dir.join("again.csv")).unwrap(), text);
    assert!(h.command("export dtc").status().contains("usage: :export dtc <file.csv>"));
    // A name the SPN has from a signal is in the table, and is not written into the project on the way back.
    let mut named = truck();
    named.command(&format!("names {}", data("j1939_names.csv").display()));
    named.command(&format!("export dtc {}", dir.join("named.csv").display()));
    let text = std::fs::read_to_string(dir.join("named.csv")).unwrap();
    assert!(text.contains("\n190,2,Engine Speed,,,"), "{text}");
    named.command(&format!("import dtc {}", dir.join("named.csv").display()));
    assert!(named.app.project.spn_names.is_empty(), "{:?}", named.app.project.spn_names);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn several_captures_are_told_apart() {
    let mut h = Harness::with(130, 34, &["dtc.log", "j1939.log"]);
    h.command("protocol j1939");
    h.keys("4");
    assert_eq!(h.app.dtc_rows().len(), 4, "the capture on display");
    // } shows the codes of the next capture: the three of the sample's transport session.
    h.keys("}");
    assert_eq!(h.app.dtc_rows().iter().map(|r| r.key.id.spn).collect::<Vec<_>>(), [0x0403, 0x0807, 0x0C0B]);
    // c shows them together, each row with the capture it is from.
    h.keys("c c");
    let s = h.screen();
    assert!(s.lines().nth(1).unwrap().contains("4 ECUs report · 7 codes"), "{s}");
    assert!(s.contains(" Capture ") && s.contains("● dtc") && s.contains("● j1939"), "{s}");
    assert_eq!(h.app.dtc_rows().len(), 7);
    h.keys("end");
    assert!(h.screen().contains("┌ SPN 3083 FMI 13 · ECU 00 · j1939 "), "{}", h.screen());
    // A definition is of the code, whoever reports it.
    h.app.project.edit_dtc(DtcId::new(0x0403, 5), |d| d.name = Some("Made-up code".into()));
    assert!(row(&mut h, DtcId::new(0x0403, 5)).contains("Made-up code"), "{}", h.screen());
    // Closing a capture takes its codes off the list.
    h.command("close 2");
    assert_eq!(h.app.dtc_rows().len(), 5, "four that are reported and one that is now only defined");
}

#[test]
fn the_view_keeps_to_trouble_codes() {
    let mut h = truck();
    // What is done to a message has no message here.
    for key in ["t", "S", "B", "N", "V", "i", "J", "G"] {
        h.app.status = None;
        h.keys(key);
        assert_eq!(h.status(), "That works on messages: see Playback (1), Compare (2) or Signals (3)", "{key}");
        assert!(h.app.popups.is_empty() && h.app.view == View::Dtc, "{key}");
    }
    assert!(h.app.marked.is_empty() && !h.app.inspector.visible);
    // The selected message is not touched: it is still selected in the other views.
    let selected = h.app.sel_key;
    h.keys("down down up");
    assert_eq!(h.app.sel_key, selected);
    // Tab has nowhere to go, and the mouse selects rows.
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(0));
    h.screen();
    let body = h.app.layout.strips[0];
    use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let click = |column, row| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    cantilever::input::handle_event(&mut h.app, click(body.x + 5, body.y + 3));
    assert_eq!(cursor(&mut h), TRAILER);
    let tab = h.app.layout.tabs.iter().find(|(_, view)| *view == View::Dtc).unwrap().0;
    h.keys("1");
    cantilever::input::handle_event(&mut h.app, click(tab.x + 2, tab.y));
    assert_eq!(h.app.view, View::Dtc);
    // The help opens on the tab of the view, and has its keys.
    h.keys("?");
    let s = h.screen();
    assert!(s.contains("┃  General  Capture  Playback  Annotate  Compare  Signals  DTC  Filter  Commands"), "{s}");
    // (Words that do not fit their column go on in the next row.)
    assert!(s.contains("The list of trouble codes") && s.contains("Name the SPN: what it stands"), "{s}");
    assert!(s.contains("Delete what is defined for the trouble") && s.contains("● active"), "{s}");
    h.keys("esc");

    // Every size draws, whatever is open.
    for (w, hgt) in [(40, 10), (41, 11), (60, 16), (80, 24), (100, 30), (200, 60)] {
        let mut h = Harness::with(w, hgt, &["dtc.log", "j1939.log"]);
        h.command("protocol j1939");
        h.command(&format!("import dtc {}", data("dtc_codes.csv").display()));
        for keys in [
            "4", "down", "enter", "esc", "a", "esc", "n", "esc", "d", "esc", ">", "c", "s", "v", "/", "esc", "?", "esc",
        ] {
            h.keys(keys).tick(50);
            let s = h.screen();
            assert!(s.lines().all(|l| l.chars().count() <= w as usize), "{w}x{hgt} after {keys}\n{s}");
        }
    }
}
