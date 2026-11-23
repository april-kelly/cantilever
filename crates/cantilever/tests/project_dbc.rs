//! Project persistence, autosave, DBC export and import, and the headless CLI.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use cantilever::app::SlotState;
use cantilever::popup::Popup;
use cantilever_core::MessageKey;
use cantilever_core::project::{Confidence, Project};
use common::{Harness, data};

const ENGINE: MessageKey = MessageKey::standard(0x0C9);
const BRAKE: MessageKey = MessageKey::standard(0x1A0);
const LAMP: MessageKey = MessageKey::standard(0x2F0);

/// A scratch directory with copies of the sample logs.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("cantilever-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["idle.log", "brake.log"] {
            std::fs::copy(data(f), dir.join(f)).unwrap();
        }
        Scratch(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn session(&self) -> Harness {
        let mut h = Harness::new(120, 40);
        h.app.add_capture_path(&self.path("idle.log"), None);
        h.app.add_capture_path(&self.path("brake.log"), None);
        h.app.wait_for_loads();
        h.app.dirty = false;
        h.app.status = None;
        h
    }

    fn open(&self, project: &str) -> Harness {
        let mut h = Harness::new(120, 40);
        h.app.open_project(&self.path(project)).unwrap();
        h.app.wait_for_loads();
        h
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Annotate the brake message the way a user would.
fn annotate(h: &mut Harness) {
    h.app.current = 1;
    h.app.apply_mode();
    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("BrakeStatus").keys("enter");
    h.keys("t").text("brake").keys("enter");
    h.keys("d").text("Changes when the pedal is pressed.").keys("alt-3 ctrl-s");
    h.keys("N").text("ABS").keys("enter");
    h.keys("g").text("3").keys("enter B down V S ctrl-u").text("PedalPos");
    for _ in 0..6 {
        h.keys("down");
    }
    h.keys("ctrl-u").text("0.5").keys("down down down down ctrl-u").text("%").keys("enter");
    h.keys("down down d").text("looks like a rolling counter").keys("enter esc");
    h.app.sel_key = Some(LAMP);
    h.keys("t").text("brake").keys("enter");
}

#[test]
fn save_and_reopen_restores_everything() {
    let dir = Scratch::new("save");
    let mut h = dir.session();
    annotate(&mut h);
    h.command("offset 2 -250ms");
    h.command("bitrate 1 500k");
    h.keys("m").text("pedal down").keys("enter");
    h.command("filter tag:brake");
    h.command("filter save brakes");
    assert!(h.app.dirty);
    assert!(h.screen().contains("project: untitled*"));

    let file = dir.path("analysis.cantilever.toml");
    h.command(&format!("w {}", file.display()));
    assert!(!h.app.dirty);
    assert!(h.status().contains("Saved"), "{}", h.status());
    assert!(h.screen().contains("project: analysis\n"), "{}", h.screen());
    let text = std::fs::read_to_string(&file).unwrap();
    // Human-readable, relative paths, hashes for change detection.
    for needle in [
        "version = 1",
        "path = \"idle.log\"",
        "label = \"brake\"",
        "offset_us = -250000",
        "bitrate = 500000",
        "sha256 = \"",
        "[message.0x1A0]",
        "name = \"BrakeStatus\"",
        "confidence = \"likely\"",
        "transmitter = \"ABS\"",
        "[[message.0x1A0.signal]]",
        "name = \"PedalPos\"",
        "factor = 0.5",
        "looks like a rolling counter",
        "[[bookmark]]",
        "[[filter]]",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in\n{text}");
    }

    let mut again = dir.open("analysis.cantilever.toml");
    assert!(!again.app.dirty);
    assert_eq!(again.app.project.messages, h.app.project.messages);
    assert_eq!(again.app.project.tags, h.app.project.tags);
    assert_eq!(again.app.project.nodes, h.app.project.nodes);
    assert_eq!(again.app.project.bookmarks, h.app.project.bookmarks);
    assert_eq!(again.app.project.saved_filters, h.app.project.saved_filters);
    assert_eq!(again.app.ready_slots().len(), 2);
    assert_eq!(again.app.project.captures[1].offset_us, -250_000);
    assert_eq!(again.app.shift(0), 250_000, "offsets take effect on load");
    let s = again.screen();
    assert!(s.contains("project: analysis") && s.contains("BrakeStatus"), "{s}");
    // Ctrl-S on a saved project just saves.
    again.app.sel_key = Some(ENGINE);
    again.keys("n").text("Engine").keys("enter ctrl-s");
    assert!(!again.app.dirty);
    assert!(std::fs::read_to_string(&file).unwrap().contains("name = \"Engine\""));
}

#[test]
fn first_save_asks_for_a_name_and_quit_protects_changes() {
    let dir = Scratch::new("quit");
    let mut h = dir.session();
    // Nothing changed: q quits immediately.
    h.keys("q");
    assert!(h.app.quit);
    h.app.quit = false;

    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("Brake").keys("enter q");
    let s = h.screen();
    assert!(
        s.contains("Unsaved changes") && s.contains("[s] save and quit") && s.contains("[d] discard and quit"),
        "{s}"
    );
    h.keys("esc");
    assert!(!h.app.quit && h.app.popups.is_empty());

    // Save and quit on an untitled project asks where to save (default next to the first capture).
    h.keys("q s");
    let s = h.screen();
    assert!(s.contains("Save project as") && s.contains("analysis.cantilever.toml"), "{s}");
    h.keys("ctrl-u").text(&dir.path("mine").to_string_lossy()).keys("enter");
    assert!(h.app.quit);
    assert!(dir.path("mine.cantilever.toml").is_file(), "the extension is added");

    // Discard.
    let mut h = dir.session();
    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("X").keys("enter q d");
    assert!(h.app.quit);
    // :q! never asks; Ctrl-C asks like q.
    let mut h = dir.session();
    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("X").keys("enter ctrl-c");
    assert!(h.screen().contains("Unsaved changes"));
    h.keys("esc");
    h.command("q!");
    assert!(h.app.quit);
}

#[test]
fn autosave_and_recovery() {
    let dir = Scratch::new("autosave");
    let mut h = dir.session();
    h.app.config.autosave_secs = 60;
    let file = dir.path("p.cantilever.toml");
    h.command(&format!("w {}", file.display()));
    let auto = dir.path("p.cantilever.toml.autosave");
    h.tick(61_000);
    assert!(!auto.exists(), "nothing to autosave while unchanged");
    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("Unsaved").keys("enter");
    h.tick(30_000);
    assert!(!auto.exists(), "not before the interval");
    h.tick(31_000);
    assert!(auto.is_file(), "autosaved after the interval");
    assert!(!std::fs::read_to_string(&file).unwrap().contains("Unsaved"), "the project file itself is untouched");

    // A new session notices the newer autosave and can recover it.
    let mut fresh = dir.open("p.cantilever.toml");
    assert_eq!(fresh.app.pending_recovery(), Some(auto.clone()));
    assert_eq!(fresh.app.project.name(BRAKE), None);
    fresh.app.recover_autosave().unwrap();
    fresh.app.wait_for_loads();
    assert_eq!(fresh.app.project.name(BRAKE), Some("Unsaved"));
    assert!(fresh.app.dirty, "recovered work still needs saving");
    assert_eq!(fresh.app.ready_slots().len(), 2);
    // Saving removes the autosave.
    fresh.keys("ctrl-s");
    assert!(!auto.exists());
    assert_eq!(fresh.app.pending_recovery(), None);
}

#[test]
fn missing_and_changed_capture_files() {
    let dir = Scratch::new("missing");
    let mut h = dir.session();
    annotate(&mut h);
    let file = dir.path("p.cantilever.toml");
    h.command(&format!("w {}", file.display()));
    std::fs::rename(dir.path("brake.log"), dir.path("moved.log")).unwrap();
    // idle.log gets one more frame after the project was saved.
    let mut idle = std::fs::read_to_string(dir.path("idle.log")).unwrap();
    idle.push_str("(1700000005.500000) can0 7FF#00\n");
    std::fs::write(dir.path("idle.log"), idle).unwrap();

    let mut again = dir.open("p.cantilever.toml");
    // Annotations load even though a capture is unavailable.
    assert_eq!(again.app.project.name(BRAKE), Some("BrakeStatus"));
    assert!(matches!(again.app.slots[1].state, SlotState::Failed { missing: true, .. }));
    assert_eq!(again.app.ready_slots(), vec![0]);
    assert!(again.status().contains("file changed since the project was saved"), "{}", again.status());
    assert!(again.app.dirty, "the new hash wants saving");
    again.keys("C");
    let s = again.screen();
    assert!(s.contains("file not found — R relocates"), "{s}");
    again.keys("down R ctrl-u").text(&dir.path("moved.log").to_string_lossy()).keys("enter");
    again.app.wait_for_loads();
    assert_eq!(again.app.ready_slots(), vec![0, 1]);
    assert!(again.app.project.captures[1].path.ends_with("moved.log"));
    // A wrong location is refused in the prompt.
    again.keys("R ctrl-u").text("/no/such/file.log").keys("enter");
    assert!(again.screen().contains("no such file"), "{}", again.screen());
}

#[test]
fn capture_settings_form() {
    let dir = Scratch::new("settings");
    let mut h = dir.session();
    h.keys("C e");
    let s = h.screen();
    assert!(
        s.contains("Capture settings") && s.contains("Label") && s.contains("Time offset") && s.contains("Bitrate"),
        "{s}"
    );
    h.keys("ctrl-u")
        .text("baseline")
        .keys("down right down ctrl-u")
        .text("1.5s")
        .keys("down")
        .text("250k")
        .keys("enter");
    let c = &h.app.project.captures[0];
    assert_eq!((c.label.as_str(), c.offset_us, c.bitrate), ("baseline", 1_500_000, Some(250_000)));
    assert_eq!(c.colour.to_string(), "white", "cyan + one step");
    assert_eq!(h.app.shift(0), 1_500_000);
    // Validation keeps the form open.
    h.keys("e down down ctrl-u").text("later").keys("enter");
    assert!(h.screen().contains("offset: enter a time"), "{}", h.screen());
    h.keys("esc e ctrl-u").text("brake").keys("enter");
    assert!(h.screen().contains("already called `brake`"), "{}", h.screen());
    h.keys("esc");
    // Remove a capture (asks first).
    h.keys("down d");
    assert!(h.screen().contains("Remove `brake` from the project?"));
    h.keys("y esc");
    assert_eq!(h.app.project.captures.len(), 1);
    assert_eq!(h.app.ready_slots(), vec![0]);
}

#[test]
fn export_dialog_writes_a_dbc_that_imports_back() {
    let dir = Scratch::new("export");
    let mut h = dir.session();
    annotate(&mut h);
    h.keys("E");
    let s = h.screen();
    assert!(
        s.contains("Export DBC")
            && s.contains("Include guesses")
            && s.contains("Unannotated stubs")
            && s.contains("Cycle times"),
        "{s}"
    );
    let out = dir.path("car.dbc");
    h.keys("ctrl-u").text(&out.to_string_lossy()).keys("enter");
    assert!(h.status().contains("Exported 2 messages, 1 signals"), "{}", h.status());
    assert_eq!(h.app.project.dbc_settings.output.as_deref(), Some(out.as_path()));
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("BO_ 416 BrakeStatus: 8 ABS"), "{text}");
    assert!(text.contains(" SG_ PedalPos : 8|8@1+ (0.5,0) [0|0] \"%\" Vector__XXX"), "{text}");
    assert!(text.contains("BO_ 752 MSG_2F0: 2 Vector__XXX"), "tagged-only message under an automatic name\n{text}");
    assert!(
        text.contains("CM_ BO_ 416 \"Changes when the pedal is pressed.\n[byte 3] looks like a rolling counter\";"),
        "{text}"
    );
    assert!(
        text.contains("BA_ \"CantileverTags\" BO_ 416 \"brake\";")
            && text.contains("BA_ \"CantileverConfidence\" BO_ 416 2;"),
        "{text}"
    );

    // Import into a fresh session over the same captures: everything comes back.
    let mut fresh = dir.session();
    fresh.command(&format!("import dbc {}", out.display()));
    assert!(fresh.status().contains("2 new, 0 completed, 0 unchanged"), "{}", fresh.status());
    let mut expect = h.app.project.messages.clone();
    for m in expect.values_mut() {
        m.dlc = fresh.app.project.messages.values().find(|x| x.name == m.name).and_then(|x| x.dlc);
    }
    assert_eq!(fresh.app.project.messages, expect);
    assert_eq!(fresh.app.project.messages[&BRAKE].dlc, Some(8));
    assert!(fresh.app.project.node("ABS").is_some() && fresh.app.project.tag("brake").is_some());
    // The whole import is one undo step.
    fresh.keys("u");
    assert!(fresh.app.project.messages.is_empty() && fresh.app.project.nodes.is_empty());
    // Importing into the session that exported it changes nothing.
    h.command(&format!("import dbc {}", out.display()));
    assert!(
        h.status().contains("0 new") && h.status().contains("nothing to change") || h.status().contains("2 completed"),
        "{}",
        h.status()
    );
}

#[test]
fn export_options_stubs_guesses_cycle_times_and_scope() {
    let dir = Scratch::new("options");
    let mut h = dir.session();
    annotate(&mut h);
    h.app.sel_key = Some(BRAKE);
    // Mark the signal as a guess.
    h.keys("enter d alt-2 ctrl-s esc");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].confidence, Confidence::Guess);
    let out = dir.path("opts.dbc");
    h.command(&format!("export dbc {}", out.display()));
    assert!(h.status().contains("2 messages, 0 signals; skipped 1 guess-confidence items"), "{}", h.status());
    assert!(!std::fs::read_to_string(&out).unwrap().contains("PedalPos"));

    // Turn everything on in the dialog: guesses, stubs, cycle times.
    h.keys("E up up space up space up space enter");
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(h.status().contains("7 messages, 1 signals (5 stubs)"), "{}", h.status());
    assert!(text.contains("PedalPos") && text.contains("BO_ 201 MSG_0C9: 8 Vector__XXX"), "{text}");
    assert!(
        text.contains("BA_ \"GenMsgCycleTime\" BO_ 416 20;") && text.contains("BA_ \"GenMsgCycleTime\" BO_ 201 10;"),
        "{text}"
    );
    assert!(h.app.project.dbc_settings.include_guesses && h.app.project.dbc_settings.include_stubs);

    // Scope: only messages tagged "brake"; an unknown tag is refused.
    h.keys("E");
    for _ in 0..6 {
        h.keys("up");
    }
    h.keys("right down").text("nope").keys("enter");
    assert!(h.screen().contains("there is no tag `nope`"), "{}", h.screen());
    h.keys("ctrl-u").text("brake").keys("enter");
    assert!(h.status().contains("2 messages, 1 signals"), "{}", h.status());
    // Scope: current filter.
    h.keys("E");
    for _ in 0..6 {
        h.keys("up");
    }
    h.keys("right enter");
    assert!(h.screen().contains("there is no filter set"), "{}", h.screen());
    h.keys("esc");
    h.command("filter id:0x2F0");
    h.keys("E");
    for _ in 0..6 {
        h.keys("up");
    }
    h.keys("right enter");
    assert!(h.status().contains("1 messages, 0 signals"), "{}", h.status());
}

