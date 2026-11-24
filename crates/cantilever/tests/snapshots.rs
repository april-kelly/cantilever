//! Snapshot tests of rendered screens (ratatui `TestBackend` + insta).
//!
//! Review changes with `cargo insta review`, or accept them all with
//! `INSTA_UPDATE=always cargo test -p cantilever --test snapshots`.

mod common;

use std::sync::Arc;

use cantilever::popup::Popup;
use cantilever_core::MessageKey;
use common::bench::Bench;
use common::{Harness, data};
use insta::assert_snapshot;

const BRAKE: MessageKey = MessageKey::standard(0x1A0);

/// The brake capture with a named, tagged, described message and two signals.
fn annotated(width: u16, height: u16) -> Harness {
    let mut h = Harness::with(width, height, &["brake.log", "idle.log"]);
    h.app.sel_key = Some(BRAKE);
    // With the Inspector, which shows what is annotated here; it is hidden until asked for,
    // and opens with the keys: Esc gives them back to the table and leaves it open.
    h.keys("i esc");
    h.keys("n").text("BrakeStatus").keys("enter t").text("brake").keys("enter");
    h.keys("d").text("Changes when the pedal is pressed. Byte 3 unknown.").keys("alt-3 ctrl-s");
    h.keys("N").text("ABS").keys("enter");
    h.keys("S ctrl-u").text("PedalPos").keys("down ctrl-u").text("8");
    for _ in 0..5 {
        h.keys("down");
    }
    h.keys("ctrl-u").text("0.5").keys("down down down down ctrl-u").text("%").keys("enter");
    h.keys("S ctrl-u").text("Pressed").keys("down ctrl-u").text("0").keys("down ctrl-u").text("1");
    for _ in 0..9 {
        h.keys("down");
    }
    h.text("0=Released, 1=Pressed").keys("enter");
    h.keys("B down down down d").text("looks like a rolling counter").keys("enter esc");
    h.keys("g").text("3").keys("enter");
    h.app.status = None;
    h
}

#[test]
fn playback_monitor() {
    let mut h = annotated(120, 24);
    assert_snapshot!("playback_monitor", h.screen());
}

#[test]
fn playback_monitor_wide_with_decoded_column() {
    let mut h = annotated(150, 16);
    h.keys("b");
    assert_snapshot!("playback_monitor_binary_wide", h.screen());
}

#[test]
fn playback_trace() {
    let mut h = annotated(120, 24);
    h.keys("v up up");
    assert_snapshot!("playback_trace", h.screen());
}

#[test]
fn playback_stacked_and_merged() {
    let mut h = annotated(120, 30);
    h.keys("c");
    h.app.status = None;
    assert_snapshot!("playback_stacked", h.screen());
    h.keys("c");
    h.app.status = None;
    assert_snapshot!("playback_merged", h.screen());
}

#[test]
fn inspector_focused() {
    let mut h = annotated(120, 30);
    h.keys("enter down");
    assert_snapshot!("inspector_focused", h.screen());
    // The fields of the message itself are above its signals: here the description.
    h.keys("up up");
    assert_snapshot!("inspector_description", h.screen());
    // The first of them is the name, which is where the cursor is when the Inspector is opened by i.
    h.keys("esc i i up up up up");
    assert_snapshot!("inspector_name", h.screen());
}

#[test]
fn compare_table_and_detail() {
    let mut h = annotated(130, 24);
    h.keys("2");
    assert_snapshot!("compare_table", h.screen());
    // The message that is selected in Playback is the one under the cursor here: Enter opens its diff.
    h.keys("enter down V");
    assert_snapshot!("compare_detail", h.screen());
}

#[test]
fn bit_inspector() {
    let mut h = annotated(120, 30);
    h.keys("B down right right v right right right");
    assert_snapshot!("bit_inspector", h.screen());
}

