//! The bit grid: bytes as rows, bits 7..0 as columns. Shared by the bit
//! inspector and the message diff view, together with its cursor and
//! selection logic.

use cantilever_core::project::{BitSpan, ByteOrder};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::theme::Theme;

/// Cursor and selection on a bit grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitSel {
    /// Cursor byte (row).
    pub byte: usize,
    /// Cursor bit within the byte; 7 is the leftmost column.
    pub bit: u8,
    /// Other end of the selection, when one is active.
    pub anchor: Option<(usize, u8)>,
    /// Selection covers whole bytes.
    pub bytewise: bool,
    /// How a multi-byte selection is interpreted.
    pub order: ByteOrder,
    /// Number of bytes in the grid.
    pub len: usize,
}

impl BitSel {
    pub fn new(len: usize, order: ByteOrder) -> Self {
        Self { byte: 0, bit: 7, anchor: None, bytewise: false, order, len: len.max(1) }
    }

    /// Move the cursor: `dx` in columns (positive = right, towards bit 0),
    /// `dy` in rows. Moving past either end of a row wraps to the next row.
    pub fn move_by(&mut self, dx: i32, dy: i32) {
        // Position in reading order: byte * 8 + (7 - bit).
        let last = (self.len * 8 - 1) as i32;
        let mut pos = (self.byte * 8) as i32 + (7 - self.bit as i32);
        pos = (pos + dx).clamp(0, last);
        let row = (pos / 8 + dy).clamp(0, self.len as i32 - 1);
        pos = row * 8 + pos % 8;
        self.byte = (pos / 8) as usize;
        self.bit = (7 - pos % 8) as u8;
    }

    /// Start a selection at the cursor, switch its kind, or drop it.
    pub fn toggle_select(&mut self, bytewise: bool) {
        if self.anchor.is_some() && self.bytewise == bytewise {
            self.clear();
        } else {
            if self.anchor.is_none() {
                self.anchor = Some((self.byte, self.bit));
            }
            self.bytewise = bytewise;
        }
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.bytewise = false;
    }

    pub fn is_selecting(&self) -> bool {
        self.anchor.is_some()
    }

    /// The selection as a signal layout: `(start_bit, length)` where the
    /// start is the position of the least significant bit.
    pub fn range(&self) -> (u16, u16) {
        let cursor = (self.byte, self.bit);
        let anchor = self.anchor.unwrap_or(cursor);
        if self.bytewise && self.anchor.is_some() {
            let (lo, hi) = (anchor.0.min(cursor.0), anchor.0.max(cursor.0));
            let bytes = (hi - lo + 1).min(8);
            return match self.order {
                ByteOrder::Intel => ((lo * 8) as u16, (bytes * 8) as u16),
                ByteOrder::Motorola => (((lo + bytes - 1) * 8) as u16, (bytes * 8) as u16),
            };
        }
        let lsb0 = |p: (usize, u8)| (p.0 * 8) as u16 + p.1 as u16;
        match self.order {
            ByteOrder::Intel => {
                let (a, b) = (lsb0(anchor), lsb0(cursor));
                (a.min(b), (a.max(b) - a.min(b) + 1).min(64))
            }
            ByteOrder::Motorola => {
                let (a, b) = (signal::flip_bit_numbering(lsb0(anchor)), signal::flip_bit_numbering(lsb0(cursor)));
                let (first, last) = (a.min(b), a.max(b));
                let length = (last - first + 1).min(64);
                // Keep the most significant end when the selection is too long.
                (signal::flip_bit_numbering(first + length - 1), length)
            }
        }
    }

    /// Bits covered by the selection (or just the cursor bit).
    pub fn mask(&self) -> BitMask {
        let (start, length) = self.range();
        signal::signal_mask(start, length, self.order).unwrap_or_default()
    }

