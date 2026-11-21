//! On-demand analysis of a single message: the numbers behind the message
//! diff view and the quick-assist suggestions of the bit inspector.

use std::collections::HashMap;

use crate::capture::Capture;
use crate::frame::{FrameKind, MessageKey};
use crate::project::{BitSpan, ByteOrder, Confidence, MessageAnnotation, SignalAnnotation};
use crate::signal;
use crate::stats::{BitMask, MessageStats};

/// Value range of one payload byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub min: u8,
    pub max: u8,
    /// Number of distinct values seen.
    pub distinct: u16,
}

/// Histogram of inter-frame periods.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PeriodHistogram {
    pub min_us: u64,
    pub max_us: u64,
    /// Equal-width bins spanning `min_us..=max_us`.
    pub bins: Vec<u64>,
}

/// Detailed per-capture view of one message.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MessageDetail {
    pub count: u64,
    pub max_len: u8,
    /// Flip count per bit position.
    pub flips: Vec<u32>,
    /// Per byte, for bytes that were present in at least one frame.
    pub byte_ranges: Vec<Option<ByteRange>>,
    /// Most frequent payloads with their counts, most frequent first.
    pub top_payloads: Vec<(Vec<u8>, u64)>,
    pub periods: PeriodHistogram,
}

/// Number of payloads listed in [`MessageDetail::top_payloads`].
pub const TOP_PAYLOADS: usize = 10;
/// Number of bins in the period histogram.
pub const PERIOD_BINS: usize = 24;

/// Compute the detail view for `key` in `capture`.
pub fn message_detail(capture: &Capture, key: MessageKey) -> Option<MessageDetail> {
    let indices = capture.index(key)?;
    let stats = capture.stats(key)?;
    let max_len = stats.max_len as usize;
    let mut seen = vec![[false; 256]; max_len];
    let mut payloads: HashMap<&[u8], u64> = HashMap::new();
    let mut periods: Vec<u64> = Vec::with_capacity(indices.len().saturating_sub(1));
    let mut prev_ts = None;
    for &i in indices {
        let f = &capture.frames[i as usize];
        if let Some(p) = prev_ts {
            periods.push(f.ts_us - p);
        }
        prev_ts = Some(f.ts_us);
        if f.kind != FrameKind::Data {
            continue;
        }
        let data = capture.data(f);
        for (b, &v) in data.iter().enumerate() {
            seen[b][v as usize] = true;
        }
        *payloads.entry(data).or_default() += 1;
    }
    let byte_ranges = seen
        .iter()
        .map(|s| {
            let min = s.iter().position(|&x| x)?;
            let max = s.iter().rposition(|&x| x)?;
            Some(ByteRange { min: min as u8, max: max as u8, distinct: s.iter().filter(|&&x| x).count() as u16 })
        })
        .collect();
    let mut top: Vec<(Vec<u8>, u64)> = payloads.into_iter().map(|(p, c)| (p.to_vec(), c)).collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(TOP_PAYLOADS);

    let mut hist = PeriodHistogram::default();
    if let (Some(&min), Some(&max)) = (periods.iter().min(), periods.iter().max()) {
        hist.min_us = min;
        hist.max_us = max;
        let bins = if min == max { 1 } else { PERIOD_BINS };
        hist.bins = vec![0; bins];
        let span = (max - min) as f64;
        for p in periods {
            let bin = if span == 0.0 { 0 } else { (((p - min) as f64 / span) * bins as f64) as usize };
            hist.bins[bin.min(bins - 1)] += 1;
        }
    }
    Some(MessageDetail {
        count: stats.count,
        max_len: stats.max_len,
        flips: stats.bit_flip_counts.clone(),
        byte_ranges,
        top_payloads: top,
        periods: hist,
    })
}

/// What a time series is drawn from.
#[derive(Clone, Debug)]
pub enum SeriesSource<'a> {
    Byte(usize),
    Signal(&'a SignalAnnotation),
}

