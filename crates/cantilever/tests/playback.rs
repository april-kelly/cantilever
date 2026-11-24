//! Playback view: transport, monitor, trace, filtering, multi-capture modes.

mod common;

use cantilever::app::{DisplayMode, Focus, SortKey, View};
use cantilever_core::MessageKey;
use cantilever_core::playback::PlayState;
use common::Harness;

const ENGINE: MessageKey = MessageKey::standard(0x0C9);
const BRAKE: MessageKey = MessageKey::standard(0x1A0);
const STATIC: MessageKey = MessageKey::standard(0x3E8);
const LAMP: MessageKey = MessageKey::standard(0x2F0);

fn two() -> Harness {
    Harness::with(120, 34, &["idle.log", "brake.log"])
}

#[test]
fn starts_on_the_first_capture_with_a_selection() {
    let mut h = two();
    assert_eq!(h.app.label(h.app.current), "idle");
    assert_eq!(h.app.sel_key, Some(ENGINE));
    assert_eq!(h.app.engine.state(), PlayState::Stopped);
    assert_eq!(h.app.view, View::Playback);
    assert!(!h.app.dirty);
    let s = h.screen();
    assert!(s.contains("Capture: ● idle"), "{s}");
    assert!(s.contains("■ STOPPED x1"), "{s}");
    assert!(s.contains("Messages (live state)"), "{s}");
    // Every ID of the capture is listed even before playback reaches it.
    for id in ["0C9", "1A0", "3E8", "4B0", "0CF00400", "18FEF100"] {
        assert!(s.contains(id), "missing {id}\n{s}");
    }
    assert!(!s.contains("2F0"), "brake-only ID must not show for idle");
}

#[test]
fn play_pause_and_speeds() {
    let mut h = two();
    h.keys("space").tick(1000);
    assert_eq!(h.app.engine.state(), PlayState::Playing);
    assert_eq!(h.app.engine.playhead_us(), 1_000_000);
    let s = h.screen();
    assert!(s.contains("▶ PLAYING x1    00:01.000 / 00:04.997"), "{s}");
    // 100 Hz and 50 Hz messages show their live rate.
    let engine_row = s.lines().find(|l| l.contains(" 0C9 ")).unwrap();
    assert!(engine_row.contains("  100   8 "), "{engine_row}");
    let brake_row = s.lines().find(|l| l.contains(" 1A0 ")).unwrap();
    assert!(brake_row.contains(" 50.0   8 "), "{brake_row}");

    h.keys("]").tick(500);
    assert_eq!(h.app.engine.speed(), Some(2.0));
    assert_eq!(h.app.engine.playhead_us(), 2_000_000);
    h.keys("[ [").tick(1000);
    assert_eq!(h.app.engine.speed(), Some(0.5));
    assert_eq!(h.app.engine.playhead_us(), 2_500_000);
    h.keys("=");
    assert_eq!(h.app.engine.speed(), Some(1.0));
    h.keys("space").tick(1000);
    assert_eq!(h.app.engine.state(), PlayState::Paused);
    assert_eq!(h.app.engine.playhead_us(), 2_500_000);
    assert!(h.screen().contains("⏸ PAUSED"));

    // All the way up is "max"; playback then finishes within a tick and ends paused at the last frame.
    for _ in 0..12 {
        h.keys("]");
    }
    assert!(h.screen().contains(" max "));
    h.keys("space").tick(1);
    assert_eq!(h.app.engine.state(), PlayState::Paused);
    assert_eq!(h.app.engine.playhead_us(), h.app.engine.extent().end_us);
    h.command("speed 0.25");
    assert_eq!(h.app.engine.speed(), Some(0.25));
    h.command("speed 3");
    assert!(h.status().contains("available speeds"), "{}", h.status());
    // Stop and rewind. (0, which once did that, is the Capture view now.)
    h.keys("backspace");
    assert_eq!((h.app.engine.state(), h.app.engine.playhead_us()), (PlayState::Stopped, 0));
    h.keys("end 0");
    assert_eq!(h.app.view, View::Capture);
    assert_eq!(h.app.engine.playhead_us(), h.app.engine.extent().end_us, "the playhead stays where it was");
    h.keys("1");
    assert_eq!(h.app.view, View::Playback);
}

