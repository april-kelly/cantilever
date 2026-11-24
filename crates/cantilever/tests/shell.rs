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

/// The help dialog, which is the dialog on top.
fn help(h: &Harness) -> &cantilever::help::Help {
    match h.app.popups.last() {
        Some(cantilever::popup::Popup::Help(help)) => help,
        _ => panic!("the help is not on top"),
    }
}

/// The tab the help shows.
fn help_tab(h: &Harness) -> &'static str {
    help(h).tabs[help(h).tab].title
}

/// The words the tab on display has for `keys`, wherever on it they are.
fn help_line(h: &Harness, keys: &str) -> Vec<String> {
    let tab = &help(h).tabs[help(h).tab];
    tab.sections.iter().flat_map(|s| &s.entries).filter(|e| e.keys == keys).map(|e| e.text.clone()).collect()
}

#[test]
fn help_is_in_tabs_by_subject() {
    let mut h = Harness::with(120, 40, &["idle.log"]);
    h.keys("?");
    // It opens on the tab of the view it was asked for in, with every tab in sight.
    assert_eq!(help_tab(&h), "Playback");
    let s = h.screen();
    let tabs = s.lines().find(|l| l.contains(" General ")).expect("a row of tabs");
    for title in ["General", "Capture", "Playback", "Annotate", "Compare", "Signals", "Filter", "Commands"] {
        assert!(tabs.contains(&format!(" {title} ")), "{title} is missing from {tabs}");
    }
    // What belongs together stands together, under a heading, the sections side by side.
    let row = |s: &str, text: &str| {
        s.lines().find(|l| l.contains(text)).unwrap_or_else(|| panic!("no {text}\n{s}")).to_string()
    };
    assert!(row(&s, "Transport").contains("Monitor and Trace"), "two columns\n{s}");
    assert!(row(&s, "Play or pause").contains("Space") && row(&s, "Stop and rewind").contains("Backspace"), "{s}");
    for heading in ["Seeking and stepping", "Bookmarks", "Several captures", "J1939"] {
        assert!(s.contains(heading), "{heading}\n{s}");
    }
    assert!(row(&s, "Seek 10 s forward").contains("Shift-→") && s.contains("Step one frame forward"), "{s}");
    assert!(!s.contains("Tag the selected") && !s.contains(":export"), "one subject at a time\n{s}");

    // ← → turn the tabs, and go around the ends.
    h.keys("right");
    assert_eq!(help_tab(&h), "Annotate");
    let s = h.screen();
    assert!(
        row(&s, "Tag the selected message(s)").contains(" t ")
            && s.contains("Inspector")
            && s.contains("Bit inspector"),
        "{s}"
    );
    assert!(help_line(&h, "Del").contains(&"Delete the tag from the project, wherever it is used".to_string()));
    h.keys("left left");
    assert_eq!(help_tab(&h), "Capture");
    let s = h.screen();
    assert!(row(&s, "Capture live from a CAN interface").contains(" L "), "{s}");
    assert!(s.contains("Live capture dialog") && s.contains("Remove the capture from the project"), "{s}");
    h.keys("left");
    assert_eq!(help_tab(&h), "General");
    let s = h.screen();
    assert!(
        row(&s, "Switch to the Capture view").contains(" 0 ") && row(&s, "Save the project").contains("Ctrl-s"),
        "{s}"
    );
    assert!(s.contains("config.toml"), "{s}");
    h.keys("left");
    assert_eq!(help_tab(&h), "Commands");
    let s = h.screen();
    assert!(
        s.contains("Project and files") && s.contains(":export dbc [file]") && s.contains(":live [interface|stop]"),
        "{s}"
    );
    // A tab longer than the dialog scrolls, and says where in it this is.
    assert_eq!(help(&h).scroll, 0);
    assert!(s.contains(" of 5") && !s.contains(":help [words]"), "{s}");
    h.keys("pagedown down");
    assert!(help(&h).scroll > 10);
    h.keys("end");
    let s = h.screen();
    assert!(s.contains(":help [words]") && s.contains("Typing them") && !s.contains(":export dbc [file]"), "{s}");
    let end = help(&h).scroll;
    h.keys("down down");
    h.screen();
    assert_eq!(help(&h).scroll, end, "no further than the end");
    h.keys("up");
    h.screen();
    assert_eq!(help(&h).scroll, end - 1);
    h.keys("home tab");
    assert_eq!((help_tab(&h), help(&h).scroll), ("General", 0));
    h.keys("shift-tab left");
    assert_eq!(help_tab(&h), "Filter");
    assert!(h.screen().contains("id:0x100-0x1FF") && h.screen().contains("data[1]&0x80"), "{}", h.screen());
    h.keys("esc");
    assert!(h.app.popups.is_empty());

    // Each view has its tab, and the help opens on it; in the Inspector it is about annotating.
    h.keys("2 ?");
    assert_eq!(help_tab(&h), "Compare");
    assert!(h.screen().contains("Make this capture the reference") && h.screen().contains("Message diff"));
    h.keys("q");
    assert!(h.app.popups.is_empty() && !h.app.quit, "q closes the help, not the program");
    h.keys("0 ?");
    assert_eq!(help_tab(&h), "Capture");
    h.keys("? 1 enter ?");
    assert_eq!((h.app.focus, help_tab(&h)), (Focus::Inspector, "Annotate"));
    h.keys("esc esc B ?");
    assert_eq!((h.app.popups.len(), help_tab(&h)), (2, "Annotate"));
    h.keys("esc esc");
    h.command("help");
    assert_eq!((h.app.popups.len(), help_tab(&h)), (1, "Playback"));
    h.keys("esc");

    // On a screen that has no room for two columns, or for all the tabs, it is all still there.
    for (w, hgt) in [(100, 30), (80, 24), (60, 16), (40, 10)] {
        let mut h = Harness::with(w, hgt, &["idle.log"]);
        h.keys("?");
        let mut seen = String::new();
        for _ in 0..40 {
            seen.push_str(&h.screen());
            h.keys("pagedown");
        }
        // (Words that do not fit a narrow dialog go on in the next row.)
        assert!(seen.contains("Play or pause") && seen.contains("Fold or unfold"), "{w}x{hgt}\n{seen}");
        assert!(seen.lines().all(|l| l.chars().count() <= w as usize));
        // Every tab can be turned to, and shows in the row of tabs when it is the one on display.
        for title in ["Annotate", "Compare", "Signals", "DTC", "Filter", "Commands", "General", "Capture", "Playback"] {
            h.keys("right");
            assert_eq!(help_tab(&h), title);
            assert!(
                h.screen().lines().any(|l| l.contains(&format!(" {title} "))),
                "{title} at {w}x{hgt}\n{}",
                h.screen()
            );
        }
    }
}