/// A value over time, resampled to a fixed number of columns.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Series {
    /// One value per column; `None` before the first frame.
    pub values: Vec<Option<f64>>,
    pub min: f64,
    pub max: f64,
}

/// Sample a byte or signal of `key` over the capture's duration into
/// `width` columns (each column holds the last value seen in its slot,
/// carried forward through empty slots). `min` and `max` describe the
/// sampled values.
///
/// The cost depends on `width`, not on the number of frames: the frames of
/// each column are located by binary search, so this is cheap enough to
/// call on every redraw of a message with millions of frames.
pub fn series(capture: &Capture, key: MessageKey, source: &SeriesSource, width: usize) -> Series {
    let mut out = Series { values: vec![None; width], min: f64::INFINITY, max: f64::NEG_INFINITY };
    let Some(indices) = capture.index(key) else { return Series { min: 0.0, max: 0.0, ..out } };
    if width == 0 {
        return Series { min: 0.0, max: 0.0, ..out };
    }
    let span = capture.duration_us.max(1) as f64;
    let column = |i: u32| (((capture.frames[i as usize].ts_us as f64 / span) * width as f64) as usize).min(width - 1);
    let value = |i: u32| {
        let f = &capture.frames[i as usize];
        if f.kind != FrameKind::Data {
            return None;
        }
        let data = capture.data(f);
        match source {
            SeriesSource::Byte(b) => data.get(*b).map(|v| *v as f64),
            SeriesSource::Signal(sig) => signal::decode(data, sig).map(|d| d.value),
        }
    };
    let mut rest = indices;
    for col in 0..width {
        // Frames are in time order, so each column owns a contiguous run.
        let n = rest.partition_point(|&i| column(i) <= col);
        let (mine, later) = rest.split_at(n);
        rest = later;
        // The last frame of the run that carries the value (short or remote frames do not).
        if let Some(v) = mine.iter().rev().find_map(|&i| value(i)) {
            out.values[col] = Some(v);
            out.min = out.min.min(v);
            out.max = out.max.max(v);
        }
    }
    let mut last = None;
    for v in &mut out.values {
        match v {
            Some(x) => last = Some(*x),
            None => *v = last,
        }
    }
    if !out.min.is_finite() {
        out.min = 0.0;
        out.max = 0.0;
    }
    out
}

/// A quick-assist proposal for annotating a message.
#[derive(Clone, Debug, PartialEq)]
pub enum Suggestion {
    /// Bits that increment by one (mod 2^length) from frame to frame.
    Counter { start_bit: u16, length: u16 },
    /// A trailing byte that changes whenever the rest of the payload does.
    Checksum { byte: u8 },
    /// A run of bytes that never change.
    Constant { first: u8, last: u8, values: Vec<u8> },
    /// Bits that toggle in this capture but are constant in the reference
    /// capture (or the other way round).
    Differs { bits: BitMask },
}

impl Suggestion {
    /// One-line description for the suggestion list.
    pub fn describe(&self) -> String {
        match self {
            Suggestion::Counter { start_bit, length } => {
                format!("{length}-bit counter at byte {} bit {}", start_bit / 8, start_bit % 8)
            }
            Suggestion::Checksum { byte } => format!("byte {byte} looks like a checksum"),
            Suggestion::Constant { first, last, values } => {
                let hex: Vec<String> = values.iter().map(|v| format!("{v:02X}")).collect();
                if first == last {
                    format!("byte {first} is constant 0x{}", hex[0])
                } else {
                    format!("bytes {first}-{last} are constant {}", hex.join(" "))
                }
            }
            Suggestion::Differs { bits } => {
                let list: Vec<String> = runs(bits).iter().map(|s| s.describe()).collect();
                format!("activity differs from reference: {}", list.join(", "))
            }
        }
    }

