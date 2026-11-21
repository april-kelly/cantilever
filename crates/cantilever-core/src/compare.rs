//! Comparison of captures: which messages exist where, and how differently
//! they behave.

use std::collections::{BTreeMap, BTreeSet};

use crate::capture::Capture;
use crate::frame::MessageKey;
use crate::j1939;
use crate::stats::{BitMask, MessageStats};

/// Relative weights of the diff score components.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffWeights {
    pub presence: f64,
    pub rate: f64,
    pub dlc: f64,
    pub bits: f64,
}

impl Default for DiffWeights {
    fn default() -> Self {
        Self { presence: 0.5, rate: 0.15, dlc: 0.10, bits: 0.25 }
    }
}

/// How rows are matched across captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CompareBy {
    /// Full identifier.
    #[default]
    Id,
    /// J1939 PGN for 29-bit identifiers (so a changed source address still
    /// lines up); full identifier for 11-bit ones.
    Pgn,
}

/// What a comparison row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowKey {
    Message(MessageKey),
    Pgn(u32),
}

/// One capture's statistics for a row.
#[derive(Clone, Debug, PartialEq)]
pub struct CellStats {
    pub count: u64,
    pub rate_hz: f64,
    /// Standard deviation of the inter-frame period.
    pub jitter_us: f64,
    pub dlcs: BTreeSet<u8>,
    pub unique_payloads: u64,
    pub changing_bits: BitMask,
    pub max_len: u8,
    /// Message keys merged into this cell (more than one only in PGN mode).
    pub members: u32,
}

impl CellStats {
    fn from_stats(s: &MessageStats) -> Self {
        Self {
            count: s.count,
            rate_hz: s.rate_hz(),
            jitter_us: s.period_stddev_us,
            dlcs: s.dlcs.clone(),
            unique_payloads: s.unique_payloads,
            changing_bits: s.changing_bits,
            max_len: s.max_len,
            members: 1,
        }
    }

    fn merge(&mut self, s: &MessageStats) {
        let total = self.count + s.count;
        if total > 0 {
            self.jitter_us = (self.jitter_us * self.count as f64 + s.period_stddev_us * s.count as f64) / total as f64;
        }
        self.count = total;
        self.rate_hz += s.rate_hz();
        self.dlcs.extend(s.dlcs.iter().copied());
        self.unique_payloads += s.unique_payloads;
        self.changing_bits = self.changing_bits.union(&s.changing_bits);
        self.max_len = self.max_len.max(s.max_len);
        self.members += 1;
    }
}

/// The ingredients of a diff score, each in 0..=1.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct DiffComponents {
    /// 1 when the row is missing from at least one capture.
    pub presence: f64,
    /// Largest relative rate change against the baseline capture.
    pub rate: f64,
    /// Largest Jaccard distance between sets of payload lengths.
    pub dlc: f64,
    /// Largest Jaccard distance between sets of changing bits.
    pub bits: f64,
}

