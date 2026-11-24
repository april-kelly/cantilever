//! Row models for the Playback view: the per-ID Monitor table and the
//! chronological Trace, plus the live values shown in them.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cantilever_core::Capture;
use cantilever_core::capture::{KeyCursor, NONE};
use cantilever_core::filter::{Filter, FilterContext};
use cantilever_core::frame::{FrameKind, MessageKey};
use cantilever_core::j1939::{self, J1939Analysis, TpRole};
use cantilever_core::project::MessageAnnotation;
use cantilever_core::signal;
use rayon::prelude::*;

use crate::app::{App, DisplayMode, SortKey, TraceView, WorkerMsg};

/// What is known about a message at the playhead.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Live {
    /// Frames seen so far.
    pub count: u32,
    /// Most recent frame of any kind.
    pub last: Option<u32>,
    /// Most recent data frame (the payload on display).
    pub last_data: Option<u32>,
    /// Most recent data frame that changed the payload.
    pub last_change: Option<u32>,
    /// Frames per second around the playhead.
    pub rate: f64,
}

fn opt(i: u32) -> Option<u32> {
    (i != NONE).then_some(i)
}

/// Rate at the playhead: the mean rate over the frames of the last second,
/// or the reciprocal of the last period for slow messages that are still alive.
pub fn live_rate(cap: &Capture, key: MessageKey, count: u32, local_now: u64) -> f64 {
    let Some(index) = cap.index(key) else { return 0.0 };
    let n = (count as usize).min(index.len());
    if n < 2 {
        return 0.0;
    }
    let ts = |p: usize| cap.frames[index[p] as usize].ts_us;
    let window_start = local_now.saturating_sub(1_000_000);
    let first = index[..n].partition_point(|&i| cap.frames[i as usize].ts_us < window_start);
    let in_window = n - first;
    if in_window >= 2 {
        let span = ts(n - 1) - ts(first);
        return if span == 0 { 0.0 } else { (in_window - 1) as f64 * 1e6 / span as f64 };
    }
    let period = ts(n - 1) - ts(n - 2);
    let since = local_now.saturating_sub(ts(n - 1));
    if period == 0 || since > period.saturating_mul(2).max(1_000_000) { 0.0 } else { 1e6 / period as f64 }
}

/// Live values of `key` given its playback cursor.
pub fn live(cap: &Capture, key: MessageKey, cursor: Option<KeyCursor>, local_now: Option<u64>) -> Live {
    let Some(c) = cursor else { return Live::default() };
    Live {
        count: c.count,
        last: opt(c.last),
        last_data: opt(c.last_data),
        last_change: opt(c.last_change),
        rate: local_now.map_or(0.0, |now| live_rate(cap, key, c.count, now)),
    }
}

/// For each payload byte, how long ago (µs before `local_now`) it last
/// changed, looking back at most `window_us`. `None` = not within the window.
pub fn byte_ages(cap: &Capture, key: MessageKey, count: u32, local_now: u64, window_us: u64) -> [Option<u64>; 64] {
    let mut ages = [None; 64];
    let Some(index) = cap.index(key) else { return ages };
    let n = (count as usize).min(index.len());
    let oldest = local_now.saturating_sub(window_us);
    let mut newer: Option<&cantilever_core::Frame> = None;
    // Walk data frames from newest to oldest, comparing neighbours.
    for &i in index[..n].iter().rev().take(256) {
        let f = &cap.frames[i as usize];
        if f.kind != FrameKind::Data {
            continue;
        }
        if let Some(nf) = newer {
            let (a, b) = (cap.data(f), cap.data(nf));
            let age = local_now.saturating_sub(nf.ts_us);
            for (byte, slot) in ages.iter_mut().enumerate().take(b.len()) {
                if slot.is_none() && a.get(byte) != b.get(byte) {
                    *slot = Some(age);
                }
            }
        }
        if f.ts_us < oldest {
            return ages;
        }
        newer = Some(f);
    }
    // The oldest frame examined is the first ever seen: everything in it is new.
    if let Some(nf) = newer
        && nf.ts_us >= oldest
        && n <= 256
    {
        let age = local_now.saturating_sub(nf.ts_us);
        for slot in ages.iter_mut().take(nf.payload_len()) {
            if slot.is_none() {
                *slot = Some(age);
            }
        }
    }
    ages
}