#[test]
fn help_can_be_searched() {
    let mut h = Harness::with(120, 40, &["idle.log"]);
    h.keys("?");
    assert!(h.screen().contains("/ search all tabs"), "{}", h.screen());
    // / searches every tab at once; what is found is listed under the tab and heading it is from.
    h.keys("/").text("bookmark");
    assert!(help(&h).typing && help(&h).searching());
    let s = h.screen();
    assert!(s.contains("Playback · Bookmarks") && s.contains("Commands · Annotations"), "{s}");
    assert!(s.contains("Bookmark the playhead") && s.contains(":bookmarks"), "{s}");
    assert!(!s.contains("Play or pause"), "only what was found\n{s}");
    let count = help(&h).found().len();
    assert!(s.contains(&format!("{count} lines")), "{s}");
    // More words narrow it down; the letters of the keys that scroll and close are letters here.
    h.text(" jump q");
    assert_eq!(help(&h).query.value(), "bookmark jump q");
    assert!(h.screen().contains("Nothing in the help has `bookmark jump q`."), "{}", h.screen());
    h.keys("backspace backspace");
    let s = h.screen();
    assert!(
        s.contains("Jump to the next bookmark") && !s.contains("Bookmark the playhead") && s.contains("2 lines"),
        "{s}"
    );
    // Enter keeps what was found, to scroll it with the keys of the help; / goes on typing.
    h.keys("enter");
    assert!(!help(&h).typing && help(&h).searching());
    h.keys("j k /").text("s");
    assert_eq!(help(&h).query.value(), "bookmark jumps");
    // Esc leaves the search for the tab it was started from, and only then closes the help.
    h.keys("esc");
    assert!(!help(&h).searching() && !help(&h).typing);
    assert_eq!(help_tab(&h), "Playback");
    assert!(h.screen().contains("Play or pause"));
    h.keys("/").text("tag").keys("enter esc");
    assert_eq!(h.app.popups.len(), 1, "the first Esc was for the search");
    h.keys("esc");
    assert!(h.app.popups.is_empty());

    // A key is found by its name: what it does in each view, and nothing else.
    h.keys("? /").text("s");
    let s = h.screen();
    assert!(s.contains("Playback · Monitor and Trace") && s.contains("Compare · The table"), "{s}");
    assert!(s.contains("Signals · Type and scale") && s.contains("Set the scale factor"), "{s}");
    assert!(!s.contains("Save the project"), "{s}");
    h.keys("ctrl-u").text("ctrl-s");
    let s = h.screen();
    assert!(s.contains("General · The session") && s.contains("Save the project"), "{s}");
    // Turning to a tab leaves the search too.
    h.keys("enter right");
    assert!(!help(&h).searching());
    assert_eq!(help_tab(&h), "Annotate");
    h.keys("esc");

    // Pasted text is searched for, and :help with words opens the help on what they find.
    h.keys("? /");
    h.app.popup_paste("reference");
    assert_eq!(help(&h).query.value(), "reference");
    h.keys("esc esc");
    h.command("help split interface");
    assert!(help(&h).searching() && !help(&h).typing);
    let s = h.screen();
    assert!(s.contains("Split the capture into one per interface") && s.contains(":split-iface [capture]"), "{s}");
    h.keys("esc esc");
    assert!(h.app.popups.is_empty());
}

