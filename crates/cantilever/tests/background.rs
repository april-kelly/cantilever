//! Work that grows with the size of a capture runs on worker threads once a
//! capture is large. These tests force that path on the small fixtures by
//! lowering the threshold, and check it against the in-line path.

mod common;

use std::path::{Path, PathBuf};

use common::{Harness, data};

/// An empty scratch directory, removed again when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("cantilever-bg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A session that treats every capture as "large".
fn background(width: u16, height: u16, files: &[&str]) -> Harness {
    let mut h = Harness::with(width, height, files);
    h.app.sync_limit = 0;
    h
}

fn trace_title(screen: &str) -> &str {
    screen.lines().find(|l| l.contains(" Trace ")).expect("trace title")
}

#[test]
fn trace_filters_of_large_captures_are_built_in_the_background() {
    let mut inline = Harness::with(120, 30, &["brake.log"]);
    let mut bg = background(120, 30, &["brake.log"]);
    for h in [&mut inline, &mut bg] {
        h.keys("v end");
    }
    let unfiltered = inline.screen();
    assert_eq!(bg.screen(), unfiltered);
    assert!(trace_title(&unfiltered).contains("1202/1202"), "{unfiltered}");

    for h in [&mut inline, &mut bg] {
        h.command("filter id:1A0 data[0]>0");
    }
    let want = inline.screen();
    assert!(trace_title(&want).contains("125/125"), "{want}");
    assert!(!want.contains("filtering"), "{want}");

    // The first draw only starts the job: the previous rows stay, marked as stale.
    let stale = bg.screen();
    assert!(trace_title(&stale).contains("filtering…"), "{stale}");
    assert!(trace_title(&stale).contains("1202/1202"), "{stale}");
    assert!(bg.app.is_busy() && bg.app.animating());
    // Drawing again does not start a second job for the same filter.
    let _ = bg.screen();

    bg.app.wait_for_loads();
    assert!(!bg.app.is_busy());
    let done = bg.screen();
    assert_eq!(done, want);

    // Clearing the filter needs no scan at all.
    for h in [&mut inline, &mut bg] {
        h.command("filter");
    }
    assert_eq!(bg.screen(), inline.screen());
    assert!(!bg.app.is_busy());
}

#[test]
fn a_newer_filter_supersedes_a_running_build() {
    let mut inline = Harness::with(120, 30, &["brake.log"]);
    let mut bg = background(120, 30, &["brake.log"]);
    for h in [&mut inline, &mut bg] {
        h.keys("v end");
        h.command("filter id:0C9");
        let _ = h.screen();
        h.command("filter id:3E8");
    }
    let want = inline.screen();
    assert!(trace_title(&want).contains("50/50"), "{want}");
    let _ = bg.screen();
    bg.app.wait_for_loads();
    assert_eq!(bg.screen(), want);

    // Annotation edits re-run a filter that depends on them.
    for h in [&mut inline, &mut bg] {
        h.command("filter named");
        let _ = h.screen();
        h.app.wait_for_loads();
        assert!(trace_title(&h.screen()).contains(" 0/0"), "{}", h.screen());
        h.command("name Odometer");
        let _ = h.screen();
        h.app.wait_for_loads();
    }
    // The selected message (0x0C9, 501 frames) now has a name.
    let want = inline.screen();
    assert!(trace_title(&want).contains("501/501") && want.contains("Odometer"), "{want}");
    assert_eq!(bg.screen(), want);
}

#[test]
fn large_captures_are_split_by_interface_in_the_background() {
    let mut inline = Harness::with(120, 30, &["mixed.log", "idle.log"]);
    let mut bg = background(120, 30, &["mixed.log", "idle.log"]);
    inline.command("split-iface mixed");
    assert_eq!(inline.status(), "Split into 2 captures, one per interface");

    bg.command("split-iface mixed");
    assert!(bg.status().contains("Splitting mixed by interface in the background"), "{}", bg.status());
    assert_eq!(bg.app.project.captures.len(), 2, "the capture stays usable meanwhile");
    assert!(bg.app.is_busy());
    bg.app.wait_for_loads();
    assert_eq!(bg.status(), "Split mixed into 2 captures, one per interface");

    for h in [&inline, &bg] {
        // The parts take the place of the capture they came from.
        let labels: Vec<&str> = h.app.project.captures.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["mixed:can0", "mixed:can1", "idle"]);
        assert_eq!(h.app.project.captures[1].iface.as_deref(), Some("can1"));
        assert_eq!(h.app.capture(0).unwrap().frames.len(), 8);
        assert_eq!(h.app.capture(1).unwrap().frames.len(), 3);
        assert_eq!(h.app.capture(2).unwrap().frames.len(), 1125);
        assert!(h.app.dirty);
        // Every capture has its own identity.
        let mut ids: Vec<u32> = (0..3).map(|s| h.app.capture(s).unwrap().id.0).collect();
        ids.dedup();
        assert_eq!(ids.len(), 3);
    }
    assert_eq!(bg.screen(), inline.screen().replace("Split into 2", "Split mixed into 2"));
}

