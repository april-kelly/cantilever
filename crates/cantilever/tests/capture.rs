//! The Capture view: the captures of the project and the CAN interfaces,
//! and what its keys do to them.

mod common;

use std::sync::Arc;

use cantilever::app::{DisplayMode, Focus, SlotState, View};
use cantilever::input;
use cantilever::popup::{Form, Popup};
use cantilever_core::MessageKey;
use cantilever_core::playback::PlayState;
use cantilever_core::project::TimeAlign;
use common::bench::Bench;
use common::{Harness, data};
use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

const BRAKE: MessageKey = MessageKey::standard(0x1A0);

fn three() -> Harness {
    let mut h = Harness::with(120, 34, &["idle.log", "brake.log", "mixed.log"]);
    h.keys("0");
    h
}

/// The row of the capture table for the capture numbered `number`.
fn row(h: &mut Harness, number: usize) -> String {
    let screen = h.screen();
    let wanted = format!(" {number} [");
    screen.lines().find(|l| l.contains(&wanted)).unwrap_or_else(|| panic!("no capture {number}\n{screen}")).to_string()
}

/// What the details say under `label`.
fn detail(h: &mut Harness, label: &str) -> String {
    let screen = h.screen();
    let wanted = format!("│ {label:<10}");
    let line = screen.lines().find(|l| l.starts_with(&wanted)).unwrap_or_else(|| panic!("no {label}\n{screen}"));
    line.trim_start_matches(&wanted).trim_end_matches('│').trim().to_string()
}

fn mouse(h: &mut Harness, kind: MouseEventKind, column: u16, row: u16) {
    input::handle_event(&mut h.app, Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }));
}

#[test]
fn zero_shows_the_captures_there_are() {
    let mut h = three();
    assert_eq!((h.app.view, h.app.focus), (View::Capture, Focus::Main(0)));
    let s = h.screen();
    let tabs = s.lines().next().unwrap();
    assert!(tabs.contains(" 0 Capture ") && tabs.find(" 0 Capture ") < tabs.find(" 1 Playback "), "{tabs}");
    // What the other views show of all this, as they say it themselves.
    let header = s.lines().nth(1).unwrap();
    assert!(
        header.contains("Capture: ● idle ▾ Single") && header.contains("timeline: every capture starts at 0"),
        "{header}"
    );
    assert!(header.trim_end().ends_with("3 captures"), "{header}");
    // One row per capture, numbered the way commands name them.
    assert!(s.contains("Captures · 3") && s.contains("Capture     State        Frames  IDs Length"), "{s}");
    let idle = row(&mut h, 1);
    assert!(
        idle.contains("[x] ● idle *") && idle.contains("on display") && idle.contains("1125    6 00:04.997"),
        "{idle}"
    );
    assert!(idle.trim_end().trim_end_matches('┃').trim_end().ends_with("idle.log"), "{idle}");
    let brake = row(&mut h, 2);
    assert!(brake.contains("● brake") && brake.contains("ready") && brake.contains("1202    6 00:04.998"), "{brake}");
    assert!(!brake.contains('*'), "only the reference of Compare is starred: {brake}");
    assert!(row(&mut h, 3).contains("11    6 00:00.120"), "{}", row(&mut h, 3));
    // And all there is to say about the one under the cursor.
    assert!(s.contains("┌ idle ─"), "{s}");
    assert_eq!(detail(&mut h, "File"), "../../tests/data/idle.log · 51.4 kB");
    assert_eq!(detail(&mut h, "Recorded"), "2023-11-14 22:13:20 UTC");
    assert_eq!(detail(&mut h, "Frames"), "1125 in 00:04.997 · 1125 data, 0 remote, 0 error · 6 IDs · 225 frames/s");
    assert_eq!(detail(&mut h, "Bus"), "can0 · bitrate not set (e sets it, for the bus load)");
    assert_eq!(
        detail(&mut h, "Timeline"),
        "starts at 00:00.000 · takes part in Stacked and Merged · the reference in Compare"
    );
    assert_eq!(detail(&mut h, "Notes"), "every line of the file was a frame");
    // The cursor moves over the captures; the details follow it.
    h.keys("down down");
    assert_eq!(h.app.capture_ui.cursor, 2);
    assert!(h.screen().contains("┌ mixed ─"));
    assert_eq!(detail(&mut h, "Frames"), "11 in 00:00.120 · 8 data, 2 remote, 1 error · 6 IDs · 91.7 frames/s");
    assert_eq!(detail(&mut h, "Bus"), "can0, can1 · bitrate not set (e sets it, for the bus load)");
    assert_eq!(detail(&mut h, "Notes"), "3 malformed lines (i lists them) · s splits it by interface");
    h.keys("down j pagedown");
    assert_eq!(h.app.capture_ui.cursor, 2, "no further than the last");
    h.keys("home");
    assert_eq!(h.app.capture_ui.cursor, 0);
    h.keys("end k");
    assert_eq!(h.app.capture_ui.cursor, 1);
    // The keys that matter here are said at the bottom.
    let hints = h.screen().lines().last().unwrap().to_string();
    for hint in ["o open", "L capture live", "Enter show", "Tab interfaces", "Space in/out", "e settings", "? help"] {
        assert!(hints.contains(hint), "{hint} is missing from: {hints}");
    }
    assert_eq!(h.app.sel_key.map(|k| k.id), Some(0x0C9), "the selected message is as it was");
    assert!(!h.app.dirty);

    // Enter shows the capture under the cursor where captures are looked at.
    h.keys("enter");
    assert_eq!((h.app.view, h.app.focus), (View::Playback, Focus::Main(0)));
    assert_eq!(h.app.label(h.app.current), "brake");
    assert!(h.screen().contains("Capture: ● brake ▾ Single"));
    // Coming back, the cursor is on the capture that is shown.
    h.keys("0");
    assert_eq!(h.app.capture_ui.cursor, 1);
    assert!(row(&mut h, 2).contains("on display") && !row(&mut h, 1).contains("on display"));
    // The other views are a key away as they are from each other.
    h.keys("2");
    assert_eq!(h.app.view, View::Compare);
    h.keys("0 3");
    assert_eq!(h.app.view, View::Signals);
    h.keys("0");
    assert_eq!(h.app.view, View::Capture);
}