#[test]
fn dialogs() {
    let mut h = annotated(120, 34);
    h.keys("t");
    assert_snapshot!("tag_picker", h.screen());
    h.keys("esc enter enter");
    assert_snapshot!("signal_editor", h.screen());
    h.keys("esc esc d");
    assert_snapshot!("describe_dialog", h.screen());
    h.keys("esc C");
    assert_snapshot!("capture_selector", h.screen());
    h.keys("esc");
    h.app.project.dbc_settings.output = Some("car.dbc".into());
    h.keys("E");
    assert_snapshot!("export_dialog", h.screen());
    h.keys("esc ?");
    assert_snapshot!("help", h.screen());
    h.keys("left");
    assert_snapshot!("help_capture_tab", h.screen());
    h.keys("/").text("tag");
    assert_snapshot!("help_search", h.screen());
    h.keys("esc esc :").text("offset 2 -1.25s");
    assert_snapshot!("command_line", h.screen());
    h.keys("esc /").text("tag:brake rate>");
    assert_snapshot!("filter_editing_with_error", h.screen());
}

#[test]
fn signals_view() {
    // A named signal and a flag: not mostly flags, so lines by default.
    let mut h = annotated(120, 34);
    h.keys("3");
    h.app.status = None;
    assert_snapshot!("signals_line", h.screen());
    h.keys("g");
    h.app.status = None;
    assert_snapshot!("signals_histogram", h.screen());
    h.keys("g z");
    h.app.status = None;
    assert_snapshot!("signals_waterfall_zoomed", h.screen());
    // The counter byte split into its bits: mostly flags now, so a waterfall without asking.
    let mut h = annotated(100, 30);
    h.keys("3 down down b");
    h.app.status = None;
    assert_snapshot!("reference_signals", h.screen());
}

#[test]
fn j1939_grouped() {
    let mut h = Harness::with(130, 26, &["j1939.log"]);
    h.command("protocol j1939");
    h.keys("end G");
    h.app.status = None;
    assert_snapshot!("j1939_grouped", h.screen());
    h.keys("G v");
    h.command("filter pgn:0xFECA | pgn:0xD300 | pgn:0xF004");
    h.app.status = None;
    assert_snapshot!("j1939_trace_with_transport", h.screen());
}

#[test]
fn merge_view() {
    let mut h = annotated(120, 30);
    let dbc = std::env::temp_dir().join(format!("cantilever-snap-{}", std::process::id())).join("vendor.dbc");
    std::fs::create_dir_all(dbc.parent().unwrap()).unwrap();
    std::fs::write(
        &dbc,
        "VERSION \"\"\n\nBU_: ECM\n\nBO_ 416 BrakePedal: 8 ECM\n SG_ PedalPos : 8|8@1+ (0.4,0) [0|100] \"%\" Vector__XXX\n SG_ Counter : 24|8@1+ (1,0) [0|0] \"\" Vector__XXX\n\nBO_ 201 EngineData: 8 ECM\n",
    )
    .unwrap();
    h.command(&format!("import dbc {}", dbc.display()));
    std::fs::remove_dir_all(dbc.parent().unwrap()).unwrap();
    assert_snapshot!("merge_view", h.screen());
}

#[test]
fn empty_and_narrow() {
    let mut h = Harness::new(100, 16);
    assert_snapshot!("empty_session", h.screen());
    // The whole hint of the open dialog fits, also at the reference width.
    h.keys("o");
    assert_snapshot!("open_dialog", h.screen());
    let mut h = Harness::with(80, 20, &["idle.log"]);
    h.keys("end");
    assert_snapshot!("narrow_playback", h.screen());
}

/// 100×30 is the smallest size the specification promises to be fully usable.
#[test]
fn reference_size_100x30() {
    let mut h = annotated(100, 30);
    h.command("goto 3");
    assert_snapshot!("reference_playback", h.screen());
    h.keys("v");
    assert_snapshot!("reference_trace", h.screen());
    h.keys("v 2");
    assert_snapshot!("reference_compare", h.screen());
    h.keys("enter");
    assert_snapshot!("reference_compare_detail", h.screen());
    h.keys("esc 1 B");
    assert_snapshot!("reference_bit_inspector", h.screen());
}

#[test]
fn capture_view() {
    let mut h = Harness::with(120, 30, &["brake.log", "idle.log", "mixed.log"]);
    h.command("bitrate 3 500k");
    h.command("offset 3 -1.25s");
    h.keys("0 down down");
    h.app.status = None;
    assert_snapshot!("capture_view", h.screen());
    // Nothing open, at the reference size.
    let mut h = Harness::new(100, 30);
    h.keys("0");
    assert_snapshot!("capture_view_empty", h.screen());
}