#[test]
fn seeking_and_goto() {
    let mut h = two();
    h.keys("right right right");
    assert_eq!(h.app.engine.playhead_us(), 3_000_000);
    h.keys("left");
    assert_eq!(h.app.engine.playhead_us(), 2_000_000);
    h.keys("shift-right");
    assert_eq!(h.app.engine.playhead_us(), h.app.engine.extent().end_us, "clamped to the end");
    h.keys("shift-left");
    assert_eq!(h.app.engine.playhead_us(), 0);
    h.keys("end");
    assert_eq!(h.app.engine.playhead_us(), h.app.engine.extent().end_us);
    h.keys("home");
    assert_eq!(h.app.engine.playhead_us(), 0);

    h.keys("g").text("1.5").keys("enter");
    assert_eq!(h.app.engine.playhead_us(), 1_500_000);
    h.keys("g").text("+250ms").keys("enter");
    assert_eq!(h.app.engine.playhead_us(), 1_750_000);
    h.keys("g").text("0:02.5").keys("enter");
    assert_eq!(h.app.engine.playhead_us(), 2_500_000);
    // A bad time keeps the prompt open with an explanation.
    h.keys("g").text("soon").keys("enter");
    let s = h.screen();
    assert!(s.contains("Go to time") && s.contains("is not a time"), "{s}");
    h.keys("esc");
    assert_eq!(h.app.engine.playhead_us(), 2_500_000);
    h.command("goto -1s");
    assert_eq!(h.app.engine.playhead_us(), 1_500_000);
}

#[test]
fn stepping_frames_and_ids() {
    let mut h = two();
    let cap = h.app.capture(0).unwrap().clone();
    h.keys("home");
    let start = h.app.engine.cursor(0);
    h.keys(".");
    assert_eq!(h.app.engine.cursor(0), start + 1);
    assert_eq!(h.app.engine.playhead_us(), cap.frames[start].ts_us);
    h.keys(". .");
    assert_eq!(h.app.engine.cursor(0), start + 3);
    h.keys(",");
    assert_eq!(h.app.engine.cursor(0), start + 2);
    assert_eq!(h.app.engine.state(), PlayState::Paused);

    // Step between frames of the selected (static, 10 Hz) message.
    h.app.sel_key = Some(STATIC);
    let frames = cap.index(STATIC).unwrap().to_vec();
    h.keys("home >");
    let first_after = frames.iter().find(|&&f| f as usize >= start).copied().unwrap();
    assert_eq!(h.app.engine.playhead_us(), cap.frames[first_after as usize].ts_us);
    h.keys("> >");
    let pos = frames.iter().position(|&f| f == first_after).unwrap();
    assert_eq!(h.app.engine.playhead_us(), cap.frames[frames[pos + 2] as usize].ts_us);
    h.keys("<");
    assert_eq!(h.app.engine.playhead_us(), cap.frames[frames[pos + 1] as usize].ts_us);
    h.keys("end >");
    assert!(h.status().contains("No later frame"), "{}", h.status());
}

#[test]
fn looping() {
    let mut h = two();
    h.keys("l");
    assert!(h.app.engine.looping());
    assert!(h.screen().contains(" loop"));
    h.keys("end space").tick(100);
    assert_eq!(h.app.engine.state(), PlayState::Playing, "wrapped around instead of stopping");
    assert!(h.app.engine.playhead_us() < 1_000_000);
    h.keys("l");
    assert!(!h.app.engine.looping());
}

#[test]
fn bookmarks() {
    let mut h = two();
    h.keys("g").text("1.5").keys("enter m").text("pedal goes down").keys("enter");
    h.keys("g").text("4").keys("enter m enter");
    assert_eq!(h.app.project.bookmarks.len(), 2);
    assert_eq!(h.app.project.bookmarks[0].capture, "idle");
    assert_eq!(h.app.project.bookmarks[0].ts_us, 1_500_000);
    assert_eq!(h.app.project.bookmarks[0].note, "pedal goes down");
    assert_eq!(h.app.project.bookmarks[1].note, "");
    assert!(h.app.dirty);
    // Ticks on the scrubber.
    let s = h.screen();
    assert_eq!(s.matches('┿').count(), 1, "one tick visible besides the playhead\n{s}");
    h.keys("home '");
    assert_eq!(h.app.engine.playhead_us(), 1_500_000);
    h.keys("'");
    assert_eq!(h.app.engine.playhead_us(), 4_000_000);
    h.keys("'");
    assert_eq!(h.app.engine.playhead_us(), 1_500_000, "wraps to the first");
    h.keys("\"");
    assert_eq!(h.app.engine.playhead_us(), 4_000_000, "and backwards to the last");

    // The list: jump, edit, delete; all undoable.
    h.command("bookmarks");
    let s = h.screen();
    assert!(
        s.contains("Bookmarks")
            && !s.contains("01:30")
            && s.contains("00:01.500  idle")
            && s.contains("pedal goes down"),
        "{s}"
    );
    h.keys("down d");
    assert_eq!(h.app.project.bookmarks.len(), 1);
    h.keys("e").text("!").keys("enter");
    assert_eq!(h.app.project.bookmarks[0].note, "pedal goes down!");
    h.keys("enter");
    assert_eq!(h.app.engine.playhead_us(), 1_500_000);
    h.keys("u u");
    assert_eq!(h.app.project.bookmarks.len(), 2);
    assert_eq!(h.app.project.bookmarks[0].note, "pedal goes down");
}

