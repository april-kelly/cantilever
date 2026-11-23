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

/// What a value did during one column of a plot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub first: f64,
    pub last: f64,
    pub min: f64,
    pub max: f64,
}

impl Span {
    fn new(v: f64) -> Span {
        Span { first: v, last: v, min: v, max: v }
    }

    fn add(&mut self, v: f64) {
        self.last = v;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }
}

/// A value carried by a message over a stretch of time, reduced to plot columns.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Trace {
    /// Per column what the value did there; `None` where no frame carried it
    /// (it then still stands at what the last frame before said).
    pub columns: Vec<Option<Span>>,
    /// The value in force when the window opens.
    pub before: Option<f64>,
    /// Extremes of `columns` and `before`; both 0 when there is no value at all.
    pub min: f64,
    pub max: f64,
    /// Frames of the message inside the window.
    pub frames: usize,
    /// Values that are not finite numbers (NaN and infinities of float signals); they are left out.
    pub non_finite: u64,
    /// Only some of the frames of each column were looked at.
    pub sampled: bool,
}

/// The frames of `key` with `window.0 <= ts <= window.1`, and those before.
fn frames_in(capture: &Capture, key: MessageKey, window: (u64, u64)) -> (&[u32], &[u32]) {
    let indices = capture.index(key).unwrap_or(&[]);
    let ts = |i: &u32| capture.frames[*i as usize].ts_us;
    let lo = indices.partition_point(|i| ts(i) < window.0);
    let hi = indices.partition_point(|i| ts(i) <= window.1);
    (&indices[..lo], &indices[lo..hi.max(lo)])
}

/// How far back from a window the value in force at its start is looked for.
const LOOK_BACK: usize = 64;

/// Reduce what each of `values` reads from the payloads of `key` to
/// `columns` plot columns spanning `window` (capture-local microseconds,
/// both ends included). The result has one trace per value, in order.
///
/// Every frame is read once for all the values, which is what makes a graph
/// of many signals cost little more than a graph of one. Up to `budget`
/// frames are read. A window holding more is sampled: of each column only
/// evenly spaced frames, among them its first and its last. The picture
/// then costs the same however long the capture is, at the price of
/// extremes that fall between the samples.
pub fn traces<F: Fn(&[u8]) -> Option<f64>>(
    capture: &Capture,
    key: MessageKey,
    window: (u64, u64),
    columns: usize,
    budget: usize,
    values: &[F],
) -> Vec<Trace> {
    let (earlier, frames) = frames_in(capture, key, window);
    let blank = Trace { columns: vec![None; columns], frames: frames.len(), ..Default::default() };
    let mut out = vec![blank; values.len()];
    let payload = |i: u32| -> Option<&[u8]> {
        let f = &capture.frames[i as usize];
        (f.kind == FrameKind::Data).then(|| capture.data(f))
    };
    // What each value was when the window opens.
    for &i in earlier.iter().rev().take(LOOK_BACK) {
        if out.iter().all(|t| t.before.is_some()) {
            break;
        }
        let Some(data) = payload(i) else { continue };
        for (trace, value) in out.iter_mut().zip(values).filter(|(t, _)| t.before.is_none()) {
            trace.before = value(data).filter(|v| v.is_finite());
        }
    }
    if columns == 0 {
        return out;
    }
    let span = window.1.saturating_sub(window.0).max(1) as f64;
    let column = |i: u32| {
        let t = capture.frames[i as usize].ts_us.saturating_sub(window.0) as f64;
        ((t / span * columns as f64) as usize).min(columns - 1)
    };
    let add = |col: usize, i: u32, out: &mut [Trace]| {
        let Some(data) = payload(i) else { return };
        for (trace, value) in out.iter_mut().zip(values) {
            match value(data) {
                Some(v) if v.is_finite() => match &mut trace.columns[col] {
                    Some(s) => s.add(v),
                    slot => *slot = Some(Span::new(v)),
                },
                Some(_) => trace.non_finite += 1,
                None => {}
            }
        }
    };
    if frames.len() <= budget {
        for &i in frames {
            add(column(i), i, &mut out);
        }
    } else {
        let per_column = (budget / columns).max(2);
        let mut rest = frames;
        for col in 0..columns {
            // Frames are in time order, so each column owns a contiguous run.
            let n = rest.partition_point(|&i| column(i) <= col);
            let (mine, later) = rest.split_at(n);
            rest = later;
            if mine.len() <= per_column {
                for &i in mine {
                    add(col, i, &mut out);
                }
            } else {
                for k in 0..per_column {
                    add(col, mine[k * (mine.len() - 1) / (per_column - 1)], &mut out);
                }
            }
        }
    }
    for trace in &mut out {
        trace.sampled = frames.len() > budget;
        let seen = trace.columns.iter().flatten().flat_map(|s| [s.min, s.max]).chain(trace.before);
        let (min, max) = seen.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        if min.is_finite() {
            (trace.min, trace.max) = (min, max);
        }
    }
    out
}