    /// The payload bits the suggestion is about.
    pub fn span(&self) -> BitSpan {
        match self {
            Suggestion::Counter { start_bit, length } => BitSpan { start_bit: *start_bit, length: *length },
            Suggestion::Checksum { byte } => BitSpan::byte(*byte),
            Suggestion::Constant { first, last, .. } => BitSpan::bytes(*first, *last),
            Suggestion::Differs { bits } => runs(bits).first().copied().unwrap_or(BitSpan::byte(0)),
        }
    }

    /// Apply the suggestion to an annotation. Returns false when there is
    /// nothing to write (`Differs` only points at bits for the user to select).
    pub fn apply(&self, m: &mut MessageAnnotation) -> bool {
        match self {
            Suggestion::Counter { start_bit, length } => {
                let name = m.unique_signal_name("Counter");
                let mut sig = SignalAnnotation::new(name, *start_bit, *length, ByteOrder::Intel);
                sig.confidence = Confidence::Guess;
                sig.description = Some("Rolling counter (detected automatically)".into());
                m.signals.push(sig);
                true
            }
            Suggestion::Checksum { byte } => {
                let name = m.unique_signal_name("Checksum");
                let mut sig = SignalAnnotation::new(name, *byte as u16 * 8, 8, ByteOrder::Intel);
                sig.confidence = Confidence::Guess;
                sig.description = Some("Checksum candidate (detected automatically)".into());
                m.signals.push(sig);
                true
            }
            Suggestion::Constant { first, last, values } => {
                let hex: Vec<String> = values.iter().map(|v| format!("{v:02X}")).collect();
                let text = if first == last {
                    format!("constant 0x{}", hex[0])
                } else {
                    format!("constant {}", hex.join(" "))
                };
                m.byte_notes.insert(BitSpan::bytes(*first, *last), text);
                true
            }
            Suggestion::Differs { .. } => false,
        }
    }
}

/// Contiguous runs of set bits as spans, in ascending order.
pub fn runs(bits: &BitMask) -> Vec<BitSpan> {
    let mut out: Vec<BitSpan> = Vec::new();
    for b in bits.iter() {
        match out.last_mut() {
            Some(span) if span.end_bit() as usize == b => span.length += 1,
            _ => out.push(BitSpan { start_bit: b as u16, length: 1 }),
        }
    }
    out
}

/// Bits that toggle in exactly one of two captures.
pub fn differing_bits(a: &MessageStats, b: &MessageStats) -> BitMask {
    a.changing_bits.difference(&b.changing_bits).union(&b.changing_bits.difference(&a.changing_bits))
}

/// Frames examined by the heuristics.
const SAMPLE: usize = 4096;
/// Minimum transitions before a pattern is believed.
const MIN_TRANSITIONS: usize = 8;

