//! Colours and styles, in three flavours: true colour, 256 colours and
//! monochrome (attributes only).

use cantilever_core::project::Colour;
use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColourMode {
    TrueColour,
    /// The 256-colour palette.
    Indexed,
    /// No colours at all; emphasis through bold, dim, underline and reverse.
    Mono,
}

impl ColourMode {
    /// Guess from the environment: `NO_COLOR` wins, then `COLORTERM`.
    pub fn detect() -> ColourMode {
        if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return ColourMode::Mono;
        }
        match std::env::var("COLORTERM").as_deref() {
            Ok("truecolor") | Ok("24bit") => ColourMode::TrueColour,
            _ => ColourMode::Indexed,
        }
    }
}

/// Semantic styles used throughout the UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub mode: ColourMode,
}

/// Nearest entry of the 6x6x6 colour cube.
fn cube(r: u8, g: u8, b: u8) -> Color {
    let q = |v: u8| -> u8 {
        match v {
            0..=47 => 0,
            48..=114 => 1,
            _ => (v - 35) / 40,
        }
    };
    Color::Indexed(16 + 36 * q(r) + 6 * q(g) + q(b))
}

impl Theme {
    pub fn new(mode: ColourMode) -> Self {
        Self { mode }
    }

    fn mono(&self) -> bool {
        self.mode == ColourMode::Mono
    }

    /// Terminal colour for a project colour (`None` in monochrome).
    pub fn colour(&self, c: Colour) -> Option<Color> {
        match self.mode {
            ColourMode::Mono => None,
            ColourMode::TrueColour => {
                let (r, g, b) = c.rgb();
                Some(Color::Rgb(r, g, b))
            }
            ColourMode::Indexed => Some(match c {
                Colour::Red => Color::Indexed(203),
                Colour::Green => Color::Indexed(77),
                Colour::Yellow => Color::Indexed(179),
                Colour::Blue => Color::Indexed(69),
                Colour::Magenta => Color::Indexed(170),
                Colour::Cyan => Color::Indexed(80),
                Colour::White => Color::Indexed(254),
                Colour::Gray => Color::Indexed(245),
                Colour::Orange => Color::Indexed(208),
                Colour::Pink => Color::Indexed(211),
                Colour::Purple => Color::Indexed(141),
                Colour::Teal => Color::Indexed(37),
                Colour::Rgb(r, g, b) => cube(r, g, b),
            }),
        }
    }

    /// Style that paints text in a project colour.
    pub fn fg(&self, c: Colour) -> Style {
        match self.colour(c) {
            Some(col) => Style::new().fg(col),
            None => Style::new(),
        }
    }

    fn pick(&self, truecolour: Color, indexed: u8) -> Option<Color> {
        match self.mode {
            ColourMode::TrueColour => Some(truecolour),
            ColourMode::Indexed => Some(Color::Indexed(indexed)),
            ColourMode::Mono => None,
        }
    }

    fn fg_pick(&self, truecolour: Color, indexed: u8, mono: Modifier) -> Style {
        match self.pick(truecolour, indexed) {
            Some(c) => Style::new().fg(c),
            None => Style::new().add_modifier(mono),
        }
    }

    pub fn text(&self) -> Style {
        Style::new()
    }

    /// De-emphasised text.
    pub fn dim(&self) -> Style {
        self.fg_pick(Color::Rgb(0x80, 0x86, 0x8E), 244, Modifier::DIM)
    }

    pub fn border(&self) -> Style {
        self.fg_pick(Color::Rgb(0x5A, 0x60, 0x68), 240, Modifier::DIM)
    }

    pub fn border_focus(&self) -> Style {
        self.fg_pick(Color::Rgb(0x4C, 0xC6, 0xD6), 80, Modifier::BOLD)
    }

    pub fn title(&self) -> Style {
        self.fg_pick(Color::Rgb(0xE6, 0xE6, 0xE6), 254, Modifier::BOLD).add_modifier(Modifier::BOLD)
    }