#[test]
fn export_validation_errors_and_warnings() {
    let dir = Scratch::new("validate");
    let mut h = dir.session();
    annotate(&mut h);
    h.app.sel_key = Some(BRAKE);
    // A second signal over the same bits: export refuses.
    h.keys("S ctrl-u").text("Clash").keys("down ctrl-u").text("12").keys("down ctrl-u").text("8").keys("enter");
    let out = dir.path("bad.dbc");
    h.command(&format!("export dbc {}", out.display()));
    let s = h.screen();
    assert!(
        s.contains("Export failed") && s.contains("Nothing was written") && s.contains("PedalPos: overlaps `Clash`"),
        "{s}"
    );
    assert!(!out.exists());
    h.keys("esc");
    // Marking one as an alternative fixes it.
    h.keys("enter down e esc");
    h.command(&format!("export dbc {}", out.display()));
    assert!(h.status().contains("1 signals not marked for export"), "{}", h.status());
    assert!(out.is_file());

    // Warnings (a name needing sanitising elsewhere, min above max) ask before writing.
    std::fs::remove_file(&out).unwrap();
    h.keys("enter enter down down down down down down down down ctrl-u")
        .text("9")
        .keys("down ctrl-u")
        .text("1")
        .keys("enter esc");
    h.command(&format!("export dbc {}", out.display()));
    let s = h.screen();
    assert!(
        s.contains("Export warnings") && s.contains("minimum 9 is above maximum 1") && s.contains("[w] write anyway"),
        "{s}"
    );
    assert!(!out.exists(), "not written until confirmed");
    h.keys("esc");
    assert!(!out.exists());
    h.command(&format!("export dbc {}", out.display()));
    h.keys("w");
    assert!(out.is_file());
    assert!(h.status().contains("1 warnings"), "{}", h.status());
}