    /// The selection as a note span. Selections that are not one contiguous
    /// run of bits (partial multi-byte Motorola ranges) widen to whole bytes.
    pub fn span(&self) -> BitSpan {
        let bits: Vec<usize> = self.mask().iter().collect();
        let (Some(&first), Some(&last)) = (bits.first(), bits.last()) else { return BitSpan::byte(self.byte as u8) };
        if last - first + 1 == bits.len() {
            BitSpan { start_bit: first as u16, length: bits.len() as u16 }
        } else {
            BitSpan::bytes((first / 8) as u8, (last / 8) as u8)
        }
    }

    /// Select exactly the bits of a signal layout.
    pub fn select_layout(&mut self, start: u16, length: u16, order: ByteOrder) {
        let Some(msb) = signal::bit_position(start, order, length.saturating_sub(1)) else { return };
        let clamp = |bit: u16| ((bit as usize / 8).min(self.len - 1), (bit % 8) as u8);
        self.order = order;
        self.bytewise = false;
        self.anchor = Some(clamp(msb));
        (self.byte, self.bit) = clamp(start);
        if length <= 1 {
            self.anchor = None;
        }
    }

    /// Select a contiguous span of bits (as used by notes and suggestions).
    pub fn select_span(&mut self, span: BitSpan) {
        if span.is_whole_bytes() {
            let first = (span.start_bit / 8) as usize;
            let last = ((span.end_bit() - 1) / 8) as usize;
            self.anchor = Some((first.min(self.len - 1), 7));
            self.byte = last.min(self.len - 1);
            self.bit = 0;
            self.bytewise = true;
        } else {
            self.select_layout(span.start_bit, span.length, ByteOrder::Intel);
        }
    }
}

/// Everything the grid needs to draw itself.
pub struct Grid<'a> {
    /// Number of payload bytes.
    pub len: usize,
    /// Payload to show bit values from.
    pub payload: Option<&'a [u8]>,
    /// Flip counts per bit, for activity shading.
    pub flips: &'a [u32],
    /// Highest flip count the shading is scaled to.
    pub max_flips: u32,
    pub sel: Option<&'a BitSel>,
    /// Bits covered by each signal, with the signal's index.
    pub signals: &'a [(BitMask, usize)],
    /// Bits covered by notes.
    pub notes: &'a BitMask,
    /// Bits whose activity differs between captures.
    pub differs: &'a BitMask,
    /// Draw activity blocks instead of bit values.
    pub heat: bool,
}

/// Width of a grid in columns.
pub const GRID_WIDTH: u16 = 23;

