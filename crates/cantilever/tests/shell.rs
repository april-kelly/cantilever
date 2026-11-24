//! The frame around the views: help, commands, mouse, small terminals, startup states.

mod common;

use cantilever::app::{Focus, View};
use cantilever::input;
use cantilever_core::MessageKey;
use cantilever_core::playback::PlayState;
use common::{Harness, data};
use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

fn mouse(h: &mut Harness, kind: MouseEventKind, column: u16, row: u16) {
    input::handle_event(&mut h.app, Event::Mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }));
}

#[test]
fn empty_session_explains_itself() {
    let mut h = Harness::new(100, 30);
    let s = h.screen();
    assert!(s.contains("No capture open.") && s.contains("o  open a candump log"), "{s}");
    assert!(s.contains("■ STOPPED"), "{s}");
    // Nothing to play, nothing to annotate: keys answer politely.
    h.keys("space");
    assert!(h.status().contains("Open a capture first"), "{}", h.status());
    h.keys("t");
    assert!(h.status().contains("Select a message first"), "{}", h.status());
    h.keys("B n d S N . , > < m ' A z } { P");
    assert!(h.app.popups.is_empty());
    h.keys("2");
    assert!(h.screen().contains("Open one or more captures to compare"), "{}", h.screen());
    h.keys("enter y F s R p esc 1");
    assert_eq!(h.app.view, View::Playback);
}

#[test]
fn open_dialog_with_completion_and_errors() {
    let mut h = Harness::new(110, 30);
    h.keys("o");
    assert!(h.screen().contains("Open capture"));
    let dir = data("");
    let partial = format!("{}/idl", dir.display());
    h.text(&partial).keys("tab");
    let s = h.screen();
    assert!(s.contains("idle.log") && s.contains("idle.log.gz"), "candidates are listed\n{s}");
    // Tab completed the common part (idle.log); a wrong name is refused in place.
    h.text("x").keys("enter");
    assert!(h.screen().contains("no such file: /"), "{}", h.screen());
    h.keys("backspace enter");
    assert!(h.app.popups.is_empty());
    h.app.wait_for_loads();
    assert_eq!(h.app.ready_slots().len(), 1);
    assert_eq!(h.app.label(0), "idle");
    // Loading a file that is not a candump log reports why.
    h.command(&format!("open {}", data("j1939_names.csv").display()));
    h.app.wait_for_loads();
    assert!(h.status().contains("no CAN frames found"), "{}", h.status());
    h.keys("C");
    assert!(h.screen().contains("failed:"), "{}", h.screen());
    h.keys("down i");
    assert!(h.screen().contains("Load error"), "{}", h.screen());
    h.keys("esc d y esc");
    assert_eq!(h.app.project.captures.len(), 1);
    // A second file with the same name gets a distinct label.
    h.command(&format!("open {}", data("idle.log.gz").display()));
    h.app.wait_for_loads();
    assert_eq!(h.app.label(1), "idle-2");
}