#[test]
fn import_with_conflicts_opens_the_merge_view() {
    let dir = Scratch::new("merge");
    let dbc = dir.path("other.dbc");
    std::fs::write(
        &dbc,
        "VERSION \"\"\n\nBU_: ECM\n\n\
BO_ 416 BrakePedal: 8 ECM\n SG_ PedalPos : 8|8@1+ (0.4,0) [0|100] \"%\" Vector__XXX\n SG_ Counter : 24|8@1+ (1,0) [0|0] \"\" Vector__XXX\n\n\
BO_ 201 EngineData: 8 ECM\n SG_ Rpm : 7|16@0+ (0.25,0) [0|16000] \"rpm\" Vector__XXX\n\n\
BO_ 1000 Static: 4 Vector__XXX\n\n\
CM_ BO_ 201 \"Engine speed and load\";\n",
    )
    .unwrap();
    let mut h = dir.session();
    annotate(&mut h);
    h.app.sel_key = Some(ENGINE);
    h.keys("t").text("engine").keys("enter");
    h.command(&format!("import dbc {}", dbc.display()));
    let Some(Popup::Merge(_)) = h.app.popups.last() else { panic!("expected the merge view: {}", h.status()) };
    let s = h.screen();
    assert!(
        s.contains("Import other.dbc") && s.contains("1 new messages · 1 completed · 0 unchanged · 1 conflicts"),
        "{s}"
    );
    assert!(s.contains("keep mine") && s.contains("0x1A0") && s.contains("BrakeStatus ⇄ BrakePedal"), "{s}");
    assert!(s.contains("name: `BrakeStatus` here, `BrakePedal` in the DBC"), "{s}");
    assert!(s.contains("PedalPos 8|8@1+") && s.contains("Counter 24|8@1+"), "both sides' signals are shown\n{s}");

    // Keep both: my signal stays, theirs come in as alternatives.
    h.keys("b");
    assert!(h.screen().contains("keep both"));
    h.keys("enter");
    assert!(h.status().contains("1 new, 1 completed, 0 unchanged, 1 conflicts resolved"), "{}", h.status());
    let brake = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(brake.name.as_deref(), Some("BrakeStatus"));
    let names: Vec<(&str, bool)> = brake.signals.iter().map(|s| (s.name.as_str(), s.export)).collect();
    assert_eq!(names, vec![("PedalPos", true), ("PedalPos_dbc", false), ("Counter", true)]);
    // The non-conflicting message was completed: my tag plus their name, signal and comment.
    let engine = h.app.project.annotation(ENGINE).unwrap();
    assert!(engine.tags.contains("engine"));
    assert_eq!(engine.name.as_deref(), Some("EngineData"));
    assert_eq!(engine.description.as_deref(), Some("Engine speed and load"));
    assert_eq!(engine.signals[0].start_bit, 8, "Motorola 7|16 is stored by its LSB");
    assert_eq!(h.app.project.name(MessageKey::standard(0x3E8)), Some("Static"));
    assert!(h.app.project.node("ECM").is_some());

    // Undo, then import again taking theirs for everything.
    h.keys("u");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals.len(), 1);
    h.command(&format!("import dbc {}", dbc.display()));
    h.keys("T enter");
    let brake = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!(brake.name.as_deref(), Some("BrakePedal"));
    assert_eq!(brake.signals.len(), 2);
    assert_eq!(brake.signals[0].factor, 0.4);
    assert!(brake.tags.contains("brake"), "my tag survives");
    // Esc in the merge view imports nothing.
    h.keys("u");
    h.command(&format!("import dbc {}", dbc.display()));
    h.keys("esc");
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().name.as_deref(), Some("BrakeStatus"));
    assert!(h.status().contains("Import cancelled"));
    // A broken file is reported, not half-imported.
    std::fs::write(&dbc, "BO_ this is not dbc").unwrap();
    h.command(&format!("import dbc {}", dbc.display()));
    assert!(h.status().contains("not a valid DBC file"), "{}", h.status());
}