#[test]
fn monitor_sorting_static_and_binary() {
    let mut h = two();
    h.keys("end");
    assert_eq!(h.app.playback.sort, SortKey::Id);
    let order = |h: &mut Harness| -> Vec<u32> {
        let slots = h.app.strips()[0].clone();
        h.app.monitor_rows(&slots).iter().map(|r| r.key.id).collect()
    };
    assert_eq!(order(&mut h), vec![0x0C9, 0x1A0, 0x3E8, 0x4B0, 0x0CF00400, 0x18FEF100]);
    h.keys("s s"); // name, then rate
    assert_eq!(h.app.playback.sort, SortKey::Rate);
    assert_eq!(order(&mut h)[0], 0x0C9, "100 Hz first");
    assert_eq!(*order(&mut h).last().unwrap(), 0x4B0, "5 Hz last");
    h.keys("r");
    assert_eq!(order(&mut h)[0], 0x4B0);
    h.keys("r s");
    assert_eq!(h.app.playback.sort, SortKey::Count);
    assert_eq!(order(&mut h)[0], 0x0C9);
    h.keys("s");
    assert_eq!(h.app.playback.sort, SortKey::LastChanged);
    let last = order(&mut h);
    // Messages that never change sort to the bottom of "last changed".
    assert!(last.iter().position(|&i| i == 0x3E8) > last.iter().position(|&i| i == 0x0C9));
    h.keys("s");
    assert_eq!(h.app.playback.sort, SortKey::Id);

    // Hide IDs whose payload never changes.
    h.keys("x");
    let ids = order(&mut h);
    assert!(!ids.contains(&0x3E8) && !ids.contains(&0x18FEF100), "{ids:X?}");
    let s = h.screen();
    assert!(s.contains("static hidden") && s.contains("· 4/6"), "{s}");
    h.keys("x");
    assert_eq!(order(&mut h).len(), 6);

    h.keys("b");
    assert!(h.screen().contains("00010010 00110100 01010110 01111000"), "0x12345678 in binary");
    h.keys("b");
    assert!(h.screen().contains("12 34 56 78"));
}

/// Columns of the Tags column of the Monitor on screen, if it is there:
/// from its header to the column before the Count column, which is 7 wide
/// and has its header at its right end.
fn tags_column(screen: &str) -> Option<usize> {
    let header: Vec<char> = screen.lines().find(|l| l.contains(" Name ") && l.contains(" DLC "))?.chars().collect();
    let at = |word: &str| {
        let word: Vec<char> = word.chars().collect();
        header.windows(word.len()).position(|w| w == word.as_slice())
    };
    Some(at(" Count")? + 6 - 7 - 1 - (at(" Tags")? + 1))
}

#[test]
fn the_tags_column_is_as_wide_as_the_tags_need() {
    // With room to spare the column is a roomy one, also before anything is tagged.
    let mut h = Harness::with(120, 34, &["idle.log", "brake.log"]);
    assert_eq!(tags_column(&h.screen()), Some(24), "{}", h.screen());
    h.keys("t").text("powertrain").keys("enter t").text("unknown-periodic").keys("enter t").text("todo").keys("enter");
    h.app.status = None;
    // Three tags that the old 12 columns cut short are shown whole.
    let s = h.screen();
    assert_eq!(tags_column(&s), Some(32), "{s}");
    let row = s.lines().find(|l| l.contains(" 0C9 ")).unwrap();
    assert!(row.contains(" powertrain todo unknown-periodic ") && !row.contains('+'), "{row}");
    // More than the column may grow to: what does not fit is counted.
    for tag in ["checked-twice", "drivetrain"] {
        h.command(&format!("tag {tag}"));
    }
    h.app.status = None;
    let s = h.screen();
    assert_eq!(tags_column(&s), Some(40), "{s}");
    let row = s.lines().find(|l| l.contains(" 0C9 ")).unwrap();
    assert!(row.contains(" checked-twice drivetrain powertrain +2 "), "{row}");
    // The name keeps 20 columns, and where the screen is narrower the tags take what is left, down to 12.
    let mut narrow = Harness::with(100, 30, &["idle.log", "brake.log"]);
    assert_eq!(tags_column(&narrow.screen()), Some(17), "name 26, and what is left: {}", narrow.screen());
    narrow.keys("t").text("powertrain").keys("enter t").text("unknown-periodic").keys("enter");
    narrow.app.status = None;
    let s = narrow.screen();
    assert_eq!(tags_column(&s), Some(23), "the name gives way down to 20 columns\n{s}");
    assert!(s.lines().find(|l| l.contains(" 0C9 ")).unwrap().contains(" powertrain +1 "), "{s}");
    let mut narrow = Harness::with(80, 24, &["idle.log", "brake.log"]);
    assert_eq!(tags_column(&narrow.screen()), Some(12), "{}", narrow.screen());
    // Beside decoded values the column is as wide as its tags, up to half of what the two share...
    h.keys("S enter");
    h.app.status = None;
    let s = h.screen();
    assert!(s.contains(" Decoded") && tags_column(&s) == Some(21), "{:?}\n{s}", tags_column(&s));
    assert!(
        s.lines().find(|l| l.contains(" 0C9 ")).unwrap().contains(" checked-twice +4 ") && s.contains("Signal=12"),
        "tags and values\n{s}"
    );
    // ...and with the Inspector beside the table too, there is room for the values only: it shows the tags.
    h.keys("i");
    let s = h.screen();
    assert!(s.contains(" Decoded") && tags_column(&s).is_none() && s.contains("tags: checked-twice drivetrain"), "{s}");
    // A wide screen has room for a roomy column beside the values.
    let mut wide = Harness::with(170, 30, &["idle.log", "brake.log"]);
    wide.keys("S enter t").text("a").keys("enter");
    wide.app.status = None;
    let s = wide.screen();
    assert!(s.contains(" Decoded") && tags_column(&s) == Some(24), "{:?}\n{s}", tags_column(&s));
}

