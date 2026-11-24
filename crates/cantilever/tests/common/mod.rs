//! Headless driver for the application: feed keys, advance time, read the screen.
#![allow(dead_code)]

pub mod bench;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cantilever::app::App;
use cantilever::config::Config;
use cantilever::theme::ColourMode;
use cantilever::{input, ui};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data").join(name)
}

pub struct Harness {
    pub app: App,
    pub terminal: Terminal<TestBackend>,
    /// A directory of its own, removed when the harness is dropped.
    scratch: Option<PathBuf>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        // Readers are stopped before their recordings are swept away.
        self.app.stop_all_live();
        if let Some(dir) = &self.scratch {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Harness {
    pub fn new(width: u16, height: u16) -> Harness {
        let config = Config { theme: Some(ColourMode::Mono), autosave_secs: 0, ..Config::default() };
        let mut app = App::new(config);
        // No test looks at the machine it runs on: there are no CAN interfaces unless it brings some.
        app.can = Arc::new(bench::Bench::default());
        Harness { app, terminal: Terminal::new(TestBackend::new(width, height)).unwrap(), scratch: None }
    }

    /// A session on a made-up machine. Recordings go to a directory of the
    /// test's own, called `name`: the project (not saved yet) lives there.
    pub fn on(width: u16, height: u16, bench: &Arc<bench::Bench>, name: &str) -> Harness {
        let mut h = Harness::new(width, height);
        h.app.can = bench.clone();
        let dir = std::env::temp_dir().join(format!("cantilever-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        h.app.project_path = Some(dir.join("bench.cantilever.toml"));
        h.scratch = Some(dir);
        h
    }

    /// The directory recordings go to (see [`Harness::on`]).
    pub fn dir(&self) -> &Path {
        self.scratch.as_deref().expect("a harness made with `on`")
    }

    /// A session with the given sample logs loaded.
    pub fn with(width: u16, height: u16, files: &[&str]) -> Harness {
        let mut h = Harness::new(width, height);
        for f in files {
            h.app.add_capture_path(&data(f), None);
        }
        h.app.wait_for_loads();
        // Fixture paths differ per machine; keep them out of what the tests see.
        h.app.dirty = false;
        h.app.status = None;
        h
    }

    /// Press keys given as space-separated names (`space`, `ctrl-s`, `G`, `enter`, …).
    pub fn keys(&mut self, keys: &str) -> &mut Self {
        for k in keys.split_whitespace() {
            let chord = cantilever::keymap::Chord::parse(k).unwrap_or_else(|e| panic!("{k}: {e}"));
            input::handle_key(&mut self.app, KeyEvent::new(chord.code, chord.mods));
        }
        self
    }

    /// Type literal text.
    pub fn text(&mut self, text: &str) -> &mut Self {
        for c in text.chars() {
            input::handle_key(&mut self.app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        self
    }

    /// Type a `:` command and run it.
    pub fn command(&mut self, cmd: &str) -> &mut Self {
        self.keys(":").text(cmd).keys("enter")
    }

    pub fn tick(&mut self, ms: u64) -> &mut Self {
        self.app.tick(Duration::from_millis(ms));
        self
    }

    /// Let what goes on in the background go on until `there` holds: for
    /// what does not end by itself, such as a `sudo` waiting for an answer.
    pub fn until(&mut self, what: &str, there: impl Fn(&App) -> bool) -> &mut Self {
        let started = std::time::Instant::now();
        while !there(&self.app) {
            assert!(started.elapsed() < Duration::from_secs(20), "waited in vain for {what}\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(1));
            self.app.tick(Duration::ZERO);
        }
        self
    }

    /// Draw and return the screen as text.
    pub fn screen(&mut self) -> String {
        let app = &mut self.app;
        self.terminal.draw(|f| ui::draw(f, app)).unwrap();
        let buf = self.terminal.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            let mut line = String::new();
            for x in 0..area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    /// The status message, if one is showing.
    pub fn status(&self) -> String {
        self.app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default()
    }
}
