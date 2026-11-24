//! Per-message statistics computed once when a capture is loaded.

use std::collections::{BTreeSet, HashSet};
use std::hash::BuildHasherDefault;

use crate::frame::{CANFD_MAX_DLEN, Frame, FrameKind, KeyHasher};

/// A set of bit positions within a payload (up to 64 bytes).
///
/// Bit `i` is bit `i % 8` (LSB = 0) of payload byte `i / 8`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct BitMask(pub [u64; 8]);

impl BitMask {
    pub const EMPTY: BitMask = BitMask([0; 8]);
    pub const BITS: usize = CANFD_MAX_DLEN * 8;

    #[inline]
    pub fn get(&self, bit: usize) -> bool {
        bit < Self::BITS && self.0[bit / 64] >> (bit % 64) & 1 != 0
    }

    #[inline]
    pub fn set(&mut self, bit: usize) {
        if bit < Self::BITS {
            self.0[bit / 64] |= 1 << (bit % 64);
        }
    }

    pub fn from_bits(bits: impl IntoIterator<Item = usize>) -> Self {
        let mut m = Self::EMPTY;
        for b in bits {
            m.set(b);
        }
        m
    }

    pub fn count(&self) -> u32 {
        self.0.iter().map(|w| w.count_ones()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }

    pub fn union(&self, other: &BitMask) -> BitMask {
        let mut out = *self;
        for (a, b) in out.0.iter_mut().zip(&other.0) {
            *a |= b;
        }
        out
    }

    pub fn intersection(&self, other: &BitMask) -> BitMask {
        let mut out = *self;
        for (a, b) in out.0.iter_mut().zip(&other.0) {
            *a &= b;
        }
        out
    }

    pub fn difference(&self, other: &BitMask) -> BitMask {
        let mut out = *self;
        for (a, b) in out.0.iter_mut().zip(&other.0) {
            *a &= !b;
        }
        out
    }

    pub fn intersects(&self, other: &BitMask) -> bool {
        self.0.iter().zip(&other.0).any(|(a, b)| a & b != 0)
    }

    /// Jaccard distance (1 - |A∩B| / |A∪B|); 0 when both sets are empty.
    pub fn jaccard_distance(&self, other: &BitMask) -> f64 {
        let union = self.union(other).count();
        if union == 0 {
            return 0.0;
        }
        1.0 - self.intersection(other).count() as f64 / union as f64
    }

    /// Set bit positions in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &word)| {
            let mut rest = word;
            std::iter::from_fn(move || {
                if rest == 0 {
                    return None;
                }
                let t = rest.trailing_zeros() as usize;
                rest &= rest - 1;
                Some(w * 64 + t)
            })
        })
    }

    /// The byte value mask for payload byte `byte`.
    pub fn byte(&self, byte: usize) -> u8 {
        if byte >= CANFD_MAX_DLEN {
            return 0;
        }
        (self.0[byte / 8] >> ((byte % 8) * 8)) as u8
    }
}

impl std::fmt::Debug for BitMask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// Statistics for one message key within one capture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessageStats {
    /// Frames with this key (data and remote).
    pub count: u64,
    /// How many of those were remote requests.
    pub rtr_count: u64,
    pub first_ts: u64,
    pub last_ts: u64,
    pub period_mean_us: f64,
    pub period_stddev_us: f64,
    pub period_min_us: u64,
    pub period_max_us: u64,
    /// Payload lengths seen.
    pub dlcs: BTreeSet<u8>,
    pub max_len: u8,
    /// Distinct payloads.
    pub unique_payloads: u64,
    /// Bits that toggled at least once.
    pub changing_bits: BitMask,
    /// Toggle count per bit position (`8 * max_len` entries).
    pub bit_flip_counts: Vec<u32>,
    /// Interfaces (indices into the capture's list) this key was seen on.
    pub ifaces: Vec<u8>,
    /// Estimated bits this key put on the wire, including stuff bits.
    pub bus_bits: u64,
}

impl MessageStats {
    /// Mean frame rate over the span in which the key was seen.
    pub fn rate_hz(&self) -> f64 {
        if self.count >= 2 && self.last_ts > self.first_ts {
            (self.count - 1) as f64 * 1e6 / (self.last_ts - self.first_ts) as f64
        } else {
            0.0
        }
    }

    /// True when the payload never changed.
    pub fn is_static(&self) -> bool {
        self.unique_payloads <= 1
    }

    pub fn data_count(&self) -> u64 {
        self.count - self.rtr_count
    }
}

