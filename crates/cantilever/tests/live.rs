//! Live capture: the dialog that sets an interface up (through sudo, when
//! that takes root), and a capture that grows while it is looked at.

mod common;

use std::sync::Arc;

use cantilever::app::{Focus, View};
use cantilever::popup::{Form, Popup, SecretPrompt};
use cantilever_core::capture::{CaptureId, FrameBatch};
use cantilever_core::playback::PlayState;
use cantilever_core::project::Protocol;
use cantilever_core::{Capture, MessageKey};
use cantilever_socketcan::LiveEvent;
use common::bench::Bench;
use common::{Harness, data};

const COUNTER: MessageKey = MessageKey::standard(0x100);

/// The live capture dialog, which is the dialog on top.
fn form(h: &Harness) -> &Form {
    match h.app.popups.last() {
        Some(Popup::Form(f)) => f,
        _ => panic!("the live capture dialog is not on top"),
    }
}

/// What the dialog on top says: the rows between its borders, as one line.
fn dialog(h: &mut Harness) -> String {
    let screen = h.screen();
    let rows: Vec<&str> = screen
        .lines()
        .filter_map(|l| {
            // The table behind a dialog may be drawn with the same border.
            let parts: Vec<&str> = l.split('┃').collect();
            parts.get(if parts.len() > 3 { 2 } else { 1 }).copied()
        })
        .collect();
    rows.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The row of the message `id` in the table on screen.
fn row<'a>(screen: &'a str, id: &str) -> &'a str {
    let wanted = format!("┃  {id} ");
    screen.lines().find(|l| l.starts_with(&wanted)).unwrap_or_else(|| panic!("no row for {id}\n{screen}"))
}

/// Traffic of `from..to` milliseconds arrives on `iface`: 0x100 every 10 ms
/// with a counter, 0x200 every 50 ms and never changing, and the extended
/// 0x18FEF100 every 100 ms.
fn traffic(bench: &Bench, iface: &str, from: u64, to: u64) {
    let mut frames: Vec<(u64, u32, Vec<u8>)> = Vec::new();
    for ms in (from..to).step_by(10) {
        frames.push((ms * 1000, 0x100, vec![(ms / 10) as u8, 0x55]));
        if ms % 50 == 0 {
            frames.push((ms * 1000 + 100, 0x200, vec![0xAA]));
        }
        if ms % 100 == 0 {
            frames.push((ms * 1000 + 200, 0x18FE_F100, vec![0; 8]));
        }
    }
    let frames: Vec<(u64, u32, &[u8])> = frames.iter().map(|(at, id, data)| (*at, *id, data.as_slice())).collect();
    bench.hear(iface, &frames);
}

/// A session that captures from `vcan0`, which is up and has nothing to set.
fn capturing(name: &str) -> (Arc<Bench>, Harness) {
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(120, 34, &bench, name);
    h.keys("L enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    (bench, h)
}

#[test]
fn the_dialog_shows_each_interface_as_it_is_set() {
    let bench = Arc::new(Bench::with(&["vcan0", "can0", "can1", "can2", "can3"]));
    let mut h = Harness::on(110, 34, &bench, "preload");
    h.keys("L");
    // The first real adapter is offered, not the virtual interface listed before it, set as it is now.
    let f = form(&h);
    assert_eq!((f.title.as_str(), f.choice("iface")), ("Live capture", 1));
    assert_eq!((f.text("bitrate").as_str(), f.text("sample").as_str(), f.flag("listen")), ("250000", "0.875", true));
    assert!(f.field("fd").is_none() && f.field("dbitrate").is_none(), "gs_usb here cannot do CAN FD");
    assert_eq!(f.text("record"), h.dir().join("can0.log").to_string_lossy());
    let said = dialog(&mut h);
    assert!(said.contains("Interface vcan0 can0 can1 can2 can3"), "{said}");
    assert!(said.contains("now: gs_usb · down · 250 kbit/s · sample point 0.875 · listen-only"), "{said}");
    // It is down: bringing it up is all that is needed, and that is said before it is done.
    assert!(said.contains("Enter first runs these as root") && said.contains("ip link set can0 up"), "{said}");
    assert!(!said.contains("type can"), "nothing is set that is already so\n{said}");

    // A CAN FD adapter that is up and running.
    h.keys("right");
    let f = form(&h);
    assert_eq!((f.text("bitrate").as_str(), f.text("sample").as_str(), f.flag("listen")), ("500000", "0.8", false));
    assert_eq!((f.flag("fd"), f.text("dbitrate").as_str()), (true, "2000000"));
    assert!(f.text("record").ends_with("can1.log"), "the proposed recording follows the interface");
    let said = dialog(&mut h);
    assert!(said.contains("now: mcp251xfd · up · 500 kbit/s · sample point 0.8 · CAN FD, data 2 Mbit/s"), "{said}");
    assert!(said.contains("Enter starts capturing: it is up and set like this"), "{said}");

    // A data bitrate below the bitrate is not CAN FD: the cursor goes to the field that is wrong.
    h.keys("down down down down down ctrl-u").text("250k").keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("the data bitrate of CAN FD is at least the bitrate"));
    assert_eq!(form(&h).fields[form(&h).cursor].id, "dbitrate");
    h.keys("ctrl-u").text("2M").keys("up up up up up");
    assert!(form(&h).error.is_none() && form(&h).fields[form(&h).cursor].id == "iface");

    // One that was never set up has nothing to show, and says what it needs.
    h.keys("right");
    let f = form(&h);
    assert_eq!((f.text("bitrate").as_str(), f.text("sample").as_str(), f.flag("listen")), ("", "", false));
    assert!(f.field("fd").is_some(), "whether it can do CAN FD is not known: it can be tried");
    assert!(dialog(&mut h).contains("now: peak_usb · down · no bitrate set yet"));
    h.keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("enter the bitrate of the bus, such as 250k or 500000"));
    assert_eq!(form(&h).fields[form(&h).cursor].id, "bitrate", "the cursor is where the problem is");
    h.text("fast").keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("`fast` is not a bitrate: try 250k or 500000"));
    h.keys("ctrl-u").text("250k").keys("down").text("1.5x").keys("enter");
    assert!(form(&h).error.as_deref().unwrap().contains("is not a sample point"), "{:?}", form(&h).error);
    h.keys("ctrl-u").text("87.5%");
    let said = dialog(&mut h);
    assert!(said.contains("ip link set can2 type can bitrate 250000 sample-point 0.875 ip link set can2 up"), "{said}");
    // CAN FD needs the bitrate of its data phase.
    h.keys("down down space enter");
    assert_eq!(form(&h).error.as_deref(), Some("CAN FD needs the bitrate of its data phase, such as 2M"));
    h.text("2M");
    assert!(dialog(&mut h).contains("bitrate 250000 sample-point 0.875 dbitrate 2000000 fd on ip link"));

    // One with a fixed set of bitrates, which has gone bus-off.
    h.keys("up up up up up right");
    assert_eq!(form(&h).text("bitrate"), "125000");
    let said = dialog(&mut h);
    assert!(said.contains("now: can · up · bus-off · 125 kbit/s"), "{said}");
    assert!(said.contains("ip link set can3 down ip link set can3 up"), "restarting it is what Enter does\n{said}");
    h.keys("down ctrl-u").text("33333").keys("enter");
    let error = form(&h).error.clone().unwrap();
    assert_eq!(error, "can3 only offers these bitrates: 20k, 50k, 100k, 125k, 250k, 500k, 800k, 1M");

    // A virtual interface has nothing to set: there is only where to record it.
    h.keys("up left left left left");
    let f = form(&h);
    assert_eq!(f.fields.iter().map(|field| field.id).collect::<Vec<_>>(), ["iface", "record"]);
    assert!(f.error.is_none(), "another interface, another story");
    assert!(dialog(&mut h).contains("now: vcan · up · nothing to set"));
    // A recording the user named stays when the interface changes; `~` and a missing extension are understood.
    let named = format!("{}/blades-on", h.dir().display());
    h.keys("down ctrl-u").text(&named).keys("up right");
    assert_eq!(form(&h).text("record"), named);
    assert_eq!(form(&h).text("bitrate"), "250000", "can0 again, as it is");
    h.keys("esc");
    assert!(h.app.popups.is_empty() && h.app.slots.is_empty() && bench.ran().is_empty());
}