#[test]
fn project_files_open_from_the_dialog_and_the_command_line() {
    let dir = Scratch::new("open-project");
    let file = dir.path("analysis.cantilever.toml");
    let mut h = dir.session();
    annotate(&mut h);
    h.command(&format!("w {}", file.display()));
    let saved = h.app.project.clone();
    let opened = |h: &mut Harness, how: &str| {
        assert!(h.app.popups.is_empty(), "{how}: {}", h.screen());
        assert!(h.status().contains("Opened analysis.cantilever.toml"), "{how}: {}", h.status());
        h.app.wait_for_loads();
        assert_eq!(h.app.project_path.as_deref(), Some(file.as_path()), "{how}");
        assert_eq!(h.app.project, saved, "{how}");
        assert_eq!(h.app.ready_slots().len(), 2, "{how}: the project's captures are loaded, the project is not one");
        assert!(!h.app.dirty, "{how}");
        let s = h.screen();
        assert!(s.contains("project: analysis") && s.contains("BrakeStatus"), "{how}\n{s}");
    };

    // The open dialog, with Tab completing the name.
    let mut h = Harness::new(120, 40);
    h.keys("o").text(&format!("{}/ana", dir.0.display())).keys("tab enter");
    opened(&mut h, "dialog");
    // The command line: `:open` by extension, `:project` for any name.
    let mut h = Harness::new(120, 40);
    h.command(&format!("open {}", file.display()));
    opened(&mut h, ":open");
    let mut h = Harness::new(120, 40);
    h.command(&format!("project {}", file.display()));
    opened(&mut h, ":project");
    // A relative path, the extension in capitals.
    let cwd = std::env::current_dir().unwrap();
    let relative = cantilever_core::project::relative_to(&file, &cwd);
    assert!(relative.is_relative() && relative.starts_with(".."), "{}", relative.display());
    let mut h = Harness::new(120, 40);
    h.command(&format!("open {}", relative.display()));
    opened(&mut h, "relative :open");
    let upper = dir.path("UPPER.TOML");
    std::fs::copy(&file, &upper).unwrap();
    let mut h = Harness::new(120, 40);
    h.keys("o").text(&upper.display().to_string()).keys("enter");
    h.app.wait_for_loads();
    assert_eq!((h.app.project_path.as_deref(), h.app.ready_slots().len()), (Some(upper.as_path()), 2));

    // Together with a log and a database: both go into the project that was opened.
    let dbc = dir.path("vendor.dbc");
    write_dbc(&dbc, &[(0x0C9, "EngineData", "Rpm")]);
    std::fs::copy(data("mixed.log"), dir.path("mixed.log")).unwrap();
    let mut h = Harness::new(120, 40);
    h.command(&format!("open {} {} {}", dir.path("mixed.log").display(), dbc.display(), file.display()));
    h.app.wait_for_loads();
    assert_eq!(h.app.project_path.as_deref(), Some(file.as_path()));
    let labels: Vec<&str> = h.app.project.captures.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["idle", "brake", "mixed"]);
    assert_eq!((h.app.project.name(BRAKE), h.app.project.name(ENGINE)), (Some("BrakeStatus"), Some("EngineData")));
    assert!(h.app.dirty, "the project gained a capture and a message");
    h.keys("u");
    assert_eq!(h.app.project.name(ENGINE), None, "the import is the one undo step in the new session");

    // What cannot be opened is refused in place and leaves the session alone.
    let other = dir.path("other.cantilever.toml");
    std::fs::copy(&file, &other).unwrap();
    let broken = dir.path("broken.toml");
    std::fs::write(&broken, "version = 1\n[[capture]]\nlabel = 7\n").unwrap();
    let mut h = Harness::new(120, 40);
    h.keys("o").text(&format!("{} {}", file.display(), other.display())).keys("enter");
    assert!(h.screen().contains("only one project can be open"), "{}", h.screen());
    h.keys("ctrl-u").text(&format!("{} {}", dir.path("idle.log").display(), broken.display())).keys("enter");
    assert!(h.screen().contains("broken.toml: "), "{}", h.screen());
    h.keys("ctrl-u").text(&dir.path("absent.toml").display().to_string()).keys("enter");
    assert!(h.screen().contains("no such file: "), "{}", h.screen());
    assert_eq!(h.app.popups.len(), 1, "the dialog stays open");
    h.keys("esc");
    h.command(&format!("project {}", broken.display()));
    assert!(h.status().contains("broken.toml: "), "{}", h.status());
    assert!(h.app.project.captures.is_empty() && h.app.project_path.is_none());
}