#[test]
fn a_split_that_is_overtaken_by_events_is_dropped() {
    let mut h = background(120, 30, &["mixed.log", "idle.log"]);
    h.command("split-iface mixed");
    // The capture goes away before the worker delivers.
    h.command("close mixed");
    h.app.wait_for_loads();
    let labels: Vec<&str> = h.app.project.captures.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["idle"]);
    assert!(!h.app.is_busy());
    let _ = h.screen();
}

#[test]
fn large_captures_are_exported_in_the_background() {
    let dir = TempDir::new("export");
    let (a, b) = (dir.path().join("inline.log"), dir.path().join("background.log"));
    let mut inline = Harness::with(120, 30, &["mixed.log"]);
    inline.command(&format!("export log {}", a.display()));
    assert!(inline.status().starts_with("Wrote 11 frames to "), "{}", inline.status());

    let mut bg = background(120, 30, &["mixed.log"]);
    bg.command(&format!("export log {}", b.display()));
    assert!(bg.status().contains("Writing 11 frames in the background"), "{}", bg.status());
    assert!(bg.app.is_busy());
    bg.app.wait_for_loads();
    assert!(bg.status().starts_with("Wrote 11 frames to "), "{}", bg.status());
    assert!(!bg.app.is_writing());
    assert!(bg.app.finish_writers().is_empty(), "the report was already shown");

    let written = std::fs::read_to_string(&a).unwrap();
    assert_eq!(written, std::fs::read_to_string(&b).unwrap());
    assert_eq!(written.lines().count(), 11);
    // Nothing is left behind next to the finished files.
    let mut names: Vec<String> =
        std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["background.log", "inline.log"]);

    // The export is what the tool itself reads back.
    let mut again = Harness::new(120, 30);
    again.app.add_capture_path(&b, None);
    again.app.wait_for_loads();
    let (x, y) = (again.app.capture(0).unwrap(), bg.app.capture(0).unwrap());
    assert_eq!(x.frames.len(), y.frames.len());
    assert_eq!(x.payload, y.payload);
    assert_eq!(x.parse_error_count, 0);
}

#[test]
fn a_failed_background_export_is_reported_and_leaves_no_file() {
    let dir = TempDir::new("failed");
    let target = dir.path().join("missing-dir").join("out.log");
    for mut h in [Harness::with(120, 30, &["mixed.log"]), background(120, 30, &["mixed.log"])] {
        h.command(&format!("export log {}", target.display()));
        h.app.wait_for_loads();
        assert!(
            h.status().contains("out.log")
                && h.app.status.as_ref().is_some_and(|s| s.kind == cantilever::app::StatusKind::Error),
            "{}",
            h.status()
        );
        assert!(!h.app.is_busy());
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn an_export_still_running_at_exit_is_completed() {
    let dir = TempDir::new("exit");
    let out = dir.path().join("out.log");
    let mut h = background(120, 30, &["brake.log"]);
    h.command(&format!("export log {}", out.display()));
    // Quit without ever ticking again: the writer is joined, its report returned.
    let reports = h.app.finish_writers();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].as_ref().is_ok_and(|t| t.starts_with("Wrote 1202 frames to ")), "{reports:?}");
    assert_eq!(std::fs::read_to_string(&out).unwrap().lines().count(), 1202);
}

#[test]
fn loader_threads_prepare_the_j1939_analysis() {
    let h = Harness::with(120, 30, &["j1939.log"]);
    let analysis = h.app.slots[0].j1939.as_ref().expect("analysis arrives with the capture");
    assert!(analysis.has_transport());
    assert!(!analysis.claims.is_empty());
}

#[test]
fn splitting_on_load_keeps_the_order_of_the_command_line() {
    // Whichever file finishes first, the project lists captures as they were given.
    for _ in 0..8 {
        let mut h = Harness::new(120, 30);
        h.app.split_on_load = true;
        for f in ["idle.log", "mixed.log", "brake.log"] {
            h.app.add_capture_path(&data(f), None);
        }
        h.app.wait_for_loads();
        let labels: Vec<&str> = h.app.project.captures.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["idle", "mixed:can0", "mixed:can1", "brake"]);
        assert_eq!(h.app.current, 0);
        assert_eq!(h.app.capture(2).unwrap().frames.len(), 3);
        assert_eq!(h.app.project.captures[2].iface.as_deref(), Some("can1"));
        let s = h.screen();
        assert!(s.contains("Messages (live state)"), "{s}");
    }
}

#[test]
fn closing_another_capture_keeps_the_current_one() {
    let mut h = Harness::with(120, 30, &["idle.log", "brake.log", "mixed.log"]);
    h.keys("}");
    assert_eq!(h.app.label(h.app.current), "brake");
    h.command("close idle");
    assert_eq!(h.app.label(h.app.current), "brake");
    h.command("close mixed");
    assert_eq!(h.app.label(h.app.current), "brake");
    let s = h.screen();
    assert!(s.contains("0x1A0") || s.contains("1A0"), "{s}");
}