#[test]
fn cursor_navigation_and_focus() {
    let mut h = two();
    h.keys("down down");
    assert_eq!(h.app.sel_key, Some(STATIC));
    h.keys("k");
    assert_eq!(h.app.sel_key, Some(BRAKE));
    h.keys("pagedown");
    assert_eq!(h.app.sel_key.unwrap().id, 0x18FEF100);
    h.keys("j");
    assert_eq!(h.app.sel_key.unwrap().id, 0x18FEF100, "stays on the last row");
    h.keys("pageup");
    assert_eq!(h.app.sel_key, Some(ENGINE));
    // The Inspector is hidden until asked for. Enter shows it for the
    // selection for as long as it has the focus; Esc returns.
    assert!(!h.app.inspector.visible && !h.screen().contains("Inspector"));
    h.keys("enter");
    assert_eq!(h.app.focus, Focus::Inspector);
    assert!(h.screen().contains("Inspector"));
    h.keys("esc");
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(!h.app.inspector.visible && !h.screen().contains("Inspector"));
    // Tab has only the table to go to...
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(0));
    // ...until i opens the Inspector to stay. It is opened to be used, so it has the keys at once.
    h.keys("i");
    assert!(h.app.inspector.visible && h.screen().contains("Inspector"));
    assert_eq!(h.app.focus, Focus::Inspector);
    assert!(h.screen().lines().last().unwrap().contains("Enter name the message"), "{}", h.screen());
    // Tab cycles the panes, and Esc goes back to the table: either way it stays open.
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(h.screen().contains("Inspector"), "open stays open");
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Inspector);
    h.keys("esc");
    assert_eq!(h.app.focus, Focus::Main(0));
    h.keys("enter esc");
    assert!(h.screen().contains("Inspector"), "open stays open");
    // i closes it again: from the table...
    h.keys("i tab");
    assert!(!h.app.inspector.visible);
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(!h.screen().contains("Inspector"));
    // ...and from the Inspector itself, which gives the keys back.
    h.keys("i i");
    assert!(!h.app.inspector.visible && !h.screen().contains("Inspector"));
    assert_eq!(h.app.focus, Focus::Main(0));
    // Where the screen has no room to keep it beside the table it is there while it has
    // the keys, and one press of i brings it back each time.
    let mut narrow = Harness::with(90, 30, &["idle.log"]);
    for _ in 0..2 {
        narrow.keys("i");
        assert_eq!(narrow.app.focus, Focus::Inspector);
        assert!(narrow.screen().contains("Inspector"));
        narrow.keys("esc");
        assert!(!narrow.screen().contains("Inspector"), "{}", narrow.screen());
    }
    narrow.keys("i i");
    assert!(!narrow.screen().contains("Inspector") && narrow.app.focus == Focus::Main(0));
}

/// The message under the cursor of the Monitor, as the first strip has it.
fn monitor_cursor(h: &mut Harness) -> Option<MessageKey> {
    let slots = h.app.strips()[0].clone();
    let rows = h.app.monitor_rows(&slots);
    h.app.monitor_cursor(&rows).map(|at| rows[at].key)
}

/// The message under the cursor of the Compare table: one of the IDs of its row.
fn compare_cursor(h: &mut Harness) -> Option<Vec<MessageKey>> {
    let rows = h.app.compare_rows();
    let at = h.app.compare_cursor(&rows)?;
    Some(h.app.compare.table.as_ref().unwrap().rows[rows[at]].keys.clone())
}