#[test]
fn an_empty_session_says_how_to_get_captures() {
    let mut h = Harness::new(100, 30);
    h.keys("0");
    let s = h.screen();
    assert!(s.contains("No capture open.") && s.contains("o  open a candump log"), "{s}");
    assert!(s.contains("L  capture live from a CAN interface") && s.contains("Tab  go to the interfaces below"), "{s}");
    assert!(s.lines().nth(1).unwrap().contains("Capture: (none)"), "{s}");
    assert!(s.contains("`ip link` lists no CAN interface"), "{s}");
    // Nothing to act on: the keys say so and do nothing.
    h.keys("enter");
    assert_eq!(h.status(), "No capture is open yet");
    h.keys("space e r R s * i w d delete up down home end pageup pagedown");
    assert!(h.app.popups.is_empty() && h.app.slots.is_empty() && !h.app.dirty, "{}", h.status());
    assert_eq!(h.app.view, View::Capture);
    // Opening a file from here puts the cursor on it.
    h.keys("o");
    assert!(h.screen().contains("Open capture, project or DBC"));
    h.text(&data("idle.log").to_string_lossy()).keys("enter");
    h.app.wait_for_loads();
    assert_eq!((h.app.view, h.app.capture_ui.cursor), (View::Capture, 0));
    assert!(row(&mut h, 1).contains("● idle") && row(&mut h, 1).contains("on display"));
    h.command(&format!("open {}", data("brake.log").display()));
    h.app.wait_for_loads();
    assert_eq!(h.app.capture_ui.cursor, 1, "the cursor goes to what was just opened");
    assert_eq!(h.app.label(h.app.current), "idle", "which is not shown until it is asked for");
}