/// What a session looks like before anything is asked for: the table has the whole width.
#[test]
fn playback_without_the_inspector() {
    let mut h = Harness::with(120, 20, &["brake.log", "idle.log"]);
    h.keys("g").text("3").keys("enter");
    assert_snapshot!("playback_default", h.screen());
}

#[test]
fn live_capture() {
    // The dialog, with an adapter that was set up before and is down.
    let bench = Arc::new(Bench::locked(&["can0", "can1", "vcan0"], "hunter2"));
    let mut h = Harness::new(110, 30);
    h.app.can = bench.clone();
    h.keys("L down ctrl-u").text("500k").keys("down down space");
    assert_snapshot!("live_dialog", h.screen());
    // Setting it up takes root: sudo waits for a finger first, and then asks for a password.
    bench.state().finger = true;
    h.keys("enter");
    h.until("sudo to speak", |app| matches!(app.popups.last(), Some(Popup::Secret(_))));
    bench.reader_gives_up();
    h.until("sudo to ask", |app| matches!(app.popups.last(), Some(Popup::Secret(p)) if p.asked));
    h.text("secret");
    assert_snapshot!("sudo_prompt", h.screen());
    h.keys("esc esc");

    // A capture in progress, in each view.
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(100, 30, &bench, "snapshot");
    h.keys("L enter");
    let mut frames: Vec<(u64, u32, Vec<u8>)> = Vec::new();
    for ms in (0..3000u64).step_by(10) {
        let ramp = (ms / 20) as u8;
        frames.push((ms * 1000, 0x0C9, vec![0x0E, ramp, 0x00, (ms / 500) as u8]));
        if ms % 20 == 0 {
            frames.push((ms * 1000 + 300, 0x1A0, vec![(ms >= 1500) as u8, ramp.min(90), 0x00, (ms / 20) as u8]));
        }
        if ms % 100 == 0 {
            frames.push((ms * 1000 + 600, 0x18FE_F100, vec![0x12, 0x34, 0x56, 0x78, 0, 0, 0, 0]));
        }
    }
    let frames: Vec<(u64, u32, &[u8])> = frames.iter().map(|(at, id, data)| (*at, *id, data.as_slice())).collect();
    bench.hear("vcan0", &frames);
    h.tick(33);
    h.app.status = None;
    assert_snapshot!("live_playback", h.screen());
    h.keys("down 3");
    assert_snapshot!("live_signals", h.screen());
    h.keys("2");
    assert_snapshot!("live_compare", h.screen());
    // And where captures are looked after: the recording among them, and the interface it is read from.
    h.keys("0 tab");
    assert_snapshot!("live_capture_view", h.screen());
}

#[test]
fn dtc_view() {
    // A truck whose engine lists two trouble codes at this moment, with what a table said they are.
    let mut h = Harness::with(120, 34, &["dtc.log"]);
    h.command("protocol j1939");
    h.command(&format!("import dtc {}", data("dtc_codes.csv").display()));
    h.command("j1939-nodes");
    h.command("goto 5.5");
    h.app.status = None;
    h.keys("4");
    assert_snapshot!("dtc_view", h.screen());
    h.keys("enter");
    assert_snapshot!("dtc_editor", h.screen());
    h.keys("esc ?");
    assert_snapshot!("help_dtc_tab", h.screen());
    // The reference size, later in the capture: an inactive code, one that flashes its lamp, one that is
    // only defined, and an SPN nobody has named.
    let mut h = Harness::with(100, 30, &["dtc.log"]);
    h.command("protocol j1939");
    h.command(&format!("import dtc {}", data("dtc_codes.csv").display()));
    h.keys("4 a").text("84").keys("down").text("2").keys("down down").text("Speed sensor erratic").keys("enter");
    h.command("goto 9");
    h.app.status = None;
    h.keys("home");
    assert_snapshot!("reference_dtc", h.screen());
    let mut h = Harness::new(100, 20);
    h.keys("4");
    assert_snapshot!("dtc_view_empty", h.screen());
}