#[test]
fn the_selected_message_is_the_same_in_every_view() {
    let mut h = two();
    // Before a message is chosen each table has its cursor on its first row: the Monitor on the
    // first ID, Compare on what differs most (0x2F0, which only the other capture has).
    assert_eq!(monitor_cursor(&mut h), Some(ENGINE));
    h.keys("2");
    assert_eq!((h.app.sel_key, compare_cursor(&mut h)), (Some(LAMP), Some(vec![LAMP])));
    h.keys("1");
    assert_eq!((monitor_cursor(&mut h), h.app.label(h.app.current)), (Some(ENGINE), "idle"));
    // Doing something to the message under the cursor is choosing it, also where the cursor
    // was on it from the start: opened in Compare, it is the one Playback has selected.
    let mut used = two();
    used.keys("2 enter esc 1");
    assert_eq!((monitor_cursor(&mut used), used.app.label(used.app.current)), (Some(LAMP), "brake"));
    let mut named = two();
    named.keys("2 n").text("BrakeLamp").keys("enter 1");
    assert_eq!(monitor_cursor(&mut named), Some(LAMP));
    assert!(named.screen().contains(" 2F0      BrakeLamp "), "{}", named.screen());
    // And the first row of the Monitor, once inspected, is the row of Compare.
    let mut inspected = two();
    inspected.keys("i esc 2");
    assert_eq!(compare_cursor(&mut inspected), Some(vec![ENGINE]));

    // A message chosen in Playback is the one under the cursor of Compare...
    h.keys("down");
    assert_eq!(h.app.sel_key, Some(BRAKE));
    h.keys("2");
    assert_eq!((h.app.sel_key, compare_cursor(&mut h)), (Some(BRAKE), Some(vec![BRAKE])));
    // ...where Enter opens its diff, not that of the first row,
    h.keys("enter");
    assert!(h.screen().contains("Message diff · 0x1A0"), "{}", h.screen());
    // ...the one the Signals view plots,
    h.keys("esc 3");
    assert_eq!(h.app.sel_key, Some(BRAKE));
    assert!(h.screen().contains("┌ 0x1A0 · 8 bytes"), "{}", h.screen());
    // ...and still the one in Compare and in Playback after that, however often the views change.
    h.keys("2");
    assert_eq!(compare_cursor(&mut h), Some(vec![BRAKE]));
    h.keys("0 4 1");
    assert_eq!((h.app.sel_key, monitor_cursor(&mut h)), (Some(BRAKE), Some(BRAKE)));

    // A message chosen in Compare is the one under the cursor of Playback, and the one Signals plots.
    h.keys("2 down");
    let chosen = h.app.sel_key.unwrap();
    assert_ne!(chosen, BRAKE);
    assert_eq!(compare_cursor(&mut h), Some(vec![chosen]));
    h.keys("1");
    assert_eq!((h.app.sel_key, monitor_cursor(&mut h)), (Some(chosen), Some(chosen)));
    h.keys("3");
    assert!(h.screen().contains(&format!("┌ 0x{} ", chosen.id_hex())), "{}", h.screen());
    // What rearranges the Compare table leaves the cursor on its message.
    h.keys("2 s s r F F F F F F");
    assert_eq!(compare_cursor(&mut h), Some(vec![chosen]));
    // Rows that stand for several IDs (by PGN) have the cursor when one of them is selected.
    let ccvs = MessageKey::extended(0x18FE_F100);
    h.app.select_key(ccvs);
    h.keys("G");
    assert_eq!(compare_cursor(&mut h).map(|keys| keys.contains(&ccvs)), Some(true));
    h.keys("G 1");
    assert_eq!(monitor_cursor(&mut h), Some(ccvs));

    // A message only another capture has: Playback shows the capture that has it.
    // (Six more presses bring the sort back to what differs most, which is that message.)
    h.keys("2 s s s s s s home");
    assert_eq!(h.app.sel_key, Some(LAMP));
    h.keys("1");
    assert_eq!((monitor_cursor(&mut h), h.app.label(h.app.current)), (Some(LAMP), "brake"));
    assert!(h.screen().contains("Capture: ● brake"), "{}", h.screen());
    // A preset or a filter that hides its row leaves it selected: there is no cursor until a row is chosen.
    h.keys("2");
    h.command("filter id:0x1A0");
    assert_eq!((h.app.sel_key, compare_cursor(&mut h)), (Some(LAMP), None));
    h.keys("down");
    assert_eq!((h.app.sel_key, compare_cursor(&mut h)), (Some(BRAKE), Some(vec![BRAKE])));
    h.command("filter");

    // In the Trace the cursor is on a frame: the frames of the selected message are marked.
    h.keys("1 g").text("1").keys("enter v");
    let marked = |h: &mut Harness| -> Vec<String> {
        h.screen().lines().filter(|l| l.starts_with("┃▸")).map(str::to_string).collect()
    };
    let rows = marked(&mut h);
    assert!(!rows.is_empty() && rows.iter().all(|l| l.contains(" 1A0 ")), "{}", h.screen());
    // Moving the cursor chooses the message of the frame it comes to.
    h.keys("up");
    let now = h.app.sel_key.unwrap();
    assert!(marked(&mut h).iter().all(|l| l.contains(&format!(" {} ", now.id_hex()))), "{}", h.screen());
    // Compare has that one under its cursor then.
    h.keys("2");
    assert_eq!(compare_cursor(&mut h).map(|keys| keys.contains(&now)), Some(true));
}