#[inline]
fn hash_payload(len: u8, bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64 ^ len as u64;
    let (words, rem) = bytes.as_chunks::<8>();
    for c in words {
        let w = u64::from_le_bytes(*c);
        h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    if !rem.is_empty() {
        let mut w = [0u8; 8];
        w[..rem.len()].copy_from_slice(rem);
        h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    h.wrapping_mul(0xBF58_476D_1CE4_E5B9)
}

/// Number of stuff bits a bit sequence picks up under CAN's 5-identical-bits rule.
fn stuff_bits(bits: u128, nbits: u32) -> u32 {
    let mut stuffed = 0;
    let mut run = 0u32;
    let mut prev = 2u8;
    for i in (0..nbits).rev() {
        let bit = (bits >> i & 1) as u8;
        if bit == prev {
            run += 1;
        } else {
            prev = bit;
            run = 1;
        }
        if run == 5 {
            stuffed += 1;
            // The inserted stuff bit has the opposite polarity and starts a new run.
            prev = bit ^ 1;
            run = 1;
        }
    }
    stuffed
}

/// Estimated number of bits a frame occupies on the bus, including the
/// interframe space and stuff bits (stuffing of the CRC field is ignored).
pub fn frame_bus_bits(frame: &Frame, payload: &[u8]) -> u32 {
    let n = payload.len() as u32;
    if frame.key.fd && frame.kind == FrameKind::Data {
        // Header + data + stuff count + CRC (17/21) with fixed stuff bits + tail.
        let header = if frame.key.extended { 41 } else { 22 };
        let crc = if n <= 16 { 4 + 17 + 6 } else { 4 + 21 + 7 };
        let mut dynamic = 0;
        for chunk in payload.chunks(16) {
            let mut bits = 0u128;
            for &b in chunk {
                bits = bits << 8 | b as u128;
            }
            dynamic += stuff_bits(bits, chunk.len() as u32 * 8);
        }
        return header + 8 * n + dynamic + crc + 13;
    }
    // Classic frame: build SOF..data and count stuff bits exactly.
    let mut bits: u128 = 0; // SOF = 0
    let mut nbits = 1;
    let dlc = frame.len.min(8) as u128;
    let rtr = (frame.kind == FrameKind::Remote) as u128;
    if frame.key.extended {
        let id = frame.key.id as u128;
        bits = bits << 11 | (id >> 18 & 0x7FF);
        bits = bits << 2 | 0b11; // SRR, IDE
        bits = bits << 18 | (id & 0x3_FFFF);
        bits = bits << 1 | rtr;
        bits <<= 2; // r1, r0
        nbits += 34;
    } else {
        bits = bits << 11 | (frame.key.id as u128 & 0x7FF);
        bits = bits << 1 | rtr;
        bits <<= 2; // IDE, r0
        nbits += 14;
    }
    bits = bits << 4 | dlc;
    nbits += 4;
    for &b in payload.iter().take(8) {
        bits = bits << 8 | b as u128;
        nbits += 8;
    }
    // CRC 15 + CRC delimiter 1 + ACK 2 + EOF 7 + IFS 3.
    nbits + stuff_bits(bits, nbits) + 28
}

/// What the statistics of one key have to remember between frames, besides
/// the statistics themselves: enough to take in the next frame without
/// looking at the earlier ones again.
#[derive(Clone, Debug, Default)]
pub(crate) struct StatsAccum {
    /// Hashes of the payloads seen so far.
    seen: HashSet<u64, BuildHasherDefault<KeyHasher>>,
    /// Periods taken in, with their running mean and sum of squared
    /// deviations from it (Welford).
    periods: u64,
    mean: f64,
    m2: f64,
    /// Interfaces seen, one bit each.
    ifaces: [u64; 4],
}

impl StatsAccum {
    /// Take in the next frame of the key, in time order. `data` is its
    /// payload and `prev` the payload of the key's previous data frame.
    /// `stats` is complete again afterwards.
    pub(crate) fn push(&mut self, s: &mut MessageStats, f: &Frame, data: &[u8], prev: Option<&[u8]>) {
        let (word, bit) = ((f.iface / 64) as usize, 1u64 << (f.iface % 64));
        if self.ifaces[word] & bit == 0 {
            self.ifaces[word] |= bit;
            let at = s.ifaces.partition_point(|&i| i < f.iface);
            s.ifaces.insert(at, f.iface);
        }
        if s.count == 0 {
            s.first_ts = f.ts_us;
        } else {
            let d = f.ts_us - s.last_ts;
            s.period_min_us = if self.periods == 0 { d } else { s.period_min_us.min(d) };
            s.period_max_us = s.period_max_us.max(d);
            self.periods += 1;
            let x = d as f64;
            let delta = x - self.mean;
            self.mean += delta / self.periods as f64;
            self.m2 += delta * (x - self.mean);
            s.period_mean_us = self.mean;
            s.period_stddev_us = (self.m2 / self.periods as f64).sqrt();
        }
        s.last_ts = f.ts_us;
        s.count += 1;
        s.bus_bits += frame_bus_bits(f, data) as u64;
        if f.kind != FrameKind::Data {
            s.rtr_count += 1;
            return;
        }
        s.dlcs.insert(f.len);
        if f.len > s.max_len {
            s.max_len = f.len;
            // Bits of bytes no frame had before cannot have flipped yet.
            s.bit_flip_counts.resize(f.len as usize * 8, 0);
        }
        self.seen.insert(hash_payload(f.len, data));
        s.unique_payloads = self.seen.len() as u64;
        let Some(prev) = prev else { return };
        let common = prev.len().min(data.len());
        let mut byte = 0;
        while byte < common {
            let take = (common - byte).min(8);
            let mut a = [0u8; 8];
            let mut b = [0u8; 8];
            a[..take].copy_from_slice(&prev[byte..byte + take]);
            b[..take].copy_from_slice(&data[byte..byte + take]);
            let mut x = u64::from_le_bytes(a) ^ u64::from_le_bytes(b);
            if x != 0 {
                s.changing_bits.0[byte / 8] |= x;
                while x != 0 {
                    let t = x.trailing_zeros() as usize;
                    s.bit_flip_counts[byte * 8 + t] += 1;
                    x &= x - 1;
                }
            }
            byte += 8;
        }
    }
}

/// Compute statistics for the frames of one key.
///
/// `indices` are positions in `frames`, in time order.
pub fn compute_stats(frames: &[Frame], payload: &[u8], indices: &[u32]) -> MessageStats {
    let mut s = MessageStats::default();
    let mut accum = StatsAccum::default();
    let mut prev: Option<&[u8]> = None;
    for &idx in indices {
        let f = &frames[idx as usize];
        let off = f.data_off as usize;
        let data = &payload[off..off + f.payload_len()];
        accum.push(&mut s, f, data, prev);
        if f.kind == FrameKind::Data {
            prev = Some(data);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::MessageKey;

    #[test]
    fn bitmask_basics() {
        let mut m = BitMask::EMPTY;
        assert!(m.is_empty());
        m.set(0);
        m.set(9);
        m.set(511);
        m.set(9999); // ignored
        assert_eq!(m.count(), 3);
        assert!(m.get(9) && !m.get(10) && !m.get(9999));
        assert_eq!(m.iter().collect::<Vec<_>>(), vec![0, 9, 511]);
        assert_eq!(m.byte(0), 0x01);
        assert_eq!(m.byte(1), 0x02);
        assert_eq!(m.byte(63), 0x80);
    }

    #[test]
    fn bitmask_set_algebra() {
        let a = BitMask::from_bits([1, 2, 3]);
        let b = BitMask::from_bits([3, 4]);
        assert_eq!(a.union(&b).count(), 4);
        assert_eq!(a.intersection(&b).iter().collect::<Vec<_>>(), vec![3]);
        assert_eq!(a.difference(&b).iter().collect::<Vec<_>>(), vec![1, 2]);
        assert!(a.intersects(&b));
        assert!((a.jaccard_distance(&b) - 0.75).abs() < 1e-12);
        assert_eq!(BitMask::EMPTY.jaccard_distance(&BitMask::EMPTY), 0.0);
        assert_eq!(a.jaccard_distance(&a), 0.0);
        assert_eq!(a.jaccard_distance(&BitMask::from_bits([9])), 1.0);
    }

    #[test]
    fn stuffing_rule() {
        // 5 identical bits -> 1 stuff bit.
        assert_eq!(stuff_bits(0b00000, 5), 1);
        assert_eq!(stuff_bits(0b0000, 4), 0);
        // 00000 then 1111: stuff 1 joins the ones -> second stuff bit.
        assert_eq!(stuff_bits(0b000001111, 9), 2);
        // Ten zeros: stuff after 5, then five more zeros -> second stuff.
        assert_eq!(stuff_bits(0, 10), 2);
        assert_eq!(stuff_bits(0b0101010101, 10), 0);
    }

    #[test]
    fn classic_frame_bit_counts() {
        let f = Frame {
            ts_us: 0,
            data_off: 0,
            key: MessageKey::standard(0x555),
            iface: 0,
            kind: FrameKind::Data,
            len: 8,
            flags: 0,
        };
        // Alternating bits never stuff: 47 + 64 = 111 bits nominal for 8 bytes.
        let bits = frame_bus_bits(&f, &[0x55; 8]);
        assert!((111..=114).contains(&bits), "{bits}");
        // All-zero payload stuffs heavily.
        let zero = frame_bus_bits(&f, &[0; 8]);
        assert!(zero > bits + 10, "{zero}");
        let ext = Frame { key: MessageKey::extended(0x1555_5555), ..f };
        let ebits = frame_bus_bits(&ext, &[0x55; 8]);
        assert!((131..=136).contains(&ebits), "{ebits}");
    }

    fn mk(frames: &[(u64, &[u8])]) -> (Vec<Frame>, Vec<u8>, Vec<u32>) {
        let mut out = Vec::new();
        let mut payload = Vec::new();
        for (ts, data) in frames {
            out.push(Frame {
                ts_us: *ts,
                data_off: payload.len() as u32,
                key: MessageKey::standard(0x100),
                iface: 0,
                kind: FrameKind::Data,
                len: data.len() as u8,
                flags: 0,
            });
            payload.extend_from_slice(data);
        }
        let idx = (0..out.len() as u32).collect();
        (out, payload, idx)
    }

    #[test]
    fn stats_period_and_rate() {
        let (f, p, i) = mk(&[(0, &[0]), (10_000, &[0]), (20_000, &[0]), (40_000, &[0])]);
        let s = compute_stats(&f, &p, &i);
        assert_eq!(s.count, 4);
        assert_eq!(s.first_ts, 0);
        assert_eq!(s.last_ts, 40_000);
        assert!((s.period_mean_us - 40_000.0 / 3.0).abs() < 1e-6);
        assert_eq!(s.period_min_us, 10_000);
        assert_eq!(s.period_max_us, 20_000);
        // Population stddev of [10000, 10000, 20000].
        assert!((s.period_stddev_us - 4714.045).abs() < 0.01, "{}", s.period_stddev_us);
        assert!((s.rate_hz() - 75.0).abs() < 1e-9);
        assert_eq!(s.unique_payloads, 1);
        assert!(s.is_static());
        assert!(s.changing_bits.is_empty());
    }

    #[test]
    fn stats_bit_flips_and_unique_payloads() {
        let (f, p, i) =
            mk(&[(0, &[0x00, 0x00]), (1, &[0x01, 0x00]), (2, &[0x00, 0x80]), (3, &[0x01, 0x80]), (4, &[0x01, 0x80])]);
        let s = compute_stats(&f, &p, &i);
        assert_eq!(s.unique_payloads, 4);
        assert_eq!(s.changing_bits.iter().collect::<Vec<_>>(), vec![0, 15]);
        assert_eq!(s.bit_flip_counts.len(), 16);
        assert_eq!(s.bit_flip_counts[0], 3);
        assert_eq!(s.bit_flip_counts[15], 1);
        assert_eq!(s.dlcs.iter().copied().collect::<Vec<_>>(), vec![2]);
        assert_eq!(s.max_len, 2);
    }

    #[test]
    fn stats_mixed_lengths_and_long_payloads() {
        let a = [0u8; 12];
        let mut b = [0u8; 12];
        b[11] = 0x10;
        let (f, p, i) = mk(&[(0, &a), (1, &b), (2, &[0xFF]), (3, &[0x00])]);
        let s = compute_stats(&f, &p, &i);
        assert_eq!(s.dlcs.iter().copied().collect::<Vec<_>>(), vec![1, 12]);
        assert_eq!(s.max_len, 12);
        assert!(s.changing_bits.get(11 * 8 + 4));
        // b -> [0xFF] compares only the first byte: all 8 bits flip, then flip back.
        assert_eq!(s.bit_flip_counts[0], 2);
        assert_eq!(s.unique_payloads, 4);
        assert_eq!(s.bit_flip_counts.len(), 96);
    }

    #[test]
    fn single_frame_has_no_period() {
        let (f, p, i) = mk(&[(5, &[1, 2, 3])]);
        let s = compute_stats(&f, &p, &i);
        assert_eq!(s.count, 1);
        assert_eq!(s.rate_hz(), 0.0);
        assert_eq!(s.period_mean_us, 0.0);
        assert_eq!(s.period_min_us, 0);
    }
}