/// `Name=value unit` for every signal present in `data`.
pub fn decode_summary(ann: &MessageAnnotation, data: &[u8]) -> String {
    let mut out = String::new();
    for sig in &ann.signals {
        if !signal::is_active(ann, sig, data) {
            continue;
        }
        if let Some(d) = signal::decode(data, sig) {
            if !out.is_empty() {
                out.push_str("  ");
            }
            out.push_str(&sig.name);
            out.push('=');
            out.push_str(&signal::format_decoded(&d, sig));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowKind {
    Message {
        /// Indented under a PGN group.
        child: bool,
    },
    /// Parent row of a PGN group.
    Group { pgn: u32, members: usize, folded: bool },
}

/// One row of the Monitor table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonRow {
    pub slot: usize,
    pub key: MessageKey,
    pub kind: RowKind,
    pub live: Live,
}

/// What a trace index was built for: filter generation and collapse setting.
pub type TraceStamp = (u64, bool);

/// Which trace entries survive the filter (and J1939 transport collapsing).
#[derive(Default)]
pub struct TraceIndex {
    /// What `list` was built for.
    stamp: Option<TraceStamp>,
    /// Matching frame indices in order; `None` means every frame.
    list: Option<Vec<u32>>,
    /// A newer index being built on a worker thread, with its cancel flag.
    /// `list` stays on screen until the replacement arrives.
    pending: Option<(TraceStamp, Arc<AtomicBool>)>,
    /// For a capture that is still growing: how far `list` has come with it.
    reach: Reach,
    /// And a replacement for `list` that is built from the first frame, a
    /// stretch at a time, when `list` cannot simply be continued.
    refill: Option<(TraceStamp, Vec<u32>, Reach)>,
    /// App clock when the last replacement was begun.
    refilled: Duration,
}

/// How far a list of trace entries has come with a capture that is growing.
#[derive(Default)]
struct Reach {
    /// Frames of the capture the list accounts for.
    frames: usize,
    /// Transport sessions that were complete when it last did.
    sessions: usize,
    /// Per dense key id, what the filter's statistics terms said of the
    /// message when the list was begun (see [`Filter::statistics_verdict`]).
    verdicts: Vec<u64>,
}

impl Reach {
    /// Continue `list` towards the end of the capture, by `budget` frames at most.
    fn extend(&mut self, list: &mut Vec<u32>, eval: &TraceEval, budget: usize, verdicts: &[u64]) {
        let frames = eval.cap.frames.len();
        let mut from = self.frames.min(frames);
        let sessions = eval.tp.map_or(0, |tp| tp.messages.len());
        // A session that has completed since makes members of frames that
        // were entries of their own: those are decided again.
        if let Some(tp) = eval.tp
            && let Some(first) = tp.messages[self.sessions.min(sessions)..].iter().map(|m| m.first_frame as usize).min()
        {
            from = from.min(first);
        }
        let upto = frames.min(from + budget);
        if from < upto || from < self.frames {
            list.truncate(list.partition_point(|&i| (i as usize) < from));
            list.extend(eval.run(from..upto, None).unwrap_or_default());
        }
        self.frames = upto;
        self.sessions = sessions;
        // Messages that have appeared since are taken as they are now.
        if self.verdicts.len() < verdicts.len() {
            self.verdicts.extend_from_slice(&verdicts[self.verdicts.len()..]);
        }
    }
}

/// A list over a growing capture that is not exact any more (statistics the
/// filter looks at have moved on) is rebuilt at once while that is cheap,
/// and otherwise no more often than this.
const REFILL_EVERY: Duration = Duration::from_secs(1);

impl TraceIndex {
    /// Every frame of the capture.
    fn whole(stamp: TraceStamp) -> TraceIndex {
        let mut index = TraceIndex::default();
        index.stamp = Some(stamp);
        index
    }

    /// The frames in `list`.
    fn listed(stamp: TraceStamp, list: Vec<u32>) -> TraceIndex {
        let mut index = TraceIndex::whole(stamp);
        index.list = Some(list);
        index
    }

    pub fn len(&self, cap: &Capture) -> usize {
        self.list.as_ref().map_or(cap.frames.len(), Vec::len)
    }

    /// Frame index of entry `pos`.
    pub fn frame(&self, pos: usize) -> u32 {
        match &self.list {
            Some(l) => l[pos],
            None => pos as u32,
        }
    }

    /// Number of entries whose frame lies before `frame_cursor`.
    pub fn upto(&self, frame_cursor: usize) -> usize {
        match &self.list {
            Some(l) => l.partition_point(|&i| (i as usize) < frame_cursor),
            None => frame_cursor,
        }
    }

    /// Whether a replacement is being computed.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some() || self.refill.is_some()
    }

    /// Install the result of a background build, unless it has been superseded.
    pub(crate) fn deliver(&mut self, stamp: TraceStamp, list: Option<Vec<u32>>) {
        if self.pending.as_ref().is_some_and(|p| p.0 == stamp) {
            self.pending = None;
            // A cancelled build delivers nothing; the next draw starts over.
            if let Some(list) = list {
                self.stamp = Some(stamp);
                self.list = Some(list);
            }
        }
    }
}

impl Drop for TraceIndex {
    fn drop(&mut self) {
        // Nobody is waiting for the result any more.
        if let Some((_, cancel)) = &self.pending {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Everything needed to build a trace index, detached from the application
/// so that it can run on a worker thread.
pub struct TraceJob {
    pub cap: Arc<Capture>,
    filter: Filter,
    /// Annotations of the keys the filter may be asked about.
    annotations: HashMap<MessageKey, MessageAnnotation>,
    label: String,
    tp: Option<Arc<J1939Analysis>>,
    cancel: Arc<AtomicBool>,
}

impl TraceJob {
    /// Matching frame indices in order, or `None` when cancelled.
    pub fn run(&self) -> Option<Vec<u32>> {
        let annotation = |key: MessageKey| self.annotations.get(&key);
        let eval = TraceEval {
            cap: &self.cap,
            filter: &self.filter,
            annotation: &annotation,
            label: &self.label,
            tp: self.tp.as_deref(),
        };
        eval.run(0..self.cap.frames.len(), Some(&self.cancel))
    }
}

/// What decides which frames of a capture the Trace lists.
struct TraceEval<'a> {
    cap: &'a Capture,
    filter: &'a Filter,
    /// The annotation of a message, if it has one.
    annotation: &'a (dyn Fn(MessageKey) -> Option<&'a MessageAnnotation> + Sync),
    /// Label of the capture.
    label: &'a str,
    /// Transport sessions to show as the messages they carried.
    tp: Option<&'a J1939Analysis>,
}

impl<'a> TraceEval<'a> {
    /// What the filter may know of each message without seeing a frame of
    /// it, by dense key id.
    fn contexts(&self) -> Vec<FilterContext<'a>> {
        let cap = self.cap;
        cap.keys_by_appearance()
            .iter()
            .map(|&key| {
                let stats = cap.stats(key);
                FilterContext {
                    key,
                    annotation: (self.annotation)(key),
                    changing: stats.map(|s| !s.is_static()),
                    rate_hz: stats.map(|s| s.rate_hz()),
                    count: stats.map(|s| s.count),
                    dlc: stats.map(|s| s.max_len),
                    capture: Some(self.label),
                    ..Default::default()
                }
            })
            .collect()
    }

    /// By dense key id, what the filter's statistics terms say of each message.
    fn verdicts(&self) -> Vec<u64> {
        self.contexts().iter().map(|ctx| self.filter.statistics_verdict(ctx)).collect()
    }

    /// The matching frames among those in `range`, in order; `None` when cancelled.
    fn run(&self, range: Range<usize>, cancel: Option<&AtomicBool>) -> Option<Vec<u32>> {
        const CHUNK: usize = 1 << 16;
        let cap = self.cap;
        let filter = self.filter;
        let all = filter.is_all();
        let frame_level = filter.is_frame_level();
        let label = self.label;
        let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        // Message-level context per key, computed once.
        let base = self.contexts();
        let key_ok: Vec<bool> = base.iter().map(|ctx| filter.matches(ctx)).collect();
        let tp = self.tp;
        let start = range.start;
        let chunks: Vec<Vec<u32>> = cap.frames[range]
            .par_chunks(CHUNK)
            .enumerate()
            .map(|(chunk, frames)| {
                let mut list = Vec::new();
                if cancelled() {
                    return list;
                }
                for (offset, f) in frames.iter().enumerate() {
                    let i = (start + chunk * CHUNK + offset) as u32;
                    if let Some(tp) = tp {
                        match tp.role(i) {
                            TpRole::Member(_) => continue,
                            TpRole::Final(m) => {
                                let msg = &tp.messages[m as usize];
                                let key = msg.virtual_key();
                                let iface = [cap.iface_name(f)];
                                let ctx = FilterContext {
                                    key,
                                    annotation: (self.annotation)(key),
                                    dlc: Some(msg.data.len().min(255) as u8),
                                    data: Some(&msg.data),
                                    ifaces: Some(&iface),
                                    capture: Some(label),
                                    ..Default::default()
                                };
                                if filter.matches(&ctx) {
                                    list.push(i);
                                }
                                continue;
                            }
                            TpRole::None => {}
                        }
                    }
                    if f.kind == FrameKind::Error {
                        if all {
                            list.push(i);
                        }
                        continue;
                    }
                    let Some(dense) = cap.key_id(f.key) else { continue };
                    let ok = if frame_level {
                        let iface = [cap.iface_name(f)];
                        let mut ctx = base[dense as usize];
                        ctx.ifaces = Some(&iface);
                        ctx.data = Some(cap.data(f));
                        filter.matches(&ctx)
                    } else {
                        key_ok[dense as usize]
                    };
                    if ok {
                        list.push(i);
                    }
                }
                list
            })
            .collect();
        if cancelled() {
            return None;
        }
        let mut list = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
        for chunk in &chunks {
            list.extend_from_slice(chunk);
        }
        Some(list)
    }
}

/// One row of the Trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRow {
    pub slot: usize,
    pub frame: u32,
}