impl DiffComponents {
    /// Weighted sum normalised to 0..=100.
    pub fn score(&self, w: &DiffWeights) -> f64 {
        let total = w.presence + w.rate + w.dlc + w.bits;
        if total <= 0.0 {
            return 0.0;
        }
        100.0 * (w.presence * self.presence + w.rate * self.rate + w.dlc * self.dlc + w.bits * self.bits) / total
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompareRow {
    pub key: RowKey,
    /// Message keys behind this row (one, except in PGN mode).
    pub keys: Vec<MessageKey>,
    /// Per capture: statistics, or `None` when absent.
    pub cells: Vec<Option<CellStats>>,
    pub components: DiffComponents,
    /// Sorting aid, 0..=100.
    pub score: f64,
}

impl CompareRow {
    pub fn present_count(&self) -> usize {
        self.cells.iter().filter(|c| c.is_some()).count()
    }

    pub fn present_in(&self, capture: usize) -> bool {
        self.cells.get(capture).is_some_and(|c| c.is_some())
    }

    /// Rate change of `capture` against `reference` in percent.
    pub fn rate_delta_percent(&self, capture: usize, reference: usize) -> Option<f64> {
        let c = self.cells.get(capture)?.as_ref()?;
        let r = self.cells.get(reference)?.as_ref()?;
        if r.rate_hz == 0.0 {
            return (c.rate_hz == 0.0).then_some(0.0);
        }
        Some((c.rate_hz - r.rate_hz) / r.rate_hz * 100.0)
    }

    /// A representative message key (the lowest member).
    pub fn first_key(&self) -> MessageKey {
        self.keys[0]
    }
}

/// Preset row filters of the Compare view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Preset {
    All,
    /// Present in exactly one capture.
    OnlyInOne,
    /// Absent from the reference capture.
    MissingFromReference,
    /// Present everywhere but behaving differently.
    PresentInAllButDifferent,
    /// Rate differs from the reference by more than this many percent.
    RateChanged(f64),
    /// The sets of changing bits differ between captures.
    BitsDiffer,
}

impl Preset {
    pub fn label(&self) -> String {
        match self {
            Preset::All => "All".into(),
            Preset::OnlyInOne => "Only in one capture".into(),
            Preset::MissingFromReference => "Missing from reference".into(),
            Preset::PresentInAllButDifferent => "Present in all but different".into(),
            Preset::RateChanged(p) => format!("Rate changed > {p}%"),
            Preset::BitsDiffer => "Bits differ".into(),
        }
    }

    /// The presets in the order the UI cycles through them.
    pub fn cycle(rate_percent: f64) -> [Preset; 6] {
        [
            Preset::All,
            Preset::OnlyInOne,
            Preset::MissingFromReference,
            Preset::PresentInAllButDifferent,
            Preset::RateChanged(rate_percent),
            Preset::BitsDiffer,
        ]
    }