    /// Table header row.
    pub fn header(&self) -> Style {
        self.fg_pick(Color::Rgb(0x9A, 0xB4, 0xC8), 110, Modifier::UNDERLINED).add_modifier(Modifier::BOLD)
    }

    pub fn accent(&self) -> Style {
        self.fg_pick(Color::Rgb(0x4C, 0xC6, 0xD6), 80, Modifier::BOLD)
    }

    /// The cursor row.
    pub fn selected(&self) -> Style {
        match self.pick(Color::Rgb(0x2B, 0x3A, 0x4A), 237) {
            Some(bg) => Style::new().bg(bg).add_modifier(Modifier::BOLD),
            None => Style::new().add_modifier(Modifier::REVERSED),
        }
    }

    /// The cursor row of a pane that does not have the focus.
    pub fn selected_inactive(&self) -> Style {
        match self.pick(Color::Rgb(0x24, 0x28, 0x2E), 235) {
            Some(bg) => Style::new().bg(bg),
            None => Style::new().add_modifier(Modifier::UNDERLINED),
        }
    }

    /// Rows marked for a bulk action.
    pub fn marked(&self) -> Style {
        self.fg_pick(Color::Rgb(0xE5, 0xC0, 0x4A), 179, Modifier::BOLD)
    }

    pub fn error(&self) -> Style {
        self.fg_pick(Color::Rgb(0xF0, 0x60, 0x60), 203, Modifier::BOLD).add_modifier(Modifier::BOLD)
    }

    pub fn warn(&self) -> Style {
        self.fg_pick(Color::Rgb(0xE5, 0xC0, 0x4A), 179, Modifier::BOLD)
    }

    pub fn ok(&self) -> Style {
        self.fg_pick(Color::Rgb(0x5F, 0xC8, 0x6B), 77, Modifier::empty())
    }

    /// The mark of a capture that is being recorded.
    pub fn live(&self) -> Style {
        self.fg_pick(Color::Rgb(0xF0, 0x60, 0x60), 203, Modifier::REVERSED).add_modifier(Modifier::BOLD)
    }

    /// Key names in hints.
    pub fn key(&self) -> Style {
        self.fg_pick(Color::Rgb(0xE6, 0xE6, 0xE6), 254, Modifier::BOLD).add_modifier(Modifier::BOLD)
    }

    /// Payload byte that changed `age` of the way through the fade window
    /// (0 = just now, 1 = old).
    pub fn changed(&self, age: f32) -> Style {
        if self.mono() {
            return match age {
                a if a < 0.34 => Style::new().add_modifier(Modifier::REVERSED),
                a if a < 0.67 => Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                a if a < 1.0 => Style::new().add_modifier(Modifier::BOLD),
                _ => Style::new(),
            };
        }
        let step = |tc: Color, idx: u8| Style::new().fg(self.pick(tc, idx).unwrap());
        match age {
            a if a < 0.25 => match self.pick(Color::Rgb(0xC8, 0x3C, 0x3C), 160) {
                Some(bg) => Style::new().bg(bg).fg(Color::White).add_modifier(Modifier::BOLD),
                None => Style::new(),
            },
            a if a < 0.5 => step(Color::Rgb(0xFF, 0x7A, 0x5C), 209).add_modifier(Modifier::BOLD),
            a if a < 0.75 => step(Color::Rgb(0xF0, 0xA8, 0x60), 215),
            a if a < 1.0 => step(Color::Rgb(0xD8, 0xC8, 0x90), 187),
            _ => Style::new(),
        }
    }