impl App {
    /// Live values of `key` in `slot` at the playhead.
    pub fn live(&self, slot: usize, key: MessageKey) -> Live {
        let (Some(cap), Some(src)) = (self.capture(slot), self.source(slot)) else { return Live::default() };
        if !self.engine.is_enabled(src) {
            return Live::default();
        }
        live(cap, key, self.engine.key_state(src, key), self.engine.local_time(src))
    }

    /// Timeline shift of a slot's capture.
    pub fn shift(&self, slot: usize) -> u64 {
        self.source(slot).map_or(0, |s| self.engine.source(s).shift_us())
    }

    /// Fade window for change highlighting, in timeline microseconds.
    pub fn fade_window_us(&self) -> u64 {
        (1e6 * self.engine.speed().unwrap_or(100.0).max(1.0)) as u64
    }

    /// Rows of the Monitor table for a strip showing `slots`.
    pub fn monitor_rows(&self, slots: &[usize]) -> Vec<MonRow> {
        let mut rows: Vec<MonRow> = Vec::new();
        for &slot in slots {
            let Some(cap) = self.capture(slot) else { continue };
            for &key in cap.keys() {
                let Some(stats) = cap.stats(key) else { continue };
                if self.playback.hide_static && stats.is_static() {
                    continue;
                }
                if !self.filter.is_all() {
                    let mut ifaces = Vec::new();
                    let ctx = self.filter_ctx(slot, key, &mut ifaces);
                    if !self.filter.matches(&ctx) {
                        continue;
                    }
                }
                rows.push(MonRow { slot, key, kind: RowKind::Message { child: false }, live: self.live(slot, key) });
            }
        }
        let change_ts = |r: &MonRow| {
            r.live
                .last_change
                .and_then(|i| self.capture(r.slot).map(|c| c.frames[i as usize].ts_us + self.shift(r.slot)))
        };
        let sort = self.playback.sort;
        rows.sort_by(|a, b| {
            let primary = match sort {
                SortKey::Id => std::cmp::Ordering::Equal,
                SortKey::Name => {
                    let (x, y) = (self.project.name(a.key), self.project.name(b.key));
                    // Named rows first, alphabetically.
                    x.is_none().cmp(&y.is_none()).then_with(|| x.map(str::to_lowercase).cmp(&y.map(str::to_lowercase)))
                }
                SortKey::Rate => b.live.rate.total_cmp(&a.live.rate),
                SortKey::Count => b.live.count.cmp(&a.live.count),
                SortKey::LastChanged => change_ts(b).cmp(&change_ts(a)),
            };
            primary.then_with(|| a.key.cmp(&b.key)).then_with(|| a.slot.cmp(&b.slot))
        });
        if self.playback.reverse {
            rows.reverse();
        }
        if self.playback.group_pgn {
            rows = self.group_rows(rows);
        }
        rows
    }