#[test]
fn opening_a_project_asks_before_replacing_unsaved_work() {
    let dir = Scratch::new("open-project-dirty");
    let file = dir.path("analysis.cantilever.toml");
    let mut h = dir.session();
    annotate(&mut h);
    h.command(&format!("w {}", file.display()));
    std::fs::copy(data("mixed.log"), dir.path("mixed.log")).unwrap();

    for how in ["o", ":open", ":project"] {
        // A session with a name that exists nowhere else.
        let mut h = dir.session();
        h.app.sel_key = Some(LAMP);
        h.keys("n").text("Unsaved").keys("enter");
        assert!(h.app.dirty);
        let ask = |h: &mut Harness| match how {
            "o" => {
                h.keys("o ctrl-u").text(&format!("{} {}", file.display(), dir.path("mixed.log").display()));
                h.keys("enter");
            }
            ":open" => {
                h.command(&format!("open {} {}", file.display(), dir.path("mixed.log").display()));
            }
            _ => {
                h.command(&format!("project {}", file.display()));
            }
        };
        ask(&mut h);
        let s = h.screen();
        assert!(s.contains("Unsaved changes") && s.contains("Opening analysis.cantilever.toml replaces"), "{how}\n{s}");
        // Esc keeps everything as it was.
        h.keys("esc");
        assert!(h.app.popups.is_empty(), "{how}");
        assert_eq!((h.app.project.name(LAMP), h.app.project_path.clone(), h.app.dirty), (Some("Unsaved"), None, true));
        assert_eq!(h.app.project.captures.len(), 2, "{how}: nothing was opened yet");
        // Discarding opens the project and then whatever else was named.
        ask(&mut h);
        h.keys("d");
        h.app.wait_for_loads();
        assert!(h.app.popups.is_empty(), "{how}");
        assert_eq!(h.app.project_path.as_deref(), Some(file.as_path()), "{how}");
        assert_eq!((h.app.project.name(LAMP), h.app.project.name(BRAKE)), (None, Some("BrakeStatus")), "{how}");
        assert_eq!(h.app.project.captures.len(), if how == ":project" { 2 } else { 3 }, "{how}");
        // Saved work is replaced without a question.
        h.command(&format!("w {}", dir.path("elsewhere.cantilever.toml").display()));
        ask(&mut h);
        assert!(h.app.popups.is_empty() && h.status().contains("Opened analysis"), "{how}: {}", h.status());
    }

    // An autosave newer than the project is offered, as it is at startup.
    let mut h = dir.open("analysis.cantilever.toml");
    h.app.config.autosave_secs = 60;
    h.app.sel_key = Some(LAMP);
    h.keys("n").text("Crashed").keys("enter");
    h.tick(61_000);
    assert!(dir.path("analysis.cantilever.toml.autosave").is_file());
    let mut fresh = Harness::new(120, 40);
    fresh.keys("o").text(&file.display().to_string()).keys("enter");
    assert!(fresh.screen().contains("Recover unsaved work?"), "{}", fresh.screen());
    assert_eq!(fresh.app.project.name(LAMP), None);
    fresh.keys("r");
    fresh.app.wait_for_loads();
    assert_eq!(fresh.app.project.name(LAMP), Some("Crashed"));
    assert!(fresh.app.dirty && fresh.app.popups.is_empty());
}