#[test]
fn an_interface_that_is_ready_is_captured_from_without_root() {
    // Setting anything up would take a password here; nothing needs to be.
    let bench = Arc::new(Bench::locked(&["can0", "can1"], "hunter2"));
    let mut h = Harness::on(110, 34, &bench, "ready");
    h.command("live can1");
    assert_eq!(form(&h).choice("iface"), 1, "the interface named is the one shown");
    h.keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert!(bench.ran().is_empty() && bench.state().passwords_given == 0);
    assert!(bench.is_read("can1") && !bench.is_read("can0"));
    assert_eq!(h.status(), "Capturing can1, recording to can1.log — L stops");
    // The capture is there, empty, on display and followed; its bitrate is known for load figures.
    assert_eq!((h.app.slots.len(), h.app.label(0), h.app.current), (1, "can1", 0));
    assert!(h.app.is_recording(0) && h.app.capture(0).unwrap().is_growing());
    let cref = &h.app.project.captures[0];
    assert_eq!((cref.path.clone(), cref.bitrate), (h.dir().join("can1.log"), Some(500_000)));
    assert!(h.dir().join("can1.log").is_file(), "the recording is begun");
    assert!(h.app.engine.is_following() && h.app.animating());
    assert!(!h.app.dirty, "nothing was heard yet, so there is nothing to save");
    // The same interface is not captured twice at once; another one is, with a file of its own.
    h.command("live can1");
    h.keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("can1 is already being captured"));
    h.keys("esc");
    assert_eq!(h.app.live_slots(), vec![0]);
}

/// Let the attempt go on until `sudo` waits for an answer, and return the
/// dialog it asks through.
fn asked(h: &mut Harness) -> &SecretPrompt {
    h.until("sudo to ask", |app| matches!(app.popups.last(), Some(Popup::Secret(p)) if p.asked));
    match h.app.popups.last() {
        Some(Popup::Secret(prompt)) => prompt,
        _ => unreachable!(),
    }
}

/// Let the attempt go on until it is over and the capture runs.
fn capture_begins(h: &mut Harness) {
    h.until("the capture to begin", |app| app.popups.is_empty());
    assert!(!h.app.live_slots().is_empty(), "{}", h.screen());
}

#[test]
fn sudo_asks_for_a_password_when_setting_up_takes_one() {
    let bench = Arc::new(Bench::locked(&["can0"], "hunter2"));
    let mut h = Harness::on(110, 34, &bench, "sudo");
    h.keys("L down ctrl-u").text("500k").keys("down down space enter");
    // The attempt runs in the background; until it is back there is nothing to edit.
    assert!(dialog(&mut h).contains("Setting up can0… (Esc stops waiting)"));
    h.keys("down x backspace");
    assert_eq!(form(&h).text("bitrate"), "500k");
    // sudo wants a password: its question is put to the user as it asked it, with what this is for.
    let prompt = asked(&mut h);
    assert!(prompt.input.is_empty());
    assert_eq!(prompt.question.as_deref(), Some(Bench::QUESTION));
    let said = dialog(&mut h);
    assert!(said.contains("Setting up can0 takes root. Once sudo knows it is you, it runs:"), "{said}");
    assert!(
        said.contains(
            "ip link set can0 type can bitrate 500000 sample-point 0.875 listen-only off ip link set can0 up"
        ),
        "{said}"
    );
    assert!(said.contains(Bench::QUESTION) && said.contains("It goes to sudo and nowhere else"), "{said}");
    assert!(bench.ran().is_empty() && bench.state().passwords_given == 0);

    // What is typed shows as dots, and nowhere as itself.
    h.text("hunter3");
    let screen = h.screen();
    assert!(screen.contains(": •••••••") && !screen.contains("hunter"), "{screen}");
    h.keys("backspace");
    assert!(h.screen().contains(": ••••••  "));
    h.text("3").keys("enter");
    // It is sudo's while sudo looks at it, and gone from here.
    let Some(Popup::Secret(prompt)) = h.app.popups.last() else { panic!("the dialog stays while sudo decides") };
    assert!(prompt.sent && !prompt.asked && prompt.input.is_empty() && prompt.ready.is_none());
    let said = dialog(&mut h);
    assert!(said.contains("sudo has it, and is making sure of it…") && !said.contains('•'), "{said}");
    // sudo did not take it: it says so, asks again, and nothing was changed.
    h.until("sudo to ask again", asked_again);
    let said = dialog(&mut h);
    assert!(said.contains("Sorry, try again.") && said.contains("sudo did not take that."), "{said}");
    assert!(bench.ran().is_empty() && bench.state().passwords_given == 1);
    h.keys("enter");
    assert!(dialog(&mut h).contains("Nothing was typed. Esc gives up."));
    assert_eq!(bench.state().passwords_given, 1, "nothing is no password");
    // Pasted or typed, Ctrl-u starts over.
    cantilever::input::handle_event(&mut h.app, ratatui::crossterm::event::Event::Paste("oops\n".into()));
    assert!(h.screen().contains(": ••••  "), "the line end of what was pasted is not part of it");
    h.keys("ctrl-u").text("hunter2").keys("enter");

    // The right one: the interface is set up, in order, and the capture begins.
    capture_begins(&mut h);
    assert_eq!(
        bench.ran(),
        ["ip link set can0 type can bitrate 500000 sample-point 0.875 listen-only off", "ip link set can0 up"]
    );
    let can0 = bench.interface("can0");
    assert!(can0.up && !can0.listen_only);
    assert!(h.app.is_recording(0) && bench.is_read("can0"));
    assert_eq!(h.app.project.captures[0].bitrate, Some(500_000), "as it was set, not as it was");
    assert_eq!(h.status(), "Capturing can0, recording to can0.log — L stops");
    let screen = h.screen();
    assert!(!screen.contains("hunter") && !screen.contains('•'), "{screen}");
    assert!(std::mem::take(&mut h.app.repaint), "the screen is drawn anew once sudo is done");

    // sudo remembers: setting up again asks nothing.
    h.keys("L s");
    assert!(!h.app.is_recording(0));
    h.keys("L down ctrl-u").text("250k").keys("enter");
    h.app.wait_for_loads();
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert_eq!(bench.state().passwords_given, 2, "the one that was wrong and the one that was right");
    assert_eq!(
        bench.ran()[2..],
        ["ip link set can0 down", "ip link set can0 type can bitrate 250000 sample-point 0.875", "ip link set can0 up"]
    );
}