    pub fn matches(&self, row: &CompareRow, reference: usize) -> bool {
        let present = row.present_count();
        match *self {
            Preset::All => true,
            Preset::OnlyInOne => present == 1 && row.cells.len() > 1,
            Preset::MissingFromReference => !row.present_in(reference) && present > 0,
            Preset::PresentInAllButDifferent => {
                present == row.cells.len()
                    && present > 1
                    && (row.components.dlc > 0.0 || row.components.bits > 0.0 || row.components.rate > 0.10)
            }
            Preset::RateChanged(pct) => (0..row.cells.len())
                .any(|i| i != reference && row.rate_delta_percent(i, reference).is_some_and(|d| d.abs() > pct)),
            Preset::BitsDiffer => present > 1 && row.components.bits > 0.0,
        }
    }
}

/// How many rows fall into each presence class.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PresenceSummary {
    pub in_all: usize,
    /// Present in more than one but not all captures.
    pub in_some: usize,
    /// Per capture: rows found only there.
    pub unique: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompareTable {
    /// Rows in key order.
    pub rows: Vec<CompareRow>,
    pub presence: PresenceSummary,
    pub captures: usize,
    pub reference: usize,
    pub by: CompareBy,
}

fn row_key(key: MessageKey, by: CompareBy) -> RowKey {
    match (by, j1939::pgn_of(key)) {
        (CompareBy::Pgn, Some(pgn)) => RowKey::Pgn(pgn),
        _ => RowKey::Message(key),
    }
}

fn jaccard_u8(a: &BTreeSet<u8>, b: &BTreeSet<u8>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    1.0 - a.intersection(b).count() as f64 / union as f64
}

/// Diff components of a row against its baseline (the reference capture
/// when the row is present there, otherwise the first capture that has it).
fn components(cells: &[Option<CellStats>], reference: usize) -> DiffComponents {
    let present = cells.iter().filter(|c| c.is_some()).count();
    let mut out = DiffComponents::default();
    if present == 0 {
        return out;
    }
    if present < cells.len() {
        out.presence = 1.0;
    }
    let base = cells
        .get(reference)
        .and_then(|c| c.as_ref())
        .or_else(|| cells.iter().flatten().next())
        .expect("at least one cell is present");
    for cell in cells.iter().flatten() {
        if std::ptr::eq(cell, base) {
            continue;
        }
        let hi = cell.rate_hz.max(base.rate_hz);
        if hi > 0.0 {
            out.rate = out.rate.max((cell.rate_hz - base.rate_hz).abs() / hi);
        }
        out.dlc = out.dlc.max(jaccard_u8(&cell.dlcs, &base.dlcs));
        out.bits = out.bits.max(cell.changing_bits.jaccard_distance(&base.changing_bits));
    }
    out
}

/// Build the comparison table for a set of captures.
pub fn compare(captures: &[&Capture], reference: usize, by: CompareBy, weights: &DiffWeights) -> CompareTable {
    let n = captures.len();
    let reference = reference.min(n.saturating_sub(1));
    let mut rows: BTreeMap<RowKey, (BTreeSet<MessageKey>, Vec<Option<CellStats>>)> = BTreeMap::new();
    for (ci, cap) in captures.iter().enumerate() {
        for &key in cap.keys() {
            let Some(stats) = cap.stats(key) else { continue };
            let (keys, cells) = rows.entry(row_key(key, by)).or_insert_with(|| (BTreeSet::new(), vec![None; n]));
            keys.insert(key);
            match &mut cells[ci] {
                Some(cell) => cell.merge(stats),
                slot => *slot = Some(CellStats::from_stats(stats)),
            }
        }
    }
    let mut presence = PresenceSummary { unique: vec![0; n], ..Default::default() };
    let rows: Vec<CompareRow> = rows
        .into_iter()
        .map(|(key, (keys, cells))| {
            let present = cells.iter().filter(|c| c.is_some()).count();
            if present == n {
                presence.in_all += 1;
            } else if present == 1 {
                presence.unique[cells.iter().position(|c| c.is_some()).unwrap()] += 1;
            } else {
                presence.in_some += 1;
            }
            let components = components(&cells, reference);
            CompareRow { key, keys: keys.into_iter().collect(), cells, score: components.score(weights), components }
        })
        .collect();
    CompareTable { rows, presence, captures: n, reference, by }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// Render rows as CSV. `describe` supplies the name and tags of a row.
pub fn to_csv<'a>(
    rows: impl IntoIterator<Item = &'a CompareRow>,
    labels: &[String],
    reference: usize,
    mut describe: impl FnMut(&CompareRow) -> (String, String),
) -> String {
    use std::fmt::Write;
    let mut out = String::from("id,name,tags");
    for l in labels {
        let l = csv_field(l);
        let _ = write!(
            out,
            ",{l} present,{l} count,{l} rate_hz,{l} rate_delta_pct,{l} jitter_us,{l} dlc,{l} unique_payloads,{l} changing_bits"
        );
    }
    out.push_str(",diff_score\n");
    for row in rows {
        let id = match row.key {
            RowKey::Message(k) => format!("0x{}", k.id_hex()),
            RowKey::Pgn(p) => format!("PGN 0x{p:04X}"),
        };
        let (name, tags) = describe(row);
        let _ = write!(out, "{},{},{}", id, csv_field(&name), csv_field(&tags));
        for (i, cell) in row.cells.iter().enumerate() {
            match cell {
                Some(c) => {
                    let dlcs: Vec<String> = c.dlcs.iter().map(|d| d.to_string()).collect();
                    let delta = row.rate_delta_percent(i, reference).map(|d| format!("{d:.1}")).unwrap_or_default();
                    let _ = write!(
                        out,
                        ",1,{},{:.3},{},{:.1},{},{},{}",
                        c.count,
                        c.rate_hz,
                        delta,
                        c.jitter_us,
                        dlcs.join("/"),
                        c.unique_payloads,
                        c.changing_bits.count()
                    );
                }
                None => out.push_str(",0,,,,,,,"),
            }
        }
        let _ = writeln!(out, ",{:.1}", row.score);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureBuilder, CaptureId};

    const A: MessageKey = MessageKey::standard(0x100);
    const B: MessageKey = MessageKey::standard(0x200);
    const C: MessageKey = MessageKey::standard(0x300);
    const D: MessageKey = MessageKey::standard(0x400);

    /// `spec`: (key, period in ms, payload generator).
    /// One message of a test capture: key, period and payload as a function of the frame number.
    type Spec = (MessageKey, u64, fn(u64) -> Vec<u8>);

    fn build(id: u32, spec: &[Spec]) -> Capture {
        let mut b = CaptureBuilder::new();
        for &(key, period, payload) in spec {
            let mut t = 0;
            while t <= 1000 {
                b.data(t * 1000, key, &payload(t / period));
                t += period;
            }
        }
        b.build(CaptureId(id), "c")
    }

    fn constant(_: u64) -> Vec<u8> {
        vec![0x10, 0x00]
    }

    fn low_bit(i: u64) -> Vec<u8> {
        vec![0x10, (i % 2) as u8]
    }

    fn high_bit(i: u64) -> Vec<u8> {
        vec![0x10, ((i % 2) << 7) as u8]
    }

    fn longer(_: u64) -> Vec<u8> {
        vec![0x10, 0x00, 0x00]
    }

    fn table(by: CompareBy) -> (CompareTable, [Capture; 3]) {
        let c0 = build(0, &[(A, 10, constant), (B, 10, low_bit), (C, 100, constant)]);
        let c1 = build(1, &[(A, 10, constant), (B, 20, high_bit), (D, 100, constant)]);
        let c2 = build(2, &[(A, 10, longer), (B, 10, low_bit), (C, 100, constant)]);
        let t = compare(&[&c0, &c1, &c2], 0, by, &DiffWeights::default());
        (t, [c0, c1, c2])
    }

    fn row(t: &CompareTable, key: MessageKey) -> &CompareRow {
        t.rows.iter().find(|r| r.key == RowKey::Message(key)).unwrap()
    }

    #[test]
    fn presence_sets() {
        let (t, _) = table(CompareBy::Id);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows.iter().map(|r| r.key).collect::<Vec<_>>(), [A, B, C, D].map(RowKey::Message));
        assert_eq!(row(&t, A).present_count(), 3);
        assert_eq!(row(&t, C).cells.iter().map(|c| c.is_some()).collect::<Vec<_>>(), vec![true, false, true]);
        assert_eq!(row(&t, D).cells.iter().map(|c| c.is_some()).collect::<Vec<_>>(), vec![false, true, false]);
        assert_eq!(t.presence, PresenceSummary { in_all: 2, in_some: 1, unique: vec![0, 1, 0] });
    }