/// A small database: `BO_ <id> <name>` with one 8-bit signal each.
fn write_dbc(path: &Path, messages: &[(u32, &str, &str)]) {
    let mut text = String::from("VERSION \"\"\n\nBU_: ECM\n\n");
    for (id, name, signal) in messages {
        text.push_str(&format!("BO_ {id} {name}: 8 ECM\n SG_ {signal} : 0|8@1+ (1,0) [0|255] \"\" Vector__XXX\n\n"));
    }
    std::fs::write(path, text).unwrap();
}

#[test]
fn open_dialog_and_open_command_import_dbc_files() {
    let dir = Scratch::new("open-dbc");
    let dbc = dir.path("vendor.dbc");
    write_dbc(&dbc, &[(0x0C9, "EngineData", "Rpm"), (0x1A0, "BrakeStatus", "PedalPos")]);
    // The dialog: a database and a log in one go.
    let mut h = Harness::new(120, 40);
    h.keys("o").text(&format!("{} {}", dbc.display(), dir.path("idle.log").display())).keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert!(h.status().contains("Imported vendor.dbc: 2 new"), "{}", h.status());
    h.app.wait_for_loads();
    assert_eq!(h.app.project.captures.len(), 1, "the DBC is not a capture");
    assert_eq!(h.app.label(0), "idle");
    assert_eq!(h.app.project.name(ENGINE), Some("EngineData"));
    assert_eq!(h.app.project.annotation(BRAKE).unwrap().signals[0].name, "PedalPos");
    assert!(h.app.dirty && h.screen().contains("EngineData"), "{}", h.screen());
    // One undo step per imported file; the capture stays.
    h.keys("u");
    assert!(h.status().contains("Undid: import DBC"), "{}", h.status());
    assert_eq!(h.app.project.name(ENGINE), None);
    assert_eq!(h.app.project.captures.len(), 1);

    // The command, with the extension in capitals and the capture list's `a` as a way in.
    let upper = dir.path("VENDOR2.DBC");
    write_dbc(&upper, &[(0x2F0, "Lamps", "Left")]);
    h.command(&format!("open {} {}", upper.display(), dir.path("brake.log").display()));
    h.app.wait_for_loads();
    assert_eq!(h.app.project.name(LAMP), Some("Lamps"));
    assert_eq!(h.app.project.captures.len(), 2);
    h.keys("u C a ctrl-u").text(&dbc.display().to_string()).keys("enter");
    assert_eq!(h.app.project.name(ENGINE), Some("EngineData"));
    assert_eq!(h.app.project.captures.len(), 2);
    h.keys("esc");

    // A broken database is refused in the dialog, and nothing else in the list is opened.
    let broken = dir.path("broken.dbc");
    std::fs::write(&broken, "BO_ this is not dbc").unwrap();
    h.keys("o ctrl-u").text(&format!("{} {}", dir.path("idle.log").display(), broken.display())).keys("enter");
    let s = h.screen();
    assert!(s.contains("broken.dbc: not a valid DBC file"), "{s}");
    assert_eq!(h.app.popups.len(), 1, "the dialog stays open");
    assert_eq!(h.app.project.captures.len(), 2);
    h.keys("esc");
    h.command(&format!("open {} {}", broken.display(), dir.path("idle.log").display()));
    assert!(h.status().contains("broken.dbc: not a valid DBC file"), "{}", h.status());
    assert_eq!(h.app.project.captures.len(), 2);
    // `:import dbc` takes any file name, and names the file in its error as well.
    h.command(&format!("import dbc {}", dir.path("idle.log").display()));
    assert!(h.status().contains("idle.log: not a valid DBC file"), "{}", h.status());
}