    /// Heat-map cell for a bit that flipped `level` (0..=1) as often as the busiest bit.
    pub fn heat(&self, level: f32) -> Style {
        if self.mono() {
            return if level > 0.0 {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::new().add_modifier(Modifier::DIM)
            };
        }
        if level <= 0.0 {
            return self.dim();
        }
        match self.mode {
            ColourMode::TrueColour => {
                let t = level.clamp(0.0, 1.0);
                let lerp = |a: f32, b: f32| (a + (b - a) * t) as u8;
                Style::new().fg(Color::Rgb(lerp(70.0, 255.0), lerp(130.0, 96.0), lerp(180.0, 64.0)))
            }
            _ => Style::new().fg(Color::Indexed(match level {
                l if l < 0.25 => 67,
                l if l < 0.5 => 110,
                l if l < 0.75 => 215,
                _ => 203,
            })),
        }
    }

    /// Background for the bits covered by the `n`-th signal of a message.
    pub fn signal(&self, n: usize) -> Style {
        match self.mode {
            ColourMode::Mono => Style::new().add_modifier(Modifier::UNDERLINED),
            _ => {
                let c = Colour::PALETTE[n % Colour::PALETTE.len()];
                Style::new().fg(self.colour(c).unwrap())
            }
        }
    }

    /// What is plotted for the `n`-th signal of a message: its colour, or
    /// nothing at all in monochrome, where the shapes have to do.
    pub fn plot(&self, n: usize) -> Style {
        if self.mono() { Style::new() } else { self.signal(n) }
    }

    /// The bit under the cursor.
    pub fn cursor(&self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }

    /// Bits inside the current selection.
    pub fn selection(&self) -> Style {
        match self.pick(Color::Rgb(0x3C, 0x5A, 0x8C), 61) {
            Some(bg) => Style::new().bg(bg).fg(Color::White),
            None => Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD),
        }
    }

    /// A bit that behaves differently across captures.
    pub fn differs(&self) -> Style {
        match self.pick(Color::Rgb(0xE5, 0xC0, 0x4A), 179) {
            Some(c) => Style::new().fg(c).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            None => Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_never_uses_colour() {
        let t = Theme::new(ColourMode::Mono);
        let styles = [
            t.text(),
            t.dim(),
            t.border(),
            t.border_focus(),
            t.title(),
            t.header(),
            t.accent(),
            t.selected(),
            t.selected_inactive(),
            t.marked(),
            t.error(),
            t.warn(),
            t.ok(),
            t.live(),
            t.key(),
            t.changed(0.0),
            t.changed(0.4),
            t.changed(0.9),
            t.changed(2.0),
            t.heat(0.0),
            t.heat(1.0),
            t.signal(3),
            t.plot(3),
            t.cursor(),
            t.selection(),
            t.differs(),
            t.fg(Colour::Red),
            t.fg(Colour::Rgb(1, 2, 3)),
        ];
        for s in styles {
            assert_eq!(s.fg, None, "{s:?}");
            assert_eq!(s.bg, None, "{s:?}");
        }
        assert_eq!(t.colour(Colour::Red), None);
    }

    #[test]
    fn colour_modes_map_project_colours() {
        let tc = Theme::new(ColourMode::TrueColour);
        assert_eq!(tc.colour(Colour::Rgb(1, 2, 3)), Some(Color::Rgb(1, 2, 3)));
        let ix = Theme::new(ColourMode::Indexed);
        for (_, c) in Colour::NAMED {
            assert!(matches!(ix.colour(c), Some(Color::Indexed(_))));
            assert!(matches!(tc.colour(c), Some(Color::Rgb(..))));
        }
        assert_eq!(ix.colour(Colour::Rgb(255, 255, 255)), Some(Color::Indexed(231)));
        assert_eq!(ix.colour(Colour::Rgb(0, 0, 0)), Some(Color::Indexed(16)));
        assert_eq!(ix.colour(Colour::Rgb(255, 0, 0)), Some(Color::Indexed(196)));
    }

    #[test]
    fn recent_changes_stand_out_and_fade() {
        for mode in [ColourMode::TrueColour, ColourMode::Indexed, ColourMode::Mono] {
            let t = Theme::new(mode);
            assert_ne!(t.changed(0.0), t.changed(5.0), "{mode:?}");
            assert_eq!(t.changed(5.0), Style::new(), "{mode:?}");
        }
    }
}