    #[test]
    fn cell_statistics() {
        let (t, _) = table(CompareBy::Id);
        let b = row(&t, B);
        let c0 = b.cells[0].as_ref().unwrap();
        let c1 = b.cells[1].as_ref().unwrap();
        assert_eq!(c0.count, 101);
        assert_eq!(c1.count, 51);
        assert!((c0.rate_hz - 100.0).abs() < 1e-9);
        assert!((c1.rate_hz - 50.0).abs() < 1e-9);
        assert_eq!(c0.unique_payloads, 2);
        assert_eq!(c0.changing_bits.iter().collect::<Vec<_>>(), vec![8]);
        assert_eq!(c1.changing_bits.iter().collect::<Vec<_>>(), vec![15]);
        assert_eq!(c0.jitter_us, 0.0);
        assert!((b.rate_delta_percent(1, 0).unwrap() + 50.0).abs() < 1e-9);
        assert_eq!(b.rate_delta_percent(0, 0), Some(0.0));
        assert_eq!(row(&t, C).rate_delta_percent(1, 0), None);
    }

    #[test]
    fn diff_components_and_score() {
        let (t, _) = table(CompareBy::Id);
        let w = DiffWeights::default();
        // A: same rate everywhere, DLC differs in capture 2.
        let a = row(&t, A);
        assert_eq!(a.components.presence, 0.0);
        assert_eq!(a.components.rate, 0.0);
        assert_eq!(a.components.dlc, 1.0);
        assert_eq!(a.components.bits, 0.0);
        assert!((a.score - 10.0).abs() < 1e-9);
        // B: rate halves and a different bit toggles in capture 1.
        let b = row(&t, B);
        assert_eq!(b.components.presence, 0.0);
        assert!((b.components.rate - 0.5).abs() < 1e-9);
        assert_eq!(b.components.bits, 1.0);
        assert!((b.score - (0.15 * 0.5 + 0.25) * 100.0).abs() < 1e-9);
        // C and D are missing somewhere: presence dominates.
        assert_eq!(row(&t, C).components.presence, 1.0);
        assert!((row(&t, C).score - 50.0).abs() < 1e-9);
        assert!((row(&t, D).score - 50.0).abs() < 1e-9);
        // Ranking: missing rows first.
        let mut order: Vec<&CompareRow> = t.rows.iter().collect();
        order.sort_by(|x, y| y.score.total_cmp(&x.score));
        assert!(matches!(order[0].key, RowKey::Message(k) if k == C || k == D));
        assert_eq!(order[3].key, RowKey::Message(A));
        assert_eq!(DiffComponents { presence: 1.0, rate: 1.0, dlc: 1.0, bits: 1.0 }.score(&w), 100.0);
        assert_eq!(DiffComponents::default().score(&w), 0.0);
        let zero = DiffWeights { presence: 0.0, rate: 0.0, dlc: 0.0, bits: 0.0 };
        assert_eq!(a.components.score(&zero), 0.0);
    }

