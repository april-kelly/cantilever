//! Signal bit layout and decoding.
//!
//! Internally a signal's `start_bit` is always the position of its least
//! significant bit, numbered `byte * 8 + bit` (bit 0 = LSB of the byte).
//! DBC files use a different convention for Motorola signals (the start bit
//! is the most significant bit); [`dbc_start_bit`] and [`from_dbc_start_bit`]
//! convert between the two.

use crate::project::{
    ByteOrder, FLOAT_LENGTHS, FloatFormat, MessageAnnotation, Multiplex, SignalAnnotation, SignalKind,
};
use crate::stats::BitMask;

/// Switch between LSB-first (`byte*8 + bit`) and MSB-first (`byte*8 + 7-bit`)
/// numbering of the same physical bit. The mapping is its own inverse.
#[inline]
pub fn flip_bit_numbering(bit: u16) -> u16 {
    (bit & !7) | (7 - (bit & 7))
}

/// Physical position of the bit with significance `i` (0 = LSB) of a signal.
pub fn bit_position(start: u16, order: ByteOrder, i: u16) -> Option<u16> {
    match order {
        ByteOrder::Intel => start.checked_add(i),
        ByteOrder::Motorola => flip_bit_numbering(start).checked_sub(i).map(flip_bit_numbering),
    }
}

/// Physical bit positions of a signal from LSB to MSB, or `None` when a
/// Motorola signal would start before byte 0.
pub fn signal_bits(start: u16, length: u16, order: ByteOrder) -> Option<Vec<u16>> {
    (0..length).map(|i| bit_position(start, order, i)).collect()
}

/// The set of payload bits a signal occupies (bits beyond 64 bytes are dropped).
pub fn signal_mask(start: u16, length: u16, order: ByteOrder) -> Option<BitMask> {
    signal_bits(start, length, order).map(|bits| BitMask::from_bits(bits.into_iter().map(usize::from)))
}

/// Number of payload bytes a signal needs, or `None` when the layout is impossible.
pub fn required_bytes(start: u16, length: u16, order: ByteOrder) -> Option<usize> {
    if length == 0 || length > 64 {
        return None;
    }
    let bits = signal_bits(start, length, order)?;
    bits.iter().map(|b| *b as usize / 8 + 1).max()
}

/// Whether the signal lies completely inside a payload of `len` bytes.
pub fn fits(start: u16, length: u16, order: ByteOrder, len: usize) -> bool {
    required_bytes(start, length, order).is_some_and(|n| n <= len)
}

/// Start bit as written in a DBC file.
pub fn dbc_start_bit(start: u16, length: u16, order: ByteOrder) -> Option<u16> {
    match order {
        ByteOrder::Intel => Some(start),
        ByteOrder::Motorola => flip_bit_numbering(start).checked_sub(length.checked_sub(1)?).map(flip_bit_numbering),
    }
}

/// Internal start bit for a start bit read from a DBC file.
pub fn from_dbc_start_bit(dbc_start: u16, length: u16, order: ByteOrder) -> Option<u16> {
    match order {
        ByteOrder::Intel => Some(dbc_start),
        ByteOrder::Motorola => {
            flip_bit_numbering(dbc_start).checked_add(length.checked_sub(1)?).map(flip_bit_numbering)
        }
    }
}

/// Extract the raw (unsigned) value of a signal, or `None` when it does not
/// fit in `data`.
pub fn extract_raw(data: &[u8], start: u16, length: u16, order: ByteOrder) -> Option<u64> {
    if length == 0 || length > 64 {
        return None;
    }
    let (start, length) = (start as usize, length as usize);
    let mask = if length == 64 { u64::MAX } else { (1u64 << length) - 1 };
    match order {
        ByteOrder::Intel => {
            let first = start / 8;
            let shift = start % 8;
            let nbytes = (shift + length).div_ceil(8);
            let bytes = data.get(first..first + nbytes)?;
            let mut acc: u128 = 0;
            for (i, &b) in bytes.iter().enumerate() {
                acc |= (b as u128) << (8 * i);
            }
            Some((acc >> shift) as u64 & mask)
        }
        ByteOrder::Motorola => {
            // MSB-first position of the least significant bit.
            let lsb = flip_bit_numbering(start as u16) as usize;
            let msb = lsb.checked_sub(length - 1)?;
            let first = msb / 8;
            let last = lsb / 8;
            let bytes = data.get(first..=last)?;
            let mut acc: u128 = 0;
            for &b in bytes {
                acc = acc << 8 | b as u128;
            }
            let shift = 7 - lsb % 8;
            Some((acc >> shift) as u64 & mask)
        }
    }
}

/// Write a raw value into `data` (the inverse of [`extract_raw`]).
/// Returns false when the signal does not fit.
pub fn insert_raw(data: &mut [u8], start: u16, length: u16, order: ByteOrder, raw: u64) -> bool {
    let Some(bits) = signal_bits(start, length, order) else { return false };
    if length == 0 || length > 64 || bits.iter().any(|&b| b as usize / 8 >= data.len()) {
        return false;
    }
    for (i, &pos) in bits.iter().enumerate() {
        let (byte, bit) = (pos as usize / 8, pos % 8);
        if raw >> i & 1 != 0 {
            data[byte] |= 1 << bit;
        } else {
            data[byte] &= !(1 << bit);
        }
    }
    true
}

/// Interpret a raw bit pattern as a (possibly signed) integer.
pub fn to_integer(raw: u64, length: u16, signed: bool) -> i128 {
    if signed && length > 0 && length <= 64 && raw >> (length - 1) & 1 != 0 {
        let extended = if length == 64 { raw } else { raw | (u64::MAX << length) };
        extended as i64 as i128
    } else {
        raw as i128
    }
}

/// 2 to the power of `e`, exactly, for every `e` a double has (-1074 to 1023).
fn pow2(e: i32) -> f64 {
    debug_assert!((-1074..=1023).contains(&e), "2^{e} is not a double");
    if e >= -1022 { f64::from_bits(((e + 1023) as u64) << 52) } else { f64::from_bits(1 << (e + 1074)) }
}

/// The number a bit pattern stands for in `format`, read as IEEE 754 reads
/// its own formats. Every such number is a double, so nothing is rounded.
fn ieee(raw: u64, format: FloatFormat) -> f64 {
    let (exponent_bits, fraction_bits) = (format.exponent() as u32, format.fraction() as u32);
    let fraction = raw & ((1 << fraction_bits) - 1);
    let exponent = (raw >> fraction_bits & ((1 << exponent_bits) - 1)) as i32;
    let highest = (1 << exponent_bits) - 1;
    let bias = highest / 2;
    let magnitude = if exponent == highest {
        if fraction == 0 { f64::INFINITY } else { f64::NAN }
    } else if exponent == 0 {
        // Subnormal: the fraction counts steps of the smallest size, with no leading one.
        fraction as f64 * pow2(1 - bias - fraction_bits as i32)
    } else {
        (fraction | 1 << fraction_bits) as f64 * pow2(exponent - bias - fraction_bits as i32)
    };
    if raw >> (exponent_bits + fraction_bits) & 1 != 0 { -magnitude } else { magnitude }
}

