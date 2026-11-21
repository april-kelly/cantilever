//! Signal bit layout and decoding.
//!
//! Internally a signal's `start_bit` is always the position of its least
//! significant bit, numbered `byte * 8 + bit` (bit 0 = LSB of the byte).
//! DBC files use a different convention for Motorola signals (the start bit
//! is the most significant bit); [`dbc_start_bit`] and [`from_dbc_start_bit`]
//! convert between the two.

use crate::project::{ByteOrder, MessageAnnotation, Multiplex, SignalAnnotation};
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

/// A decoded signal value.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// Raw integer (sign-extended when the signal is signed).
    pub raw: i128,
    /// `raw * factor + offset`.
    pub value: f64,
}

/// Decode a signal from a payload; `None` when it does not fit.
pub fn decode(data: &[u8], sig: &SignalAnnotation) -> Option<Decoded> {
    let raw = extract_raw(data, sig.start_bit, sig.length, sig.byte_order)?;
    let raw = to_integer(raw, sig.length, sig.signed);
    Some(Decoded { raw, value: raw as f64 * sig.factor + sig.offset })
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

/// Format a floating-point value compactly (up to 6 significant decimals, no trailing zeros).
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Human-readable value: the value-table label when there is one, otherwise
/// the scaled number with its unit.
pub fn format_decoded(d: &Decoded, sig: &SignalAnnotation) -> String {
    if let Ok(k) = i64::try_from(d.raw)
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
    fn number_formatting() {
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(0.4), "0.4");
        assert_eq!(format_number(-12.5), "-12.5");
        assert_eq!(format_number(1.0 / 3.0), "0.333333");
        assert_eq!(format_number(1e20), "100000000000000000000");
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

    proptest! {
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