/// [`traces`] for a single value.
pub fn trace(
    capture: &Capture,
    key: MessageKey,
    window: (u64, u64),
    columns: usize,
    budget: usize,
    value: impl Fn(&[u8]) -> Option<f64>,
) -> Trace {
    traces(capture, key, window, columns, budget, &[value]).pop().unwrap_or_default()
}

/// How often each value of a message occurred.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Histogram {
    /// Lowest and highest value counted.
    pub min: f64,
    pub max: f64,
    /// Counts per bin. The bins split `min..=max` evenly; there are none when nothing was counted.
    pub bins: Vec<u64>,
    /// Every bin stands for exactly one whole number.
    pub discrete: bool,
    /// Values counted.
    pub total: u64,
    pub non_finite: u64,
    /// Only every n-th frame was counted.
    pub sampled: bool,
}

impl Histogram {
    /// The bin a value falls into.
    pub fn bin_of(&self, v: f64) -> Option<usize> {
        if self.bins.is_empty() || !(self.min..=self.max).contains(&v) {
            return None;
        }
        let n = self.bins.len();
        let bin = if self.discrete {
            (v - self.min).round() as usize
        } else if self.max > self.min {
            ((v - self.min) / (self.max - self.min) * n as f64) as usize
        } else {
            0
        };
        Some(bin.min(n - 1))
    }

    /// Lowest value of bin `i` (the one value of a discrete bin).
    pub fn bin_start(&self, i: usize) -> f64 {
        if self.discrete || self.bins.len() <= 1 {
            self.min + i as f64
        } else {
            self.min + (self.max - self.min) * i as f64 / self.bins.len() as f64
        }
    }
}

/// Count what each of `values` reads from the payloads of `key` within
/// `window` into at most `max_bins` bins; one histogram per value, in order.
/// Whole numbers that span no more than `max_bins` get a bin each. Every
/// frame is read once for all the values, and at most about `budget` frames
/// are read (every n-th of more).
pub fn histograms<F: Fn(&[u8]) -> Option<f64>>(
    capture: &Capture,
    key: MessageKey,
    window: (u64, u64),
    max_bins: usize,
    budget: usize,
    values: &[F],
) -> Vec<Histogram> {
    let (_, frames) = frames_in(capture, key, window);
    let stride = frames.len().div_ceil(budget.max(1)).max(1);
    let mut out = vec![Histogram { sampled: stride > 1, ..Default::default() }; values.len()];
    let mut seen: Vec<Vec<f64>> = vec![Vec::with_capacity(frames.len() / stride + 1); values.len()];
    for &i in frames.iter().step_by(stride) {
        let f = &capture.frames[i as usize];
        if f.kind != FrameKind::Data {
            continue;
        }
        let data = capture.data(f);
        for ((hist, seen), value) in out.iter_mut().zip(&mut seen).zip(values) {
            match value(data) {
                Some(v) if v.is_finite() => seen.push(v),
                Some(_) => hist.non_finite += 1,
                None => {}
            }
        }
    }
    for (hist, seen) in out.iter_mut().zip(seen) {
        if seen.is_empty() || max_bins == 0 {
            continue;
        }
        hist.total = seen.len() as u64;
        (hist.min, hist.max) =
            seen.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        let width = hist.max - hist.min;
        hist.discrete = width < max_bins as f64 && seen.iter().all(|v| v.fract() == 0.0);
        let bins = if hist.discrete { width as usize + 1 } else { max_bins };
        hist.bins = vec![0; if width == 0.0 { 1 } else { bins }];
        for v in seen {
            if let Some(bin) = hist.bin_of(v) {
                hist.bins[bin] += 1;
            }
        }
    }
    out
}