#[test]
fn several_dbc_files_are_merged_one_after_the_other() {
    let dir = Scratch::new("open-dbcs");
    let (first, second, third) = (dir.path("a.dbc"), dir.path("b.dbc"), dir.path("c.dbc"));
    // `a` conflicts with the project; `b` conflicts with what `a` brings; `c` only adds.
    write_dbc(&first, &[(0x1A0, "BrakePedal", "Pedal"), (0x0C9, "EngineData", "Rpm")]);
    write_dbc(&second, &[(0x0C9, "Motor", "Speed"), (0x2F0, "Lamps", "Left")]);
    write_dbc(&third, &[(0x3E8, "Static", "Byte0")]);
    let mut h = dir.session();
    h.app.sel_key = Some(BRAKE);
    h.keys("n").text("BrakeStatus").keys("enter");
    h.keys("o ctrl-u").text(&format!("{} {} {}", first.display(), second.display(), third.display())).keys("enter");
    // Only the first review is open; the other files wait for its outcome.
    assert_eq!(h.app.popups.len(), 1);
    let Some(Popup::Merge(m)) = h.app.popups.last() else { panic!("expected the merge view: {}", h.status()) };
    assert_eq!((m.path.clone(), m.plan.conflicts.len(), m.plan.added.len()), (first.clone(), 1, 1));
    assert_eq!(h.app.project.name(ENGINE), None);
    h.keys("t enter");
    // `b` is planned against the project as `a` left it: EngineData is now ours to disagree about.
    let Some(Popup::Merge(m)) = h.app.popups.last() else { panic!("expected the second merge: {}", h.status()) };
    assert_eq!(m.path, second);
    assert_eq!(m.plan.conflicts.len(), 1, "{:?}", m.plan);
    assert_eq!(m.plan.conflicts[0].key, ENGINE);
    assert_eq!(m.plan.added, vec![LAMP]);
    assert_eq!(h.app.project.name(BRAKE), Some("BrakePedal"));
    assert_eq!(h.app.project.name(MessageKey::standard(0x3E8)), None, "c.dbc waits its turn");
    // Keeping ours for the second file; the third then goes in without a question.
    h.keys("enter");
    assert!(h.app.popups.is_empty(), "{}", h.screen());
    assert_eq!(h.app.project.name(ENGINE), Some("EngineData"));
    assert_eq!(h.app.project.name(LAMP), Some("Lamps"));
    assert_eq!(h.app.project.name(MessageKey::standard(0x3E8)), Some("Static"));
    assert!(h.status().contains("Imported c.dbc: 1 new"), "{}", h.status());
    // Three files, three undo steps.
    h.keys("u u u");
    assert_eq!(h.app.project.name(BRAKE), Some("BrakeStatus"));
    assert_eq!((h.app.project.name(ENGINE), h.app.project.name(LAMP)), (None, None));

    // Cancelling one review skips that file only.
    h.command(&format!("open {} {}", first.display(), third.display()));
    h.keys("esc");
    assert!(h.app.popups.is_empty());
    assert_eq!(h.app.project.name(BRAKE), Some("BrakeStatus"));
    assert_eq!(h.app.project.name(MessageKey::standard(0x3E8)), Some("Static"));
    // Ctrl-C drops the review and everything queued behind it.
    h.keys("u");
    h.command(&format!("open {} {}", first.display(), third.display()));
    h.keys("ctrl-c esc");
    assert!(h.app.popups.is_empty() && !h.app.quit);
    assert_eq!(h.app.project.name(MessageKey::standard(0x3E8)), None);
}

fn cantilever() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cantilever"))
}

#[test]
fn cli_refuses_missing_and_broken_dbc_files_before_starting() {
    let dir = Scratch::new("cli-dbc");
    let broken = dir.path("broken.dbc");
    std::fs::write(&broken, "BO_ this is not dbc").unwrap();
    let (ok, _, err) = run(cantilever().arg("--no-config").arg(dir.path("idle.log")).arg(&broken));
    assert!(!ok && err.contains("cantilever: broken.dbc: not a valid DBC file"), "{err}");
    let (ok, _, err) = run(cantilever().arg("--no-config").arg("--dbc").arg(dir.path("idle.log")));
    assert!(!ok && err.contains("idle.log: not a valid DBC file"), "{err}");
    let (ok, _, err) = run(cantilever().arg("--no-config").arg("--dbc").arg(dir.path("absent.dbc")));
    assert!(!ok && err.contains("absent.dbc: no such file"), "{err}");
    // The same goes for projects named among the files.
    let (a, b) = (dir.path("a.cantilever.toml"), dir.path("b.cantilever.toml"));
    std::fs::write(&a, "version = 1\n").unwrap();
    std::fs::write(&b, "version = 1\n[[capture]]\nlabel = 7\n").unwrap();
    let (ok, _, err) = run(cantilever().arg("--no-config").arg(&b));
    assert!(!ok && err.contains("b.cantilever.toml: "), "{err}");
    let (ok, _, err) = run(cantilever().arg("--no-config").arg(&a).arg(&b));
    assert!(!ok && err.contains("only one project can be open"), "{err}");
    let (ok, _, err) = run(cantilever().arg("--no-config").arg("--project").arg(&a).arg(&a));
    assert!(!ok && err.contains("only one project can be open"), "{err}");
    let (ok, _, err) = run(cantilever().arg("--no-config").arg(dir.path("absent.toml")));
    assert!(!ok && err.contains("absent.toml: no such file"), "{err}");
}