#[test]
fn the_keys_of_the_capture_list_work_on_the_capture_under_the_cursor() {
    let mut h = three();
    // Space: in or out of the Stacked and Merged displays.
    h.keys("down down space");
    assert!(!h.app.slots[2].selected);
    assert_eq!(h.status(), "mixed is left out of Stacked and Merged");
    assert!(row(&mut h, 3).contains("[ ] ● mixed"), "{}", row(&mut h, 3));
    assert!(detail(&mut h, "Timeline").contains("left out of Stacked and Merged"));
    // c: the display mode of Playback, which the row under the tabs names.
    h.keys("c");
    assert_eq!(h.app.playback.mode, DisplayMode::Stacked);
    assert_eq!(h.app.strips(), vec![vec![0], vec![1]]);
    assert!(h.screen().lines().nth(1).unwrap().contains("Capture: ● idle + ● brake ▾ Stacked"), "{}", h.screen());
    assert_eq!((h.app.view, h.app.focus, h.app.capture_ui.cursor), (View::Capture, Focus::Main(0), 2));
    h.keys("space");
    assert_eq!(h.status(), "mixed takes part in Stacked");
    assert_eq!(h.app.strips().len(), 3);
    h.keys("c c");
    assert_eq!(h.app.playback.mode, DisplayMode::Single);

    // e: label, colour, offset and bitrate, which the table and the details then show.
    h.keys("e");
    assert!(h.screen().contains("Capture settings ·"), "{}", h.screen());
    h.keys("ctrl-u").text("both-buses").keys("down down ctrl-u").text("-1.25s").keys("down").text("500k").keys("enter");
    assert_eq!(h.app.label(2), "both-buses");
    let mixed = row(&mut h, 3);
    assert!(mixed.contains("● both-buses") && mixed.contains("500 kbit/s") && mixed.contains("-1.250 s"), "{mixed}");
    assert!(mixed.contains("mixed.log"), "the file is still named: {mixed}");
    assert_eq!(detail(&mut h, "Bus"), "can0, can1 · 500 kbit/s · load 1.7 %");
    // The earliest capture is where the timeline begins: the others start 1.25 s in.
    assert!(detail(&mut h, "Timeline").starts_with("starts at 00:00.000 (offset -1.250 s)"));
    h.keys("up");
    assert!(detail(&mut h, "Timeline").starts_with("starts at 00:01.250 ·"), "{}", detail(&mut h, "Timeline"));
    assert!(h.app.dirty);

    // *: the reference of Compare.
    assert!(row(&mut h, 1).contains("idle *"));
    h.keys("*");
    assert_eq!(h.status(), "Reference capture: brake");
    assert!(row(&mut h, 2).contains("brake *") && !row(&mut h, 1).contains('*'));
    assert!(detail(&mut h, "Timeline").ends_with("the reference in Compare"));
    h.keys("2");
    assert!(h.screen().contains("● brake (ref)"), "{}", h.screen());
    h.keys("0 down");
    assert_eq!(h.app.capture_ui.cursor, 1, "0 puts the cursor on the capture on display");
    h.keys("down");

    // t: where captures lie on the timeline.
    h.keys("t");
    assert_eq!(h.app.project.time_align, TimeAlign::Absolute);
    assert_eq!(h.status(), "Timeline: captures keep their real start times");
    assert!(h.screen().lines().nth(1).unwrap().contains("timeline: real start times"), "{}", h.screen());
    h.keys("t");
    assert_eq!(
        (h.app.project.time_align, h.status().as_str()),
        (TimeAlign::FirstFrame, "Timeline: every capture starts at 0")
    );

    // i: what went wrong reading it.
    h.keys("i");
    let s = h.screen();
    assert!(s.contains("Parse errors") && s.contains("3 malformed") && s.contains("line 8: no (timestamp)"), "{s}");
    assert_eq!(h.app.label(h.app.current), "idle", "looking at one capture's errors does not show another capture");
    h.keys("esc");

    // w: a candump log of it, in a file that is not there yet.
    let dir = std::env::temp_dir().join(format!("cantilever-it-captureview-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.keys("w");
    let Some(Popup::Prompt(p)) = h.app.popups.last() else { panic!("no prompt") };
    assert_eq!(p.title, "Write both-buses to a candump log");
    assert!(p.input.value().ends_with("/both-buses-copy.log"), "next to the capture: {}", p.input.value());
    let copy = dir.join("copy.log");
    h.keys("ctrl-u").text(&dir.join("copy").to_string_lossy()).keys("enter");
    assert!(h.status().starts_with("Wrote 11 frames to "), "{}", h.status());
    let written = std::fs::read_to_string(&copy).unwrap();
    assert_eq!(written.lines().count(), 11);
    assert!(written.contains(" can1 "), "{written}");
    // The cursor's capture, not the one on display.
    h.keys("w ctrl-u").text(&copy.to_string_lossy()).keys("enter");
    let Some(Popup::Prompt(p)) = h.app.popups.last() else { panic!("the prompt closed") };
    let refused = format!("{} already exists: name a file that is not there yet", copy.display());
    assert_eq!(p.error.as_deref(), Some(refused.as_str()));
    h.keys("esc");

    // s: one capture per interface, in its place.
    h.keys("s");
    assert_eq!(h.status(), "Split into 2 captures, one per interface");
    assert_eq!(h.app.slots.len(), 4);
    assert!(row(&mut h, 3).contains("mixed:can0") && row(&mut h, 3).contains("mixed.log (can0)"), "{}", row(&mut h, 3));
    assert!(row(&mut h, 4).contains("mixed:can1"), "{}", row(&mut h, 4));
    assert_eq!(detail(&mut h, "File"), "../../tests/data/mixed.log · only can0 · 559 B");
    h.keys("s");
    assert!(h.status().contains("has only one interface"), "{}", h.status());

    // R: where the file is now; r: read it again.
    h.keys("R");
    let Some(Popup::Prompt(p)) = h.app.popups.last() else { panic!("no prompt") };
    assert_eq!(p.title, "Relocate capture");
    h.keys("ctrl-u").text(&copy.to_string_lossy()).keys("enter");
    h.app.wait_for_loads();
    assert_eq!(h.app.project.captures[2].path, copy);
    assert!(row(&mut h, 3).contains("copy.log (can0)"), "{}", row(&mut h, 3));
    std::fs::write(&copy, "(1700000000.000000) can0 123#01\n(1700000000.500000) can0 123#02\n").unwrap();
    h.keys("r");
    h.app.wait_for_loads();
    assert!(h.status().starts_with("Loaded mixed:can0: 2 frames, 1 IDs"), "{}", h.status());
    assert!(row(&mut h, 3).contains("     2    1 00:00.500"), "{}", row(&mut h, 3));
    // A file that is gone says so in the table and in the details.
    std::fs::remove_dir_all(&dir).unwrap();
    h.keys("r");
    h.app.wait_for_loads();
    assert!(row(&mut h, 3).contains("not found"), "{}", row(&mut h, 3));
    assert_eq!(detail(&mut h, "Problem"), "file not found: R points the capture at where it is now");
    h.keys("enter");
    assert_eq!((h.app.view, h.status().as_str()), (View::Capture, "That capture is not loaded"));
    h.keys("i");
    assert!(h.screen().contains("Load error"), "{}", h.screen());
    h.keys("esc");

    // d: out of the project, after asking.
    h.keys("d");
    assert!(
        h.screen().contains("Remove `mixed:can0` from the project? (The log file is not touched.)"),
        "{}",
        h.screen()
    );
    h.keys("esc");
    assert_eq!(h.app.slots.len(), 4);
    h.keys("delete y");
    assert_eq!(h.app.slots.len(), 3);
    assert_eq!((h.app.capture_ui.cursor, h.app.label(2)), (2, "mixed:can1"));
    h.keys("d y d y");
    assert_eq!((h.app.slots.len(), h.app.capture_ui.cursor), (1, 0));
    assert_eq!(h.app.label(0), "idle");
}

#[test]
fn what_is_done_to_messages_is_done_elsewhere() {
    let mut h = three();
    h.app.sel_key = Some(BRAKE);
    // n, S, B, N, V, P, J, G, / and i work on messages, and there is none here.
    for key in ["n", "S", "B", "N", "V", "P", "J", "G", "/"] {
        h.app.status = None;
        h.keys(key);
        assert_eq!(h.status(), "That works on messages: see Playback (1), Compare (2) or Signals (3)", "after {key}");
        assert!(h.app.popups.is_empty(), "{key} opened something");
    }
    assert!(h.app.marked.is_empty() && !h.app.playback.j1939_columns && !h.app.playback.group_pgn);
    assert!(h.app.project.messages.is_empty() && !h.app.inspector.visible);
    // Space is for the capture here, not for playback.
    h.keys("space");
    assert_eq!(h.app.engine.state(), PlayState::Stopped);
    // What is not about a message works as everywhere: commands, undo, save, help, quitting.
    h.command("label 2 pedal");
    assert_eq!(h.app.label(1), "pedal");
    assert!(row(&mut h, 2).contains("● pedal"));
    h.keys("u");
    assert_eq!(h.status(), "Nothing to undo");
    h.keys("?");
    assert!(matches!(h.app.popups.last(), Some(Popup::Help(_))));
    h.keys("esc C");
    assert!(h.screen().contains("[x] ● pedal"), "the capture list opens here too\n{}", h.screen());
    h.keys("esc E");
    assert!(h.screen().contains("Export DBC"));
    h.keys("esc q");
    assert!(h.screen().contains("Unsaved changes"));
    h.keys("esc");
    assert!(!h.app.quit);
}

/// The live capture dialog, which is the dialog on top.
fn form(h: &Harness) -> &Form {
    match h.app.popups.last() {
        Some(Popup::Form(f)) => f,
        _ => panic!("the live capture dialog is not on top"),
    }
}

/// The row of the interface list for `name`.
fn iface_row(h: &mut Harness, name: &str) -> String {
    let screen = h.screen();
    let at = screen.lines().position(|l| l.contains(" CAN interfaces ")).unwrap_or_else(|| panic!("no list\n{screen}"));
    let wanted = format!("  {name} ");
    let found = screen.lines().skip(at).find(|l| l.contains(&wanted));
    found.unwrap_or_else(|| panic!("no interface {name}\n{screen}")).to_string()
}

#[test]
fn interfaces_are_listed_and_captured_from() {
    let bench = Arc::new(Bench::with(&["can0", "can1", "vcan0"]));
    let mut h = Harness::on(120, 34, &bench, "captureview");
    h.app.add_capture_path(&data("idle.log"), None);
    h.app.wait_for_loads();
    h.app.dirty = false;
    h.app.status = None;
    h.keys("0");
    // Every interface as it is set at this moment, the way the live capture dialog says it.
    assert!(iface_row(&mut h, "can0").contains("gs_usb · down · 250 kbit/s · sample point 0.875 · listen-only"));
    assert!(
        iface_row(&mut h, "can1").contains("mcp251xfd · up · 500 kbit/s · sample point 0.8 · CAN FD, data 2 Mbit/s")
    );
    assert!(iface_row(&mut h, "vcan0").contains("vcan · up · nothing to set"));
    // Tab goes to them, and back; Esc goes back too.
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(1));
    let hints = h.screen().lines().last().unwrap().to_string();
    assert!(hints.contains("Enter capture from it") && hints.contains("Tab captures"), "{hints}");
    h.keys("e");
    assert_eq!(h.status(), "That is done to a capture: Tab goes to the list of them");
    h.keys("esc");
    assert_eq!(h.app.focus, Focus::Main(0));
    h.keys("shift-tab down down down");
    assert_eq!((h.app.focus, h.app.capture_ui.iface), (Focus::Main(1), 2));
    assert_eq!(h.app.capture_ui.cursor, 0, "the cursor of the captures stays where it was");

    // Enter on an interface opens the live capture dialog for it.
    h.keys("up enter");
    assert_eq!((form(&h).title.as_str(), form(&h).choice("iface")), ("Live capture", 1));
    h.keys("esc down L");
    assert_eq!(form(&h).choice("iface"), 2, "L from the list is for the interface under its cursor");
    h.keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    // The capture begins: it is in the table, growing, and the interface says it is read.
    assert_eq!((h.app.view, h.app.slots.len(), h.app.capture_ui.cursor), (View::Capture, 2, 1));
    let frames: Vec<(u64, u32, Vec<u8>)> = (0..300u64).map(|i| (i * 10_000, 0x100, vec![i as u8, 0x55])).collect();
    let frames: Vec<(u64, u32, &[u8])> = frames.iter().map(|(at, id, data)| (*at, *id, data.as_slice())).collect();
    bench.hear("vcan0", &frames[..100]);
    h.tick(33);
    h.app.status = None;
    let live = row(&mut h, 2);
    assert!(live.contains("● vcan0") && live.contains("LIVE") && live.contains("100    1 00:00.990"), "{live}");
    assert!(live.contains("vcan0.log"), "{live}");
    assert!(iface_row(&mut h, "vcan0").trim_end().trim_end_matches('┃').trim_end().ends_with("● LIVE → vcan0"));
    let header = h.screen().lines().nth(1).unwrap().to_string();
    assert!(header.contains("Capture: ● vcan0 LIVE") && header.contains("2 captures · 1 being recorded"), "{header}");
    bench.hear("vcan0", &frames[100..]);
    h.tick(33);
    assert!(row(&mut h, 2).contains("300    1 00:02.990"), "{}", row(&mut h, 2));
    // The details of a recording: where from, since when, and how it goes.
    h.keys("tab");
    assert_eq!(detail(&mut h, "File"), "vcan0.log");
    assert_eq!(detail(&mut h, "Recording"), "from vcan0 since 2023-11-14 22:13:20 UTC");
    assert_eq!(detail(&mut h, "Frames"), "300 in 00:02.990 · 300 data, 0 remote, 0 error · 1 ID · 100 frames/s");
    bench.say("vcan0", cantilever_socketcan::LiveEvent::Dropped(7));
    bench.say("vcan0", cantilever_socketcan::LiveEvent::Down);
    h.tick(33);
    assert_eq!(
        detail(&mut h, "Recording"),
        "from vcan0 since 2023-11-14 22:13:20 UTC · 7 frames lost · the interface is down"
    );
    assert!(row(&mut h, 2).contains("LIVE (down)"));
    bench.say("vcan0", cantilever_socketcan::LiveEvent::Up);
    h.tick(33);
    // It cannot be read again while it is written.
    h.keys("r");
    assert!(h.status().contains("still being recorded"), "{}", h.status());

    // Enter on the interface that is read asks whether to stop that capture.
    h.keys("tab enter");
    let s = h.screen();
    assert!(
        s.contains("Capture of vcan0") && s.contains("vcan0: 300 frames in") && s.contains("[s] stop capturing"),
        "{s}"
    );
    assert!(h.screen().lines().last().is_some());
    h.keys("esc");
    assert!(h.app.is_recording(1));
    h.app.status = None;
    let hints = h.screen().lines().last().unwrap().to_string();
    assert!(hints.contains("Enter stop capturing it"), "{hints}");
    h.keys("enter s");
    assert!(!h.app.is_recording(1) && h.app.popups.is_empty());
    assert!(h.status().starts_with("Stopped. vcan0: 300 frames, 1 IDs in 00:02.990"), "{}", h.status());
    h.app.status = None;
    // It is a capture like the others now.
    assert!(row(&mut h, 2).contains("on display") && !h.screen().contains("LIVE"), "{}", h.screen());
    assert_eq!(detail(&mut h, "Recorded"), "2023-11-14 22:13:20 UTC");

    // Removing a capture that is being recorded finishes it first; one that heard nothing is gone by then.
    h.keys("enter enter");
    assert!(h.app.is_recording(2));
    bench.hear("vcan0", &frames[..10]);
    h.tick(33);
    h.keys("tab");
    assert_eq!(h.app.capture_ui.cursor, 2);
    h.keys("d");
    let s = h.screen();
    assert!(s.contains("Stop capturing vcan0 and remove `vcan0-2` from the project? (Its log is kept.)"), "{s}");
    h.keys("y");
    assert_eq!((h.app.slots.len(), h.app.live_slots().len()), (2, 0));
    assert!(!bench.is_read("vcan0") || h.app.live_slots().is_empty());
    let kept = std::fs::read_to_string(h.dir().join("vcan0-2.log")).unwrap();
    assert_eq!(kept.lines().count(), 10, "the file is whole");
    h.keys("tab enter enter");
    assert!(h.app.is_recording(2));
    h.keys("tab d y");
    assert_eq!(h.app.slots.len(), 2);
    assert!(h.status().starts_with("Nothing was heard on vcan0"), "{}", h.status());
}

#[test]
fn the_interface_list_keeps_up_with_the_machine() {
    let bench = Arc::new(Bench::default());
    let mut h = Harness::on(110, 30, &bench, "captureview-scan");
    h.keys("0");
    assert!(h.screen().contains("`ip link` lists no CAN interface. Plug in an adapter and it appears here."));
    // With nothing listed, Enter in the list still leads to the dialog, which says the same and keeps looking.
    h.keys("tab enter");
    assert_eq!(form(&h).title, "Live capture");
    h.keys("esc");
    // An adapter is plugged in: it appears by itself.
    bench.state().interfaces = Bench::with(&["can0", "vcan0"]).state().interfaces.clone();
    h.tick(500);
    assert!(h.screen().contains("lists no CAN interface"), "not looked for at every tick\n{}", h.screen());
    h.tick(2000);
    assert!(iface_row(&mut h, "can0").contains("gs_usb · down"), "{}", h.screen());
    // It is set up elsewhere: the list says how it is now.
    h.keys("down");
    assert_eq!(h.app.capture_ui.iface, 1);
    bench.state().interfaces[0].up = true;
    h.tick(2100);
    assert!(iface_row(&mut h, "can0").contains("gs_usb · up"), "{}", h.screen());
    // One is unplugged: the cursor stays on the interface it was on.
    bench.state().interfaces.remove(0);
    h.tick(2100);
    assert_eq!((h.app.capture_ui.interfaces.len(), h.app.capture_ui.iface), (1, 0));
    assert!(iface_row(&mut h, "vcan0").contains("vcan · up"));
    // Looking fails: why is said in its place.
    bench.state().broken = Some("ip: command not found".into());
    h.tick(2100);
    let s = h.screen();
    assert!(s.contains("ip: command not found") && !s.contains("vcan · up"), "{s}");
    bench.state().broken = None;
    // The other views do not look: only this one shows what there is.
    h.keys("1");
    h.tick(5000);
    assert!(h.app.capture_ui.interfaces.is_empty());
    h.keys("0");
    assert_eq!(h.app.capture_ui.interfaces.len(), 1, "looked at on coming back");
}

#[test]
fn the_mouse_selects_captures_and_interfaces() {
    let bench = Arc::new(Bench::with(&["can0", "can1", "vcan0"]));
    let mut h = Harness::on(120, 34, &bench, "captureview-mouse");
    for file in ["idle.log", "brake.log", "mixed.log"] {
        h.app.add_capture_path(&data(file), None);
    }
    h.app.wait_for_loads();
    h.keys("0");
    h.screen();
    let (table, list) = (h.app.layout.strips[0], h.app.layout.strips[1]);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), table.x + 10, table.y + 2);
    assert_eq!((h.app.focus, h.app.capture_ui.cursor), (Focus::Main(0), 2));
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), table.x + 10, table.y + 7);
    assert_eq!(h.app.capture_ui.cursor, 2, "below the last row there is nothing to select");
    mouse(&mut h, MouseEventKind::ScrollUp, table.x + 10, table.y + 2);
    assert_eq!(h.app.capture_ui.cursor, 0);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), list.x + 10, list.y + 1);
    assert_eq!((h.app.focus, h.app.capture_ui.iface), (Focus::Main(1), 1));
    mouse(&mut h, MouseEventKind::ScrollDown, list.x + 10, list.y);
    assert_eq!(h.app.capture_ui.iface, 2);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), table.x + 10, table.y);
    assert_eq!((h.app.focus, h.app.capture_ui.cursor), (Focus::Main(0), 0));
    // The tab of the view, like the tabs of the others.
    let playback = h.app.layout.tabs.iter().find(|(_, v)| *v == View::Playback).unwrap().0;
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), playback.x + 1, playback.y);
    assert_eq!(h.app.view, View::Playback);
    h.screen();
    let capture = h.app.layout.tabs.iter().find(|(_, v)| *v == View::Capture).unwrap().0;
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), capture.x + 1, capture.y);
    assert_eq!(h.app.view, View::Capture);
}