#[test]
fn help_says_what_does_not_work_in_the_view() {
    // The Signals view uses t for the type of a signal: tagging is said not to work there.
    let mut h = Harness::with(120, 40, &["brake.log"]);
    h.keys("3 ?");
    assert_eq!(help_tab(&h), "Signals");
    h.keys("left left");
    assert_eq!(help_tab(&h), "Annotate");
    assert_eq!(help_line(&h, "t")[0], "Tag the selected message(s) (not in the Signals view)");
    assert_eq!(help_line(&h, "d")[0], "Edit the description", "d describes there as it does elsewhere");
    assert!(h.screen().contains("(not in the"), "{}", h.screen());
    h.keys("esc 1 ? right");
    assert_eq!(help_line(&h, "t")[0], "Tag the selected message(s)");
    assert!(!h.screen().contains("(not in"), "{}", h.screen());
    // Keys of one's own are what the help shows.
    let mut h = Harness::with(120, 40, &["brake.log"]);
    let o = |c: &str, k: &str, a: &str| (c.to_string(), k.to_string(), a.to_string());
    h.app.keymap =
        cantilever::keymap::Keymap::with_overrides(&[o("playback", "p", "play-pause"), o("global", "f1", "help")])
            .unwrap();
    h.keys("f1");
    let s = h.screen();
    assert!(s.lines().any(|l| l.contains("p Space") && l.contains("Play or pause")), "{s}");
    h.keys("left left");
    assert!(
        h.screen().lines().any(|l| l.contains("? F1") && l.contains("Show the keys and commands")),
        "{}",
        h.screen()
    );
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
    let tab = |h: &Harness, view: View| h.app.layout.tabs.iter().find(|(_, v)| *v == view).expect("a tab").0;
    let compare_tab = tab(&h, View::Compare);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), compare_tab.x + 2, compare_tab.y);
    assert_eq!(h.app.view, View::Compare);
    h.screen();
    let table = h.app.layout.strips[0];
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), table.x + 4, table.y + 1);
    assert_eq!(h.app.sel_key, Some(MessageKey::standard(0x4B0)), "second row of the diff-sorted table");
    let capture_tab = tab(&h, View::Capture);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), capture_tab.x + 2, capture_tab.y);
    assert_eq!(h.app.view, View::Capture);
    let playback_tab = tab(&h, View::Playback);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), playback_tab.x + 2, playback_tab.y);
    assert_eq!(h.app.view, View::Playback);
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
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), compare_tab.x + 2, compare_tab.y);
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
        tiny.keys("space v 2 enter ? esc 0 tab ? / g esc esc 1 enter");
        tiny.screen();
    }
    // Every screen survives odd sizes without panicking.
    for (w, hgt) in [(40, 10), (41, 11), (55, 14), (99, 30), (100, 30), (200, 60)] {
        let mut h = Harness::with(w, hgt, &["idle.log", "brake.log", "mixed.log"]);
        for keys in [
            "space", "v", "c", "c", "2", "enter", "esc", "1", "B", "esc", "E", "esc", "C", "esc", "?", "/", "s", "esc",
            "esc", "t", "esc", "d", "esc", "S", "esc", "G", "J", "0", "tab", "?", "left", "end", "esc", "1", "enter",
            "up", "up", "esc",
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