impl Grid<'_> {
    /// Draw the grid; rows scroll to keep the cursor visible. Returns the
    /// first byte shown.
    pub fn draw(&self, buf: &mut Buffer, area: Rect, theme: &Theme) -> usize {
        if area.height < 2 || area.width < GRID_WIDTH {
            return 0;
        }
        let rows = (area.height - 1) as usize;
        let cursor_row = self.sel.map_or(0, |s| s.byte);
        let first = if self.len <= rows { 0 } else { cursor_row.saturating_sub(rows / 2).min(self.len - rows) };
        buf.set_stringn(area.x, area.y, "       7 6 5 4 3 2 1 0", area.width as usize, theme.dim());
        let selected = self.sel.filter(|s| s.is_selecting()).map(|s| s.mask());
        for (line, byte) in (first..self.len.min(first + rows)).enumerate() {
            let y = area.y + 1 + line as u16;
            let value = self.payload.and_then(|p| p.get(byte)).copied();
            buf.set_stringn(area.x, y, format!("{byte:>2}"), 2, theme.dim());
            if !self.heat {
                let hex = value.map_or("--".to_string(), |v| format!("{v:02X}"));
                buf.set_stringn(area.x + 3, y, hex, 2, theme.text());
            }
            for col in 0..8u16 {
                let bit = 7 - col as usize;
                let index = byte * 8 + bit;
                let x = area.x + 7 + col * 2;
                let flips = self.flips.get(index).copied().unwrap_or(0);
                let level = if self.max_flips == 0 { 0.0 } else { flips as f32 / self.max_flips as f32 };
                let symbol = if self.heat {
                    match level {
                        l if l <= 0.0 => "·",
                        l if l < 0.25 => "░",
                        l if l < 0.5 => "▒",
                        l if l < 0.75 => "▓",
                        _ => "█",
                    }
                } else {
                    match value {
                        Some(v) if v >> bit & 1 != 0 => "1",
                        Some(_) => "0",
                        None => "·",
                    }
                };
                let mut style: Style = if self.heat {
                    theme.heat(level)
                } else if flips == 0 {
                    theme.dim()
                } else {
                    theme.text()
                };
                if let Some((_, n)) = self.signals.iter().find(|(m, _)| m.get(index)) {
                    style = style.patch(theme.signal(*n));
                } else if self.notes.get(index) && !self.heat {
                    style = style.patch(theme.accent());
                }
                if self.differs.get(index) {
                    style = style.patch(theme.differs());
                }
                if selected.as_ref().is_some_and(|m| m.get(index)) {
                    style = style.patch(theme.selection());
                }
                if self.sel.is_some_and(|s| s.byte == byte && s.bit as usize == bit) {
                    style = style.patch(theme.cursor());
                }
                buf.set_stringn(x, y, symbol, 1, style);
            }
        }
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ByteOrder::{Intel, Motorola};

    #[test]
    fn cursor_movement_wraps_rows_and_clamps() {
        let mut s = BitSel::new(2, Intel);
        assert_eq!((s.byte, s.bit), (0, 7));
        s.move_by(-1, 0);
        assert_eq!((s.byte, s.bit), (0, 7), "clamped at the first cell");
        s.move_by(7, 0);
        assert_eq!((s.byte, s.bit), (0, 0));
        s.move_by(1, 0);
        assert_eq!((s.byte, s.bit), (1, 7), "wraps to the next byte");
        s.move_by(-1, 0);
        assert_eq!((s.byte, s.bit), (0, 0));
        s.move_by(0, 1);
        assert_eq!((s.byte, s.bit), (1, 0));
        s.move_by(0, 5);
        assert_eq!((s.byte, s.bit), (1, 0), "clamped at the last row");
        s.move_by(100, 0);
        assert_eq!((s.byte, s.bit), (1, 0));
        s.move_by(0, -9);
        assert_eq!((s.byte, s.bit), (0, 0));
    }

    #[test]
    fn single_bit_without_selection() {
        let mut s = BitSel::new(8, Intel);
        s.move_by(3, 2); // byte 2, bit 4
        assert_eq!(s.range(), (20, 1));
        s.order = Motorola;
        assert_eq!(s.range(), (20, 1));
        assert_eq!(s.span(), BitSpan::bits(20, 20));
    }

    #[test]
    fn intel_bit_selection() {
        let mut s = BitSel::new(8, Intel);
        // From byte 2 bit 4 to byte 3 bit 7: Intel bits 20..=31.
        s.move_by(3, 2);
        s.toggle_select(false);
        s.move_by(-3, 1);
        assert_eq!((s.byte, s.bit), (3, 7));
        assert_eq!(s.range(), (20, 12));
        let m = s.mask();
        assert_eq!(m.byte(2), 0xF0);
        assert_eq!(m.byte(3), 0xFF);
        assert_eq!(s.span(), BitSpan::bits(20, 31));
        // Selecting backwards gives the same range.
        let mut r = BitSel::new(8, Intel);
        r.move_by(0, 3);
        r.toggle_select(false);
        r.move_by(3, -1);
        assert_eq!(r.range(), (20, 12));
    }

    #[test]
    fn motorola_bit_selection_follows_reading_order() {
        let mut s = BitSel::new(8, Motorola);
        // From byte 2 bit 3 rightwards and down to byte 3 bit 0: 12 bits MSB-first.
        s.move_by(4, 2);
        assert_eq!((s.byte, s.bit), (2, 3));
        s.toggle_select(false);
        s.move_by(11, 0);
        assert_eq!((s.byte, s.bit), (3, 0));
        assert_eq!(s.range(), (24, 12));
        let m = s.mask();
        assert_eq!(m.byte(2), 0x0F);
        assert_eq!(m.byte(3), 0xFF);
        // Not one contiguous run in LSB numbering: notes widen to the bytes.
        assert_eq!(s.span(), BitSpan::bytes(2, 3));
        // The same two cells read as Intel cover something else entirely.
        s.order = Intel;
        assert_eq!(s.range(), (19, 6));
    }

    #[test]
    fn bytewise_selection_is_the_same_cells_in_both_orders() {
        let mut s = BitSel::new(8, Intel);
        s.move_by(2, 2);
        s.toggle_select(true);
        s.move_by(0, 1);
        assert_eq!(s.range(), (16, 16));
        let intel = s.mask();
        s.order = Motorola;
        assert_eq!(s.range(), (24, 16));
        assert_eq!(s.mask(), intel);
        assert_eq!(s.span(), BitSpan::bytes(2, 3));
        // At most 8 bytes fit in a signal.
        let mut big = BitSel::new(64, Intel);
        big.toggle_select(true);
        big.move_by(0, 20);
        assert_eq!(big.range(), (0, 64));
    }

    #[test]
    fn toggling_selection_modes() {
        let mut s = BitSel::new(8, Intel);
        s.toggle_select(false);
        assert!(s.is_selecting() && !s.bytewise);
        s.toggle_select(true);
        assert!(s.is_selecting() && s.bytewise, "switches kind, keeps the anchor");
        s.toggle_select(true);
        assert!(!s.is_selecting());
        s.toggle_select(false);
        s.clear();
        assert!(!s.is_selecting() && !s.bytewise);
    }

    #[test]
    fn selecting_existing_layouts() {
        let mut s = BitSel::new(8, Intel);
        s.select_layout(24, 12, Motorola);
        assert_eq!(s.range(), (24, 12));
        assert_eq!(s.order, Motorola);
        s.select_layout(20, 12, Intel);
        assert_eq!(s.range(), (20, 12));
        s.select_layout(5, 1, Intel);
        assert_eq!(s.range(), (5, 1));
        assert!(!s.is_selecting());
        s.select_span(BitSpan::bytes(4, 5));
        assert_eq!(s.range(), (32, 16));
        assert!(s.bytewise);
        s.select_span(BitSpan::bits(44, 47));
        assert_eq!(s.range(), (44, 4));
        assert!(!s.bytewise);
        // Long selections keep 64 bits.
        let mut long = BitSel::new(16, Motorola);
        long.toggle_select(false);
        long.move_by(100, 0);
        assert_eq!(long.range().1, 64);
    }

    #[test]
    fn grid_draws_values_and_cursor() {
        let theme = Theme::new(crate::theme::ColourMode::Mono);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 4));
        let sel = BitSel::new(2, Intel);
        let payload = [0xA5u8, 0x0F];
        let grid = Grid {
            len: 2,
            payload: Some(&payload),
            flips: &[1; 16],
            max_flips: 1,
            sel: Some(&sel),
            signals: &[],
            notes: &BitMask::EMPTY,
            differs: &BitMask::EMPTY,
            heat: false,
        };
        grid.draw(&mut buf, Rect::new(0, 0, 30, 4), &theme);
        let line = |y: u16| (0..GRID_WIDTH).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>();
        assert_eq!(line(0).trim_end(), "       7 6 5 4 3 2 1 0");
        assert_eq!(line(1).trim_end(), " 0 A5  1 0 1 0 0 1 0 1");
        assert_eq!(line(2).trim_end(), " 1 0F  0 0 0 0 1 1 1 1");
        // The cursor cell (byte 0, bit 7) is reversed.
        assert!(buf[(7, 1)].modifier.contains(ratatui::style::Modifier::REVERSED));
        assert!(!buf[(9, 1)].modifier.contains(ratatui::style::Modifier::REVERSED));
    }
}