#[test]
fn loading_and_missing_captures_say_so() {
    let dir = std::env::temp_dir().join(format!("cantilever-it-captureview-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(data("idle.log"), dir.join("idle.log")).unwrap();
    let project = dir.join("car.cantilever.toml");
    std::fs::write(
        &project,
        "version = 1\n\n[[capture]]\npath = \"idle.log\"\nlabel = \"idle\"\n\n[[capture]]\npath = \"gone.log\"\nlabel = \"gone\"\n",
    )
    .unwrap();
    let mut h = Harness::new(110, 30);
    h.app.open_project(&project).unwrap();
    h.app.wait_for_loads();
    h.keys("0 down");
    assert!(matches!(h.app.slots[1].state, SlotState::Failed { missing: true, .. }));
    assert!(row(&mut h, 2).contains("not found"), "{}", row(&mut h, 2));
    // Paths are said from where the project is.
    assert_eq!(detail(&mut h, "File"), "gone.log");
    assert_eq!(detail(&mut h, "Problem"), "file not found: R points the capture at where it is now");
    h.keys("up");
    assert_eq!(detail(&mut h, "File"), "idle.log · 51.4 kB");
    // Every size draws, with whatever is under the cursor.
    for (w, hgt) in [(40, 10), (41, 11), (55, 14), (60, 16), (80, 24), (99, 30), (100, 30), (200, 60)] {
        let mut h = Harness::with(w, hgt, &["idle.log", "brake.log", "mixed.log"]);
        for keys in
            ["0", "down", "tab", "enter", "esc", "tab", "space", "c", "e", "esc", "i", "esc", "?", "esc", "end", "t"]
        {
            h.keys(keys).tick(50);
            let s = h.screen();
            assert!(s.lines().all(|l| l.chars().count() <= w as usize), "{w}x{hgt} after {keys}\n{s}");
        }
    }
    // A screen of 80 columns still names the project beside the five tabs, also when it is unsaved;
    // one of 90 has the room to say what the name is the name of.
    let mut h = Harness::with(80, 24, &["idle.log"]);
    h.keys("0");
    let tabs = h.screen().lines().next().unwrap().to_string();
    assert!(tabs.ends_with(" untitled") && tabs.contains(" 4 DTC "), "{tabs}");
    h.command("label 1 base");
    assert!(h.screen().lines().next().unwrap().ends_with(" untitled*"), "{}", h.screen());
    h.app.project_path = Some("/somewhere/a-project-with-quite-a-long-name.cantilever.toml".into());
    let tabs = h.screen().lines().next().unwrap().to_string();
    assert!(tabs.ends_with(" a-projec…*") && tabs.contains(" 4 DTC "), "{tabs}");
    let mut h = Harness::with(90, 24, &["idle.log"]);
    h.command("label 1 base");
    assert!(h.screen().lines().next().unwrap().ends_with("project: untitled*"), "{}", h.screen());
    std::fs::remove_dir_all(&dir).unwrap();
}