#[test]
fn trace_view_follows_and_scrolls() {
    let mut h = two();
    h.keys("g").text("2").keys("enter v");
    let s = h.screen();
    assert!(s.contains("Trace") && s.contains("following"), "{s}");
    assert!(s.contains("Δ same ID") && s.contains("Iface"), "{s}");
    let cap = h.app.capture(0).unwrap().clone();
    let at = h.app.engine.cursor(0);
    // The bottom row is the newest frame at the playhead.
    let last_ts = format!("{}.{:06}", cap.frames[at - 1].ts_us / 1_000_000, cap.frames[at - 1].ts_us % 1_000_000);
    let body: Vec<&str> = s.lines().filter(|l| l.contains("can0")).collect();
    assert!(body.last().unwrap().contains(&last_ts), "{s}");
    assert!(!s.contains(&format!("{}.{:06}", cap.frames[at].ts_us / 1_000_000, cap.frames[at].ts_us % 1_000_000)));

    // Moving up leaves follow mode and selects that frame's ID.
    h.keys("up up up");
    assert!(!h.app.playback.traces[0].follow);
    assert_eq!(h.app.playback.traces[0].cursor, 3);
    assert_eq!(h.app.sel_key, Some(cap.frames[at - 4].key));
    let s = h.screen();
    assert!(s.contains("f follows"), "{s}");
    // Scrolling past the top of the window moves the window.
    for _ in 0..40 {
        h.keys("up");
    }
    let s = h.screen();
    assert!(!s.contains(&last_ts), "window scrolled away from the playhead\n{s}");
    // While not following, playback does not move the window.
    let before: Vec<String> = s.lines().filter(|l| l.contains("can0")).map(str::to_string).collect();
    h.keys("space").tick(500).keys("space");
    let after: Vec<String> = h.screen().lines().filter(|l| l.contains("can0")).map(str::to_string).collect();
    assert_eq!(before, after);
    h.keys("f");
    assert!(h.app.playback.traces[0].follow);
    let s = h.screen();
    let at = h.app.engine.cursor(0);
    let newest = format!("{}.{:06}", cap.frames[at - 1].ts_us / 1_000_000, cap.frames[at - 1].ts_us % 1_000_000);
    assert!(s.contains(&newest), "{s}");
    // Back at the start there is almost nothing to show.
    h.keys("home");
    let s = h.screen();
    assert_eq!(s.lines().filter(|l| l.contains("can0")).count(), h.app.engine.cursor(0), "{s}");
    assert!(s.contains("first"), "first frame of an ID has no period\n{s}");
}

#[test]
fn filtering_monitor_and_trace() {
    let mut h = two();
    h.keys("end /").text("id:0x100-0x1FF").keys("enter");
    assert_eq!(h.app.filter.source(), "id:0x100-0x1FF");
    let s = h.screen();
    assert!(s.contains("filter: id:0x100-0x1FF"), "{s}");
    assert!(s.contains(" 1A0 ") && !s.contains(" 0C9 ") && !s.contains("3E8"), "{s}");
    assert!(s.contains("· 1/6"), "{s}");
    // Trace shows only matching frames.
    h.keys("v");
    let s = h.screen();
    let rows: Vec<&str> = s.lines().filter(|l| l.contains("can0")).collect();
    assert!(!rows.is_empty() && rows.iter().all(|l| l.contains(" 1A0 ")), "{s}");
    assert!(s.contains("250/250"), "{s}");
    h.keys("v");

    // An invalid filter is not applied; the error shows while editing.
    h.keys("/ ctrl-u").text("bogus:1");
    let s = h.screen();
    assert!(s.contains("unknown filter term"), "{s}");
    h.keys("enter");
    assert_eq!(h.app.filter.source(), "id:0x100-0x1FF");
    assert_eq!(h.app.popups.len(), 1, "still editing");
    h.keys("esc");

    // Payload-level filter in the trace: only frames where the pedal bit is set (none in idle).
    h.command("filter data[0]&0x01 id:1A0");
    h.keys("v");
    assert!(h.screen().contains("0/0"), "{}", h.screen());
    h.keys("v");
    // Saved filters.
    h.command("filter changing rate>40");
    let s = h.screen();
    assert!(s.contains(" 0C9 ") && s.contains(" 1A0 ") && s.contains("0CF00400") && !s.contains("3E8"), "{s}");
    h.command("filter save busy");
    h.command("filter");
    assert!(h.app.filter.is_all());
    h.command("filters");
    assert!(h.screen().contains("busy") && h.screen().contains("changing rate>40"));
    h.keys("enter");
    assert_eq!(h.app.filter.source(), "changing rate>40");
    h.command("filter load nope");
    assert!(h.status().contains("no saved filter"), "{}", h.status());
    h.command("filter delete busy");
    assert!(h.app.project.saved_filters.is_empty());
}

