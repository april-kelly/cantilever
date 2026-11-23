//! Snapshot tests of rendered screens (ratatui `TestBackend` + insta).
//!
//! Review changes with `cargo insta review`, or accept them all with
//! `INSTA_UPDATE=always cargo test -p cantilever --test snapshots`.

mod common;

use cantilever_core::MessageKey;
use common::Harness;
use insta::assert_snapshot;

const BRAKE: MessageKey = MessageKey::standard(0x1A0);

/// The brake capture with a named, tagged, described message and two signals.
fn annotated(width: u16, height: u16) -> Harness {
    let mut h = Harness::with(width, height, &["brake.log", "idle.log"]);
    h.app.sel_key = Some(BRAKE);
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
}

#[test]
fn compare_table_and_detail() {
    let mut h = annotated(130, 24);
    h.keys("2");
    assert_snapshot!("compare_table", h.screen());
    h.keys("down down down enter down V");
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
    h.keys("esc :").text("offset 2 -1.25s");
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