/// Look for counters, checksum candidates and constant bytes in `key`.
/// `covered` holds bits already described by signals or notes; nothing is
/// suggested for them.
pub fn suggest(capture: &Capture, key: MessageKey, covered: &BitMask) -> Vec<Suggestion> {
    let (Some(indices), Some(stats)) = (capture.index(key), capture.stats(key)) else { return Vec::new() };
    let len = stats.max_len as usize;
    let payloads: Vec<&[u8]> = indices
        .iter()
        .map(|&i| &capture.frames[i as usize])
        .filter(|f| f.kind == FrameKind::Data && f.len as usize == len)
        .take(SAMPLE)
        .map(|f| capture.data(f))
        .collect();
    let mut out = Vec::new();
    if len == 0 || payloads.len() < 2 {
        return out;
    }
    let transitions = payloads.len() - 1;
    let free = |start: usize, length: usize| (start..start + length).all(|b| !covered.get(b));

    // Counters: a whole byte, or either nibble.
    let mut counter_bits = BitMask::EMPTY;
    if transitions >= MIN_TRANSITIONS {
        for byte in 0..len {
            let nib = |p: &[u8], shift: u8| p[byte] >> shift & 0x0F;
            let count = |pred: &dyn Fn(&[u8], &[u8]) -> bool| payloads.windows(2).filter(|w| pred(w[0], w[1])).count();
            let mostly = |n: usize, of: usize| n * 10 >= of * 9;
            let low_inc = count(&|a, b| nib(b, 0) == (nib(a, 0) + 1) & 0x0F);
            let high_inc = count(&|a, b| nib(b, 4) == (nib(a, 4) + 1) & 0x0F);
            let byte_inc = count(&|a, b| b[byte] == a[byte].wrapping_add(1));
            // A byte counter must carry into the high nibble when the low one wraps;
            // otherwise it is only a nibble counter next to unrelated bits.
            let wraps = count(&|a, b| nib(a, 0) == 0x0F && nib(b, 0) == 0);
            let carries = count(&|a, b| nib(a, 0) == 0x0F && nib(b, 0) == 0 && nib(b, 4) == (nib(a, 4) + 1) & 0x0F);
            let found = if mostly(byte_inc, transitions) && wraps > 0 && mostly(carries, wraps) {
                Some((0u8, 8u8))
            } else if mostly(low_inc, transitions) {
                Some((0, 4))
            } else if mostly(high_inc, transitions) {
                Some((4, 4))
            } else {
                None
            };
            if let Some((shift, bits)) = found {
                let start = byte * 8 + shift as usize;
                for b in start..start + bits as usize {
                    counter_bits.set(b);
                }
                if free(start, bits as usize) {
                    out.push(Suggestion::Counter { start_bit: start as u16, length: bits as u16 });
                }
            }
        }
    }

    // Checksum: the last byte changes (with well-mixed bits) whenever the rest changes.
    if len >= 2 && free((len - 1) * 8, 8) && counter_bits.byte(len - 1) == 0 {
        let last = len - 1;
        let mut rest_changed = 0usize;
        let mut both_changed = 0usize;
        let mut bit_flips = [0usize; 8];
        let mut values = [false; 256];
        for w in payloads.windows(2) {
            values[w[1][last] as usize] = true;
            if w[0][..last] != w[1][..last] {
                rest_changed += 1;
                let x = w[0][last] ^ w[1][last];
                if x != 0 {
                    both_changed += 1;
                    for (bit, n) in bit_flips.iter_mut().enumerate() {
                        *n += (x >> bit & 1) as usize;
                    }
                }
            }
        }
        let distinct = values.iter().filter(|&&v| v).count();
        if rest_changed >= MIN_TRANSITIONS
            && both_changed * 10 >= rest_changed * 9
            && distinct >= 16.min(rest_changed / 2)
            && bit_flips.iter().all(|&n| n * 5 >= rest_changed)
        {
            out.push(Suggestion::Checksum { byte: last as u8 });
        }
    }

    // Constant bytes, grouped into runs.
    let mut byte = 0;
    while byte < len {
        if stats.changing_bits.byte(byte) != 0 || !free(byte * 8, 8) {
            byte += 1;
            continue;
        }
        let first = byte;
        while byte < len && stats.changing_bits.byte(byte) == 0 && free(byte * 8, 8) {
            byte += 1;
        }
        out.push(Suggestion::Constant {
            first: first as u8,
            last: (byte - 1) as u8,
            values: payloads[0][first..byte].to_vec(),
        });
    }
    out
}

