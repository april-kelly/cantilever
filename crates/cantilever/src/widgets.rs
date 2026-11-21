//! Reusable input widgets.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;

/// A single-line text editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextInput {
    chars: Vec<char>,
    cursor: usize,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let cursor = chars.len();
        Self { chars, cursor }
    }

    pub fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        *self = Self::new(text);
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn insert_str(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    fn word_start(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    /// Apply a key press. Returns true when the key was an editing key.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.chars.len(),
            KeyCode::Char('u') if ctrl => {
                self.chars.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('k') if ctrl => self.chars.truncate(self.cursor),
            KeyCode::Char('w') if ctrl => {
                let start = self.word_start();
                self.chars.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.chars.remove(self.cursor);
                }
            }
            KeyCode::Delete => {
                if self.cursor < self.chars.len() {
                    self.chars.remove(self.cursor);
                }
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.chars.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            _ => return false,
        }
        true
    }

    /// Draw the text into one row of `area`, scrolling horizontally to keep
    /// the cursor visible. Returns the screen position of the cursor.
    pub fn render(&self, buf: &mut Buffer, area: Rect, style: Style) -> (u16, u16) {
        if area.width == 0 || area.height == 0 {
            return (area.x, area.y);
        }
        let width = area.width as usize;
        let start = if self.cursor >= width { self.cursor + 1 - width } else { 0 };
        let visible: String = self.chars.iter().skip(start).take(width).collect();
        buf.set_style(Rect { height: 1, ..area }, style);
        buf.set_stringn(area.x, area.y, &visible, width, style);
        (area.x + (self.cursor - start).min(width.saturating_sub(1)) as u16, area.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn typing_and_editing() {
        let mut t = TextInput::default();
        for c in "hello".chars() {
            assert!(t.handle_key(&key(KeyCode::Char(c))));
        }
        assert_eq!(t.value(), "hello");
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Backspace));
        assert_eq!(t.value(), "helo");
        t.handle_key(&key(KeyCode::Delete));
        assert_eq!(t.value(), "heo");
        t.handle_key(&key(KeyCode::Home));
        t.handle_key(&key(KeyCode::Char('X')));
        assert_eq!(t.value(), "Xheo");
        t.handle_key(&key(KeyCode::End));
        t.handle_key(&key(KeyCode::Char('!')));
        assert_eq!(t.value(), "Xheo!");
        assert!(!t.handle_key(&key(KeyCode::Up)));
        assert!(!t.handle_key(&key(KeyCode::Enter)));
    }

    #[test]
    fn readline_shortcuts() {
        let mut t = TextInput::new("tag:brake changing rate>10");
        t.handle_key(&ctrl('w'));
        assert_eq!(t.value(), "tag:brake changing ");
        t.handle_key(&ctrl('w'));
        assert_eq!(t.value(), "tag:brake ");
        t.handle_key(&ctrl('a'));
        t.handle_key(&ctrl('k'));
        assert_eq!(t.value(), "");
        t.set("abcdef");
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&ctrl('u'));
        assert_eq!(t.value(), "ef");
        assert_eq!(t.cursor(), 0);
        t.handle_key(&ctrl('e'));
        assert_eq!(t.cursor(), 2);
        // Ctrl/Alt combinations that are not shortcuts do not insert text.
        t.handle_key(&ctrl('x'));
        t.handle_key(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(t.value(), "ef");
    }

    #[test]
    fn unicode_and_paste() {
        let mut t = TextInput::new("°C");
        t.handle_key(&key(KeyCode::Backspace));
        assert_eq!(t.value(), "°");
        t.insert_str("µ\nΩ\t!");
        assert_eq!(t.value(), "°µΩ!");
    }

    #[test]
    fn rendering_scrolls_to_cursor() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 5, 1));
        let t = TextInput::new("abcdefgh");
        let (x, y) = t.render(&mut buf, Rect::new(0, 0, 5, 1), Style::new());
        let row: String = (0..5).map(|i| buf[(i, 0)].symbol().to_string()).collect();
        assert_eq!(row, "efgh ");
        assert_eq!((x, y), (4, 0));
        let mut t = TextInput::new("abc");
        t.handle_key(&key(KeyCode::Home));
        let (x, _) = t.render(&mut buf, Rect::new(0, 0, 5, 1), Style::new());
        assert_eq!(x, 0);
        // Degenerate area does not panic.
        t.render(&mut buf, Rect::new(0, 0, 0, 1), Style::new());
    }
}
