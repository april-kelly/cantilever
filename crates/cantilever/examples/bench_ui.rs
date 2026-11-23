//! Measure interactive latency (key press → state update → full redraw) on real captures.
//!
//! Usage: cargo run --release -p cantilever --example bench_ui -- <file>...
//!
//! Every step handles its input and then draws a complete 200×50 frame into an
//! in-memory terminal, so the numbers include everything except writing to the tty.

use std::path::Path;
use std::time::{Duration, Instant};

use cantilever::app::App;
use cantilever::config::Config;
use cantilever::keymap::Chord;
use cantilever::theme::ColourMode;
use cantilever::{input, ui};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

struct Bench {
    app: App,
    terminal: Terminal<TestBackend>,
    worst: (Duration, String),
}

impl Bench {
    fn draw(&mut self) {
        let app = &mut self.app;
        self.terminal.draw(|f| ui::draw(f, app)).unwrap();
    }

    fn keys(&mut self, keys: &str) {
        for k in keys.split_whitespace() {
            let chord = Chord::parse(k).unwrap_or_else(|e| panic!("{k}: {e}"));
            input::handle_key(&mut self.app, KeyEvent::new(chord.code, chord.mods));
        }
    }

    fn text(&mut self, text: &str) {
        for c in text.chars() {
            input::handle_key(&mut self.app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
    }

    fn note(&mut self, label: &str, dt: Duration) {
        if dt > self.worst.0 {
            self.worst = (dt, label.to_string());
        }
    }

    /// One interaction followed by a redraw.
    fn step(&mut self, label: &str, f: impl FnOnce(&mut Bench)) {
        let t = Instant::now();
        f(self);
        self.draw();
        let dt = t.elapsed();
        self.note(label, dt);
        println!("{label:<44} {:>9.2} ms", dt.as_secs_f64() * 1e3);
    }

    /// Wait for background work started by the previous step and show its result.
    fn settle(&mut self, label: &str) {
        if !self.app.is_busy() {
            return;
        }
        let t = Instant::now();
        self.app.wait_for_loads();
        let waited = t.elapsed();
        let t = Instant::now();
        self.draw();
        let dt = t.elapsed();
        self.note(label, dt);
        println!(
            "{:<44} {:>9.2} ms  (after {:.0} ms on a worker thread)",
            format!("  ↳ {label}"),
            dt.as_secs_f64() * 1e3,
            waited.as_secs_f64() * 1e3
        );
    }

    /// The same interaction many times; reports mean and worst.
    fn repeat(&mut self, label: &str, n: usize, mut f: impl FnMut(&mut Bench)) {
        let mut total = Duration::ZERO;
        let mut max = Duration::ZERO;
        for _ in 0..n {
            let t = Instant::now();
            f(self);
            self.draw();
            let dt = t.elapsed();
            total += dt;
            max = max.max(dt);
        }
        self.note(label, max);
        println!(
            "{:<44} {:>9.2} ms mean {:>9.2} ms worst  (×{n})",
            label,
            total.as_secs_f64() * 1e3 / n as f64,
            max.as_secs_f64() * 1e3
        );
    }
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: bench_ui <file>...");
        std::process::exit(2);
    }
    let config = Config { theme: Some(ColourMode::TrueColour), autosave_secs: 0, cache: false, ..Config::default() };
    let mut b = Bench {
        app: App::new(config),
        terminal: Terminal::new(TestBackend::new(200, 50)).unwrap(),
        worst: (Duration::ZERO, String::new()),
    };

    let t = Instant::now();
    for f in &files {
        b.app.add_capture_path(Path::new(f), None);
    }
    b.app.wait_for_loads();
    println!("{:<44} {:>9.2} ms", "load (all captures, in parallel)", t.elapsed().as_secs_f64() * 1e3);
    for slot in b.app.ready_slots() {
        let c = b.app.capture(slot).unwrap();
        println!(
            "  {}: {} frames, {} IDs, {:.1} s",
            b.app.label(slot),
            c.frames.len(),
            c.key_count(),
            c.duration_us as f64 / 1e6
        );
    }
    b.worst = (Duration::ZERO, String::new());

    b.step("first draw", |_| {});
    b.step("redraw (nothing changed)", |_| {});
    b.repeat("move selection down", 100, |b| b.keys("j"));
    b.step("seek to end", |b| b.keys("end"));
    b.step("seek to start", |b| b.keys("home"));
    b.step("goto 50%", |b| {
        let mid = b.app.capture(b.app.ready_slots()[0]).unwrap().duration_us / 2;
        b.keys(":");
        b.text(&format!("goto {}.{:06}", mid / 1_000_000, mid % 1_000_000));
        b.keys("enter");
    });
    b.repeat("seek +1 s", 100, |b| b.keys("right"));
    b.repeat("seek -10 s", 100, |b| b.keys("shift-left"));
    b.repeat("step one frame forward", 200, |b| b.keys("."));
    b.repeat("step one frame back", 200, |b| b.keys(","));
    b.repeat("step to next frame of selected ID", 200, |b| b.keys(">"));
    b.repeat("step to previous frame of selected ID", 200, |b| b.keys("<"));
    b.step("start playing (1×)", |b| b.keys("space"));
    b.repeat("playback frame at 1× (16 ms)", 300, |b| b.app.tick(Duration::from_millis(16)));
    b.step("speed: max", |b| {
        b.keys(":");
        b.text("speed max");
        b.keys("enter");
    });
    b.repeat("playback frame at max speed (16 ms)", 300, |b| b.app.tick(Duration::from_millis(16)));
    b.step("pause", |b| b.keys("space"));
    b.step("cycle sort", |b| b.keys("s"));
    b.step("hide static IDs", |b| b.keys("x"));
    b.step("show static IDs", |b| b.keys("x"));
    b.step("binary payloads", |b| b.keys("b"));
    b.step("hex payloads", |b| b.keys("b"));

    b.step("filter: open prompt", |b| b.keys("/"));
    b.repeat("filter: type a character", 8, |b| b.text("c"));
    b.step("filter: cancel", |b| b.keys("esc"));
    b.step("filter: apply `changing rate>20`", |b| {
        b.keys("/");
        b.text("changing rate>20");
        b.keys("enter");
    });
    b.step("filter: clear", |b| {
        b.keys(":");
        b.text("filter");
        b.keys("enter");
    });

    b.step("trace view on", |b| b.keys("v"));
    b.repeat("trace: cursor down", 100, |b| b.keys("j"));
    b.repeat("trace: page down", 50, |b| b.keys("pagedown"));
    b.step("trace: seek to end", |b| b.keys("end"));
    b.step("trace: seek to start", |b| b.keys("home"));
    b.step("trace: filter `data[0]>0x80` (per frame)", |b| {
        b.keys("/");
        b.text("data[0]>0x80");
        b.keys("enter");
    });
    b.repeat("trace: scroll while the filter is built", 5, |b| b.keys("j"));
    b.settle("filtered trace arrives");
    b.repeat("trace: filtered cursor down", 100, |b| b.keys("j"));
    b.step("trace: filtered seek to end", |b| b.keys("end"));
    b.step("trace: filter `changing rate>20` (per ID)", |b| {
        b.keys(":");
        b.text("filter changing rate>20");
        b.keys("enter");
    });
    b.settle("filtered trace arrives");
    b.step("trace: name a message under a filter", |b| {
        b.keys("n");
        b.text("BenchTraceMessage");
        b.keys("enter");
    });
    b.settle("filtered trace arrives");
    b.step("undo", |b| b.keys("u"));
    b.settle("filtered trace arrives");
    b.step("trace: filter clear", |b| {
        b.keys(":");
        b.text("filter");
        b.keys("enter");
    });
    b.step("protocol: J1939", |b| {
        b.keys(":");
        b.text("protocol j1939");
        b.keys("enter");
    });
    b.settle("J1939 trace arrives");
    b.step("J1939 columns", |b| b.keys("J"));
    b.step("trace: filter `pgn:0xF004 | sa:0x63`", |b| {
        b.keys(":");
        b.text("filter pgn:0xF004 | sa:0x63");
        b.keys("enter");
    });
    b.settle("filtered trace arrives");
    b.step("trace: filter clear", |b| {
        b.keys(":");
        b.text("filter");
        b.keys("enter");
    });
    b.step("trace view off", |b| b.keys("v"));
    b.step("group by PGN", |b| b.keys("G"));
    b.step("ungroup", |b| b.keys("G"));
    b.step("protocol: raw", |b| {
        b.keys(":");
        b.text("protocol raw");
        b.keys("enter");
    });

    if b.app.ready_slots().len() > 1 {
        b.step("mode: next (stacked/merged)", |b| b.keys("c"));
        b.repeat("playback frame, second mode", 100, |b| b.app.tick(Duration::from_millis(16)));
        b.step("seek to end", |b| b.keys("end"));
        b.step("mode: next", |b| b.keys("c"));
        b.step("trace view on (merged)", |b| b.keys("v"));
        b.repeat("merged trace: page down", 50, |b| b.keys("pagedown"));
        b.step("merged trace: seek to start", |b| b.keys("home"));
        b.step("trace view off", |b| b.keys("v"));
        b.step("mode: back to single", |b| b.keys("c"));
    }

    b.step("bit inspector: open", |b| b.keys("B"));
    b.repeat("bit inspector: move", 50, |b| b.keys("right"));
    b.step("bit inspector: close", |b| b.keys("esc"));
    b.step("name the message", |b| {
        b.keys("n");
        b.text("BenchMessage");
        b.keys("enter");
    });
    b.step("undo", |b| b.keys("u"));

    b.step("compare view (builds the table)", |b| b.keys("2"));
    b.repeat("compare: move down", 100, |b| b.keys("j"));
    b.step("compare: cycle sort", |b| b.keys("s"));
    b.step("compare: cycle preset", |b| b.keys("F"));
    b.step("compare: open message diff", |b| b.keys("enter"));
    b.step("compare: close message diff", |b| b.keys("esc"));
    b.step("back to playback", |b| b.keys("1"));
    b.step("help", |b| b.keys("?"));
    b.step("close help", |b| b.keys("esc"));

    // The Signals view on the busiest message whose payload changes: every edit replots it.
    let busiest = b.app.capture(b.app.current).and_then(|c| {
        let changing =
            c.keys().iter().copied().filter_map(|k| c.stats(k).filter(|s| !s.is_static()).map(|s| (k, s.count)));
        changing.max_by_key(|(_, frames)| *frames)
    });
    if let Some((key, frames)) = busiest {
        println!("  busiest message: 0x{} with {frames} frames", key.id_hex());
        b.app.sel_key = Some(key);
        b.step("signals view (first plot)", |b| b.keys("3"));
        b.step("signals: redraw (nothing changed)", |_| {});
        b.repeat("signals: a byte becomes a signal, then wider", 8, |b| b.keys("+"));
        b.repeat("signals: narrower", 8, |b| b.keys("-"));
        b.repeat("signals: move a bit", 16, |b| b.keys("H"));
        b.step("signals: byte order", |b| b.keys("o"));
        b.repeat("signals: next type", 4, |b| b.keys("t"));
        b.step("signals: split into flags", |b| b.keys("b"));
        b.repeat("signals: move the cursor", 20, |b| b.keys("j"));
        b.step("signals: graph line", |b| b.keys("g"));
        b.step("signals: graph histogram", |b| b.keys("g"));
        b.step("signals: graph waterfall", |b| b.keys("g"));
        b.repeat("signals: seek +1 s", 50, |b| b.keys("right"));
        b.repeat("signals: zoom in", 6, |b| b.keys("z"));
        b.repeat("signals: seek +1 s, zoomed", 50, |b| b.keys("right"));
        b.step("signals: play", |b| b.keys("space"));
        b.repeat("signals: playback frame, zoomed (16 ms)", 200, |b| b.app.tick(Duration::from_millis(16)));
        b.step("signals: pause", |b| b.keys("space"));
        b.step("signals: whole capture again", |b| b.keys("esc"));
        b.repeat("signals: undo", 20, |b| b.keys("u"));
        b.step("back to playback", |b| b.keys("1"));
    }

    if let Some(dir) = std::env::var_os("BENCH_OUT") {
        let out = Path::new(&dir).join("bench_ui_export.log");
        b.step("export the capture as a log", |b| {
            b.keys(":");
            b.text(&format!("export log {}", out.display()));
            b.keys("enter");
        });
        b.repeat("move selection while exporting", 20, |b| b.keys("j"));
        b.settle("export finished");
        let _ = std::fs::remove_file(&out);
    }
    let multi = b.app.ready_slots().iter().any(|&s| b.app.capture(s).is_some_and(|c| c.interfaces.len() > 1));
    if multi {
        b.step("split the capture by interface", |b| {
            b.keys(":");
            b.text("split-iface");
            b.keys("enter");
        });
        b.repeat("move selection while splitting", 20, |b| b.keys("j"));
        b.settle("split captures arrive");
        b.step("stacked view of the parts", |b| b.keys("c"));
        b.step("merged view of the parts", |b| b.keys("c"));
        b.step("merged trace", |b| b.keys("v"));
        b.repeat("merged trace: page down", 50, |b| b.keys("pagedown"));
        b.step("merged trace: seek to start", |b| b.keys("home"));
        b.step("merged trace: seek to end", |b| b.keys("end"));
        b.step("compare the parts", |b| b.keys("2"));
    }

    println!("\nworst step: {:.2} ms ({})", b.worst.0.as_secs_f64() * 1e3, b.worst.1);
}