    #[test]
    fn baseline_falls_back_when_reference_lacks_the_row() {
        // D exists only in capture 1; with reference 0 it must still compute.
        let (t, caps) = table(CompareBy::Id);
        assert_eq!(row(&t, D).components.rate, 0.0);
        // Changing the reference changes rate deltas but not presence.
        let t1 = compare(&[&caps[0], &caps[1], &caps[2]], 1, CompareBy::Id, &DiffWeights::default());
        assert_eq!(t1.reference, 1);
        assert!((row(&t1, B).rate_delta_percent(0, 1).unwrap() - 100.0).abs() < 1e-9);
        assert_eq!(t1.presence, t.presence);
    }

    #[test]
    fn presets() {
        let (t, _) = table(CompareBy::Id);
        let pick = |p: Preset| -> Vec<RowKey> { t.rows.iter().filter(|r| p.matches(r, 0)).map(|r| r.key).collect() };
        let m = |ks: &[MessageKey]| ks.iter().map(|k| RowKey::Message(*k)).collect::<Vec<_>>();
        assert_eq!(pick(Preset::All).len(), 4);
        assert_eq!(pick(Preset::OnlyInOne), m(&[D]));
        assert_eq!(pick(Preset::MissingFromReference), m(&[D]));
        assert_eq!(pick(Preset::PresentInAllButDifferent), m(&[A, B]));
        assert_eq!(pick(Preset::RateChanged(10.0)), m(&[B]));
        assert_eq!(pick(Preset::RateChanged(60.0)), m(&[]));
        assert_eq!(pick(Preset::BitsDiffer), m(&[B]));
        assert_eq!(Preset::cycle(25.0)[4].label(), "Rate changed > 25%");
    }