/// Whether `sudo` waits for an answer once more, having refused one.
fn asked_again(app: &cantilever::App) -> bool {
    matches!(app.popups.last(), Some(Popup::Secret(p)) if p.asked && p.error.is_some())
}

#[test]
fn sudo_is_heard_out_and_a_finger_is_as_good_as_a_password() {
    // Here sudo wants a finger on a reader before it asks for a password, as it does where one is set up.
    let bench = Arc::new(Bench::locked(&["can0"], "hunter2"));
    bench.state().finger = true;
    let mut h = Harness::on(110, 34, &bench, "finger");
    h.keys("L enter");
    // What it says is shown as soon as it says it, though it has asked nothing.
    h.until("sudo to speak", |app| matches!(app.popups.last(), Some(Popup::Secret(_))));
    let said = dialog(&mut h);
    assert!(said.contains("[sudo] Place your finger on the fingerprint reader"), "{said}");
    assert!(
        said.contains("Password:") && said.contains("sudo has not asked yet. What is typed now waits until it does."),
        "{said}"
    );
    assert!(said.contains("ip link set can0 up"), "what it is for is said all the same\n{said}");
    // The finger is put there: nothing was typed, nothing asked, and the capture begins.
    bench.touch();
    capture_begins(&mut h);
    assert_eq!((bench.ran(), bench.state().passwords_given), (vec!["ip link set can0 up".to_string()], 0));
    h.keys("L s");

    // No finger. A password typed while the reader still waits is kept for when sudo asks…
    bench.state().remembered = false;
    h.keys("L down ctrl-u").text("500k").keys("enter");
    h.until("sudo to speak", |app| matches!(app.popups.last(), Some(Popup::Secret(_))));
    h.text("hunter2").keys("enter");
    let Some(Popup::Secret(prompt)) = h.app.popups.last() else { panic!("the dialog stays") };
    assert!(prompt.ready.is_some() && !prompt.sent && prompt.input.is_empty());
    let said = dialog(&mut h);
    assert!(said.contains("sudo gets that as soon as it asks.") && !said.contains('•'), "{said}");
    assert_eq!(bench.state().passwords_given, 0);
    // …and given to it when it does, without another key.
    bench.reader_gives_up();
    capture_begins(&mut h);
    assert_eq!(bench.state().passwords_given, 1);
    assert!(bench.ran().iter().any(|c| c.contains("bitrate 500000")));
    h.keys("L s");

    // What sudo said last stays on display, a few lines of it, above its question.
    bench.state().remembered = false;
    h.keys("L down ctrl-u").text("250k").keys("enter");
    h.until("sudo to speak", |app| matches!(app.popups.last(), Some(Popup::Secret(_))));
    bench.reader_gives_up();
    asked(&mut h);
    let said = dialog(&mut h);
    assert!(
        said.contains("[sudo] Place your finger on the fingerprint reader [sudo] Verification timed out"),
        "{said}"
    );
    // Three wrong passwords and sudo has heard enough: its last word is passed on, and the dialog is back.
    for wrong in ["a", "b", "c"] {
        asked(&mut h);
        h.text(wrong).keys("enter");
        if wrong == "c" {
            break;
        }
        // The reader waits again before each new try.
        h.until("sudo to speak again", |app| matches!(app.popups.last(), Some(Popup::Secret(p)) if !p.sent));
        bench.reader_gives_up();
    }
    h.until("sudo to give up", |app| matches!(app.popups.last(), Some(Popup::Form(_))));
    assert_eq!(h.app.popups.len(), 1);
    let error = form(&h).error.clone().unwrap();
    assert_eq!(error, "`ip link set can0 down` failed: sudo: 3 incorrect password attempts");
    assert!(dialog(&mut h).contains("Enter first runs these as root"), "it can be tried again\n{}", h.screen());
    assert!(h.app.live_slots().is_empty());
}