/// What a dialog says: the rows between its side borders, as one line of text.
fn dialog_text(screen: &str) -> String {
    let rows: Vec<&str> = screen
        .lines()
        .filter_map(|l| {
            // The focused table behind the dialog is drawn with the same border.
            let parts: Vec<&str> = l.split('┃').collect();
            parts.get(if parts.len() > 3 { 2 } else { 1 }).copied()
        })
        .collect();
    rows.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn open_dialog_shows_its_instructions_in_full() {
    for (w, hgt) in [(80, 24), (100, 30), (110, 30), (200, 60)] {
        let mut h = Harness::new(w, hgt);
        h.keys("o");
        let Some(cantilever::popup::Popup::Prompt(p)) = h.app.popups.last() else { panic!("no open dialog") };
        let hint = p.hint.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(hint.contains(".dbc") && hint.contains("Tab completes"), "{hint}");
        let s = h.screen();
        assert!(dialog_text(&s).contains(&hint), "the hint is cut off at {w}x{hgt}\n{s}");
        assert!(s.lines().all(|l| l.chars().count() <= w as usize));
        // An error replaces the hint and is shown in full as well, however long the path.
        let missing = format!("{}/no/such/directory/{}/capture.log", data("").display(), "deeper/".repeat(12));
        h.text(&missing).keys("enter");
        let s = h.screen();
        assert!(dialog_text(&s).replace(' ', "").contains(&format!("nosuchfile:{missing}")), "{w}x{hgt}\n{s}");
        // So are more Tab candidates than fit on one row.
        h.keys("ctrl-u").text(&format!("{}/", data("").display())).keys("tab");
        let s = dialog_text(&h.screen());
        for name in ["brake.log", "brake.log.zst", "generate.py", "idle.log.gz", "j1939_names.csv", "mixed.log"] {
            assert!(s.contains(name), "{name} is missing at {w}x{hgt}\n{}", h.screen());
        }
    }
}

#[test]
fn open_command_resolves_relative_paths() {
    // Tests run in the package directory; the sample logs are two levels up.
    let cwd = std::env::current_dir().unwrap();
    assert!(cwd.join("../../tests/data/idle.log").is_file(), "unexpected working directory {}", cwd.display());
    let logs = cwd.parent().unwrap().parent().unwrap().join("tests/data");
    let mut h = Harness::new(110, 30);
    for (typed, file) in [
        ("../../tests/data/idle.log", "idle.log"),
        ("./../../tests/data/brake.log", "brake.log"),
        ("../../tests/data/../data/./mixed.log", "mixed.log"),
        ("tests/../../../tests/data/idle.log.gz", "idle.log.gz"),
    ] {
        h.command(&format!("open {typed}"));
        h.app.wait_for_loads();
        assert!(h.status().starts_with("Loaded "), "{typed}: {}", h.status());
        // The project keeps a clean absolute path, whatever was typed.
        assert_eq!(h.app.project.captures.last().unwrap().path, logs.join(file), "{typed}");
    }
    assert_eq!(h.app.ready_slots().len(), 4);
    // Several at once, relative and absolute mixed.
    h.command(&format!("open ../../tests/data/j1939.log {}", data("idle.log.gz").display()));
    h.app.wait_for_loads();
    assert_eq!(h.app.ready_slots().len(), 6);
    assert_eq!(h.app.project.captures[4].path, logs.join("j1939.log"));
    // A relative path that leads nowhere says where it was looked for and opens nothing.
    h.command("open ../../tests/data/idle.log ../tests/data/idle.log");
    assert_eq!(
        h.status(),
        format!("no such file: ../tests/data/idle.log (relative to {})", cwd.display()),
        "{}",
        h.status()
    );
    h.command("open ../../tests/data");
    assert!(h.status().starts_with("is a directory: ../../tests/data (relative to "), "{}", h.status());
    h.command("open");
    assert!(h.status().contains("usage: :open"), "{}", h.status());
    assert_eq!(h.app.project.captures.len(), 6);
    // Tab completes relative paths on the command line and in the dialog.
    h.keys(":").text("open ../../tests/data/bra").keys("tab");
    let last = h.screen().lines().last().unwrap().to_string();
    assert!(last.starts_with(":open ../../tests/data/brake.log") && last.contains("brake.log.zst"), "{last}");
    h.keys("esc o ctrl-u").text("../../tests/data/mix").keys("tab enter");
    h.app.wait_for_loads();
    assert_eq!(h.app.project.captures.last().unwrap().path, logs.join("mixed.log"));
    // A project saved elsewhere refers to the logs directly, not by way of this directory,
    // and finds them again.
    let dir = std::env::temp_dir().join(format!("cantilever-it-relative-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let project = dir.join("relative.cantilever.toml");
    h.command(&format!("w {}", project.display()));
    let toml = std::fs::read_to_string(&project).unwrap();
    let mut again = Harness::new(110, 30);
    again.app.open_project(&project).unwrap();
    again.app.wait_for_loads();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(toml.contains("tests/data/idle.log\"") && !toml.contains("crates"), "{toml}");
    assert_eq!(again.app.ready_slots().len(), 7);
}

#[test]
fn loading_shows_progress_then_the_capture() {
    let mut h = Harness::new(110, 30);
    h.app.add_capture_path(&data("idle.log"), None);
    // Before the worker has delivered, the slot is loading (or already done on a fast machine).
    let s = h.screen();
    assert!(s.contains("Loading idle") || s.contains("loading…") || s.contains("Messages (live state)"), "{s}");
    assert!(h.app.animating() || !h.app.is_loading());
    h.app.wait_for_loads();
    assert!(h.status().contains("Loaded idle: 1125 frames, 6 IDs"), "{}", h.status());
    assert!(!h.app.is_loading());
    assert!(h.screen().contains("Messages (live state)"));
}

#[test]
fn help_lists_keys_and_commands() {
    let mut h = Harness::with(110, 40, &["idle.log"]);
    h.keys("?");
    let s = h.screen();
    assert!(s.contains("Help") && s.contains("Playback view") && s.contains("Stop and rewind"), "{s}");
    assert!(s.contains("Shift-→") && s.contains("Step one frame forward"), "{s}");
    // Further down: keys that work everywhere.
    h.keys("pagedown pagedown down");
    let s = h.screen();
    assert!(s.contains("Space") && s.contains("Play or pause"), "{s}");
    assert!(s.contains("Capture live from a CAN interface"), "{s}");
    // Scroll to the end: commands and filter syntax.
    h.keys("end");
    let s = h.screen();
    assert!(s.contains(":export dbc [file]") && s.contains("config.toml"), "{s}");
    h.keys("home pagedown pagedown");
    h.keys("esc");
    assert!(h.app.popups.is_empty());
    // Compare has its own section.
    h.keys("2 ?");
    assert!(h.screen().contains("Compare view") && h.screen().contains("Make this capture the reference"));
    h.keys("q");
    assert!(h.app.popups.is_empty() && !h.app.quit, "q closes the help, not the program");
    h.command("help");
    assert_eq!(h.app.popups.len(), 1);
}

#[test]
fn command_line_completion_and_errors() {
    let mut h = Harness::with(110, 30, &["idle.log"]);
    h.keys(":").text("exp").keys("tab");
    assert_eq!(h.screen().lines().last().unwrap(), ":export", "{}", h.screen());
    let Some(cantilever::popup::Popup::Prompt(p)) = h.app.popups.last() else { panic!("command line closed") };
    assert_eq!(p.input.value(), "export ", "a unique completion adds a space");
    h.keys("esc :").text("s").keys("tab");
    let last = h.screen().lines().last().unwrap().to_string();
    assert!(
        last.contains("set") && last.contains("speed") && last.contains("split-iface") && last.contains("stop"),
        "{last}"
    );
    h.keys("esc");
    h.command("frobnicate");
    assert!(h.status().contains("unknown command `frobnicate`"), "{}", h.status());
    h.command("offset");
    assert!(h.status().contains("usage: :offset"), "{}", h.status());
    h.command("set theme neon");
    assert!(h.status().contains("themes:"), "{}", h.status());
    h.command("set theme 256");
    assert_eq!(h.app.theme.mode, cantilever::theme::ColourMode::Indexed);
    h.command("set fps 60");
    assert_eq!(h.app.config.fps, 60);
    h.command("set rate-threshold 25");
    h.keys("2 F F F F");
    assert!(h.screen().contains("Rate changed > 25%"));
    h.command("label 1 baseline");
    assert_eq!(h.app.label(0), "baseline");
    h.command("close baseline");
    assert!(h.app.project.captures.is_empty());
    h.command("close");
    assert!(h.status().contains("no capture is open"), "{}", h.status());
    // Path completion on the command line.
    h.keys(":").text(&format!("open {}/bra", data("").display())).keys("tab");
    assert!(h.screen().lines().last().unwrap().contains("brake.log"), "{}", h.screen());
    h.keys("esc");
}

#[test]
fn mouse_selects_scrolls_and_seeks() {
    let mut h = Harness::with(120, 34, &["idle.log", "brake.log"]);
    h.screen();
    // Click the third body row of the table.
    let strip = h.app.layout.strips[0];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), strip.x + 5, strip.y + 2);
    assert_eq!(h.app.sel_key, Some(MessageKey::standard(0x3E8)));
    mouse(&mut h, MouseEventKind::ScrollDown, strip.x + 5, strip.y + 2);
    assert_eq!(h.app.sel_key.unwrap().id, 0x18FEF100);
    mouse(&mut h, MouseEventKind::ScrollUp, strip.x + 5, strip.y + 2);
    assert_eq!(h.app.sel_key, Some(MessageKey::standard(0x3E8)));
    // Click and drag on the scrubber.
    let bar = h.app.layout.scrubber;
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), bar.x + bar.width / 2, bar.y);
    let mid = h.app.engine.playhead_us();
    let end = h.app.engine.extent().end_us;
    assert!(mid > end * 4 / 10 && mid < end * 6 / 10, "{mid}");
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), bar.x + bar.width - 1, bar.y);
    assert_eq!(h.app.engine.playhead_us(), end);
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), bar.x, bar.y);
    assert_eq!(h.app.engine.playhead_us(), 0);
    // Tabs and the Inspector.
    let (compare_tab, _) = h.app.layout.tabs[1];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), compare_tab.x + 2, compare_tab.y);
    assert_eq!(h.app.view, View::Compare);
    h.screen();
    let table = h.app.layout.strips[0];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), table.x + 4, table.y + 1);
    assert_eq!(h.app.sel_key, Some(MessageKey::standard(0x4B0)), "second row of the diff-sorted table");
    let (playback_tab, _) = h.app.layout.tabs[0];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), playback_tab.x + 2, playback_tab.y);
    h.screen();
    // The Inspector is not there to be clicked until it is shown.
    assert_eq!(h.app.layout.inspector.width, 0);
    h.keys("i");
    h.screen();
    let insp = h.app.layout.inspector;
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), insp.x + 3, insp.y + 3);
    assert_eq!(h.app.focus, Focus::Inspector);
    // Trace rows are clickable too; dialogs swallow the mouse.
    h.keys("esc end v");
    h.screen();
    let strip = h.app.layout.strips[0];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), strip.x + 5, strip.bottom() - 3);
    assert_eq!(h.app.playback.traces[0].cursor, 2);
    assert!(!h.app.playback.traces[0].follow);
    h.keys("?");
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), 1, 0);
    assert_eq!(h.app.view, View::Playback);
}