/// Interpret a raw bit pattern as a float of the given format.
pub fn to_float(raw: u64, format: FloatFormat) -> f64 {
    match format {
        FloatFormat::SINGLE => f32::from_bits(raw as u32) as f64,
        FloatFormat::DOUBLE => f64::from_bits(raw),
        _ => ieee(raw, format),
    }
}

/// A decoded signal value.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// Raw integer (sign-extended when the signal is signed); for a float
    /// signal, its bit pattern.
    pub raw: i128,
    /// `raw * factor + offset`, or `number * factor + offset` for a float.
    pub value: f64,
}

/// Decode a signal from a payload; `None` when it does not fit, or when a
/// float signal has a width no float format has.
pub fn decode(data: &[u8], sig: &SignalAnnotation) -> Option<Decoded> {
    let raw = extract_raw(data, sig.start_bit, sig.length, sig.byte_order)?;
    if sig.float {
        let number = to_float(raw, sig.float_format()?);
        return Some(Decoded { raw: raw as i128, value: number * sig.factor + sig.offset });
    }
    let raw = to_integer(raw, sig.length, sig.signed);
    Some(Decoded { raw, value: raw as f64 * sig.factor + sig.offset })
}

/// The number a signal's bits stand for before scaling: the integer, or the
/// number of a float signal.
pub fn decode_unscaled(data: &[u8], sig: &SignalAnnotation) -> Option<f64> {
    let raw = extract_raw(data, sig.start_bit, sig.length, sig.byte_order)?;
    if sig.float {
        sig.float_format().map(|format| to_float(raw, format))
    } else {
        Some(to_integer(raw, sig.length, sig.signed) as f64)
    }
}

// ------------------------------------------------------------------ reshaping
//
// Trying out where a signal lies and how it is read means changing one
// property at a time and seeing what the values turn into. The functions
// below say what each such step does to the layout; none of them looks at
// the payload length (see [`fits`]).

/// The start bit a signal has after its length changes while its DBC start
/// bit stays where it is: an Intel signal keeps its least significant bit, a
/// Motorola signal its most significant one, so both grow towards later bytes.
pub fn resized(start: u16, length: u16, order: ByteOrder, new_length: u16) -> Option<u16> {
    if new_length == 0 || new_length > 64 {
        return None;
    }
    let dbc = dbc_start_bit(start, length, order)?;
    let new_start = from_dbc_start_bit(dbc, new_length, order)?;
    signal_bits(new_start, new_length, order).map(|_| new_start)
}

/// The start bit of a signal moved by `columns` cells on a bit grid that
/// shows bit 7 of each byte on the left (positive = right) and by `rows`
/// bytes (positive = towards later bytes).
///
/// A cell to the right is the next less significant bit. An Intel signal
/// that runs out of a byte on the right therefore continues at bit 7 of the
/// byte before, a Motorola signal (whose bytes read like text) at bit 7 of
/// the byte after. A one-bit signal has no byte order to speak of and moves
/// like text as well.
pub fn moved(start: u16, length: u16, order: ByteOrder, columns: i32, rows: i32) -> Option<u16> {
    let down = rows.checked_mul(8)?;
    let start = if length <= 1 || order == ByteOrder::Motorola {
        // One step in reading order per column, eight per row.
        let reading = (flip_bit_numbering(start) as i32).checked_add(columns)?.checked_add(down)?;
        flip_bit_numbering(u16::try_from(reading).ok()?)
    } else {
        u16::try_from((start as i32).checked_add(down)?.checked_sub(columns)?).ok()?
    };
    signal_bits(start, length, order).map(|_| start)
}

/// The start bit that puts a signal in the other byte order. A signal made
/// of whole bytes keeps those bytes; any other keeps its least significant bit.
pub fn reordered(start: u16, length: u16, order: ByteOrder) -> Option<u16> {
    let new = order.toggled();
    let bits = signal_bits(start, length, order)?;
    let (first, last) = (bits.iter().min()? / 8, bits.iter().max()? / 8);
    // As many bits as the bytes they lie in can hold: those bytes are covered completely.
    let whole_bytes = (last - first + 1) * 8 == length;
    let new_start = if whole_bytes {
        match new {
            ByteOrder::Intel => first * 8,
            ByteOrder::Motorola => last * 8,
        }
    } else {
        start
    };
    signal_bits(new_start, length, new).map(|_| new_start)
}

/// The start bit of a signal of the same length directly after this one:
/// above its most significant bit for an Intel signal, after its least
/// significant bit in reading order for a Motorola one.
pub fn following(start: u16, length: u16, order: ByteOrder) -> Option<u16> {
    let next = match order {
        ByteOrder::Intel => start.checked_add(length)?,
        ByteOrder::Motorola => flip_bit_numbering(flip_bit_numbering(start).checked_add(length)?),
    };
    signal_bits(next, length, order).map(|_| next)
}

/// The narrowest width a float can have that is no less than `length` bits.
pub fn float_length_for(length: u16) -> Option<u16> {
    FLOAT_LENGTHS.into_iter().find(|l| *l >= length)
}

/// Read a signal as `kind` instead. A flag is one bit wide, and a float has
/// one of a few widths: it keeps the signal's width when that is one of
/// them and otherwise takes the next one up, so those kinds can change the
/// length as well. `remembered` is the width to return to after such a
/// detour: an integer kind takes it when given, and otherwise keeps the
/// width or, when the signal was a flag, takes a byte; a float takes the
/// width that goes with it. The DBC start bit stays where it is. Returns
/// false, leaving `sig` alone, when the layout that results is impossible.
pub fn set_kind(sig: &mut SignalAnnotation, kind: SignalKind, remembered: Option<u16>) -> bool {
    let length = match kind {
        SignalKind::Bit => Some(1),
        SignalKind::Float => float_length_for(remembered.unwrap_or(sig.length)),
        SignalKind::Unsigned | SignalKind::Signed => {
            Some(remembered.unwrap_or(if sig.length > 1 { sig.length } else { 8 }).clamp(2, 64))
        }
    };
    let Some(length) = length else { return false };
    let Some(start) = resized(sig.start_bit, sig.length, sig.byte_order, length) else { return false };
    sig.start_bit = start;
    sig.length = length;
    sig.float = kind == SignalKind::Float;
    sig.signed = kind == SignalKind::Signed;
    sig.tidy();
    true
}

