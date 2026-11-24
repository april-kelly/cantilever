//! cantilever: a terminal UI for reverse-engineering CAN traffic from candump logs.
//!
//! The binary is a thin wrapper around this library so the application can
//! be driven in tests with a headless backend.

pub mod actions;
pub mod app;
pub mod capture_view;
pub mod cli;
pub mod config;
pub mod dtc_view;
pub mod help;
pub mod input;
pub mod keymap;
pub mod live;
pub mod popup;
pub mod popup_keys;
pub mod rows;
pub mod signals;
pub mod theme;
pub mod ui;
pub mod util;
pub mod widgets;

use std::io::{self, Write};
use std::time::{Duration, Instant};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event;

pub use app::App;

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Ask the terminal to put `text` on the system clipboard (OSC 52).
fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    out.flush()
}

/// Run the interactive event loop until the user quits.
pub fn run(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    let mut last = Instant::now();
    loop {
        if std::mem::take(&mut app.repaint) {
            // Start from an empty screen, so that all of it is drawn and not only what changed.
            terminal.clear()?;
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
        if let Some(text) = app.clipboard.take() {
            let _ = copy_to_clipboard(&text);
        }
        let frame_time = Duration::from_secs_f64(1.0 / app.config.fps.max(1) as f64);
        // While nothing moves on its own, sleep until input arrives.
        let timeout =
            if app.animating() { frame_time.saturating_sub(last.elapsed()) } else { Duration::from_millis(250) };
        if event::poll(timeout)? {
            // Handle everything that is already waiting before drawing again.
            for _ in 0..256 {
                input::handle_event(app, event::read()?);
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        let now = Instant::now();
        app.tick(now - last);
        last = now;
        if app.quit {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_known_vectors() {
        for (input, expect) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(super::base64(input.as_bytes()), expect);
        }
    }
}