#[test]
fn setting_up_can_be_declined_fail_or_be_done_by_hand() {
    let bench = Arc::new(Bench::locked(&["can0"], "hunter2"));
    let mut h = Harness::on(110, 34, &bench, "declined");
    h.keys("L enter");
    asked(&mut h);
    // No password: back to the dialog, which says what else can be done.
    h.text("hunt").keys("esc");
    let error = form(&h).error.clone().unwrap();
    assert!(error.starts_with("Not set up.") && error.contains("run the commands above yourself"), "{error}");
    let said = dialog(&mut h);
    assert!(said.contains("ip link set can0 up") && said.contains(&error), "all of it can be read\n{}", h.screen());
    // sudo is not left waiting, and what it does not get it cannot use.
    h.app.wait_for_loads();
    assert!(bench.ran().is_empty() && h.app.slots.is_empty() && bench.state().passwords_given == 0);
    assert_eq!(h.app.popups.len(), 1);
    // Done by hand in another terminal: looking again sees it, and nothing needs root any more.
    bench.state().interfaces[0].up = true;
    h.keys("ctrl-r");
    assert!(form(&h).error.is_none());
    assert!(dialog(&mut h).contains("Enter starts capturing"), "{}", h.screen());
    h.keys("enter");
    assert!(h.app.popups.is_empty() && h.app.is_recording(0), "{}", h.screen());
    assert_eq!(bench.state().passwords_given, 0);
    h.keys("L s");

    // A command that fails says which one and why, and the dialog stays to be corrected.
    bench.state().remembered = true;
    bench.state().fail = Some(("123456".into(), "RTNETLINK answers: Invalid argument".into()));
    h.keys("L down ctrl-u").text("123456").keys("enter");
    h.app.wait_for_loads();
    let error = form(&h).error.clone().unwrap();
    assert_eq!(
        error,
        "`ip link set can0 type can bitrate 123456 sample-point 0.875` failed: RTNETLINK answers: Invalid argument"
    );
    // It is longer than a line of the dialog, and is shown whole: the reason is at its end.
    assert!(dialog(&mut h).contains("failed: RTNETLINK answers: Invalid argument"), "{}", h.screen());
    // What was done before it failed is seen: the interface is down now.
    assert_eq!(bench.ran().last().map(String::as_str), Some("ip link set can0 down"));
    assert!(dialog(&mut h).contains("now: gs_usb · down"), "{}", h.screen());
    h.keys("ctrl-u").text("250k").keys("enter");
    h.app.wait_for_loads();
    assert!(h.app.popups.is_empty() && h.app.is_recording(0), "{}", h.screen());
    h.keys("L s");

    // Without sudo there is nobody to ask: the commands are there to be run as root.
    {
        let mut state = bench.state();
        (state.remembered, state.no_sudo, state.fail) = (false, true, None);
    }
    h.keys("L down ctrl-u").text("500k").keys("enter");
    h.app.wait_for_loads();
    let error = form(&h).error.clone().unwrap();
    assert!(error.contains("there is no sudo here") && error.contains("then press Ctrl-r"), "{error}");
    assert!(dialog(&mut h).contains(&error), "{}", h.screen());
    assert!(h.app.popups.len() == 1 && !bench.ran().iter().any(|c| c.contains("500000")));

    // Waiting for an attempt can be given up; what it does later is ignored.
    bench.state().no_sudo = false;
    h.keys("enter");
    assert!(dialog(&mut h).contains("Setting up can0…"));
    h.keys("esc");
    let error = form(&h).error.clone().unwrap();
    assert!(error.starts_with("Stopped waiting.") && dialog(&mut h).contains(&error), "{}", h.screen());
    h.app.wait_for_loads();
    assert!(matches!(h.app.popups.last(), Some(Popup::Form(_))), "nothing is asked for an attempt that was given up");
    assert_eq!(h.app.popups.len(), 1);
    // The dialog can be closed while sudo waits for an answer, too: that ends the attempt.
    h.keys("enter");
    asked(&mut h);
    h.keys("esc esc");
    assert!(h.app.popups.is_empty());
    h.app.wait_for_loads();
    assert!(h.app.popups.is_empty() && h.app.live_slots().is_empty() && bench.state().passwords_given == 0);

    // The commands may run and the interfaces still not be seen: that is said, and looking again helps.
    bench.state().remembered = true;
    h.keys("L down ctrl-u").text("500k");
    bench.state().broken = Some("ip: cannot be run".into());
    h.keys("enter");
    h.app.wait_for_loads();
    let error = form(&h).error.clone().unwrap();
    assert!(error.starts_with("The commands ran, but how it is set now cannot be read (ip: cannot be run)"), "{error}");
    assert!(dialog(&mut h).contains(&error), "{}", h.screen());
    bench.state().broken = None;
    h.keys("ctrl-r");
    assert!(dialog(&mut h).contains("Enter starts capturing"), "{}", h.screen());
    h.keys("enter");
    assert!(h.app.popups.is_empty() && h.app.is_recording(0), "{}", h.screen());
}

#[test]
fn the_recording_is_a_new_file_in_a_place_that_exists() {
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(110, 34, &bench, "record");
    let dir = h.dir().to_path_buf();
    std::fs::write(dir.join("vcan0.log"), "(1.0) vcan0 123#00\n").unwrap();
    std::fs::write(dir.join("vcan0-2.log"), "").unwrap();
    h.keys("L");
    // Names that are taken are passed over.
    assert_eq!(form(&h).text("record"), dir.join("vcan0-3.log").to_string_lossy());
    let cases = [
        ("", "enter a file to record to"),
        (&format!("{}/vcan0.log", dir.display()), "already exists: a recording never replaces a file"),
        (&format!("{}/nowhere/x.log", dir.display()), "no such directory"),
        (&format!("{}/x.cantilever.toml", dir.display()), "a recording is a candump log"),
        (&format!("{}/x.dbc", dir.display()), "a recording is a candump log"),
        (&format!("{}/x.log.gz", dir.display()), "a recording is written as plain text"),
        (&format!("{}/x.ZST", dir.display()), "a recording is written as plain text"),
    ];
    h.keys("down");
    for (typed, problem) in cases {
        h.keys("ctrl-u").text(typed).keys("enter");
        let error = form(&h).error.clone().unwrap_or_default();
        assert!(error.contains(problem), "`{typed}`: {error}");
        assert!(h.app.slots.is_empty());
    }
    assert_eq!(std::fs::read_to_string(dir.join("vcan0.log")).unwrap(), "(1.0) vcan0 123#00\n", "untouched");
    // A name of the user's own labels the capture; without an extension it gets one.
    h.keys("ctrl-u").text(&format!("{}/blades-on", dir.display())).keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert_eq!(h.app.label(0), "blades-on");
    assert_eq!(h.app.project.captures[0].path, dir.join("blades-on.log"));
    assert!(dir.join("blades-on.log").is_file());
    assert_eq!(h.status(), "Capturing vcan0, recording to blades-on.log — L stops");
}