/// [`histograms`] for a single value.
pub fn histogram(
    capture: &Capture,
    key: MessageKey,
    window: (u64, u64),
    max_bins: usize,
    budget: usize,
    value: impl Fn(&[u8]) -> Option<f64>,
) -> Histogram {
    histograms(capture, key, window, max_bins, budget, &[value]).pop().unwrap_or_default()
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

    fn byte0(data: &[u8]) -> Option<f64> {
        data.first().map(|v| *v as f64)
    }

    fn span(first: f64, last: f64, min: f64, max: f64) -> Option<Span> {
        Some(Span { first, last, min, max })
    }

    #[test]
    fn trace_reduces_to_columns() {
        let mut b = CaptureBuilder::new();
        b.data(0, K, &[10]);
        b.data(100_000, K, &[40]);
        b.data(200_000, K, &[5]);
        b.data(240_000, K, &[20]);
        b.remote(260_000, K, 1);
        b.data(300_000, MessageKey::standard(0x700), &[99]);
        b.data(500_000, K, &[30]);
        b.data(1_000_000, K, &[7]);
        let cap = b.build(CaptureId(0), "t");
        let t = trace(&cap, K, (0, 1_000_000), 4, 1000, byte0);
        assert_eq!(
            t.columns,
            vec![span(10.0, 20.0, 5.0, 40.0), None, span(30.0, 30.0, 30.0, 30.0), span(7.0, 7.0, 7.0, 7.0)]
        );
        assert_eq!((t.min, t.max, t.before), (5.0, 40.0, None));
        assert_eq!((t.frames, t.non_finite, t.sampled), (7, 0, false), "the remote frame is a frame of the message");

        // A window that opens later knows what the value was when it opened.
        let t = trace(&cap, K, (250_000, 750_000), 2, 1000, byte0);
        assert_eq!(t.columns, vec![None, span(30.0, 30.0, 30.0, 30.0)]);
        assert_eq!(t.before, Some(20.0));
        assert_eq!((t.min, t.max, t.frames), (20.0, 30.0, 2));
        // The window includes both of its ends.
        let t = trace(&cap, K, (100_000, 200_000), 1, 1000, byte0);
        assert_eq!(t.columns, vec![span(40.0, 5.0, 5.0, 40.0)]);
        assert_eq!(t.before, Some(10.0));

        // Values that are not numbers are counted, not plotted.
        let odd = |d: &[u8]| {
            Some(if d[0] == 40 {
                f64::NAN
            } else if d[0] == 5 {
                f64::INFINITY
            } else {
                d[0] as f64
            })
        };
        let t = trace(&cap, K, (0, 1_000_000), 1, 1000, odd);
        assert_eq!(t.columns, vec![span(10.0, 7.0, 7.0, 30.0)]);
        assert_eq!(t.non_finite, 2);
        // Nothing to show: no frames, no columns, no such message, a payload too short.
        assert_eq!(trace(&cap, K, (2_000_000, 3_000_000), 3, 1000, byte0).columns, vec![None; 3]);
        assert_eq!(trace(&cap, K, (2_000_000, 3_000_000), 3, 1000, byte0).before, Some(7.0));
        assert!(trace(&cap, K, (0, 1_000_000), 0, 1000, byte0).columns.is_empty());
        let none = trace(&cap, MessageKey::standard(0x999), (0, 1_000_000), 2, 1000, byte0);
        assert_eq!((none.columns, none.frames, none.min, none.max), (vec![None; 2], 0, 0.0, 0.0));
        assert_eq!(trace(&cap, K, (0, 1_000_000), 2, 1000, |d| d.get(4).map(|v| *v as f64)).columns, vec![None; 2]);
    }

    #[test]
    fn trace_samples_what_exceeds_the_budget() {
        let mut b = CaptureBuilder::new();
        // Column 0: 1 100 2 3 5 - the spike lies between the samples.
        for (i, v) in [1u8, 100, 2, 3, 5].into_iter().enumerate() {
            b.data(i as u64 * 10, K, &[v]);
        }
        b.data(900, K, &[8]);
        b.data(1000, K, &[9]);
        let cap = b.build(CaptureId(0), "s");
        let exact = trace(&cap, K, (0, 1000), 2, 7, byte0);
        assert!(!exact.sampled);
        assert_eq!(exact.columns, vec![span(1.0, 5.0, 1.0, 100.0), span(8.0, 9.0, 8.0, 9.0)]);
        let sampled = trace(&cap, K, (0, 1000), 2, 6, byte0);
        assert!(sampled.sampled);
        // First and last of the column are exact; the rest is thinned out.
        assert_eq!(sampled.columns, vec![span(1.0, 5.0, 1.0, 5.0), span(8.0, 9.0, 8.0, 9.0)]);
        assert_eq!(sampled.frames, 7);
    }

    proptest::proptest! {
        /// With room for every frame the reduction is what a plain scan gives; with less,
        /// each column still starts and ends right and never invents an extreme.
        #[test]
        fn trace_matches_a_full_scan(
            frames in proptest::collection::vec((0u64..50, proptest::prelude::any::<u8>()), 0..200),
            columns in 1usize..24,
            start in 0u64..400,
            len in 1u64..3000,
            budget in 1usize..80,
        ) {
            let mut b = CaptureBuilder::new();
            let mut ts = 0;
            for (gap, v) in &frames {
                ts += gap;
                b.data(ts, K, &[*v]);
            }
            let cap = b.build(CaptureId(0), "p");
            let window = (start, start + len);
            let mut want: Vec<Option<Span>> = vec![None; columns];
            let mut before = None;
            for &i in cap.index(K).unwrap_or(&[]) {
                let f = &cap.frames[i as usize];
                let v = cap.data(f)[0] as f64;
                if f.ts_us < window.0 {
                    before = Some(v);
                } else if f.ts_us <= window.1 {
                    let col = (((f.ts_us - window.0) as f64 / len as f64 * columns as f64) as usize).min(columns - 1);
                    match &mut want[col] {
                        Some(s) => s.add(v),
                        slot => *slot = Some(Span::new(v)),
                    }
                }
            }
            let exact = trace(&cap, K, window, columns, usize::MAX, byte0);
            proptest::prop_assert_eq!(&exact.columns, &want);
            proptest::prop_assert_eq!(exact.before, before);
            proptest::prop_assert!(!exact.sampled);
            let thin = trace(&cap, K, window, columns, budget, byte0);
            proptest::prop_assert_eq!(thin.frames, exact.frames);
            for (got, want) in thin.columns.iter().zip(&want) {
                match (got, want) {
                    (Some(g), Some(w)) => {
                        proptest::prop_assert_eq!((g.first, g.last), (w.first, w.last));
                        proptest::prop_assert!(g.min >= w.min && g.max <= w.max);
                    }
                    (None, None) => {}
                    other => proptest::prop_assert!(false, "{:?}", other),
                }
            }
            proptest::prop_assert!(thin.min >= exact.min && thin.max <= exact.max);
        }
    }

    #[test]
    fn several_values_in_one_pass_match_one_at_a_time() {
        let mut b = CaptureBuilder::new();
        for i in 0..400u64 {
            b.data(i * 1000, K, &[(i % 7) as u8, (i / 3) as u8, if i % 50 == 0 { 255 } else { 1 }]);
            if i % 9 == 0 {
                b.remote(i * 1000 + 500, K, 3);
            }
        }
        let cap = b.build(CaptureId(0), "m");
        type Value = fn(&[u8]) -> Option<f64>;
        let values: [Value; 4] = [
            |d| Some(d[0] as f64),
            |d| Some(d[1] as f64 * 0.5),
            |d| (d[2] != 255).then_some(1.0),
            |d| Some(if d[0] == 3 { f64::NAN } else { d[1] as f64 }),
        ];
        for (window, columns, budget) in [
            ((0, 399_000), 40, usize::MAX),
            ((100_000, 250_000), 7, 1000),
            ((0, 399_000), 16, 60),
            ((50_000, 60_000), 3, 5),
        ] {
            let together = traces(&cap, K, window, columns, budget, &values);
            let counted = histograms(&cap, K, window, columns, budget, &values);
            assert_eq!(together.len(), 4);
            for (i, value) in values.iter().enumerate() {
                assert_eq!(together[i], trace(&cap, K, window, columns, budget, value), "trace {i} {window:?}");
                assert_eq!(counted[i], histogram(&cap, K, window, columns, budget, value), "histogram {i} {window:?}");
            }
        }
        // No values: nothing to give back.
        assert!(traces::<Value>(&cap, K, (0, 1000), 4, 100, &[]).is_empty());
        assert!(histograms::<Value>(&cap, K, (0, 1000), 4, 100, &[]).is_empty());
    }

    #[test]
    fn histogram_bins() {
        let mut b = CaptureBuilder::new();
        for (i, v) in [1u8, 1, 2, 5, 200].into_iter().enumerate() {
            b.data(i as u64 * 1000, K, &[v]);
        }
        b.remote(4500, K, 1);
        let cap = b.build(CaptureId(0), "h");
        // Whole numbers that fit get a bin each.
        let h = histogram(&cap, K, (0, 3000), 10, 1000, byte0);
        assert_eq!((h.min, h.max, h.total, h.discrete, h.sampled), (1.0, 5.0, 4, true, false));
        assert_eq!(h.bins, vec![2, 1, 0, 0, 1]);
        assert_eq!((h.bin_of(2.0), h.bin_of(5.0), h.bin_of(6.0), h.bin_of(0.0)), (Some(1), Some(4), None, None));
        assert_eq!((h.bin_start(0), h.bin_start(4)), (1.0, 5.0));
        // Too wide a range is split evenly; the top value lands in the last bin.
        let h = histogram(&cap, K, (0, 9000), 10, 1000, byte0);
        assert_eq!((h.min, h.max, h.total, h.discrete), (1.0, 200.0, 5, false));
        assert_eq!(h.bins, vec![4, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(h.bin_start(5), 1.0 + 199.0 / 2.0);
        // Scaled values are not whole numbers.
        let h = histogram(&cap, K, (0, 3000), 4, 1000, |d| Some(d[0] as f64 * 0.5));
        assert_eq!((h.min, h.max, h.discrete), (0.5, 2.5, false));
        assert_eq!(h.bins, vec![2, 1, 0, 1]);
        // One value, one bin.
        let h = histogram(&cap, K, (0, 1000), 10, 1000, byte0);
        assert_eq!((h.bins.clone(), h.min, h.max, h.bin_of(1.0)), (vec![2], 1.0, 1.0, Some(0)));
        // Every second frame when the budget is half the frames.
        let h = histogram(&cap, K, (0, 9000), 10, 3, byte0);
        assert!(h.sampled);
        assert_eq!(h.total, 3, "frames 0, 2 and 4");
        // Not-numbers are counted apart; nothing at all gives no bins.
        let h = histogram(&cap, K, (0, 9000), 10, 1000, |d| Some(if d[0] == 200 { f64::NAN } else { d[0] as f64 }));
        assert_eq!((h.total, h.non_finite, h.max), (4, 1, 5.0));
        let h = histogram(&cap, K, (50_000, 60_000), 10, 1000, byte0);
        assert_eq!((h.bins.len(), h.total, h.bin_of(1.0)), (0, 0, None));
        assert!(histogram(&cap, K, (0, 9000), 0, 1000, byte0).bins.is_empty());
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