fn run(cmd: &mut Command) -> (bool, String, String) {
    let out = cmd.output().expect("run cantilever");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn cli_summary_and_compare() {
    let (ok, out, err) = run(cantilever().arg("summary").arg(data("idle.log")).arg(data("mixed.log")));
    assert!(ok, "{err}");
    assert!(out.contains("idle.log: 1125 frames (1125 data, 0 remote, 0 error), 6 IDs"), "{out}");
    assert!(
        out.contains("mixed.log: 11 frames (8 data, 2 remote, 1 error), 6 IDs") && out.contains("3 malformed lines"),
        "{out}"
    );
    assert!(out.contains("line 8: no (timestamp)"), "{out}");
    let engine = out.lines().find(|l| l.trim_start().starts_with("0C9")).unwrap();
    assert!(engine.contains("500") && engine.contains("100"), "{engine}");

    let (ok, out, err) = run(cantilever().arg("compare").arg(data("idle.log")).arg(data("brake.log")));
    assert!(ok, "{err}");
    assert!(
        out.contains("1 idle: 1125 frames") && out.contains("(reference)") && out.contains("only here: 1"),
        "{out}"
    );
    assert!(out.contains("in all: 5 · in some: 0"), "{out}");
    let lamp = out.lines().find(|l| l.starts_with("2F0")).unwrap();
    assert!(lamp.contains("absent") && lamp.contains("50"), "{lamp}");
    assert!(!out.lines().any(|l| l.starts_with("3E8")), "identical rows are left out by default\n{out}");
    let (_, all, _) = run(cantilever().args(["compare", "--all"]).arg(data("idle.log")).arg(data("brake.log")));
    assert!(all.lines().any(|l| l.starts_with("3E8")));
    let (ok, csv, _) =
        run(cantilever().args(["compare", "--csv", "--reference", "2"]).arg(data("idle.log")).arg(data("brake.log")));
    assert!(ok && csv.starts_with("id,name,tags,idle present"), "{csv}");
    // Bad input is an error with a message, not a panic.
    let (ok, _, err) = run(cantilever().args(["summary", "/no/such.log"]));
    assert!(!ok && err.contains("cantilever:") && err.contains("/no/such.log"), "{err}");
    let (ok, _, err) =
        run(cantilever().args(["compare", "--reference", "5"]).arg(data("idle.log")).arg(data("brake.log")));
    assert!(!ok && err.contains("--reference must be between 1 and 2"), "{err}");
}

#[test]
fn cli_export_matches_the_ui_export() {
    let dir = Scratch::new("cli");
    let mut h = dir.session();
    annotate(&mut h);
    let project = dir.path("p.cantilever.toml");
    h.command(&format!("w {}", project.display()));
    let ui_out = dir.path("ui.dbc");
    h.command(&format!("export dbc {}", ui_out.display()));

    let cli_out = dir.path("cli.dbc");
    let (ok, out, err) = run(cantilever().arg("export").arg("--project").arg(&project).arg("--out").arg(&cli_out));
    assert!(ok, "{err}");
    assert!(out.contains("2 messages, 1 signals"), "{out}");
    assert_eq!(std::fs::read(&cli_out).unwrap(), std::fs::read(&ui_out).unwrap());

    // Flags override the saved settings; the project's names show in summaries.
    let (ok, out, _) = run(cantilever()
        .arg("export")
        .arg("-p")
        .arg(&project)
        .arg("-o")
        .arg(&cli_out)
        .args(["--include-stubs", "--cycle-times"]));
    assert!(ok && out.contains("(5 stubs)"), "{out}");
    assert!(std::fs::read_to_string(&cli_out).unwrap().contains("GenMsgCycleTime"));
    let (ok, out, _) = run(cantilever().arg("summary").arg(dir.path("brake.log")).arg("-p").arg(&project));
    assert!(ok && out.contains("BrakeStatus"), "{out}");
    // Without captures the lengths come from the project.
    let (ok, out, _) =
        run(cantilever().arg("export").arg("-p").arg(&project).arg("-o").arg(&cli_out).arg("--no-captures"));
    assert!(ok && out.contains("2 messages"), "{out}");
    // Validation errors give a non-zero exit code and no file.
    let mut p = Project::load(&project).unwrap();
    let mut clash = p.messages[&BRAKE].signals[0].clone();
    clash.name = "Clash".into();
    p.messages.get_mut(&BRAKE).unwrap().signals.push(clash);
    p.save(&project).unwrap();
    let bad = dir.path("bad.dbc");
    let (ok, _, err) = run(cantilever().arg("export").arg("-p").arg(&project).arg("-o").arg(&bad));
    assert!(!ok && err.contains("overlaps `Clash`") && err.contains("nothing written"), "{err}");
    assert!(!bad.exists());
    let (ok, _, err) = run(cantilever().args(["export", "-p", "/no/such/project.toml", "-o", "x.dbc"]));
    assert!(!ok && err.contains("/no/such/project.toml"), "{err}");
}

#[test]
fn parse_cache_is_used_when_enabled() {
    let dir = Scratch::new("cache");
    let project = dir.path("p.cantilever.toml");
    let load = |dir: &Path| {
        let mut h = Harness::new(100, 30);
        h.app.config.cache = true;
        h.app.project_path = Some(project.clone());
        h.app.add_capture_path(&dir.join("idle.log"), None);
        h.app.wait_for_loads();
        h
    };
    let first = load(&dir.0);
    let cache = dir.path(".cantilever-cache");
    let entries: Vec<_> = std::fs::read_dir(&cache).unwrap().flatten().collect();
    assert_eq!(entries.len(), 1, "one cache entry next to the project");
    // Second load reads the cache and yields the same capture.
    let second = load(&dir.0);
    let (a, b) = (first.app.capture(0).unwrap(), second.app.capture(0).unwrap());
    assert_eq!(a.frames, b.frames);
    assert_eq!(a.sha256, b.sha256);
    assert_eq!(a.keys(), b.keys());
}