#[test]
fn a_capture_grows_while_it_is_looked_at() {
    let (bench, mut h) = capturing("grow");
    // Nothing heard yet: every screen says that a capture is on, and this one that it waits.
    let s = h.screen();
    assert!(s.lines().next().unwrap().contains("● LIVE vcan0"), "{s}");
    assert!(s.contains("Capture: ● vcan0 LIVE"), "{s}");
    assert!(s.contains("Listening on vcan0: nothing heard yet."), "{s}");
    assert!(s.contains("● LIVE    x1    00:00.000 / 00:00.000"), "{s}");
    assert!(s.lines().last().unwrap().contains("Capturing vcan0"), "{s}");

    // A second of traffic arrives.
    traffic(&bench, "vcan0", 0, 1000);
    h.tick(33);
    let cap = h.app.capture(0).unwrap().clone();
    assert_eq!((cap.frames.len(), cap.key_count(), cap.duration_us), (130, 3, 990_000));
    assert!(cap.is_growing());
    assert!(h.app.dirty, "now there is something to keep");
    assert_eq!(h.app.sel_key, Some(COUNTER), "the first message is selected, as in a capture that was opened");
    // Playback is where the newest frame is, whatever the clock here says.
    assert_eq!((h.app.engine.playhead_us(), h.app.engine.state()), (990_000, PlayState::Playing));
    assert!(h.app.engine.is_following());
    let s = h.screen();
    assert!(row(&s, "100").contains("   100    100   2 63 55"), "count, rate and the newest payload\n{s}");
    assert!(row(&s, "200").contains("    20   20.0   1 AA") && s.contains("18FEF100"), "{s}");
    assert!(s.contains("● LIVE    x1    00:00.990 / 00:00.990"), "{s}");
    drop(cap);

    // Paused, the screen holds still while the capture goes on.
    h.keys("space");
    traffic(&bench, "vcan0", 1000, 2000);
    h.tick(500);
    assert_eq!(h.app.capture(0).unwrap().frames.len(), 260);
    assert_eq!((h.app.engine.playhead_us(), h.app.engine.state()), (990_000, PlayState::Paused));
    let s = h.screen();
    assert!(s.contains("⏸ PAUSED  x1    00:00.990 / 00:01.990"), "{s}");
    assert!(row(&s, "100").contains("   100    100   2 63 55"), "{s}");
    assert!(s.contains("Capture: ● vcan0 LIVE") && s.lines().next().unwrap().contains("● LIVE vcan0"), "{s}");
    // The hints say how to get back.
    h.tick(6000);
    let hints = h.screen().lines().last().unwrap().to_string();
    assert!(hints.contains("End back to live") && hints.contains("L stop capturing"), "{hints}");
    // Played from where it was paused, it is behind the bus by as much as it was held.
    h.keys("space").tick(100);
    assert_eq!(h.app.engine.playhead_us(), 1_090_000);
    assert!(!h.app.engine.is_following());
    assert!(h.screen().contains("▶ PLAYING x1    00:01.090 / 00:01.990"));
    // Seeking back looks back; End is now.
    h.keys("left");
    assert_eq!(h.app.engine.playhead_us(), 90_000);
    h.keys("end");
    assert_eq!(h.app.engine.playhead_us(), 1_990_000);
    assert!(h.app.engine.is_following());
    traffic(&bench, "vcan0", 2000, 2500);
    h.tick(1);
    assert_eq!(h.app.engine.playhead_us(), 2_490_000);
    assert!(h.screen().contains("● LIVE    x1    00:02.490 / 00:02.490"));

    // The bus goes quiet: time goes on, and what was fast is seen to have stopped.
    bench.quiet("vcan0", 6_000_000);
    h.tick(33);
    assert_eq!(h.app.engine.playhead_us(), 6_000_000);
    let s = h.screen();
    assert!(s.contains("● LIVE    x1    00:06.000 / 00:06.000"), "{s}");
    assert!(row(&s, "100").contains("   250      0   2 F9 55"), "{s}");
}

#[test]
fn every_view_shows_the_capture_as_it_grows() {
    let (bench, mut h) = capturing("views");
    traffic(&bench, "vcan0", 0, 1000);
    h.tick(33);

    // The Trace follows: the newest frame is at the bottom.
    h.keys("v");
    let s = h.screen();
    assert!(s.contains("Trace · 130/130 · following"), "{s}");
    let last = s.lines().rfind(|l| l.contains("vcan0") && l.starts_with('┃')).unwrap();
    assert!(last.contains("0.990000") && last.contains(" 100 ") && last.contains("63 55"), "{last}");
    traffic(&bench, "vcan0", 1000, 1100);
    h.tick(33);
    let s = h.screen();
    assert!(s.contains("Trace · 143/143 · following"), "{s}");
    assert!(s.lines().rfind(|l| l.starts_with('┃')).unwrap().contains("1.090000"), "{s}");
    // Filtered, it keeps up as well.
    h.command("filter id:200");
    assert!(h.screen().contains("Trace · 22/22 · following"), "{}", h.screen());
    traffic(&bench, "vcan0", 1100, 1200);
    h.tick(33);
    let s = h.screen();
    assert!(s.contains("Trace · 24/24 · following"), "{s}");
    assert!(s.lines().rfind(|l| l.starts_with('┃')).unwrap().contains("1.150100"), "{s}");
    h.command("filter");
    h.keys("v");

    // Signals: whose frames are plotted is said as in Playback, and the plot grows.
    h.keys("3");
    let s = h.screen();
    assert_eq!(s.lines().nth(1).unwrap().trim(), "Capture: ● vcan0 LIVE");
    assert!(s.contains("0x100 · 2 bytes · payload at 00:01.190 · 120 frames · 100 Hz"), "{s}");
    assert!(s.contains(" 00:00.000 – 00:01.190 ┓"), "{s}");
    traffic(&bench, "vcan0", 1200, 2000);
    h.tick(33);
    let s = h.screen();
    assert!(s.contains("payload at 00:01.990 · 200 frames") && s.contains(" 00:00.000 – 00:01.990 ┓"), "{s}");
    assert!(s.contains("● LIVE    x1"), "the transport says so too\n{s}");
    // A signal can be shaped while its values arrive.
    h.keys("]");
    assert_eq!(h.app.project.annotation(COUNTER).unwrap().signals.len(), 1);
    assert!(h.screen().contains("16 bits"), "{}", h.screen());
    h.keys("u");

    // Compare: against a capture from a file, with figures that keep up.
    h.app.add_capture_path(&data("idle.log"), None);
    h.app.wait_for_loads();
    h.app.status = None;
    assert_eq!(h.app.current, 0, "the capture on display stays the one that is recorded");
    assert!(h.app.engine.is_following(), "and is still followed");
    h.keys("2");
    let s = h.screen();
    let summary = s.lines().nth(1).unwrap();
    assert!(summary.contains("● vcan0") && summary.contains("REF LIVE 00:01.990  260 frames  3 IDs"), "{summary}");
    assert!(s.lines().nth(2).unwrap().contains("● idle") && !s.lines().nth(2).unwrap().contains("LIVE"), "{s}");
    assert!(s.contains("● vcan0 (ref) LIVE"), "{s}");
    assert!(row(&s, "100").contains("   200   100"), "{s}");
    traffic(&bench, "vcan0", 2000, 3000);
    h.tick(600);
    let s = h.screen();
    assert!(s.lines().nth(1).unwrap().contains("00:02.990  390 frames"), "{s}");
    assert!(row(&s, "100").contains("   300   100"), "{s}");
    // The message diff of a row keeps up too.
    h.app.compare.cursor = Some(cantilever_core::compare::RowKey::Message(COUNTER));
    h.keys("enter");
    assert!(h.screen().contains("300 frames · 100 Hz"), "{}", h.screen());
    traffic(&bench, "vcan0", 3000, 3500);
    h.tick(600);
    assert!(h.screen().contains("350 frames · 100 Hz"), "{}", h.screen());
    h.keys("esc 1");

    // Stacked with the file: both strips, one of them growing; the capture list says which.
    h.keys("c");
    let s = h.screen();
    assert!(s.contains("Capture: ● vcan0 LIVE + ● idle"), "{s}");
    assert!(s.contains("Messages (live state) · vcan0") && s.contains("Messages (live state) · idle"), "{s}");
    h.keys("C");
    let s = h.screen();
    assert!(s.contains("LIVE from vcan0 · 455 frames · 3 IDs"), "{s}");
    h.keys("esc c c");
}