    #[test]
    fn single_capture_has_no_differences() {
        let c0 = build(0, &[(A, 10, constant), (B, 10, low_bit)]);
        let t = compare(&[&c0], 0, CompareBy::Id, &DiffWeights::default());
        assert!(t.rows.iter().all(|r| r.score == 0.0));
        assert_eq!(t.presence, PresenceSummary { in_all: 2, in_some: 0, unique: vec![0] });
        assert!(t.rows.iter().all(|r| !Preset::OnlyInOne.matches(r, 0)));
        let empty = compare(&[], 0, CompareBy::Id, &DiffWeights::default());
        assert!(empty.rows.is_empty());
    }

    #[test]
    fn compare_by_pgn_lines_up_changed_source_addresses() {
        let speed_00 = MessageKey::extended(0x18FEF100);
        let speed_21 = MessageKey::extended(0x18FEF121);
        let other = MessageKey::extended(0x18FEF200);
        let c0 = build(0, &[(speed_00, 10, low_bit), (other, 100, constant), (A, 100, constant)]);
        let c1 = build(1, &[(speed_21, 10, low_bit), (other, 100, constant), (A, 100, constant)]);
        let by_id = compare(&[&c0, &c1], 0, CompareBy::Id, &DiffWeights::default());
        assert_eq!(by_id.rows.len(), 4);
        assert_eq!(by_id.presence.unique, vec![1, 1]);
        let by_pgn = compare(&[&c0, &c1], 0, CompareBy::Pgn, &DiffWeights::default());
        assert_eq!(by_pgn.rows.len(), 3);
        assert_eq!(by_pgn.presence, PresenceSummary { in_all: 3, in_some: 0, unique: vec![0, 0] });
        let speed = by_pgn.rows.iter().find(|r| r.key == RowKey::Pgn(0xFEF1)).unwrap();
        assert_eq!(speed.keys, vec![speed_00, speed_21]);
        assert_eq!(speed.score, 0.0);
        // 11-bit IDs stay keyed by identifier.
        assert!(by_pgn.rows.iter().any(|r| r.key == RowKey::Message(A)));

        // Two source addresses in one capture merge into one cell.
        let c2 = build(2, &[(speed_00, 10, low_bit), (speed_21, 10, high_bit)]);
        let merged = compare(&[&c2], 0, CompareBy::Pgn, &DiffWeights::default());
        let cell = merged.rows[0].cells[0].as_ref().unwrap();
        assert_eq!(cell.members, 2);
        assert_eq!(cell.count, 202);
        assert!((cell.rate_hz - 200.0).abs() < 1e-9);
        assert_eq!(cell.changing_bits.iter().collect::<Vec<_>>(), vec![8, 15]);
    }

    #[test]
    fn csv_export() {
        let (t, _) = table(CompareBy::Id);
        let labels = vec!["idle".to_string(), "brake, hard".to_string(), "third".to_string()];
        let csv = to_csv(&t.rows, &labels, 0, |r| {
            if r.key == RowKey::Message(A) { ("Engine".into(), "a,b".into()) } else { (String::new(), String::new()) }
        });
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].starts_with("id,name,tags,idle present,idle count"));
        assert!(lines[0].contains("\"brake, hard\" present"));
        assert!(lines[0].ends_with(",diff_score"));
        assert!(lines[1].starts_with("0x100,Engine,\"a,b\",1,101,100.000,0.0,0.0,2,1,0,"), "{}", lines[1]);
        // D: absent in captures 0 and 2.
        assert!(lines[4].starts_with("0x400,,,0,,,,,,,,1,11,"), "{}", lines[4]);
        // Every line has the same number of columns (quoted commas aside).
        let cols = |l: &str| {
            let mut n = 1;
            let mut q = false;
            for c in l.chars() {
                match c {
                    '"' => q = !q,
                    ',' if !q => n += 1,
                    _ => {}
                }
            }
            n
        };
        assert!(lines.iter().all(|l| cols(l) == cols(lines[0])));
    }
}