#[test]
fn stacked_and_merged_modes() {
    let mut h = two();
    h.keys("g").text("2").keys("enter c");
    assert_eq!(h.app.playback.mode, DisplayMode::Stacked);
    assert_eq!(h.app.strips(), vec![vec![0], vec![1]]);
    let s = h.screen();
    assert!(s.contains("Messages (live state) · idle") && s.contains("Messages (live state) · brake"), "{s}");
    assert!(s.contains("Stacked"), "{s}");
    // Both strips follow the same playhead; extents are drawn per capture.
    assert_eq!(s.matches(" 1A0 ").count(), 2, "{s}");
    assert!(s.matches('▬').count() > 20, "{s}");
    // The same message is selected in both strips; Tab moves between strips.
    h.app.sel_key = Some(BRAKE);
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(1));
    h.keys("down");
    assert_eq!(h.app.sel_key, Some(LAMP), "next row of the brake strip");
    assert_eq!(h.app.label(h.app.current), "brake");

    h.keys("c");
    assert_eq!(h.app.playback.mode, DisplayMode::Merged);
    assert_eq!(h.app.strips(), vec![vec![0, 1]]);
    let s = h.screen();
    assert!(s.contains("idle + brake") && s.contains("Capture  ID"), "{s}");
    // One row per (message, capture).
    let slots = h.app.strips()[0].clone();
    let rows = h.app.monitor_rows(&slots);
    assert_eq!(rows.len(), 12);
    assert_eq!(rows.iter().filter(|r| r.key == BRAKE).count(), 2);
    assert_eq!(rows.iter().filter(|r| r.key == LAMP).count(), 1);
    // Merged trace interleaves both captures by time with a capture column.
    h.keys("v");
    let s = h.screen();
    assert!(s.contains("● idle") && s.contains("● brake") && s.contains("Capture"), "{s}");
    let times: Vec<f64> = s
        .lines()
        .filter(|l| l.contains("can0"))
        .map(|l| l.split_whitespace().nth(1).unwrap().parse().unwrap())
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "rows in time order: {times:?}");
    h.keys("v c");
    assert_eq!(h.app.playback.mode, DisplayMode::Single);

    // } and { switch the capture in Single mode.
    h.app.current = 0;
    h.keys("}");
    assert_eq!(h.app.label(h.app.current), "brake");
    assert!(h.screen().contains("Capture: ● brake"));
    h.keys("{");
    assert_eq!(h.app.label(h.app.current), "idle");
}

#[test]
fn capture_selector_controls_participation() {
    let mut h = Harness::with(120, 34, &["idle.log", "brake.log", "mixed.log"]);
    h.keys("c");
    assert_eq!(h.app.strips().len(), 3);
    h.keys("C");
    let s = h.screen();
    assert!(s.contains("Captures") && s.contains("[x]") && s.contains("1125 frames · 6 IDs"), "{s}");
    // Take the third capture out of the stacked view.
    h.keys("down down space esc");
    assert_eq!(h.app.strips(), vec![vec![0], vec![1]]);
    // Enter shows a capture.
    h.keys("c c C down enter");
    assert_eq!(h.app.label(h.app.current), "brake");
    assert!(h.app.popups.is_empty());
}

#[test]
fn offsets_and_align_on_event() {
    let mut h = two();
    h.keys("c");
    h.command("offset 2 -1s");
    assert_eq!(h.app.project.captures[1].offset_us, -1_000_000);
    // The earliest capture defines t = 0, so idle now starts one second in.
    assert_eq!(h.app.shift(0), 1_000_000);
    assert_eq!(h.app.shift(1), 0);
    assert!(h.app.dirty);
    h.command("offset brake 0");
    assert_eq!((h.app.shift(0), h.app.shift(1)), (0, 0));
    h.command("offset 9 1s");
    assert!(h.status().contains("no capture `9`"), "{}", h.status());
    h.command("offset 1 soon");
    assert!(h.status().contains("not a time offset"), "{}", h.status());

    // Align on event: mark 1.0 s in idle and 2.5 s in brake; brake shifts so both coincide.
    h.keys("c c"); // back to Single
    h.app.sel_key = None;
    h.keys("g").text("1").keys("enter A");
    assert!(h.status().contains("Marked idle at 00:01.000"), "{}", h.status());
    h.keys("}").keys("g").text("2.5").keys("enter A");
    assert!(h.status().contains("Aligned to idle: brake -1.500 s"), "{}", h.status());
    assert_eq!(h.app.project.captures[1].offset_us, -1_500_000);
    assert_eq!((h.app.shift(0), h.app.shift(1)), (1_500_000, 0));
    // The playhead lands on the common event.
    assert_eq!(h.app.engine.playhead_us(), 2_500_000);
    assert!(h.app.playback.align_marks.is_empty());

    // Absolute alignment keeps the real 600 s gap between the recordings.
    h.command("offset 2 0");
    h.command("align absolute");
    assert_eq!(
        h.app.shift(1) - h.app.shift(0),
        600_000_000 + (h.app.capture(1).unwrap().start_abs_us % 1_000_000)
            - (h.app.capture(0).unwrap().start_abs_us % 1_000_000)
    );
    h.command("align first");
    assert_eq!((h.app.shift(0), h.app.shift(1)), (0, 0));
}