#[test]
fn stopping_leaves_an_ordinary_capture_and_its_file() {
    let (bench, mut h) = capturing("stop");
    traffic(&bench, "vcan0", 0, 1000);
    h.tick(33);
    h.keys("down down");
    let selected = h.app.sel_key;
    // The key that started the capture asks before it ends it.
    h.keys("L");
    let said = dialog(&mut h);
    assert!(said.contains("vcan0: 130 frames in 00:00.990 so far, from vcan0, recorded to"), "{said}");
    assert!(said.contains("[s] stop capturing") && said.contains("[Esc] cancel"), "{said}");
    h.keys("esc");
    assert!(h.app.is_recording(0));
    // Frames that arrive before the reader is stopped are still taken in.
    traffic(&bench, "vcan0", 1000, 1500);
    h.keys("L s");
    assert!(h.app.popups.is_empty() && !h.app.is_recording(0));
    let cap = h.app.capture(0).unwrap().clone();
    assert!(!cap.is_growing());
    assert_eq!((cap.frames.len(), cap.duration_us), (195, 1_490_000));
    let path = h.dir().join("vcan0.log");
    assert_eq!(h.status(), format!("Stopped. vcan0: 195 frames, 3 IDs in 00:01.490 — recorded to {}", path.display()));
    // Nothing follows any more: the capture is one that can be played.
    let s = h.screen();
    assert!(!s.contains("LIVE"), "{s}");
    assert!(s.contains("Capture: ● vcan0 ") && s.contains("⏸ PAUSED  x1    00:01.490 / 00:01.490"), "{s}");
    assert_eq!(h.app.sel_key, selected, "the selection is the user's");
    assert!(!h.app.animating());
    h.keys("home space").tick(250);
    assert_eq!(h.app.engine.playhead_us(), 250_000);
    h.keys("v");
    assert!(h.screen().contains("Trace · 34/195"), "{}", h.screen());
    h.keys("v space");

    // What was recorded is what was shown: read from its file again, it is the same capture.
    let before = (cap.frames.clone(), cap.payload.clone(), cap.start_abs_us, cap.keys().to_vec());
    h.command("reload");
    h.app.wait_for_loads();
    assert!(h.status().starts_with("Loaded vcan0: 195 frames, 3 IDs"), "{}", h.status());
    let again = h.app.capture(0).unwrap().clone();
    assert_eq!((again.frames.clone(), again.payload.clone(), again.start_abs_us, again.keys().to_vec()), before);
    assert_eq!(again.stats(COUNTER), cap.stats(COUNTER));
    // And a project that is saved finds it there.
    let project = h.dir().join("bench.cantilever.toml");
    h.keys("ctrl-s");
    let saved = std::fs::read_to_string(&project).unwrap();
    assert!(saved.contains("path = \"vcan0.log\"") && saved.contains("label = \"vcan0\""), "{saved}");
    let mut reopened = Harness::new(100, 30);
    reopened.app.open_project(&project).unwrap();
    reopened.app.wait_for_loads();
    assert_eq!(reopened.app.capture(0).unwrap().frames.len(), 195);
    // The next capture of the same interface gets a file and a label of its own.
    h.keys("L");
    assert_eq!(form(&h).text("record"), h.dir().join("vcan0-2.log").to_string_lossy());
    h.keys("enter");
    assert_eq!((h.app.slots.len(), h.app.label(1), h.app.current), (2, "vcan0-2", 1));
    assert!(h.app.is_recording(1) && !h.app.is_recording(0));
    h.command("live stop");
    assert!(h.app.live_slots().is_empty());
    h.command("live stop");
    assert_eq!(h.status(), "nothing is being captured");
}

#[test]
fn a_capture_that_heard_nothing_leaves_nothing_behind() {
    let (bench, mut h) = capturing("silent");
    let path = h.dir().join("vcan0.log");
    assert!(path.is_file() && !h.app.dirty);
    bench.quiet("vcan0", 3_000_000);
    h.tick(33);
    h.keys("L s");
    assert!(h.app.slots.is_empty() && h.app.project.captures.is_empty());
    assert!(!path.exists(), "the file that was begun for it is gone");
    assert!(!h.app.dirty, "and the project is as it was");
    assert!(h.status().starts_with("Nothing was heard on vcan0"), "{}", h.status());
    assert!(h.screen().contains("No capture open."));
    // The name is free again.
    h.keys("L");
    assert_eq!(form(&h).text("record"), path.to_string_lossy());
}

#[test]
fn what_goes_wrong_while_capturing_is_said() {
    let (bench, mut h) = capturing("trouble");
    traffic(&bench, "vcan0", 0, 500);
    h.tick(33);
    // The interface is taken down: the capture waits for it, and every screen says so.
    bench.say("vcan0", LiveEvent::Down);
    h.tick(33);
    assert_eq!(h.status(), "vcan0 went down: the capture goes on when it is back up");
    h.app.status = None;
    let s = h.screen();
    assert!(
        s.contains("Capture: ● vcan0 LIVE (down)") && s.lines().next().unwrap().contains("● LIVE vcan0 (down)"),
        "{s}"
    );
    bench.say("vcan0", LiveEvent::Up);
    h.tick(33);
    assert_eq!(h.status(), "vcan0 is up again");
    assert!(!h.screen().contains("(down)"));
    // Frames are news of it being up as well.
    bench.say("vcan0", LiveEvent::Down);
    traffic(&bench, "vcan0", 500, 600);
    h.tick(33);
    assert!(!h.screen().contains("(down)"));

    // Frames were lost: said once, counted to the end.
    bench.say("vcan0", LiveEvent::Dropped(3));
    h.tick(33);
    assert!(h.status().contains("frames are arriving faster than they are read"), "{}", h.status());
    h.app.status = None;
    bench.say("vcan0", LiveEvent::Dropped(12));
    h.tick(33);
    assert_eq!(h.status(), "");
    // The recording cannot be written: the capture goes on in memory, and can be saved from there.
    bench.say("vcan0", LiveEvent::RecordFailed("No space left on device (os error 28)".into()));
    h.tick(33);
    assert!(
        h.status().contains("can no longer be written (No space left on device (os error 28))")
            && h.status().contains(":export log <file>"),
        "{}",
        h.status()
    );
    traffic(&bench, "vcan0", 600, 700);
    h.tick(33);
    assert_eq!(h.app.capture(0).unwrap().frames.len(), 91);

    // The adapter is unplugged: the capture ends by itself and keeps what it has.
    bench.say("vcan0", LiveEvent::Ended("the interface is gone (was it unplugged?)".into()));
    h.tick(33);
    assert!(!h.app.is_recording(0) && !h.app.capture(0).unwrap().is_growing());
    let said = h.status();
    assert!(
        said.starts_with("The capture of vcan0 ended: the interface is gone (was it unplugged?). vcan0: 91 frames"),
        "{said}"
    );
    assert!(said.contains("12 lost") && said.contains("the recording is incomplete: :export log <file>"), "{said}");
    assert!(!h.screen().contains("LIVE"));
    // What is in memory can be written out whole.
    let whole = h.dir().join("whole.log");
    h.command(&format!("export log {}", whole.display()));
    assert_eq!(std::fs::read_to_string(&whole).unwrap().lines().count(), 91);

    // One that ends before anything was heard leaves nothing.
    h.keys("L enter");
    bench.say("vcan0", LiveEvent::Ended("the interface is gone (was it unplugged?)".into()));
    h.tick(33);
    assert_eq!(h.app.slots.len(), 1);
    assert!(h.status().starts_with("The capture of vcan0 ended before anything was heard"), "{}", h.status());
}