#[test]
fn small_and_tiny_terminals() {
    let mut h = Harness::with(80, 24, &["idle.log", "brake.log"]);
    let s = h.screen();
    assert!(!s.contains("Inspector"), "the Inspector collapses below 100 columns\n{s}");
    assert!(s.contains("Messages (live state)") && s.contains("Transport"), "{s}");
    assert!(s.lines().all(|l| l.chars().count() <= 80));
    // Focusing the Inspector brings it back even when narrow.
    h.keys("enter");
    assert!(h.screen().contains("Inspector"));
    h.keys("esc 2");
    let s = h.screen();
    assert!(s.contains("● idle (ref)") && s.contains("Count"), "{s}");
    h.keys("enter");
    assert!(h.screen().contains("Message diff"));
    h.keys("esc 1 B");
    assert!(h.screen().contains("Bits"));
    h.keys("esc ? esc E esc t esc C esc");

    for (w, hgt) in [(39, 20), (60, 9), (10, 3), (1, 1)] {
        let mut tiny = Harness::with(w, hgt, &["idle.log"]);
        let s = tiny.screen();
        assert!(s.contains("cantilever needs") || w < 20, "{s}");
        tiny.keys("space v 2 enter ? esc");
        tiny.screen();
    }
    // Every screen survives odd sizes without panicking.
    for (w, hgt) in [(40, 10), (41, 11), (55, 14), (99, 30), (100, 30), (200, 60)] {
        let mut h = Harness::with(w, hgt, &["idle.log", "brake.log", "mixed.log"]);
        for keys in [
            "space", "v", "c", "c", "2", "enter", "esc", "1", "B", "esc", "E", "esc", "C", "esc", "?", "esc", "t",
            "esc", "d", "esc", "S", "esc", "G", "J",
        ] {
            h.keys(keys).tick(50);
            h.screen();
        }
    }
}

#[test]
fn undo_redo_messages_and_limits() {
    let mut h = Harness::with(110, 30, &["idle.log"]);
    h.keys("u");
    assert!(h.status().contains("Nothing to undo"));
    h.keys("ctrl-r");
    assert!(h.status().contains("Nothing to redo"));
    h.keys("n").text("A").keys("enter u");
    assert!(h.status().contains("Undid: rename"), "{}", h.status());
    h.command("redo");
    assert_eq!(h.app.project.name(h.app.sel_key.unwrap()), Some("A"));
    assert_eq!(h.app.engine.state(), PlayState::Stopped);
}

#[test]
fn status_messages_expire() {
    let mut h = Harness::with(110, 30, &["idle.log"]);
    h.keys("x");
    assert!(!h.status().is_empty());
    assert!(h.screen().lines().last().unwrap().contains("Hiding IDs"));
    h.tick(6000);
    assert!(h.status().is_empty());
    // With no message the last line shows key hints.
    assert!(h.screen().lines().last().unwrap().contains("play/pause"));
}