#[test]
fn compressed_and_human_readable_logs_load() {
    let mut h = Harness::with(120, 34, &["idle.log.gz", "brake.log.zst", "human_ta.log", "human_td.log"]);
    assert_eq!(h.app.ready_slots().len(), 4);
    let plain = Harness::with(120, 34, &["idle.log", "brake.log"]);
    assert_eq!(h.app.capture(0).unwrap().frames, plain.app.capture(0).unwrap().frames);
    assert_eq!(h.app.capture(1).unwrap().frames, plain.app.capture(1).unwrap().frames);
    assert_eq!(h.app.label(0), "idle");
    assert_eq!(h.app.label(1), "brake");
    let ta = h.app.capture(2).unwrap().clone();
    assert_eq!(ta.frames.len(), 33);
    assert!(ta.keys().iter().any(|k| k.fd), "the [12] frame is CAN FD");
    assert_eq!(ta.remote_frames, 1);
    let td = h.app.capture(3).unwrap().clone();
    assert!(td.delta_timestamps);
    assert_eq!(td.frames.len(), 30);
    assert_eq!(td.duration_us, 9 * 10_000 + 10 * 2_500 + 10 * 7_500);
    h.app.current = 2;
    h.app.apply_mode();
    h.keys("end");
    let s = h.screen();
    assert!(s.contains("321 FD") && !s.contains("RTR"), "{s}");
}

#[test]
fn mixed_log_shows_errors_and_special_frames() {
    let mut h = Harness::with(120, 34, &["mixed.log"]);
    let cap = h.app.capture(0).unwrap().clone();
    assert_eq!(cap.interfaces, vec!["can0", "can1"]);
    assert_eq!((cap.data_frames, cap.remote_frames, cap.error_frames), (8, 2, 1));
    assert_eq!(cap.parse_error_count, 3);
    h.command("errors");
    let s = h.screen();
    // The heading starts with the fixture's path, so where it wraps depends on the checkout.
    assert!(s.contains("3 malformed"), "{s}");
    assert!(
        s.contains("line 8: no (timestamp)")
            && s.contains("line 10: malformed payload")
            && s.contains("line 11: CAN identifier out of range"),
        "{s}"
    );
    h.keys("esc end v");
    let s = h.screen();
    assert!(s.contains("ERR") && s.contains("bus error"), "{s}");
    assert!(s.contains("RTR"), "{s}");
    assert!(s.contains("can0›"), "transmitted frame is marked\n{s}");
    assert!(s.contains("123 FD") && s.contains("1ABCDEF0 FD"), "{s}");
    // Header lists the interfaces; the filter can select one.
    assert!(s.contains("iface: can0,can1"), "{s}");
    h.command("filter iface:can1");
    let s = h.screen();
    let rows: Vec<&str> =
        s.lines().filter(|l| l.contains("can0") || l.contains("can1 ")).filter(|l| !l.contains("iface:")).collect();
    assert_eq!(rows.len(), 3, "{s}");
    assert!(rows.iter().all(|l| l.contains("can1")), "{s}");

    // Split into one capture per interface.
    h.command("filter");
    h.command("split-iface");
    assert_eq!(h.app.project.captures.len(), 2);
    assert_eq!(h.app.label(0), "mixed:can0");
    assert_eq!(h.app.label(1), "mixed:can1");
    assert_eq!(h.app.project.captures[1].iface.as_deref(), Some("can1"));
    assert_eq!(h.app.capture(1).unwrap().frames.len(), 3);
    h.command("split-iface 1");
    assert!(h.status().contains("only one interface"), "{}", h.status());
}

#[test]
fn stacked_view_shows_four_strips_and_scrolls() {
    let files = ["idle.log", "brake.log", "mixed.log", "j1939.log", "human_ta.log", "human_td.log"];
    let mut h = Harness::with(120, 50, &files);
    h.keys("c");
    assert_eq!(h.app.strips().len(), 6);
    let s = h.screen();
    assert_eq!(s.matches("Messages (live state) ·").count(), 4, "{s}");
    assert!(s.contains("· idle") && s.contains("· j1939") && !s.contains("· human_ta"), "{s}");
    assert!(s.contains("strips 1-4 of 6"), "{s}");
    // Tabbing to the fifth strip scrolls the window.
    h.keys("tab tab tab tab");
    assert_eq!(h.app.focus, Focus::Main(4));
    let s = h.screen();
    assert!(s.contains("· human_ta") && !s.contains("(live state) · idle"), "{s}");
    assert!(s.contains("strips 2-5 of 6"), "{s}");
    // Rows of hidden strips are not clickable targets.
    assert_eq!(h.app.layout.strips.len(), 6);
    assert_eq!(h.app.layout.strips[0].height, 0);
    assert!(h.app.layout.strips[4].height > 0);
}