#[test]
fn a_capture_in_progress_is_handled_with_care() {
    let (bench, mut h) = capturing("care");
    traffic(&bench, "vcan0", 0, 300);
    h.tick(33);
    // Its file is still being written: it is not read again from there, nor split.
    h.command("reload");
    assert!(h.status().contains("is still being recorded"), "{}", h.status());
    assert!(h.app.is_recording(0) && h.app.capture(0).unwrap().frames.len() == 39);
    h.command("split-iface");
    assert!(h.status().contains("only one interface"), "{}", h.status());
    // It can be written out as it is so far, and goes on growing.
    let so_far = h.dir().join("so-far.log");
    h.command(&format!("export log {}", so_far.display()));
    assert_eq!(std::fs::read_to_string(&so_far).unwrap().lines().count(), 39);
    traffic(&bench, "vcan0", 300, 400);
    h.tick(33);
    assert_eq!(h.app.capture(0).unwrap().frames.len(), 52);
    // Annotating does not wait for the capture to end.
    h.keys("n").text("Counter").keys("enter t").text("live").keys("enter");
    assert_eq!(h.app.project.name(COUNTER), Some("Counter"));
    traffic(&bench, "vcan0", 400, 500);
    h.tick(33);
    let s = h.screen();
    assert!(row(&s, "100").contains("Counter") && row(&s, "100").contains("live"), "{s}");
    // Bookmarks are in the capture's own time, which starts at its first frame as it will in the file.
    h.keys("m enter");
    assert_eq!((h.app.project.bookmarks[0].capture.as_str(), h.app.project.bookmarks[0].ts_us), ("vcan0", 490_000));

    // Quitting says what happens to it; quitting anyway ends it.
    h.keys("q");
    let said = dialog(&mut h);
    assert!(said.contains("Quitting ends the capture of vcan0; what was heard is in"), "{said}");
    h.keys("esc");
    // Closing the capture stops its reader: the file is complete and stays.
    let path = h.dir().join("vcan0.log");
    h.command("close");
    assert!(h.app.slots.is_empty() && h.app.live_slots().is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 65);
    assert!(!h.app.animating());
    assert!(!h.screen().contains("LIVE"));
}

#[test]
fn interfaces_are_looked_for_until_one_is_there() {
    let bench = Arc::new(Bench::default());
    let mut h = Harness::on(110, 34, &bench, "none");
    h.keys("L");
    let said = dialog(&mut h);
    assert!(said.contains("`ip link` lists no CAN interface. Plug in an adapter and it appears here."), "{said}");
    assert!(said.contains("sudo ip link add dev vcan0 type vcan"), "{said}");
    h.keys("enter");
    assert_eq!(form(&h).error.as_deref(), Some("there is no CAN interface to capture from (Ctrl-r looks again)"));
    // One is plugged in: the dialog finds it by itself, set as it is.
    bench.state().interfaces = Bench::with(&["can0"]).state().interfaces.clone();
    h.tick(1000);
    assert!(form(&h).field("bitrate").is_none(), "not looked for at every tick");
    h.tick(1000);
    assert_eq!((form(&h).text("bitrate").as_str(), form(&h).choice("iface")), ("250000", 0));
    assert!(form(&h).error.is_none());
    assert!(dialog(&mut h).contains("now: gs_usb · down · 250 kbit/s"));
    // Once there is one, the dialog is left alone: what is typed is not replaced.
    h.keys("down ctrl-u").text("500k");
    bench.state().interfaces.clear();
    h.tick(5000);
    assert_eq!(form(&h).text("bitrate"), "500k");
    // Looking again by hand sees that it is gone.
    h.keys("ctrl-r");
    assert!(form(&h).field("bitrate").is_none());
    h.keys("esc");

    // An interface that is named but not there is said to be missing, with what there is.
    bench.state().interfaces = Bench::with(&["can0", "vcan0"]).state().interfaces.clone();
    h.command("live can7");
    assert_eq!(form(&h).error.as_deref(), Some("there is no CAN interface `can7`: `ip link` lists can0, vcan0"));
    assert_eq!(form(&h).choice("iface"), 0);
    h.keys("esc");
    // Looking for interfaces can fail altogether; why is said where the interfaces would be.
    bench.state().broken = Some("there is no `ip` command here (it comes with iproute2)".into());
    h.keys("L");
    assert!(dialog(&mut h).contains("there is no `ip` command here (it comes with iproute2)"));
    bench.state().broken = None;
    h.keys("f5");
    assert_eq!(form(&h).text("bitrate"), "250000");
    // The interface captured from last is the one offered next time.
    h.keys("esc");
    h.command("live vcan0");
    h.keys("enter");
    h.command("live stop");
    h.keys("L");
    assert_eq!(form(&h).choice("iface"), 1);
}

/// The frames of a trace index, in order.
fn listed(h: &mut Harness, slot: usize) -> Vec<u32> {
    h.app.ensure_trace(slot);
    let cap = h.app.capture(slot).unwrap().clone();
    let trace = &h.app.slots[slot].trace;
    (0..trace.len(&cap)).map(|pos| trace.frame(pos)).collect()
}