    /// Fold rows with 29-bit IDs under one parent row per PGN.
    fn group_rows(&self, rows: Vec<MonRow>) -> Vec<MonRow> {
        let mut order: Vec<u32> = Vec::new();
        let mut groups: std::collections::BTreeMap<u32, Vec<MonRow>> = Default::default();
        let mut out: Vec<(Option<u32>, MonRow)> = Vec::new();
        for r in rows {
            match j1939::pgn_of(r.key) {
                Some(pgn) => {
                    if !groups.contains_key(&pgn) {
                        order.push(pgn);
                        // Placeholder marking where the group goes.
                        out.push((Some(pgn), r));
                    }
                    groups.entry(pgn).or_default().push(r);
                }
                None => out.push((None, r)),
            }
        }
        let mut result = Vec::new();
        for (pgn, row) in out {
            let Some(pgn) = pgn else {
                result.push(row);
                continue;
            };
            let mut members = groups.remove(&pgn).unwrap_or_default();
            members.sort_by_key(|m| (j1939::J1939Id::from_can_id(m.key.id).sa, m.slot));
            let folded = self.playback.folded.contains(&pgn);
            let mut total = Live::default();
            for m in &members {
                total.count += m.live.count;
                total.rate += m.live.rate;
            }
            result.push(MonRow {
                slot: row.slot,
                key: members[0].key,
                kind: RowKind::Group { pgn, members: members.len(), folded },
                live: total,
            });
            if !folded {
                result.extend(members.into_iter().map(|m| MonRow { kind: RowKind::Message { child: true }, ..m }));
            }
        }
        result
    }