/// Bits of an annotation that are already described by signals or notes.
pub fn covered_bits(m: Option<&MessageAnnotation>) -> BitMask {
    let mut mask = BitMask::EMPTY;
    let Some(m) = m else { return mask };
    for s in &m.signals {
        if let Some(sm) = signal::signal_mask(s.start_bit, s.length, s.byte_order) {
            mask = mask.union(&sm);
        }
    }
    for span in m.byte_notes.keys() {
        for b in span.start_bit..span.end_bit() {
            mask.set(b as usize);
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureBuilder, CaptureId};

    const K: MessageKey = MessageKey::standard(0x100);

    fn checksum(data: &[u8]) -> u8 {
        // CRC-8 (poly 0x1D): well-mixed, like real automotive checksums.
        let mut crc = 0xFFu8;
        for &b in data {
            crc ^= b;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x1D } else { crc << 1 };
            }
        }
        !crc
    }

    /// byte 0: sensor value, byte 1: constant, byte 2: flags | low-nibble counter,
    /// byte 3: byte counter, bytes 4-5: constant, byte 6: slowly changing, byte 7: checksum.
    fn rich_capture() -> Capture {
        let mut b = CaptureBuilder::new();
        for i in 0..200u64 {
            let mut d = [0u8; 8];
            d[0] = ((i * 37) % 251) as u8;
            d[1] = 0x7F;
            d[2] = 0xA0 | (i % 16) as u8;
            d[3] = (i % 256) as u8;
            d[4] = 0x00;
            d[5] = 0xFF;
            d[6] = (i / 50) as u8;
            d[7] = checksum(&d[..7]);
            b.data(i * 10_000, K, &d);
        }
        b.build(CaptureId(0), "rich")
    }

    #[test]
    fn detail_byte_ranges_payloads_and_periods() {
        let mut b = CaptureBuilder::new();
        let payloads: [&[u8]; 6] = [&[1, 10], &[2, 10], &[1, 10], &[3, 10], &[1, 10], &[2, 10]];
        let times = [0u64, 10, 20, 30, 40, 100];
        for (t, p) in times.iter().zip(payloads) {
            b.data(t * 1000, K, p);
        }
        b.remote(105_000, K, 2);
        let cap = b.build(CaptureId(0), "d");
        let d = message_detail(&cap, K).unwrap();
        assert_eq!(d.count, 7);
        assert_eq!(d.max_len, 2);
        assert_eq!(d.byte_ranges[0], Some(ByteRange { min: 1, max: 3, distinct: 3 }));
        assert_eq!(d.byte_ranges[1], Some(ByteRange { min: 10, max: 10, distinct: 1 }));
        assert_eq!(d.top_payloads, vec![(vec![1, 10], 3), (vec![2, 10], 2), (vec![3, 10], 1)]);
        assert_eq!(d.periods.min_us, 5_000);
        assert_eq!(d.periods.max_us, 60_000);
        assert_eq!(d.periods.bins.len(), PERIOD_BINS);
        assert_eq!(d.periods.bins.iter().sum::<u64>(), 6);
        assert_eq!(d.periods.bins[0], 1); // the 5 ms gap to the remote frame
        assert_eq!(*d.periods.bins.last().unwrap(), 1); // the 60 ms gap
        assert_eq!(d.flips.len(), 16);
        assert!(message_detail(&cap, MessageKey::standard(0x999)).is_none());
    }

    #[test]
    fn detail_with_uniform_period_has_one_bin() {
        let mut b = CaptureBuilder::new();
        for i in 0..5 {
            b.data(i * 1000, K, &[0]);
        }
        let cap = b.build(CaptureId(0), "u");
        let d = message_detail(&cap, K).unwrap();
        assert_eq!(d.periods.bins, vec![4]);
        assert_eq!(d.top_payloads.len(), 1);
    }

    #[test]
    fn series_resamples_and_carries_forward() {
        let mut b = CaptureBuilder::new();
        b.data(0, MessageKey::standard(0x1), &[0]); // capture starts before K appears
        b.data(250_000, K, &[10, 0]);
        b.data(500_000, K, &[20, 1]);
        b.data(1_000_000, K, &[30, 2]);
        let cap = b.build(CaptureId(0), "s");
        let s = series(&cap, K, &SeriesSource::Byte(0), 4);
        assert_eq!(s.values, vec![None, Some(10.0), Some(20.0), Some(30.0)]);
        assert_eq!((s.min, s.max), (10.0, 30.0));
        let mut sig = SignalAnnotation::new("S", 0, 16, ByteOrder::Intel);
        sig.factor = 0.5;
        let s = series(&cap, K, &SeriesSource::Signal(&sig), 8);
        assert_eq!(s.values[2], Some(5.0));
        assert_eq!(s.values[3], Some(5.0)); // carried forward
        assert_eq!(s.values[7], Some((30.0 + 512.0) * 0.5));
        // Missing key or byte: empty series.
        let none = series(&cap, MessageKey::standard(0x999), &SeriesSource::Byte(0), 4);
        assert_eq!(none.values, vec![None; 4]);
        assert_eq!((none.min, none.max), (0.0, 0.0));
        assert!(series(&cap, K, &SeriesSource::Byte(5), 4).values.iter().all(|v| v.is_none()));
        assert!(series(&cap, K, &SeriesSource::Byte(0), 0).values.is_empty());
    }

    /// The obvious implementation: visit every frame of the message.
    fn series_by_scanning(cap: &Capture, key: MessageKey, byte: usize, width: usize) -> Vec<Option<f64>> {
        let mut values = vec![None; width];
        let span = cap.duration_us.max(1) as f64;
        for &i in cap.index(key).unwrap_or(&[]) {
            let f = &cap.frames[i as usize];
            if f.kind != FrameKind::Data {
                continue;
            }
            let Some(v) = cap.data(f).get(byte) else { continue };
            let col = ((f.ts_us as f64 / span) * width as f64) as usize;
            values[col.min(width - 1)] = Some(*v as f64);
        }
        let mut last = None;
        for v in &mut values {
            match v {
                Some(x) => last = Some(*x),
                None => *v = last,
            }
        }
        values
    }

    proptest::proptest! {
        /// Locating columns by binary search gives the same picture as a full scan,
        /// including for remote frames, short frames and frames with equal timestamps.
        #[test]
        fn series_matches_a_full_scan(
            frames in proptest::collection::vec((0u64..2_000, 0u8..4, proptest::collection::vec(proptest::prelude::any::<u8>(), 0..4)), 0..120),
            width in 1usize..40,
            byte in 0usize..3,
        ) {
            let mut b = CaptureBuilder::new();
            let mut ts = 0;
            for (gap, kind, data) in &frames {
                ts += gap;
                match kind {
                    0 => b.remote(ts, K, data.len() as u8),
                    1 => b.data(ts, MessageKey::standard(0x700), data),
                    _ => b.data(ts, K, data),
                };
            }
            let cap = b.build(CaptureId(0), "p");
            let s = series(&cap, K, &SeriesSource::Byte(byte), width);
            proptest::prop_assert_eq!(&s.values, &series_by_scanning(&cap, K, byte, width));
            let shown: Vec<f64> = s.values.iter().flatten().copied().collect();
            if shown.is_empty() {
                proptest::prop_assert_eq!((s.min, s.max), (0.0, 0.0));
            } else {
                proptest::prop_assert_eq!(s.min, shown.iter().copied().fold(f64::INFINITY, f64::min));
                proptest::prop_assert_eq!(s.max, shown.iter().copied().fold(f64::NEG_INFINITY, f64::max));
            }
        }
    }

    #[test]
    fn heuristics_find_counters_checksum_and_constants() {
        let cap = rich_capture();
        let s = suggest(&cap, K, &BitMask::EMPTY);
        assert!(s.contains(&Suggestion::Counter { start_bit: 16, length: 4 }), "{s:?}");
        assert!(s.contains(&Suggestion::Counter { start_bit: 24, length: 8 }), "{s:?}");
        assert!(s.contains(&Suggestion::Checksum { byte: 7 }), "{s:?}");
        assert!(s.contains(&Suggestion::Constant { first: 1, last: 1, values: vec![0x7F] }), "{s:?}");
        assert!(s.contains(&Suggestion::Constant { first: 4, last: 5, values: vec![0x00, 0xFF] }), "{s:?}");
        // The noisy sensor byte and the slow byte are not flagged as anything.
        assert_eq!(s.len(), 5, "{s:?}");
        assert_eq!(s[0].describe(), "4-bit counter at byte 2 bit 0");
        assert_eq!(
            Suggestion::Constant { first: 4, last: 5, values: vec![0, 0xFF] }.describe(),
            "bytes 4-5 are constant 00 FF"
        );
        assert_eq!(Suggestion::Checksum { byte: 7 }.span(), BitSpan::byte(7));
    }

    #[test]
    fn heuristics_skip_covered_bits_and_static_messages() {
        let cap = rich_capture();
        let mut ann = MessageAnnotation::default();
        ann.signals.push(SignalAnnotation::new("Ctr", 24, 8, ByteOrder::Intel));
        ann.byte_notes.insert(BitSpan::byte(1), "known".into());
        let covered = covered_bits(Some(&ann));
        assert_eq!(covered.count(), 16);
        let s = suggest(&cap, K, &covered);
        assert!(!s.contains(&Suggestion::Counter { start_bit: 24, length: 8 }));
        assert!(!s.iter().any(|x| matches!(x, Suggestion::Constant { first: 1, .. })));
        assert!(s.contains(&Suggestion::Counter { start_bit: 16, length: 4 }));

        // A fully static message: one constant run, no counters or checksum.
        let mut b = CaptureBuilder::new();
        for i in 0..50 {
            b.data(i * 1000, K, &[1, 2, 3, 4]);
        }
        let cap = b.build(CaptureId(0), "static");
        assert_eq!(
            suggest(&cap, K, &BitMask::EMPTY),
            vec![Suggestion::Constant { first: 0, last: 3, values: vec![1, 2, 3, 4] }]
        );
        // Too few frames: nothing.
        let mut b = CaptureBuilder::new();
        b.data(0, K, &[1]);
        assert!(suggest(&b.build(CaptureId(0), "one"), K, &BitMask::EMPTY).is_empty());
        assert!(suggest(&cap, MessageKey::standard(0x999), &BitMask::EMPTY).is_empty());
    }

    #[test]
    fn applying_suggestions() {
        let mut m = MessageAnnotation::default();
        assert!(Suggestion::Counter { start_bit: 16, length: 4 }.apply(&mut m));
        assert!(Suggestion::Counter { start_bit: 24, length: 8 }.apply(&mut m));
        assert!(Suggestion::Checksum { byte: 7 }.apply(&mut m));
        assert!(Suggestion::Constant { first: 4, last: 5, values: vec![0, 0xFF] }.apply(&mut m));
        assert!(Suggestion::Constant { first: 1, last: 1, values: vec![0x7F] }.apply(&mut m));
        assert!(!Suggestion::Differs { bits: BitMask::from_bits([3]) }.apply(&mut m));
        let names: Vec<&str> = m.signals.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["Counter", "Counter_2", "Checksum"]);
        assert!(m.signals.iter().all(|s| s.confidence == Confidence::Guess));
        assert_eq!((m.signals[2].start_bit, m.signals[2].length), (56, 8));
        assert_eq!(m.byte_notes[&BitSpan::bytes(4, 5)], "constant 00 FF");
        assert_eq!(m.byte_notes[&BitSpan::byte(1)], "constant 0x7F");
    }

    #[test]
    fn differing_bits_and_runs() {
        let a = MessageStats { changing_bits: BitMask::from_bits([0, 1, 2, 8, 20]), ..Default::default() };
        let b = MessageStats { changing_bits: BitMask::from_bits([1, 2, 3, 20, 21]), ..Default::default() };
        let d = differing_bits(&a, &b);
        assert_eq!(d.iter().collect::<Vec<_>>(), vec![0, 3, 8, 21]);
        assert_eq!(
            runs(&BitMask::from_bits([0, 1, 2, 8, 9, 20])),
            vec![
                BitSpan { start_bit: 0, length: 3 },
                BitSpan { start_bit: 8, length: 2 },
                BitSpan { start_bit: 20, length: 1 }
            ]
        );
        let s = Suggestion::Differs { bits: BitMask::from_bits([8, 9, 10, 11, 12, 13, 14, 15, 20]) };
        assert_eq!(s.describe(), "activity differs from reference: byte 1, bit 20");
        assert_eq!(s.span(), BitSpan::byte(1));
        assert!(runs(&BitMask::EMPTY).is_empty());
    }
}