#[test]
fn the_trace_of_a_growing_capture_is_the_trace_of_the_capture_so_far() {
    let whole = cantilever_core::load_capture(&data("j1939.log"), CaptureId(1), &Default::default(), None).unwrap();
    // Filters of every kind: none, by message, by payload, by statistics that
    // change as the capture grows, and by what transport sessions carried.
    let filters = [
        "",
        "id:0CF00400",
        "pgn:0xFECA | pgn:0xD300",
        "data[0]&0x01",
        "changing",
        "static | data[1]=0x02",
        "rate>15",
        "count<4",
        "-rate>15 dlc:8 | data[0]=0x20",
    ];
    for (protocol, budget) in [(Protocol::J1939, 100_000), (Protocol::J1939, 7), (Protocol::Raw, 5)] {
        for filter in filters {
            let bench = Arc::new(Bench::with(&["vcan0"]));
            let mut h = Harness::on(100, 30, &bench, "trace");
            h.app.project.protocol = protocol;
            h.app.sync_limit = budget;
            h.keys("L enter");
            h.command(&format!("filter {filter}"));
            assert_eq!(h.app.filter.source(), filter, "{}", h.status());
            for (n, frames) in whole.frames.chunks(9).enumerate() {
                let mut batch = FrameBatch::new();
                for f in frames {
                    batch.push(whole.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, whole.data(f));
                }
                bench.hear_batch("vcan0", batch);
                h.tick(33);
                // The same frames as a capture that is complete, with the same filter.
                let mut so_far: Capture = (**h.app.capture(0).unwrap()).clone();
                so_far.seal();
                let mut reference = Harness::new(100, 30);
                reference.app.project.protocol = protocol;
                reference.app.add_capture_ready(so_far, h.app.project.captures[0].clone());
                reference.app.set_filter(filter).unwrap();
                let expected = listed(&mut reference, 0);
                // The growing one gets there a stretch at a time when stretches are short,
                // and not more often than once a second where rebuilding is not cheap.
                let mut got = listed(&mut h, 0);
                for _ in 0..400 {
                    if got == expected && !h.app.slots[0].trace.is_pending() {
                        break;
                    }
                    h.tick(300);
                    got = listed(&mut h, 0);
                }
                assert_eq!(got, expected, "{protocol:?}, budget {budget}, `{filter}`, after batch {n}");
            }
            // Stopped, it is rebuilt from the whole (in the background, where that is
            // not cheap) and says the same.
            let live = listed(&mut h, 0);
            h.command("live stop");
            listed(&mut h, 0);
            h.app.wait_for_loads();
            assert_eq!(listed(&mut h, 0), live, "{protocol:?}, budget {budget}, `{filter}`");
        }
    }
}

#[test]
fn j1939_is_read_as_it_arrives() {
    let whole = cantilever_core::load_capture(&data("j1939.log"), CaptureId(1), &Default::default(), None).unwrap();
    let bench = Arc::new(Bench::with(&["vcan0"]));
    let mut h = Harness::on(130, 40, &bench, "j1939");
    h.keys("L enter");
    h.command("protocol j1939");
    h.keys("v");
    let mut sessions = Vec::new();
    for frames in whole.frames.chunks(5) {
        let mut batch = FrameBatch::new();
        for f in frames {
            batch.push(whole.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, whole.data(f));
        }
        bench.hear_batch("vcan0", batch);
        h.tick(33);
        h.screen();
        sessions.push(h.app.j1939(0).unwrap().messages.len());
    }
    // Sessions complete one after the other while the capture runs.
    assert_eq!((sessions[0], *sessions.last().unwrap()), (0, 2));
    assert!(sessions.windows(2).all(|w| w[0] <= w[1]) && sessions.contains(&1), "{sessions:?}");
    // What the capture is found to hold is what the file holds.
    let live = h.app.j1939(0).unwrap();
    let file = cantilever_core::j1939::J1939Analysis::analyze(&whole);
    assert_eq!((&live.messages, &live.claims), (&file.messages, &file.claims));
    let cap = h.app.capture(0).unwrap().clone();
    let hidden = (4 - 1) + (5 - 1);
    assert_eq!(h.app.slots[0].trace.len(&cap), cap.frames.len() - hidden);
    h.command("filter pgn:0xFECA | pgn:0xD300");
    let s = h.screen();
    assert!(s.contains("TP ×4") && s.contains("TP ×5"), "{s}");
    // Address claims become nodes while it runs.
    h.command("j1939-nodes");
    assert_eq!(h.app.project.nodes.len(), 2, "{}", h.status());
    assert_eq!(h.app.focus, Focus::Main(0));
    assert_eq!(h.app.view, View::Playback);
}

#[test]
fn a_recording_grows_where_it_is() {
    // Whatever is on screen while frames arrive, the capture is the same one: it is
    // never copied to be extended, which with millions of frames would be felt.
    let (bench, mut h) = capturing("in-place");
    h.app.add_capture_path(&data("idle.log"), None);
    h.app.wait_for_loads();
    h.command("protocol j1939");
    traffic(&bench, "vcan0", 0, 200);
    h.tick(33);
    h.app.sel_key = Some(COUNTER);
    let at = Arc::as_ptr(h.app.capture(0).unwrap());
    let mut ms = 200;
    // Keys to press, and a command to run after them: every view, graph and dialog.
    let screens: [(&str, &str); 16] = [
        ("", ""),
        ("v", "filter changing"),
        ("v 3", ""),
        ("g", ""),
        ("g", ""),
        ("] u 2", ""),
        ("enter", ""),
        ("esc 1 B", ""),
        ("esc C", ""),
        ("esc c", ""),
        ("c", ""),
        ("c i enter", ""),
        ("esc S", ""),
        ("esc ?", ""),
        ("esc v", "filter rate>15 data[0]&1"),
        ("", "filter"),
    ];
    for (keys, command) in screens {
        h.keys(keys);
        if !command.is_empty() {
            h.command(command);
        }
        let keys = format!("{keys} :{command}");
        for _ in 0..3 {
            traffic(&bench, "vcan0", ms, ms + 30);
            ms += 30;
            h.tick(33);
            h.screen();
            let capture = h.app.capture(0).unwrap();
            assert_eq!(Arc::as_ptr(capture), at, "copied while showing `{keys}`");
            assert_eq!(Arc::strong_count(capture), 2, "held by the capture list and the engine, after `{keys}`");
        }
    }
    assert_eq!(h.app.capture(0).unwrap().frames.len(), (ms / 10 + ms.div_ceil(50) + ms.div_ceil(100)) as usize);
    // Someone who does hold on to it keeps what they have, and the capture goes on from a copy.
    let held = h.app.capture(0).unwrap().clone();
    let frames = held.frames.len();
    traffic(&bench, "vcan0", ms, ms + 100);
    h.tick(33);
    assert_ne!(Arc::as_ptr(h.app.capture(0).unwrap()), at);
    assert_eq!((held.frames.len(), h.app.capture(0).unwrap().frames.len()), (frames, frames + 13));
}

#[test]
fn opening_another_project_ends_a_recording_first() {
    let (bench, mut h) = capturing("replaced");
    traffic(&bench, "vcan0", 0, 100);
    h.tick(33);
    let recording = h.dir().join("vcan0.log");
    let other = h.dir().join("other.cantilever.toml");
    std::fs::write(&other, "version = 1\n").unwrap();
    h.command(&format!("project {}", other.display()));
    // There is something that was not saved: asked first, like for any other change.
    assert!(dialog(&mut h).contains("replaces the current project, which has unsaved changes"));
    assert!(h.app.is_recording(0));
    h.keys("d");
    assert!(h.app.slots.is_empty() && h.app.live_slots().is_empty());
    assert_eq!(h.app.project_path.as_deref(), Some(other.as_path()));
    assert_eq!(std::fs::read_to_string(&recording).unwrap().lines().count(), 13, "what was heard is in its file");
    assert!(!h.app.animating());
}