    /// Index of the cursor row in `rows`, if it is visible.
    pub fn monitor_cursor(&self, rows: &[MonRow]) -> Option<usize> {
        if let Some(pgn) = self.playback.on_group
            && let Some(i) = rows.iter().position(|r| matches!(r.kind, RowKind::Group { pgn: p, .. } if p == pgn))
        {
            return Some(i);
        }
        let key = self.sel_key?;
        let is_msg = |r: &&MonRow| matches!(r.kind, RowKind::Message { .. }) && r.key == key;
        rows.iter().position(|r| is_msg(&r) && r.slot == self.current).or_else(|| rows.iter().position(|r| is_msg(&r)))
    }

    /// Put the cursor on a Monitor row.
    pub fn select_monitor_row(&mut self, row: &MonRow) {
        self.sel_key = Some(row.key);
        if self.current != row.slot {
            self.current = row.slot;
            self.current_pinned = true;
        }
        self.playback.on_group = match row.kind {
            RowKind::Group { pgn, .. } => Some(pgn),
            RowKind::Message { .. } => None,
        };
        self.inspector.cursor = 0;
        if self.playback.mode == DisplayMode::Single {
            self.apply_mode();
        }
    }

    // ----------------------------------------------------------------- trace

    /// Bring the trace index of `slot` up to date with the filter and settings.
    ///
    /// Small captures are indexed on the spot. Large ones are indexed on a
    /// worker thread so the UI never waits for a scan of the whole capture;
    /// the previous index stays on screen until the new one is delivered.
    pub fn ensure_trace(&mut self, slot: usize) {
        let collapse = self.playback.collapse_tp && self.is_j1939();
        let stamp: TraceStamp = (self.filter_gen, collapse);
        let Some(s) = self.slots.get(slot) else { return };
        // An index over a capture that is being recorded is never finished.
        let growing = s.capture().is_some_and(|c| c.is_growing());
        if !growing && (s.trace.stamp == Some(stamp) || s.trace.pending.as_ref().is_some_and(|p| p.0 == stamp)) {
            return;
        }
        let Some(cap) = self.capture(slot).cloned() else { return };
        let tp = if collapse { self.j1939(slot).filter(|a| a.has_transport()) } else { None };
        if self.filter.is_all() && tp.is_none() {
            if self.slots[slot].trace.stamp != Some(stamp) || self.slots[slot].trace.list.is_some() {
                self.slots[slot].trace = TraceIndex::whole(stamp);
            }
            return;
        }
        if growing {
            self.extend_trace(slot, &cap, stamp, tp.as_deref());
            return;
        }
        let mut annotations = HashMap::new();
        let virtual_keys = tp.iter().flat_map(|a| a.messages.iter().map(|m| m.virtual_key()));
        for key in cap.keys().iter().copied().chain(virtual_keys) {
            if let Some(a) = self.project.annotation(key) {
                annotations.entry(key).or_insert_with(|| a.clone());
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let job = TraceJob {
            cap,
            filter: self.filter.clone(),
            annotations,
            label: self.label(slot).to_string(),
            tp,
            cancel: cancel.clone(),
        };
        if job.cap.frames.len() <= self.sync_limit {
            let list = job.run().unwrap_or_default();
            self.slots[slot].trace = TraceIndex::listed(stamp, list);
            return;
        }
        let uid = self.slots[slot].uid;
        if let Some((_, superseded)) = self.slots[slot].trace.pending.replace((stamp, cancel)) {
            superseded.store(true, Ordering::Relaxed);
        }
        self.spawn_job(move || WorkerMsg::Trace {
            uid,
            capture: Arc::as_ptr(&job.cap) as usize,
            stamp,
            list: job.run(),
        });
    }

    /// Keep the trace index of a capture that is being recorded up with it.
    ///
    /// Its list is continued by the frames that have arrived: never scanned
    /// again from the start for that, and never handed to a worker thread,
    /// which would hold on to a capture that is about to grow. Where a list
    /// cannot be continued (the filter is another, or looks at statistics
    /// that have moved on) a new one is built from the first frame, a
    /// stretch per call, and takes its place when it has caught up.
    fn extend_trace(&mut self, slot: usize, cap: &Capture, stamp: TraceStamp, tp: Option<&J1939Analysis>) {
        let project = &self.project;
        let annotation = |key: MessageKey| project.annotation(key);
        let label = project.captures.get(slot).map_or("?", |c| c.label.as_str());
        let eval = TraceEval { cap, filter: &self.filter, annotation: &annotation, label, tp };
        let verdicts = if self.filter.uses_statistics() { eval.verdicts() } else { Vec::new() };
        let (frames, budget, now) = (cap.frames.len(), self.sync_limit.max(1), self.clock);
        let trace = &mut self.slots[slot].trace;

        let current = trace.stamp == Some(stamp) && trace.list.is_some();
        let moved_on = current && trace.reach.verdicts.iter().zip(&verdicts).any(|(was, is)| was != is);
        if trace.refill.as_ref().is_some_and(|refill| refill.0 != stamp) {
            trace.refill = None;
        }
        let may_begin = !current || frames <= budget || now.saturating_sub(trace.refilled) >= REFILL_EVERY;
        if (!current || moved_on) && trace.refill.is_none() && may_begin {
            trace.refill = Some((stamp, Vec::new(), Reach { verdicts: verdicts.clone(), ..Default::default() }));
            trace.refilled = now;
        }
        if current && let Some(list) = &mut trace.list {
            trace.reach.extend(list, &eval, budget, &verdicts);
        }
        if let Some((_, list, reach)) = &mut trace.refill {
            reach.extend(list, &eval, budget, &verdicts);
            if reach.frames == frames
                && let Some((stamp, list, reach)) = trace.refill.take()
            {
                (trace.stamp, trace.list, trace.reach) = (Some(stamp), Some(list), reach);
            }
        }
    }

    /// Timeline time of a trace entry.
    fn trace_ts(&self, slot: usize, pos: usize) -> u64 {
        let cap = self.capture(slot).expect("trace slot is loaded");
        cap.frames[self.slots[slot].trace.frame(pos) as usize].ts_us + self.shift(slot)
    }

    /// Per slot of a strip: how many trace entries lie at or before the playhead.
    pub fn trace_playhead_ends(&self, slots: &[usize]) -> Vec<(usize, usize)> {
        slots
            .iter()
            .filter_map(|&s| {
                let src = self.source(s)?;
                Some((s, self.slots[s].trace.upto(self.engine.cursor(src))))
            })
            .collect()
    }

    /// The last `height` trace rows ending at `ends`, oldest first.
    pub fn trace_window(&self, ends: &[(usize, usize)], height: usize) -> Vec<TraceRow> {
        let mut ends = ends.to_vec();
        let mut rows = Vec::with_capacity(height);
        while rows.len() < height {
            let Some(i) = self.trace_latest(&ends) else { break };
            ends[i].1 -= 1;
            rows.push(TraceRow { slot: ends[i].0, frame: self.slots[ends[i].0].trace.frame(ends[i].1) });
        }
        rows.reverse();
        rows
    }

    /// Which entry of `ends` holds the latest row (ties go to the later slot).
    fn trace_latest(&self, ends: &[(usize, usize)]) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        for (i, &(slot, pos)) in ends.iter().enumerate() {
            if pos == 0 {
                continue;
            }
            let ts = self.trace_ts(slot, pos - 1);
            if best.is_none_or(|(_, b)| ts >= b) {
                best = Some((i, ts));
            }
        }
        best.map(|(i, _)| i)
    }

    /// Move a trace window one row towards the past. Returns false at the start.
    pub fn trace_back(&self, ends: &mut [(usize, usize)]) -> bool {
        match self.trace_latest(ends) {
            Some(i) => {
                ends[i].1 -= 1;
                true
            }
            None => false,
        }
    }

    /// Move a trace window one row towards the playhead. Returns false when
    /// the window already ends at `limit`.
    pub fn trace_forward(&self, ends: &mut [(usize, usize)], limit: &[(usize, usize)]) -> bool {
        let mut best: Option<(usize, u64)> = None;
        for (i, &(slot, pos)) in ends.iter().enumerate() {
            let max = limit.iter().find(|l| l.0 == slot).map_or(0, |l| l.1);
            if pos >= max {
                continue;
            }
            let ts = self.trace_ts(slot, pos);
            if best.is_none_or(|(_, b)| ts < b) {
                best = Some((i, ts));
            }
        }
        match best {
            Some((i, _)) => {
                ends[i].1 += 1;
                true
            }
            None => false,
        }
    }

    /// Bring the trace state of `strip` up to date and return its window ends.
    pub fn sync_trace(&mut self, strip: usize, slots: &[usize]) -> Vec<(usize, usize)> {
        for &s in slots {
            self.ensure_trace(s);
        }
        let limit = self.trace_playhead_ends(slots);
        let Some(view) = self.playback.traces.get_mut(strip) else { return limit };
        let same_slots = view.ends.len() == limit.len() && view.ends.iter().zip(&limit).all(|(a, b)| a.0 == b.0);
        if view.follow || !same_slots {
            view.ends = limit.clone();
        } else {
            // Never show anything beyond the playhead (e.g. after seeking back).
            for (e, l) in view.ends.iter_mut().zip(&limit) {
                e.1 = e.1.min(l.1);
            }
        }
        view.ends.clone()
    }

    /// The trace row under the cursor of `strip`.
    pub fn trace_cursor_row(&mut self, strip: usize, slots: &[usize]) -> Option<TraceRow> {
        let ends = self.sync_trace(strip, slots);
        let cursor = self.playback.traces.get(strip)?.cursor;
        let rows = self.trace_window(&ends, cursor + 1);
        (rows.len() == cursor + 1).then(|| rows[0])
    }

    /// Move the trace cursor by `delta` rows (positive = towards the past).
    pub fn trace_move(&mut self, strip: usize, slots: &[usize], delta: isize, height: usize) {
        let mut ends = self.sync_trace(strip, slots);
        let limit = self.trace_playhead_ends(slots);
        let Some(view) = self.playback.traces.get(strip) else { return };
        let mut cursor = view.cursor;
        let mut follow = view.follow;
        let height = height.max(1);
        if delta > 0 {
            follow = false;
            for _ in 0..delta {
                let visible = self.trace_window(&ends, height).len();
                if cursor + 1 < visible {
                    cursor += 1;
                } else if visible == height && self.trace_window(&ends, height + 1).len() > height {
                    self.trace_back(&mut ends);
                } else {
                    break;
                }
            }
        } else {
            for _ in 0..(-delta) {
                if cursor > 0 {
                    cursor -= 1;
                } else if !self.trace_forward(&mut ends, &limit) {
                    break;
                }
            }
        }
        let view: &mut TraceView = &mut self.playback.traces[strip];
        view.cursor = cursor;
        view.follow = follow;
        view.ends = ends;
        if let Some(row) = self.trace_cursor_row(strip, slots) {
            self.select_trace_row(row);
        }
    }

    /// Make a trace row the selection.
    pub fn select_trace_row(&mut self, row: TraceRow) {
        let Some(cap) = self.capture(row.slot) else { return };
        let frame = cap.frames[row.frame as usize];
        self.current = row.slot;
        self.playback.on_group = None;
        if frame.kind != FrameKind::Error {
            self.sel_key = Some(frame.key);
        }
    }
}