/// Whether a multiplexed signal is present in this payload. Signals that are
/// not multiplexed are always active; if no multiplexor is defined the
/// signal is assumed active.
pub fn is_active(msg: &MessageAnnotation, sig: &SignalAnnotation, data: &[u8]) -> bool {
    let Some(Multiplex::Multiplexed(want)) = sig.multiplex else { return true };
    let Some(mux) = msg.signals.iter().find(|s| s.multiplex == Some(Multiplex::Multiplexor)) else {
        return true;
    };
    extract_raw(data, mux.start_bit, mux.length, mux.byte_order) == Some(want as u64)
}

/// Format a floating-point value compactly (up to 6 decimals, no trailing
/// zeros). Magnitudes that plain digits cannot show, as the bits of a float
/// signal can easily hold, are written with an exponent instead.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    if !(1e-6..1e21).contains(&v.abs()) {
        // Six significant digits, without the zeros at the end of the mantissa.
        let s = format!("{v:.5e}");
        let (mantissa, exponent) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{exponent}", mantissa.trim_end_matches('0').trim_end_matches('.'));
    }
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Format a number so that parsing the text gives the same number back: what
/// an editor shows for a value the user may leave as it is.
pub fn format_exact(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

/// Human-readable value: the value-table label when there is one, otherwise
/// the scaled number with its unit.
pub fn format_decoded(d: &Decoded, sig: &SignalAnnotation) -> String {
    // A value table names integers; the bit pattern of a float is not one.
    if !sig.float
        && let Ok(k) = i64::try_from(d.raw)
        && let Some(label) = sig.value_table.get(&k)
    {
        return label.clone();
    }
    match sig.unit.as_deref().filter(|u| !u.is_empty()) {
        Some(unit) => format!("{} {}", format_number(d.value), unit),
        None => format_number(d.value),
    }
}

/// Pairs of signals in a message whose bit ranges overlap and that are not
/// separated by multiplexing. Each pair is `(index_a, index_b)` with a < b.
pub fn overlapping_pairs(signals: &[SignalAnnotation]) -> Vec<(usize, usize)> {
    let masks: Vec<Option<BitMask>> =
        signals.iter().map(|s| signal_mask(s.start_bit, s.length, s.byte_order)).collect();
    let mut out = Vec::new();
    for a in 0..signals.len() {
        for b in a + 1..signals.len() {
            let (Some(ma), Some(mb)) = (&masks[a], &masks[b]) else { continue };
            if !ma.intersects(mb) {
                continue;
            }
            // Signals multiplexed on different selector values never coexist.
            if let (Some(Multiplex::Multiplexed(x)), Some(Multiplex::Multiplexed(y))) =
                (signals[a].multiplex, signals[b].multiplex)
                && x != y
            {
                continue;
            }
            out.push((a, b));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    use ByteOrder::{Intel, Motorola};

    #[test]
    fn numbering_flip_is_an_involution() {
        for bit in 0..512u16 {
            assert_eq!(flip_bit_numbering(flip_bit_numbering(bit)), bit);
        }
        assert_eq!(flip_bit_numbering(7), 0);
        assert_eq!(flip_bit_numbering(0), 7);
        assert_eq!(flip_bit_numbering(8), 15);
        assert_eq!(flip_bit_numbering(19), 20);
    }

    #[test]
    fn intel_extraction() {
        let data = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
        assert_eq!(extract_raw(&data, 0, 8, Intel), Some(0x12));
        assert_eq!(extract_raw(&data, 8, 16, Intel), Some(0x5634));
        assert_eq!(extract_raw(&data, 4, 8, Intel), Some(0x41));
        assert_eq!(extract_raw(&data, 0, 64, Intel), Some(u64::from_le_bytes(data)));
        assert_eq!(extract_raw(&data, 63, 1, Intel), Some(1));
        assert_eq!(extract_raw(&data, 60, 8, Intel), None);
        assert_eq!(extract_raw(&data, 0, 0, Intel), None);
        assert_eq!(extract_raw(&data, 0, 65, Intel), None);
        // Unaligned 64-bit field in a longer payload.
        let long = [0xFFu8; 9];
        assert_eq!(extract_raw(&long, 3, 64, Intel), Some(u64::MAX));
    }

    #[test]
    fn motorola_extraction() {
        let data = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
        // Whole first byte: LSB at bit 0.
        assert_eq!(extract_raw(&data, 0, 8, Motorola), Some(0x12));
        // Bytes 0-1 big-endian: LSB at byte 1 bit 0 = bit 8.
        assert_eq!(extract_raw(&data, 8, 16, Motorola), Some(0x1234));
        // 12 bits: low nibble of byte 2 + byte 3 (LSB at byte 3 bit 0 = 24).
        assert_eq!(extract_raw(&data, 24, 12, Motorola), Some(0x678));
        // 12 bits ending in the middle of byte 1 (LSB at byte 1 bit 4 = 12).
        assert_eq!(extract_raw(&data, 12, 12, Motorola), Some(0x123));
        assert_eq!(extract_raw(&data, 56, 64, Motorola), Some(u64::from_be_bytes(data)));
        // Runs off the front.
        assert_eq!(extract_raw(&data, 0, 9, Motorola), None);
        // Runs off the back.
        assert_eq!(extract_raw(&data[..2], 16, 8, Motorola), None);
    }

    #[test]
    fn dbc_start_bit_known_vectors() {
        // (internal start, length, order, DBC start)
        for (start, len, order, dbc) in [
            (8u16, 8u16, Intel, 8u16),
            (0, 8, Motorola, 7),    // byte 0
            (8, 16, Motorola, 7),   // bytes 0-1
            (24, 12, Motorola, 19), // byte 2 low nibble + byte 3
            (56, 64, Motorola, 7),  // whole 8-byte payload
            (12, 12, Motorola, 7),  // byte 0 + high nibble of byte 1
            (5, 1, Motorola, 5),    // single bit
            (16, 3, Motorola, 18),  // byte 2 bits 2..0
        ] {
            assert_eq!(dbc_start_bit(start, len, order), Some(dbc), "to dbc {start} {len}");
            assert_eq!(from_dbc_start_bit(dbc, len, order), Some(start), "from dbc {dbc} {len}");
        }
        assert_eq!(dbc_start_bit(0, 9, Motorola), None);
        assert_eq!(dbc_start_bit(0, 0, Motorola), None);
    }

    #[test]
    fn masks_and_required_bytes() {
        let m = signal_mask(24, 12, Motorola).unwrap();
        assert_eq!(m.byte(2), 0x0F);
        assert_eq!(m.byte(3), 0xFF);
        assert_eq!(m.count(), 12);
        let m = signal_mask(20, 12, Intel).unwrap();
        assert_eq!(m.byte(2), 0xF0);
        assert_eq!(m.byte(3), 0xFF);
        assert_eq!(required_bytes(20, 12, Intel), Some(4));
        assert_eq!(required_bytes(24, 12, Motorola), Some(4));
        assert_eq!(required_bytes(0, 8, Intel), Some(1));
        assert!(fits(56, 8, Intel, 8));
        assert!(!fits(57, 8, Intel, 8));
        assert!(!fits(0, 9, Motorola, 8));
        assert_eq!(required_bytes(0, 0, Intel), None);
    }

    #[test]
    fn signed_values_and_scaling() {
        assert_eq!(to_integer(0xFF, 8, true), -1);
        assert_eq!(to_integer(0x7F, 8, true), 127);
        assert_eq!(to_integer(0x80, 8, true), -128);
        assert_eq!(to_integer(0xFF, 8, false), 255);
        assert_eq!(to_integer(u64::MAX, 64, true), -1);
        assert_eq!(to_integer(u64::MAX, 64, false), u64::MAX as i128);
        assert_eq!(to_integer(0b100, 3, true), -4);

        let mut sig = SignalAnnotation::new("T", 0, 8, Intel);
        sig.signed = true;
        sig.factor = 0.5;
        sig.offset = -40.0;
        sig.unit = Some("°C".into());
        let d = decode(&[0xFE], &sig).unwrap();
        assert_eq!(d.raw, -2);
        assert_eq!(d.value, -41.0);
        assert_eq!(format_decoded(&d, &sig), "-41 °C");
        sig.value_table.insert(-2, "Invalid".into());
        assert_eq!(format_decoded(&d, &sig), "Invalid");
        assert!(decode(&[], &sig).is_none());
    }

    #[test]
    fn float_signals() {
        let mut sig = SignalAnnotation::new("F", 0, 32, Intel);
        sig.float = true;
        let d = decode(&1.5f32.to_le_bytes(), &sig).unwrap();
        assert_eq!((d.value, d.raw), (1.5, 0x3FC0_0000));
        assert_eq!(decode_unscaled(&1.5f32.to_le_bytes(), &sig), Some(1.5));
        // Big-endian: least significant bit in the last byte.
        let mut be = SignalAnnotation::new("F", 24, 32, Motorola);
        be.float = true;
        assert_eq!(decode(&(-0.25f32).to_be_bytes(), &be).unwrap().value, -0.25);
        // Doubles, scaling and a unit.
        let mut wide = SignalAnnotation::new("D", 8, 64, Intel);
        wide.float = true;
        wide.factor = 2.0;
        wide.offset = 1.0;
        wide.unit = Some("V".into());
        let mut data = vec![0xAA];
        data.extend_from_slice(&2.5f64.to_le_bytes());
        let d = decode(&data, &wide).unwrap();
        assert_eq!(d.value, 6.0);
        assert_eq!(format_decoded(&d, &wide), "6 V");
        assert_eq!(decode_unscaled(&data, &wide), Some(2.5));
        // The sign flag is not consulted, and a value table does not apply to a bit pattern.
        sig.signed = true;
        sig.value_table.insert(0x3FC0_0000, "one and a half".into());
        let d = decode(&1.5f32.to_le_bytes(), &sig).unwrap();
        assert_eq!(format_decoded(&d, &sig), "1.5");
        // Not-a-number comes through as such instead of being hidden.
        let d = decode(&f32::NAN.to_le_bytes(), &sig).unwrap();
        assert!(d.value.is_nan());
        assert_eq!(format_decoded(&d, &sig), "NaN");
        // No float is 20 or 40 bits wide; too little data is no value either.
        sig.length = 20;
        assert_eq!((decode(&[0; 8], &sig), decode_unscaled(&[0; 8], &sig)), (None, None));
        assert_eq!((FloatFormat::new(40, None), FloatFormat::new(9, Some(5))), (None, None));
        sig.length = 32;
        assert_eq!(decode(&[0; 3], &sig), None);
        // Integers go through the same door unscaled.
        let mut int = SignalAnnotation::new("I", 0, 8, Intel);
        int.signed = true;
        int.factor = 0.5;
        assert_eq!(decode_unscaled(&[0xFE], &int), Some(-2.0));
    }

    /// Half precision by another road: its bit pattern widened to a single's.
    fn half_by_widening(h: u16) -> f64 {
        let sign = (h as u32 & 0x8000) << 16;
        let (exponent, fraction) = ((h >> 10 & 0x1F) as u32, (h & 0x3FF) as u32);
        let bits = match (exponent, fraction) {
            (0, 0) => sign,
            (0, f) => {
                // Subnormal: f * 2^-24, which a single holds as a normal number.
                let top = 31 - f.leading_zeros();
                sign | (top + 103) << 23 | (f << (23 - top) & 0x7F_FFFF)
            }
            (31, f) => sign | 0x7F80_0000 | f << 13,
            (e, f) => sign | (e + 112) << 23 | f << 13,
        };
        f32::from_bits(bits) as f64
    }

    /// Whether two numbers are the same one: equal with the same sign, or both not a number.
    fn same(a: f64, b: f64) -> bool {
        a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
    }

    #[test]
    fn half_precision() {
        let half = |bits: u16| to_float(bits as u64, FloatFormat::HALF);
        // The values everyone quotes for binary16.
        for (bits, value) in [
            (0x0000, 0.0),
            (0x0001, 5.960464477539063e-8),
            (0x03FF, 6.097555160522461e-5),
            (0x0400, 6.103515625e-5),
            (0x3555, 0.333251953125),
            (0x3BFF, 0.99951171875),
            (0x3C00, 1.0),
            (0x3C01, 1.0009765625),
            (0x4000, 2.0),
            (0x7BFF, 65504.0),
            (0x7C00, f64::INFINITY),
            (0xC000, -2.0),
            (0xFBFF, -65504.0),
            (0xFC00, f64::NEG_INFINITY),
        ] {
            assert_eq!(half(bits), value, "{bits:#06x}");
        }
        assert!(half(0x8000) == 0.0 && half(0x8000).is_sign_negative());
        assert!(half(0x7E00).is_nan() && half(0x7C01).is_nan() && half(0xFFFF).is_nan());
        // And every pattern there is, against the conversion written the other way.
        for bits in 0..=u16::MAX {
            assert!(same(half(bits), half_by_widening(bits)), "{bits:#06x}");
        }
        assert_eq!(FloatFormat::new(16, None), Some(FloatFormat::HALF));
    }

    #[test]
    fn floats_below_half_precision() {
        let read =
            |length: u16, exponent: u8, bits: u64| to_float(bits, FloatFormat::new(length, Some(exponent)).unwrap());
        // A byte with a 5-bit exponent: bias 15, two fraction bits.
        assert_eq!(read(8, 5, 0x3C), 1.0);
        assert_eq!(read(8, 5, 0x3D), 1.25);
        assert_eq!(read(8, 5, 0xC0), -2.0);
        assert_eq!(read(8, 5, 0x7B), 57344.0, "the largest: 1.75 * 2^15");
        assert_eq!(read(8, 5, 0x04), 6.103515625e-5, "the smallest normal: 2^-14");
        assert_eq!(read(8, 5, 0x01), 1.52587890625e-5, "the smallest of all: 2^-16");
        assert_eq!(read(8, 5, 0x7C), f64::INFINITY);
        assert!(read(8, 5, 0x7D).is_nan() && read(8, 5, 0xFF).is_nan());
        // A byte with a 4-bit exponent: bias 7, three fraction bits.
        assert_eq!(read(8, 4, 0x38), 1.0);
        assert_eq!(read(8, 4, 0x39), 1.125);
        assert_eq!(read(8, 4, 0x77), 240.0, "the largest: 1.875 * 2^7");
        assert_eq!(read(8, 4, 0x08), 0.015625, "the smallest normal: 2^-6");
        assert_eq!(read(8, 4, 0x01), 0.001953125, "the smallest of all: 2^-9");
        assert_eq!(read(8, 4, 0xF8), f64::NEG_INFINITY);
        // Twelve bits with the usual exponent: 1.0, then one step of the 6-bit fraction more.
        assert_eq!(read(12, 5, 0x3C0), 1.0);
        assert_eq!(read(12, 5, 0x3C1), 1.015625);
        assert_eq!(to_float(0x3C1, FloatFormat::new(12, None).unwrap()), 1.015625);

        for length in [8u16, 10, 12, 14, 16] {
            let range = FloatFormat::exponents(length).unwrap();
            assert_eq!(range, 2..=(length as u8 - 2).min(11), "{length} bits");
            assert_eq!(FloatFormat::usual_exponent(length), Some(5));
            for exponent in range {
                let format = FloatFormat::new(length, Some(exponent)).unwrap();
                assert_eq!((format.exponent(), format.length()), (exponent, length));
                assert_eq!(format.fraction() as u16, length - 1 - exponent as u16);
                let sign = 1u64 << (length - 1);
                let infinity = ((1u64 << exponent) - 1) << format.fraction();
                let mut previous = f64::NEG_INFINITY;
                for bits in 0..sign {
                    let v = to_float(bits, format);
                    // The leading bits of a wider float with the same exponent mean the same number.
                    let wider = match exponent {
                        5 => Some(to_float(bits << (16 - length), FloatFormat::HALF)),
                        8 => Some(f32::from_bits((bits << (32 - length)) as u32) as f64),
                        11 => Some(f64::from_bits(bits << (64 - length))),
                        _ => None,
                    };
                    assert!(wider.is_none_or(|w| same(v, w)), "{length} bits, exponent {exponent}, {bits:#x}");
                    // The definition, worked out in floating point where that is exact.
                    let (e, f) = ((bits >> format.fraction()) as i32, (bits & ((1 << format.fraction()) - 1)) as f64);
                    let bias = (1 << (exponent - 1)) - 1;
                    let ulp = 2f64.powi(format.fraction() as i32);
                    if exponent <= 10 && bits < infinity {
                        let defined =
                            if e == 0 { f / ulp * 2f64.powi(1 - bias) } else { (1.0 + f / ulp) * 2f64.powi(e - bias) };
                        assert_eq!(v, defined, "{length} bits, exponent {exponent}, {bits:#x}");
                    }
                    // Patterns sort like the numbers they stand for, up to infinity; beyond it nothing is a number.
                    if bits <= infinity {
                        assert!(v > previous, "{length} bits, exponent {exponent}, {bits:#x}");
                        previous = v;
                    } else {
                        assert!(v.is_nan());
                    }
                    assert_eq!(v == f64::INFINITY, bits == infinity);
                    // The top bit is the sign and nothing else.
                    let negative = to_float(bits | sign, format);
                    assert!(same(negative, -v), "{length} bits, exponent {exponent}, {bits:#x}");
                }
            }
        }
        // Single and double precision have one exponent width each.
        assert_eq!(FloatFormat::exponents(32), Some(8..=8));
        assert_eq!(FloatFormat::exponents(64), Some(11..=11));
        assert_eq!(FloatFormat::new(32, Some(5)), Some(FloatFormat::SINGLE));
        assert_eq!(FloatFormat::new(64, None), Some(FloatFormat::DOUBLE));
        assert_eq!((FloatFormat::usual_exponent(32), FloatFormat::usual_exponent(64)), (Some(8), Some(11)));
        assert_eq!((FloatFormat::exponents(9), FloatFormat::usual_exponent(24)), (None, None));
        // An exponent the width has no room for is the nearest that fits.
        assert_eq!(FloatFormat::new(8, Some(9)).map(FloatFormat::exponent), Some(6));
        assert_eq!(FloatFormat::new(16, Some(14)).map(FloatFormat::exponent), Some(11));
        assert_eq!(FloatFormat::new(10, Some(0)).map(FloatFormat::exponent), Some(2));
        assert_eq!(
            FLOAT_LENGTHS.map(|l| l.to_string()).join(", "),
            crate::project::FLOAT_LENGTHS_TEXT.replace(" or", ",")
        );
        assert_eq!(FloatFormat::HALF.to_string(), "5-bit exponent, 10-bit fraction (IEEE half precision)");
        assert_eq!(FloatFormat::new(12, Some(4)).unwrap().to_string(), "4-bit exponent, 7-bit fraction");
        assert_eq!(FloatFormat::SINGLE.ieee_name(), Some("single"));
    }

    #[test]
    fn short_float_signals() {
        // Twelve bits, Intel, from bit 4: 0x3C1 is one step above 1.
        let mut sig = SignalAnnotation::new("F", 4, 12, Intel);
        sig.float = true;
        sig.factor = 100.0;
        sig.unit = Some("%".into());
        let data = [0x1F, 0x3C];
        let d = decode(&data, &sig).unwrap();
        assert_eq!((d.raw, d.value), (0x3C1, 101.5625));
        assert_eq!(decode_unscaled(&data, &sig), Some(1.015625));
        assert_eq!(format_decoded(&d, &sig), "101.5625 %");
        assert_eq!(sig.float_format().map(|f| (f.exponent(), f.fraction())), Some((5, 6)));
        // With a 4-bit exponent the last bit of the old exponent is the first of the fraction.
        sig.exponent_bits = Some(4);
        assert_eq!(decode_unscaled(&data, &sig), Some(1.0 + 65.0 / 128.0));
        // Motorola, the low two bits of byte 0 and all of byte 1: sign, 01111, then 1000 for one and a half.
        let mut be = SignalAnnotation::new("B", 8, 10, Motorola);
        be.float = true;
        assert_eq!(decode_unscaled(&[0b1111_1100, 0b1111_1000], &be), Some(1.5));
        assert_eq!(decode_unscaled(&[0b0000_0010, 0b1111_1000], &be), Some(-1.5));
        // A whole byte and a half float, with infinity and not-a-number shown for what they are.
        let mut byte = SignalAnnotation::new("E", 8, 8, Intel);
        byte.float = true;
        assert_eq!(decode_unscaled(&[0, 0xC0], &byte), Some(-2.0));
        let d = decode(&[0, 0xFC], &byte).unwrap();
        assert_eq!(format_decoded(&d, &byte), "-inf");
        let mut half = SignalAnnotation::new("H", 0, 16, Intel);
        half.float = true;
        assert_eq!(decode_unscaled(&0x3555u16.to_le_bytes(), &half), Some(0.333251953125));
        assert!(decode(&0x7E00u16.to_le_bytes(), &half).unwrap().value.is_nan());
        // An integer has no float format, whatever is left in the exponent field.
        let mut int = SignalAnnotation::new("I", 0, 12, Intel);
        int.exponent_bits = Some(4);
        assert_eq!(int.float_format(), None);
        assert_eq!(decode_unscaled(&data, &int), Some(0xC1F as f64));
    }

    #[test]
    fn tidying_a_signal() {
        let tidy = |length: u16, float: bool, signed: bool, exponent: Option<u8>| {
            let mut s = SignalAnnotation::new("S", 0, length, Intel);
            (s.float, s.signed, s.exponent_bits) = (float, signed, exponent);
            s.tidy();
            (s.signed, s.exponent_bits)
        };
        // A float has no sign of its own, and the usual exponent goes without saying.
        assert_eq!(tidy(12, true, true, Some(5)), (false, None));
        assert_eq!(tidy(12, true, false, Some(4)), (false, Some(4)));
        assert_eq!(tidy(16, true, false, Some(8)), (false, Some(8)));
        // Out of range is brought into it; single and double precision have nothing to choose.
        assert_eq!(tidy(8, true, false, Some(9)), (false, Some(6)));
        assert_eq!(tidy(8, true, false, Some(1)), (false, Some(2)));
        assert_eq!(tidy(32, true, false, Some(4)), (false, None));
        assert_eq!(tidy(64, true, false, Some(11)), (false, None));
        // Not a float, or not a width a float has: no exponent.
        assert_eq!(tidy(12, false, true, Some(4)), (true, None));
        assert_eq!(tidy(20, true, false, Some(4)), (false, None));
    }

    #[test]
    fn kinds() {
        let mut s = SignalAnnotation::new("S", 8, 8, Intel);
        assert_eq!(s.kind(), SignalKind::Unsigned);
        assert!(s.has_valid_width() && !s.is_flag());
        s.signed = true;
        assert_eq!(s.kind(), SignalKind::Signed);
        s.float = true;
        assert_eq!(s.kind(), SignalKind::Float);
        assert!(s.has_valid_width(), "a float can be a byte");
        s.length = 9;
        assert!(!s.has_valid_width(), "but not nine bits");
        s.length = 64;
        assert!(s.has_valid_width());
        let flag = SignalAnnotation::new("B", 3, 1, Motorola);
        assert_eq!(flag.kind(), SignalKind::Bit);
        assert!(flag.is_flag());
        // One signed bit is a (strange) integer, not a flag.
        let mut odd = flag.clone();
        odd.signed = true;
        assert_eq!(odd.kind(), SignalKind::Signed);
        assert_eq!(SignalKind::ALL.map(SignalKind::name), ["uint", "int", "float", "bit"]);
    }

    #[test]
    fn changing_kind_keeps_the_dbc_start_bit() {
        // Intel byte 1: an integer stays as wide as it is.
        let mut s = SignalAnnotation::new("S", 8, 8, Intel);
        assert!(set_kind(&mut s, SignalKind::Signed, None));
        assert_eq!((s.start_bit, s.length, s.signed, s.float), (8, 8, true, false));
        // The same byte can be read as a float, and as an integer again.
        assert!(set_kind(&mut s, SignalKind::Float, None));
        assert_eq!((s.start_bit, s.length, s.signed, s.float), (8, 8, false, true));
        let mut same_bits = s.clone();
        assert!(set_kind(&mut same_bits, SignalKind::Unsigned, None));
        assert_eq!((same_bits.length, same_bits.float), (8, false));
        // A width no float has becomes the next one up, growing towards later bytes...
        for (length, as_float) in [(1, 8), (9, 10), (11, 12), (13, 14), (15, 16), (16, 16), (17, 32), (33, 64)] {
            let mut grown = SignalAnnotation::new("G", 8, length, Intel);
            assert!(set_kind(&mut grown, SignalKind::Float, None));
            assert_eq!((grown.start_bit, grown.length), (8, as_float), "{length} bits");
            assert_eq!(float_length_for(length), Some(as_float));
        }
        assert_eq!(float_length_for(65), None);
        // ...and read as an integer it keeps the bits the float had...
        let mut grown = SignalAnnotation::new("G", 8, 20, Intel);
        assert!(set_kind(&mut grown, SignalKind::Float, None) && set_kind(&mut grown, SignalKind::Signed, None));
        assert_eq!((grown.length, grown.kind()), (32, SignalKind::Signed));
        // ...unless there is a width to go back to.
        assert!(set_kind(&mut s, SignalKind::Bit, None));
        assert_eq!((s.start_bit, s.length, s.kind()), (8, 1, SignalKind::Bit));
        let mut back = s.clone();
        assert!(set_kind(&mut back, SignalKind::Unsigned, Some(12)));
        assert_eq!((back.start_bit, back.length, back.kind()), (8, 12, SignalKind::Unsigned));
        // A float goes back to the float that width had: 12 bits as they are, 20 as 32.
        for (remembered, as_float) in [(Some(12), 12), (Some(20), 32), (None, 8)] {
            let mut back = s.clone();
            assert!(set_kind(&mut back, SignalKind::Float, remembered));
            assert_eq!((back.start_bit, back.length, back.kind()), (8, as_float, SignalKind::Float));
        }
        // A flag that becomes an integer without one takes a byte.
        assert!(set_kind(&mut s, SignalKind::Signed, None));
        assert_eq!((s.length, s.kind()), (8, SignalKind::Signed));

        // Motorola, 20 bits from the top of byte 1 (DBC start bit 15): the most significant bit stays.
        let mut m = SignalAnnotation::new("M", 28, 20, Motorola);
        assert_eq!(dbc_start_bit(m.start_bit, m.length, Motorola), Some(15));
        assert!(set_kind(&mut m, SignalKind::Float, None));
        assert_eq!((m.start_bit, m.length), (32, 32), "bytes 1-4");
        assert_eq!(dbc_start_bit(m.start_bit, m.length, Motorola), Some(15));
        assert!(set_kind(&mut m, SignalKind::Bit, None));
        assert_eq!(m.start_bit, 15, "the flag is the old most significant bit");
        // An exponent width belongs to the float it was chosen for.
        let mut short = SignalAnnotation::new("F", 0, 12, Intel);
        short.float = true;
        short.exponent_bits = Some(4);
        assert!(set_kind(&mut short, SignalKind::Unsigned, None));
        assert_eq!((short.length, short.exponent_bits), (12, None));
        // 40 bits can only become a double.
        let mut wide = SignalAnnotation::new("W", 0, 40, Intel);
        assert!(set_kind(&mut wide, SignalKind::Float, None));
        assert_eq!(wide.length, 64);
    }

    #[test]
    fn resizing_grows_towards_later_bytes() {
        assert_eq!(resized(16, 8, Intel, 16), Some(16));
        assert_eq!(resized(16, 8, Intel, 3), Some(16));
        // Motorola byte 2 -> bytes 2-3 -> back -> its top bit.
        assert_eq!(resized(16, 8, Motorola, 16), Some(24));
        assert_eq!(resized(24, 16, Motorola, 8), Some(16));
        assert_eq!(resized(16, 8, Motorola, 1), Some(23));
        assert_eq!(resized(23, 1, Motorola, 12), Some(28), "byte 2 and the high nibble of byte 3");
        assert_eq!(resized(16, 8, Intel, 0), None);
        assert_eq!(resized(16, 8, Motorola, 65), None);
    }

    #[test]
    fn moving_on_the_grid() {
        // A flag moves like a text cursor: right of bit 0 is bit 7 of the next byte.
        assert_eq!(moved(5, 1, Intel, 1, 0), Some(4));
        assert_eq!(moved(0, 1, Intel, 1, 0), Some(15));
        assert_eq!(moved(15, 1, Motorola, -1, 0), Some(0));
        assert_eq!(moved(7, 1, Intel, -1, 0), None, "left of the first cell");
        assert_eq!(moved(5, 1, Intel, 0, 2), Some(21));
        assert_eq!(moved(5, 1, Intel, 0, -1), None);
        // Intel: a cell to the right is one bit less significant.
        assert_eq!(moved(16, 8, Intel, 1, 0), Some(15));
        assert_eq!(moved(16, 8, Intel, -1, 0), Some(17));
        assert_eq!(moved(16, 8, Intel, 0, 1), Some(24));
        assert_eq!(moved(16, 8, Intel, 0, -2), Some(0));
        assert_eq!(moved(0, 8, Intel, 1, 0), None);
        // Motorola bytes 0-1: the whole run moves one cell in reading order.
        assert_eq!(moved(8, 16, Motorola, 1, 0), Some(23));
        assert_eq!(moved(8, 16, Motorola, -1, 0), None, "its first bit is already the first cell");
        assert_eq!(moved(8, 16, Motorola, 0, 1), Some(16));
        assert_eq!(moved(23, 16, Motorola, -1, 0), Some(8));
    }

    #[test]
    fn swapping_byte_order() {
        // Whole bytes stay the same bytes.
        assert_eq!(reordered(16, 16, Intel), Some(24));
        assert_eq!(reordered(24, 16, Motorola), Some(16));
        assert_eq!(reordered(8, 8, Intel), Some(8));
        // Part of a byte keeps its cells.
        assert_eq!(reordered(20, 4, Intel), Some(20));
        assert_eq!(signal_mask(20, 4, Intel), signal_mask(20, 4, Motorola));
        // Twelve bits from bit 0 have no Motorola reading that ends there.
        assert_eq!(reordered(0, 12, Intel), None);
        assert_eq!(reordered(12, 12, Motorola), Some(12));
    }

    #[test]
    fn the_signal_after_this_one() {
        assert_eq!(following(0, 1, Intel), Some(1));
        assert_eq!(following(7, 1, Intel), Some(8));
        assert_eq!(following(0, 16, Intel), Some(16));
        assert_eq!(following(7, 1, Motorola), Some(6));
        assert_eq!(following(0, 1, Motorola), Some(15));
        assert_eq!(following(8, 16, Motorola), Some(24));
        assert_eq!(following(24, 12, Motorola), Some(44), "byte 4 and the high nibble of byte 5");
    }

    #[test]
    fn number_formatting() {
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(0.4), "0.4");
        assert_eq!(format_number(-12.5), "-12.5");
        assert_eq!(format_number(1.0 / 3.0), "0.333333");
        assert_eq!(format_number(1e20), "100000000000000000000");
        assert_eq!(format_number(0.000001), "0.000001");
        // Beyond what digits can show: values a float signal may hold.
        assert_eq!(format_number(6.63214e-38), "6.63214e-38");
        assert_eq!(format_number(-2.5e-7), "-2.5e-7");
        assert_eq!(format_number(3e21), "3e21");
        assert_eq!(format_number(f64::MAX), "1.79769e308");
        assert_eq!(format_number(f64::INFINITY), "inf");
        // What an editor shows reads back as the same number.
        for v in [0.00390625, 0.4, -40.0, 1e-7, 123.456, 1.0 / 3.0, 250.996, 2.5e20] {
            assert_eq!(format_exact(v).parse::<f64>(), Ok(v), "{v}");
        }
        assert_eq!(format_exact(0.00390625), "0.00390625");
        assert_eq!(format_exact(3.0), "3");
    }

    #[test]
    fn multiplexing() {
        let mut msg = MessageAnnotation::default();
        let mut mux = SignalAnnotation::new("Mode", 0, 4, Intel);
        mux.multiplex = Some(Multiplex::Multiplexor);
        let mut a = SignalAnnotation::new("A", 8, 8, Intel);
        a.multiplex = Some(Multiplex::Multiplexed(1));
        let mut b = SignalAnnotation::new("B", 8, 8, Intel);
        b.multiplex = Some(Multiplex::Multiplexed(2));
        let plain = SignalAnnotation::new("Plain", 16, 8, Intel);
        msg.signals = vec![mux, a.clone(), b.clone(), plain.clone()];
        assert!(is_active(&msg, &a, &[0x01, 0]));
        assert!(!is_active(&msg, &b, &[0x01, 0]));
        assert!(is_active(&msg, &b, &[0xF2, 0]));
        assert!(is_active(&msg, &plain, &[0x01, 0]));
        // A and B share bits but are on different mux values: no overlap.
        assert_eq!(overlapping_pairs(&msg.signals), vec![]);
        // Without a multiplexor, multiplexed signals are assumed present.
        msg.signals.remove(0);
        assert!(is_active(&msg, &b, &[0x01, 0]));
    }

    #[test]
    fn overlap_detection() {
        let a = SignalAnnotation::new("A", 0, 12, Intel);
        let b = SignalAnnotation::new("B", 8, 8, Intel);
        let c = SignalAnnotation::new("C", 16, 8, Intel);
        let d = SignalAnnotation::new("D", 8, 12, Motorola); // byte 0 low nibble + byte 1
        assert_eq!(overlapping_pairs(&[a, b, c, d]), vec![(0, 1), (0, 3), (1, 3)]);
    }

    /// Reference implementation: walk the bits one at a time.
    fn extract_slow(data: &[u8], start: u16, length: u16, order: ByteOrder) -> Option<u64> {
        let bits = signal_bits(start, length, order)?;
        let mut v = 0u64;
        for (i, pos) in bits.iter().enumerate() {
            let byte = *data.get(*pos as usize / 8)?;
            v |= ((byte >> (pos % 8) & 1) as u64) << i;
        }
        Some(v)
    }

    /// Cells of a signal in reading order (byte 0 bit 7 first).
    fn cells(start: u16, length: u16, order: ByteOrder) -> Vec<u16> {
        let mut c: Vec<u16> = signal_bits(start, length, order).unwrap().into_iter().map(flip_bit_numbering).collect();
        c.sort_unstable();
        c
    }

    proptest! {
        #[test]
        fn reshaping_properties(start in 0u16..512, length in 1u16..=64, new_length in 1u16..=64,
                                columns in -9i32..=9, rows in -3i32..=3, motorola in any::<bool>()) {
            let order = if motorola { Motorola } else { Intel };
            prop_assume!(signal_bits(start, length, order).is_some());
            // Resizing never moves the DBC start bit, and can be undone.
            if let Some(s) = resized(start, length, order, new_length) {
                prop_assert_eq!(dbc_start_bit(s, new_length, order), dbc_start_bit(start, length, order));
                prop_assert_eq!(resized(s, new_length, order, length), Some(start));
            }
            // Moving keeps the shape: every cell shifts by the same amount, and back again.
            if let Some(s) = moved(start, length, order, columns, rows) {
                prop_assert_eq!(moved(s, length, order, -columns, -rows), Some(start));
                let (before, after) = (cells(start, length, order), cells(s, length, order));
                if length == 1 || motorola {
                    let shift = columns + 8 * rows;
                    prop_assert!(before.iter().zip(&after).all(|(a, b)| *b as i32 - *a as i32 == shift));
                } else {
                    // In Intel numbering a cell to the right is one bit lower.
                    let lsb = |c: &[u16]| c.iter().map(|&x| flip_bit_numbering(x)).min().unwrap() as i32;
                    prop_assert_eq!(lsb(&after) - lsb(&before), 8 * rows - columns);
                }
            }
            // Swapping the byte order twice is a round trip, and whole bytes stay put.
            if let Some(s) = reordered(start, length, order) {
                prop_assert_eq!(reordered(s, length, order.toggled()), Some(start));
                let (before, after) = (cells(start, length, order), cells(s, length, order.toggled()));
                if before.len() == (before[before.len() - 1] / 8 - before[0] / 8 + 1) as usize * 8 {
                    prop_assert_eq!(before, after);
                }
            }
            // The signal after this one touches it without overlapping: it carries on
            // where a Motorola signal ends in reading order, and above the top bit of an Intel one.
            if let Some(s) = following(start, length, order) {
                let (mine, next) = (cells(start, length, order), cells(s, length, order));
                prop_assert!(mine.iter().all(|c| !next.contains(c)));
                if motorola {
                    prop_assert_eq!(next[0], mine[mine.len() - 1] + 1);
                } else {
                    prop_assert_eq!(s, start + length);
                }
            }
        }

        #[test]
        fn floats_are_read_as_the_machine_reads_them(bits in any::<u64>(), exponent in 0u64..3, fraction in any::<u64>()) {
            // All of single and double precision, with the corners (zeros, subnormals,
            // infinities, NaN) coming up as often as everything in between.
            let corner = |all_ones: u64, width: u32| match exponent {
                0 => 0,
                1 => all_ones,
                _ => bits >> (64 - width) & all_ones,
            };
            let double = bits & 1 << 63 | corner(0x7FF, 11) << 52 | fraction >> 12;
            prop_assert!(same(ieee(double, FloatFormat::DOUBLE), f64::from_bits(double)), "{:#018x}", double);
            prop_assert!(same(to_float(double, FloatFormat::DOUBLE), f64::from_bits(double)));
            let single = (bits >> 32 & 1 << 31 | corner(0xFF, 8) << 23 | fraction >> 41) as u32;
            prop_assert!(same(ieee(single as u64, FloatFormat::SINGLE), f32::from_bits(single) as f64), "{:#010x}", single);
            prop_assert!(same(to_float(single as u64, FloatFormat::SINGLE), f32::from_bits(single) as f64));
        }

        #[test]
        fn fast_extract_matches_bitwise(data in proptest::collection::vec(any::<u8>(), 0..=64),
                                        start in 0u16..520, length in 1u16..=64, motorola in any::<bool>()) {
            let order = if motorola { Motorola } else { Intel };
            prop_assert_eq!(extract_raw(&data, start, length, order), extract_slow(&data, start, length, order));
        }

        #[test]
        fn insert_then_extract(start in 0u16..64, length in 1u16..=64, raw in any::<u64>(), motorola in any::<bool>()) {
            let order = if motorola { Motorola } else { Intel };
            let mut data = [0xA5u8; 16];
            let raw = if length == 64 { raw } else { raw & ((1 << length) - 1) };
            if insert_raw(&mut data, start, length, order, raw) {
                prop_assert_eq!(extract_raw(&data, start, length, order), Some(raw));
                // Bits outside the signal are untouched.
                let mask = signal_mask(start, length, order).unwrap();
                for bit in 0..128usize {
                    if !mask.get(bit) {
                        prop_assert_eq!(data[bit / 8] >> (bit % 8) & 1, 0xA5u8 >> (bit % 8) & 1);
                    }
                }
            } else {
                prop_assert_eq!(extract_raw(&data, start, length, order), None);
            }
        }

        #[test]
        fn dbc_start_round_trips(start in 0u16..512, length in 1u16..=64, motorola in any::<bool>()) {
            let order = if motorola { Motorola } else { Intel };
            if let Some(dbc) = dbc_start_bit(start, length, order) {
                prop_assert_eq!(from_dbc_start_bit(dbc, length, order), Some(start));
                // The DBC start bit of a Motorola signal is its most significant bit.
                if motorola {
                    prop_assert_eq!(bit_position(start, order, length - 1), Some(dbc));
                }
            }
        }
    }
}
