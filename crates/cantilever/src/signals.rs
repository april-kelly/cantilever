//! The Signals view: the signals of one message plotted over time, and the
//! one-key edits that reshape them.
//!
//! The view works on the message selected in Playback or Compare. Its rows
//! are the message's signals and, as candidates, the payload bytes no signal
//! accounts for yet. Every row has a lane in the graph, and every edit is
//! one key, one undo step and one redraw, so that trying another width, byte
//! order or type costs nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cantilever_core::Capture;
use cantilever_core::analysis::{self, Histogram, Trace};
use cantilever_core::frame::{FrameKind, MessageKey};
use cantilever_core::project::{
    FLOAT_LENGTHS, FLOAT_LENGTHS_TEXT, FloatFormat, MessageAnnotation, Multiplex, SignalAnnotation, SignalKind,
    is_valid_identifier, sanitize_identifier, unique_name,
};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use cantilever_core::undo::Edit;

use crate::app::{App, Focus, View};
use crate::popup::{Popup, PromptKind};

/// How the Signals view draws its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GraphKind {
    /// Value over time, a few rows per signal.
    Line,
    /// How often each value occurs.
    Histogram,
    /// Value over time, one row per signal: the picture for many flags at once.
    Waterfall,
}

impl GraphKind {
    pub const ALL: [GraphKind; 3] = [GraphKind::Line, GraphKind::Histogram, GraphKind::Waterfall];

    pub fn name(self) -> &'static str {
        match self {
            GraphKind::Line => "line",
            GraphKind::Histogram => "histogram",
            GraphKind::Waterfall => "waterfall",
        }
    }

    pub fn from_name(name: &str) -> Option<GraphKind> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Whether the horizontal axis is time (and so has a playhead).
    pub fn over_time(self) -> bool {
        self != GraphKind::Histogram
    }

    /// The graph a message gets until the user chooses one: a waterfall when
    /// most of its signals are one-bit flags, which as lines would be a
    /// stack of square waves; a line graph otherwise.
    pub fn default_for(m: Option<&MessageAnnotation>) -> GraphKind {
        let signals = m.map_or(&[][..], |m| &m.signals);
        let flags = signals.iter().filter(|s| s.is_flag()).count();
        if flags * 2 > signals.len() { GraphKind::Waterfall } else { GraphKind::Line }
    }
}

/// A row of the Signals view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigRow {
    /// A signal of the message, by index.
    Signal(usize),
    /// A payload byte with bits that change and that no signal covers: a
    /// candidate, which the first edit turns into a signal.
    Byte(usize),
}

/// The property a prompt of the Signals view asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalField {
    Scale,
    Offset,
    Unit,
    Name,
}

/// What a lane of the graph is drawn from.
#[derive(Clone, Debug, PartialEq)]
pub enum LaneSource {
    Signal {
        signal: Box<SignalAnnotation>,
        /// The multiplexor to consult when the signal is only present for one of its values.
        selector: Option<Box<SignalAnnotation>>,
    },
    Byte(usize),
}

impl LaneSource {
    fn present(&self, data: &[u8]) -> bool {
        match self {
            LaneSource::Signal { signal: s, selector: Some(mux) } => match s.multiplex {
                Some(Multiplex::Multiplexed(want)) => {
                    signal::extract_raw(data, mux.start_bit, mux.length, mux.byte_order) == Some(want as u64)
                }
                _ => true,
            },
            _ => true,
        }
    }

    /// The number the payload carries, before scaling.
    pub fn unscaled(&self, data: &[u8]) -> Option<f64> {
        match self {
            LaneSource::Signal { signal: s, .. } => {
                self.present(data).then(|| signal::decode_unscaled(data, s)).flatten()
            }
            LaneSource::Byte(b) => data.get(*b).map(|v| *v as f64),
        }
    }

    /// Scale a number from [`unscaled`](Self::unscaled).
    pub fn scale(&self, v: f64) -> f64 {
        match self {
            LaneSource::Signal { signal: s, .. } => v * s.factor + s.offset,
            LaneSource::Byte(_) => v,
        }
    }

    /// The value the payload carries.
    pub fn value(&self, data: &[u8]) -> Option<f64> {
        self.unscaled(data).map(|v| self.scale(v))
    }
}

/// The reduced data of one lane.
#[derive(Clone, Debug, PartialEq)]
pub enum LaneData {
    Trace(Trace),
    /// Counted before scaling, so that integers get a bin each.
    Histogram(Histogram),
}

/// Everything the graph shows, kept until what it was computed from changes.
#[derive(Debug, PartialEq)]
pub struct Plot {
    stamp: PlotStamp,
    pub lanes: Vec<LaneData>,
}

#[derive(Clone, Debug, PartialEq)]
struct PlotStamp {
    /// Address of the capture, which is immutable while it lives, unless it
    /// is being recorded: then it is as many frames as it has.
    capture: usize,
    frames: usize,
    key: MessageKey,
    kind: GraphKind,
    columns: usize,
    window: (u64, u64),
    sources: Vec<LaneSource>,
}

/// What a redraw of the graph may cost, in frames read for one lane; with
/// more lanes fewer frames are read, each for all of them. Windows holding
/// more frames than that are sampled, so that a key press is answered at
/// once however long the capture is.
pub const PLOT_BUDGET: usize = 1_600_000;

/// Frames to read for a graph of `lanes` lanes: reading a frame costs about
/// as much as decoding four values from it.
fn frame_budget(lanes: usize, columns: usize) -> usize {
    (PLOT_BUDGET / (4 + lanes)).max(columns * 4)
}

/// The shortest stretch of time the graph zooms in to.
const MIN_WINDOW_US: u64 = 50_000;

/// State of the Signals view.
#[derive(Default)]
pub struct SignalsUi {
    /// Row under the cursor, as an index into [`App::signal_rows`].
    pub cursor: usize,
    /// First lane on screen.
    pub scroll: usize,
    /// Graphs chosen by hand, per message; the others follow their content.
    pub graphs: BTreeMap<MessageKey, GraphKind>,
    /// Bytes no signal covers are hidden.
    pub hide_raw: bool,
    /// The graph spans the capture's duration divided by two to this power.
    pub zoom: u8,
    /// The message the cursor belongs to.
    key: Option<MessageKey>,
    /// The width a signal goes back to after a detour through a type that
    /// has widths of its own: what an integer was before it became a float or
    /// a flag, or a float before it became a flag.
    width_memo: Option<(MessageKey, usize, u16)>,
    plot: Option<Arc<Plot>>,
}

/// Payload of `key` in force at capture-local time `ts`.
pub fn payload_at(cap: &Capture, key: MessageKey, ts: u64) -> Option<&[u8]> {
    let index = cap.index(key)?;
    let n = index.partition_point(|&i| cap.frames[i as usize].ts_us <= ts);
    let frame = index[..n].iter().rev().take(64).map(|&i| &cap.frames[i as usize]).find(|f| f.kind == FrameKind::Data);
    frame.map(|f| cap.data(f))
}

/// Bits covered by the signals of a message (notes do not count: they
/// describe bits without saying how to read them).
pub fn signal_cover(m: Option<&MessageAnnotation>) -> BitMask {
    let masks =
        m.into_iter().flat_map(|m| &m.signals).filter_map(|s| signal::signal_mask(s.start_bit, s.length, s.byte_order));
    masks.fold(BitMask::EMPTY, |a, b| a.union(&b))
}

/// Parse a scale factor: a number, or a fraction such as `1/256`.
pub fn parse_scale(text: &str) -> Option<f64> {
    let value = match text.split_once('/') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => text.trim().parse::<f64>().ok()?,
    };
    (value.is_finite() && value != 0.0).then_some(value)
}

/// `name` without a trailing `_<number>`, so that copies count on instead of
/// growing a tail (`Wheel_2` leads to `Wheel_3`, not `Wheel_2_2`).
fn name_stem(name: &str) -> &str {
    match name.rsplit_once('_') {
        Some((stem, n)) if !stem.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => stem,
        _ => name,
    }
}

impl App {
    // ------------------------------------------------------------------ rows

    /// The capture whose frames the Signals view plots.
    pub fn signals_slot(&self) -> Option<usize> {
        self.sel_key.and_then(|k| self.slot_with_key(k))
    }

    /// Payload length of `key` in bytes: what the plotted capture carries,
    /// else what the annotation says or needs, else a classic frame.
    pub fn payload_len(&self, key: MessageKey) -> usize {
        if let Some(stats) = self.slot_with_key(key).and_then(|s| self.capture(s)).and_then(|c| c.stats(key)) {
            return stats.max_len as usize;
        }
        let ann = self.project.annotation(key);
        let needed = ann
            .into_iter()
            .flat_map(|m| &m.signals)
            .filter_map(|s| signal::required_bytes(s.start_bit, s.length, s.byte_order))
            .max()
            .unwrap_or(0);
        ann.and_then(|m| m.dlc).map_or(8, usize::from).max(needed)
    }

    /// Rows of the Signals view, in the order in which the payload reads.
    pub fn signal_rows(&self) -> Vec<SigRow> {
        let Some(key) = self.sel_key else { return Vec::new() };
        let ann = self.project.annotation(key);
        // Sorted by first cell, signals before the byte they start in, then by index.
        let mut rows: Vec<(u16, u8, usize, SigRow)> = Vec::new();
        for (i, s) in ann.into_iter().flat_map(|m| &m.signals).enumerate() {
            // First cell of the signal on a grid that shows bit 7 on the left.
            let first = signal::signal_bits(s.start_bit, s.length, s.byte_order)
                .and_then(|bits| bits.into_iter().map(signal::flip_bit_numbering).min())
                .unwrap_or(u16::MAX);
            rows.push((first, 0, i, SigRow::Signal(i)));
        }
        if !self.signals.hide_raw
            && let Some(stats) = self.signals_slot().and_then(|s| self.capture(s)).and_then(|c| c.stats(key))
        {
            let open = stats.changing_bits.difference(&signal_cover(ann));
            for b in (0..stats.max_len as usize).filter(|&b| open.byte(b) != 0) {
                rows.push(((b * 8) as u16, 1, b, SigRow::Byte(b)));
            }
        }
        rows.sort_by_key(|&(first, kind, index, _)| (first, kind, index));
        rows.into_iter().map(|(.., row)| row).collect()
    }

    /// Keep the cursor on a row of the selected message.
    pub fn sync_signals(&mut self) {
        if self.signals.key != self.sel_key {
            self.signals.key = self.sel_key;
            self.signals.cursor = 0;
            self.signals.scroll = 0;
            self.signals.zoom = 0;
            self.signals.width_memo = None;
        }
        let rows = self.signal_rows().len();
        self.signals.cursor = self.signals.cursor.min(rows.saturating_sub(1));
    }

    /// The row under the cursor.
    pub fn signals_row(&self) -> Option<SigRow> {
        self.signal_rows().get(self.signals.cursor).copied()
    }

    /// The signal under the cursor of the Signals view, as an index.
    pub fn signals_signal(&self) -> Option<usize> {
        match (self.view, self.signals_row()) {
            (View::Signals, Some(SigRow::Signal(i))) => Some(i),
            _ => None,
        }
    }

    /// Move the cursor by `delta` rows.
    pub fn move_signal_cursor(&mut self, delta: isize) {
        let rows = self.signal_rows().len();
        if rows > 0 {
            self.signals.cursor = (self.signals.cursor as isize + delta).clamp(0, rows as isize - 1) as usize;
        }
        self.signals.width_memo = None;
    }

    fn select_signal(&mut self, index: usize) {
        if let Some(pos) = self.signal_rows().iter().position(|r| *r == SigRow::Signal(index)) {
            self.signals.cursor = pos;
        }
    }

    /// Show the view for the selected message, on a capture that has it.
    pub fn enter_signals(&mut self) {
        self.view = View::Signals;
        self.focus = Focus::Main(0);
        if let Some(slot) = self.signals_slot()
            && slot != self.current
        {
            self.current = slot;
            self.apply_mode();
        }
        self.sync_signals();
    }

    /// Plot the next (or previous) capture that has the message.
    pub fn cycle_signals_capture(&mut self, delta: isize) {
        let Some(key) = self.sel_key else { return };
        let with_key: Vec<usize> =
            self.ready_slots().into_iter().filter(|&s| self.capture(s).is_some_and(|c| c.contains(key))).collect();
        let Some(pos) = with_key.iter().position(|&s| Some(s) == self.signals_slot()) else {
            self.info("This message is not in any loaded capture");
            return;
        };
        if with_key.len() < 2 {
            self.info("No other capture has this message");
            return;
        }
        self.current = with_key[(pos as isize + delta).rem_euclid(with_key.len() as isize) as usize];
        self.current_pinned = true;
        self.apply_mode();
        self.info(format!("Capture: {}", self.label(self.current)));
    }

    // ----------------------------------------------------------------- graph

    /// The graph on display for the selected message.
    pub fn graph_kind(&self) -> GraphKind {
        let Some(key) = self.sel_key else { return GraphKind::Line };
        self.signals.graphs.get(&key).copied().unwrap_or_else(|| GraphKind::default_for(self.project.annotation(key)))
    }

    /// Whether the graph on display was chosen by hand.
    pub fn graph_is_chosen(&self) -> bool {
        self.sel_key.is_some_and(|k| self.signals.graphs.contains_key(&k))
    }

    /// Choose the graph of the selected message; `None` lets it follow the content again.
    pub fn set_graph(&mut self, kind: Option<GraphKind>) {
        let Some(key) = self.sel_key else { return };
        match kind {
            Some(kind) => self.signals.graphs.insert(key, kind),
            None => self.signals.graphs.remove(&key),
        };
        let shown = self.graph_kind();
        self.info(format!("Graph: {}{}", shown.name(), if kind.is_none() { " (automatic)" } else { "" }));
    }

    pub fn cycle_graph(&mut self) {
        let now = self.graph_kind();
        let next = GraphKind::ALL[(GraphKind::ALL.iter().position(|k| *k == now).unwrap_or(0) + 1) % 3];
        self.set_graph(Some(next));
    }

    /// Halve (or double) the stretch of time the graph shows.
    pub fn zoom_signals(&mut self, closer: bool) {
        let duration = self.signals_slot().and_then(|s| self.capture(s)).map_or(0, |c| c.duration_us);
        if closer {
            if duration >> (self.signals.zoom + 1) < MIN_WINDOW_US {
                self.info("This is as close as the graph zooms");
                return;
            }
            self.signals.zoom += 1;
        } else if self.signals.zoom == 0 {
            self.info("The graph already shows the whole capture");
            return;
        } else {
            self.signals.zoom -= 1;
        }
        self.info(format!("Zoom x{}", 1u32 << self.signals.zoom));
    }

    /// Playhead in the local time of `slot`'s capture, kept within it.
    pub fn local_playhead(&self, slot: usize) -> u64 {
        let duration = self.capture(slot).map_or(0, |c| c.duration_us);
        self.source(slot).and_then(|s| self.engine.local_time(s)).unwrap_or(0).min(duration)
    }

    /// The stretch of capture-local time the graph shows in `columns`
    /// columns: the whole capture, or when zoomed a window around the playhead.
    pub fn signals_window(&self, slot: usize, columns: usize) -> (u64, u64) {
        let duration = self.capture(slot).map_or(0, |c| c.duration_us);
        let len = (duration >> self.signals.zoom).max(MIN_WINDOW_US.min(duration));
        if len >= duration {
            return (0, duration);
        }
        let start = self.local_playhead(slot).saturating_sub(len / 2).min(duration - len);
        // Scroll by whole columns: the picture then moves instead of shimmering.
        let step = (len / columns.max(1) as u64).max(1);
        let start = start / step * step;
        (start, start + len)
    }

    /// What each row's lane is drawn from.
    pub fn lane_sources(&self, key: MessageKey, rows: &[SigRow]) -> Vec<LaneSource> {
        let ann = self.project.annotation(key);
        let selector = ann.and_then(|m| m.signals.iter().find(|s| s.multiplex == Some(Multiplex::Multiplexor)));
        rows.iter()
            .filter_map(|row| match *row {
                SigRow::Signal(i) => {
                    let signal = ann?.signals.get(i)?.clone();
                    let selector = signal.multiplex.filter(|m| *m != Multiplex::Multiplexor).and(selector).cloned();
                    Some(LaneSource::Signal { signal: Box::new(signal), selector: selector.map(Box::new) })
                }
                SigRow::Byte(b) => Some(LaneSource::Byte(b)),
            })
            .collect()
    }

    /// The reduced data behind the graph, computed anew only when what it
    /// shows has changed.
    pub fn signals_plot(
        &mut self,
        slot: usize,
        key: MessageKey,
        kind: GraphKind,
        columns: usize,
        window: (u64, u64),
        sources: Vec<LaneSource>,
    ) -> Option<Arc<Plot>> {
        let cap = self.capture(slot)?.clone();
        let stamp = PlotStamp {
            capture: Arc::as_ptr(&cap) as usize,
            frames: cap.frames.len(),
            key,
            kind,
            columns,
            window,
            sources,
        };
        if let Some(plot) = self.signals.plot.as_ref().filter(|p| p.stamp == stamp) {
            return Some(plot.clone());
        }
        let budget = frame_budget(stamp.sources.len(), columns);
        let lanes = match kind {
            GraphKind::Histogram => {
                let values: Vec<_> = stamp.sources.iter().map(|s| |d: &[u8]| s.unscaled(d)).collect();
                let counted = analysis::histograms(&cap, key, window, columns, budget, &values);
                counted.into_iter().map(LaneData::Histogram).collect()
            }
            _ => {
                let values: Vec<_> = stamp.sources.iter().map(|s| |d: &[u8]| s.value(d)).collect();
                let reduced = analysis::traces(&cap, key, window, columns, budget, &values);
                reduced.into_iter().map(LaneData::Trace).collect()
            }
        };
        let plot = Arc::new(Plot { stamp, lanes });
        self.signals.plot = Some(plot.clone());
        Some(plot)
    }

    // ----------------------------------------------------------------- edits

    /// A row as an edit sees it: the index of the signal when it is one
    /// already, and the signal (for a raw byte, the one it would become).
    fn row_signal(&self, key: MessageKey, row: SigRow) -> Option<(Option<usize>, SignalAnnotation)> {
        let ann = self.project.annotation(key);
        match row {
            SigRow::Signal(i) => ann?.signals.get(i).cloned().map(|s| (Some(i), s)),
            SigRow::Byte(b) => {
                let name = ann.map_or("Signal".to_string(), |m| m.unique_signal_name("Signal"));
                Some((None, SignalAnnotation::new(name, (b * 8) as u16, 8, self.config.default_byte_order)))
            }
        }
    }

    /// Change the signal of a row as one undo step; a raw byte becomes a
    /// signal on the way. Returns the signal's index. Nothing is changed
    /// when the result would not be a signal of this message's payload.
    pub fn reshape(
        &mut self,
        key: MessageKey,
        row: SigRow,
        label: &str,
        change: impl FnOnce(&mut SignalAnnotation) -> Result<(), String>,
    ) -> Result<usize, String> {
        let (index, mut sig) = self.row_signal(key, row).ok_or("that signal is gone")?;
        change(&mut sig)?;
        sig.tidy();
        let len = self.payload_len(key);
        if !sig.has_valid_width() {
            return Err(format!("a float is {FLOAT_LENGTHS_TEXT} bits wide"));
        }
        if !signal::fits(sig.start_bit, sig.length, sig.byte_order, len) {
            return Err(format!("that would reach past the end of the {len}-byte payload"));
        }
        let at = index.unwrap_or_else(|| self.project.annotation(key).map_or(0, |m| m.signals.len()));
        let edit = Edit::message(&self.project, key, |m| match m.signals.get_mut(at) {
            Some(slot) => *slot = sig,
            None => m.signals.push(sig),
        });
        self.commit(label, edit);
        self.select_signal(at);
        Ok(at)
    }

    /// The message and row an edit key applies to.
    fn signals_target(&mut self) -> Option<(MessageKey, SigRow)> {
        let Some(key) = self.sel_key else {
            self.info("Select a message in Playback (1) or Compare (2) first");
            return None;
        };
        let row = self.signals_row();
        if row.is_none() {
            self.info("No signal here yet: a adds one");
        }
        row.map(|r| (key, r))
    }

    /// [`reshape`](Self::reshape) the row under the cursor, reporting why not when it cannot be done.
    fn reshape_cursor(&mut self, label: &str, change: impl FnOnce(&mut SignalAnnotation) -> Result<(), String>) {
        let Some((key, row)) = self.signals_target() else { return };
        if let Err(e) = self.reshape(key, row, label, change) {
            self.warn(e);
        }
    }

    /// Move the signal by bits (`columns`, positive = right) and bytes (`rows`, positive = later).
    pub fn move_signal(&mut self, columns: i32, rows: i32) {
        self.reshape_cursor("move signal", |s| {
            s.start_bit = signal::moved(s.start_bit, s.length, s.byte_order, columns, rows)
                .ok_or("the signal is at the edge of the payload")?;
            Ok(())
        });
    }

    /// Make the signal wider or narrower: by `delta` bits, or with `to_byte`
    /// to the next multiple of eight bits in that direction. A float goes to
    /// the next width a float can have instead, and with `to_byte` to the
    /// next of those that is whole bytes.
    pub fn resize_signal(&mut self, delta: i32, to_byte: bool) {
        self.reshape_cursor("resize signal", |s| {
            let length = if s.float {
                let mut widths = FLOAT_LENGTHS.into_iter().filter(|l| !to_byte || l % 8 == 0);
                if delta > 0 {
                    widths.find(|l| *l > s.length).ok_or("64 bits is as wide as a signal gets")?
                } else {
                    widths.rev().find(|l| *l < s.length).ok_or("8 bits is as narrow as a float gets")?
                }
            } else if to_byte && delta > 0 {
                (s.length / 8 + 1) * 8
            } else if to_byte && s.length <= 8 {
                return Err("a byte is as narrow as this key goes; - takes single bits away".into());
            } else if to_byte {
                (s.length - 1) / 8 * 8
            } else {
                (s.length as i32 + delta).max(1) as u16
            };
            if length > 64 {
                return Err("64 bits is as wide as a signal gets".into());
            }
            if length == s.length {
                return Err("one bit is as narrow as a signal gets".into());
            }
            s.start_bit = signal::resized(s.start_bit, s.length, s.byte_order, length)
                .ok_or("the signal cannot have that width here")?;
            s.length = length;
            Ok(())
        });
        self.signals.width_memo = None;
    }

    /// Read the signal in the other byte order.
    pub fn swap_signal_order(&mut self) {
        self.reshape_cursor("byte order", |s| {
            s.start_bit = signal::reordered(s.start_bit, s.length, s.byte_order)
                .ok_or("there is no room to read these bits in the other byte order")?;
            s.byte_order = s.byte_order.toggled();
            Ok(())
        });
    }

    /// Read the signal as the next (or previous) type that fits where it is.
    pub fn cycle_signal_kind(&mut self, forward: bool) {
        let Some((key, row)) = self.signals_target() else { return };
        let Some((index, sig)) = self.row_signal(key, row) else { return };
        let len = self.payload_len(key);
        let from = sig.kind();
        let memo = self.signals.width_memo.filter(|m| (m.0, Some(m.1)) == (key, index)).map(|m| m.2);
        let all = SignalKind::ALL;
        let pos = all.iter().position(|k| *k == from).unwrap_or(0);
        let mut order =
            (1..all.len()).map(|step| all[(pos + if forward { step } else { all.len() - step }) % all.len()]);
        // An integer says itself how wide it is; a flag or a float may be on a detour.
        let remembered = if from.is_integer() { None } else { memo };
        // The first type that this place in the payload has room for.
        let found = order.find_map(|kind| {
            let mut next = sig.clone();
            (signal::set_kind(&mut next, kind, remembered)
                && signal::fits(next.start_bit, next.length, next.byte_order, len))
            .then_some(next)
        });
        let Some(next) = found else {
            self.warn("No other type fits here");
            return;
        };
        let kind = next.kind();
        match self.reshape(key, row, "signal type", |s| {
            *s = next;
            Ok(())
        }) {
            Ok(at) => {
                // Remember what an integer was before a flag or a float took its width,
                // and what a float was when nothing is remembered from before it.
                if from.is_integer() || (from == SignalKind::Float && memo.is_none()) {
                    self.signals.width_memo = Some((key, at, sig.length));
                }
                self.info(format!("Type: {}", kind.name()));
            }
            Err(e) => self.warn(e),
        }
    }

    /// Give the exponent of the float under the cursor one bit more or one
    /// fewer; the fraction gives or takes it. Only a float shorter than 32
    /// bits has a choice: no standard says how one is split.
    pub fn step_float_exponent(&mut self, delta: i8) {
        let Some((key, row)) = self.signals_target() else { return };
        let mut chosen = None;
        let result = self.reshape(key, row, "float exponent", |s| {
            if !s.float {
                return Err("only a float has an exponent to change: t changes the type".into());
            }
            // A float of a width no float has (from a file written by hand) needs a width first.
            let unformed = || format!("a float is {FLOAT_LENGTHS_TEXT} bits wide: - and + change the width");
            let format = s.float_format().ok_or_else(unformed)?;
            let range = FloatFormat::exponents(s.length).ok_or_else(unformed)?;
            if let Some(name) = format.ieee_name().filter(|_| range.start() == range.end()) {
                return Err(format!(
                    "a {}-bit float is IEEE {name} precision: its exponent always has {} bits",
                    s.length,
                    format.exponent()
                ));
            }
            let exponent =
                format.exponent().checked_add_signed(delta).filter(|e| range.contains(e)).ok_or_else(|| {
                    format!("the exponent of a {}-bit float has {} to {} bits", s.length, range.start(), range.end())
                })?;
            s.exponent_bits = Some(exponent);
            chosen = FloatFormat::new(s.length, Some(exponent));
            Ok(())
        });
        match (result, chosen) {
            (Ok(_), Some(format)) => self.info(format!("Float: {format}")),
            (Err(e), _) => self.warn(e),
            _ => {}
        }
    }

    /// Ask for the scale, offset, unit or name of the signal under the cursor.
    pub fn open_signal_prompt(&mut self, field: SignalField) {
        let Some((key, row)) = self.signals_target() else { return };
        let Some((_, sig)) = self.row_signal(key, row) else { return };
        // Exact, so that Enter on an untouched prompt changes nothing.
        let number = |v: f64, neutral: f64| if v == neutral { String::new() } else { signal::format_exact(v) };
        let (title, hint, value) = match field {
            SignalField::Scale => (
                format!("Scale of {}", sig.name),
                "a number or a fraction such as 0.25 or 1/256; empty means 1",
                number(sig.factor, 1.0),
            ),
            SignalField::Offset => {
                (format!("Offset of {}", sig.name), "added after scaling; empty means 0", number(sig.offset, 0.0))
            }
            SignalField::Unit => {
                (format!("Unit of {}", sig.name), "e.g. km/h, %, rpm; empty means none", sig.unit.unwrap_or_default())
            }
            SignalField::Name => ("Name the signal".to_string(), "letters, digits and _", sig.name),
        };
        self.popups.push(Popup::prompt(&title, hint, &value, PromptKind::Signal { key, row, field }));
    }

    /// Apply what a prompt of the Signals view was answered with.
    pub fn set_signal_field(
        &mut self,
        key: MessageKey,
        row: SigRow,
        field: SignalField,
        text: &str,
    ) -> Result<(), String> {
        let text = text.trim();
        match field {
            SignalField::Scale => {
                let factor = if text.is_empty() {
                    1.0
                } else {
                    parse_scale(text).ok_or("the scale is a number other than 0, such as 0.25 or 1/256")?
                };
                self.reshape(key, row, "scale", |s| {
                    s.factor = factor;
                    Ok(())
                })?;
            }
            SignalField::Offset => {
                let offset = if text.is_empty() {
                    0.0
                } else {
                    text.parse::<f64>().ok().filter(|v| v.is_finite()).ok_or("the offset is a number such as -40")?
                };
                self.reshape(key, row, "offset", |s| {
                    s.offset = offset;
                    Ok(())
                })?;
            }
            SignalField::Unit => {
                let unit = (!text.is_empty()).then(|| text.split_whitespace().collect::<Vec<_>>().join(" "));
                self.reshape(key, row, "unit", |s| {
                    s.unit = unit;
                    Ok(())
                })?;
            }
            SignalField::Name => {
                if !is_valid_identifier(text) {
                    return Err(format!(
                        "names use letters, digits and _ and cannot start with a digit; try `{}`",
                        sanitize_identifier(text)
                    ));
                }
                let own = match row {
                    SigRow::Signal(i) => Some(i),
                    SigRow::Byte(_) => None,
                };
                let taken = self
                    .project
                    .annotation(key)
                    .is_some_and(|m| m.signals.iter().enumerate().any(|(i, s)| Some(i) != own && s.name == text));
                if taken {
                    return Err(format!("this message already has a signal named `{text}`"));
                }
                self.reshape(key, row, "name signal", |s| {
                    s.name = text.to_string();
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    /// Flip whether the signal under the cursor is written to DBC exports.
    pub fn toggle_signal_row_export(&mut self) {
        let Some((key, row)) = self.signals_target() else { return };
        let SigRow::Signal(i) = row else {
            self.info("A raw byte is not exported; any edit makes it a signal");
            return;
        };
        let mut exported = false;
        let edit = Edit::message(&self.project, key, |m| {
            if let Some(s) = m.signals.get_mut(i) {
                s.export = !s.export;
                exported = s.export;
            }
        });
        if self.commit("toggle export", edit) {
            self.info(if exported { "Exported" } else { "Not exported: kept as an alternative reading" });
        }
    }

    /// Delete the signal under the cursor.
    pub fn delete_signal_row(&mut self) {
        let Some((key, row)) = self.signals_target() else { return };
        let SigRow::Signal(i) = row else {
            self.info("Nothing to delete: this byte is not a signal yet");
            return;
        };
        let mut name = String::new();
        let edit = Edit::message(&self.project, key, |m| {
            if i < m.signals.len() {
                name = m.signals.remove(i).name;
            }
        });
        if self.commit("delete signal", edit) {
            self.info(format!("Deleted {name} (u brings it back)"));
        }
        self.sync_signals();
    }

    /// Add a signal: one shaped like the signal under the cursor in the next
    /// free bits after it, the raw byte under the cursor as it is, or, with
    /// nothing under the cursor, the first byte without a signal.
    pub fn add_signal(&mut self) {
        let Some(key) = self.sel_key else {
            self.info("Select a message in Playback (1) or Compare (2) first");
            return;
        };
        let len = self.payload_len(key);
        let ann = self.project.annotation(key);
        let cover = signal_cover(ann);
        let free = |s: &SignalAnnotation| {
            signal::fits(s.start_bit, s.length, s.byte_order, len)
                && signal::signal_mask(s.start_bit, s.length, s.byte_order).is_some_and(|m| !m.intersects(&cover))
        };
        let new = match self.signals_row() {
            Some(row @ SigRow::Byte(b)) => {
                match self.reshape(key, row, "add signal", |_| Ok(())) {
                    Ok(_) => self.info(format!("Byte {b} is a signal now")),
                    Err(e) => self.warn(e),
                }
                return;
            }
            Some(SigRow::Signal(i)) => {
                let Some(like) = ann.and_then(|m| m.signals.get(i)) else { return };
                let name = ann.map_or_else(String::new, |m| m.unique_signal_name(name_stem(&like.name)));
                let mut next = SignalAnnotation::new(name, like.start_bit, like.length, like.byte_order);
                (next.signed, next.float, next.exponent_bits) = (like.signed, like.float, like.exponent_bits);
                (next.factor, next.offset, next.unit) = (like.factor, like.offset, like.unit.clone());
                // Walk on from the signal until there is room.
                let found = std::iter::successors(Some(next), |s| {
                    let start = signal::following(s.start_bit, s.length, s.byte_order)?;
                    signal::fits(start, s.length, s.byte_order, len)
                        .then(|| SignalAnnotation { start_bit: start, ..s.clone() })
                })
                .skip(1)
                .find(|s| free(s));
                match found {
                    Some(s) => s,
                    None => {
                        self.warn(format!(
                            "No free bits after {} for another {}-bit signal (c copies it in place)",
                            like.name, like.length
                        ));
                        return;
                    }
                }
            }
            None => {
                let name = ann.map_or("Signal".to_string(), |m| m.unique_signal_name("Signal"));
                let byte = (0..len).find(|&b| cover.byte(b) == 0);
                match byte {
                    Some(b) => SignalAnnotation::new(name, (b * 8) as u16, 8, self.config.default_byte_order),
                    None => {
                        self.warn("Every byte already belongs to a signal");
                        return;
                    }
                }
            }
        };
        let name = new.name.clone();
        let at = ann.map_or(0, |m| m.signals.len());
        let edit = Edit::message(&self.project, key, |m| m.signals.push(new));
        if self.commit("add signal", edit) {
            self.select_signal(at);
            self.info(format!("Added {name}"));
        }
    }

    /// Copy the signal under the cursor over the same bits, as an
    /// alternative reading: the copy is not exported until asked to be.
    pub fn duplicate_signal(&mut self) {
        let Some((key, row)) = self.signals_target() else { return };
        let (SigRow::Signal(i), Some(m)) = (row, self.project.annotation(key)) else {
            self.info("This byte is not a signal yet: a makes it one");
            return;
        };
        let Some(original) = m.signals.get(i) else { return };
        let mut copy = original.clone();
        copy.name = m.unique_signal_name(name_stem(&original.name));
        copy.export = false;
        let name = copy.name.clone();
        let at = m.signals.len();
        let edit = Edit::message(&self.project, key, |m| m.signals.push(copy));
        if self.commit("copy signal", edit) {
            self.select_signal(at);
            self.info(format!("{name} is a copy to experiment with (not exported; e changes that)"));
        }
    }

    /// Replace the signal (or raw byte) under the cursor with one flag per bit.
    pub fn split_signal(&mut self) {
        let Some((key, row)) = self.signals_target() else { return };
        let Some((index, sig)) = self.row_signal(key, row) else { return };
        if sig.length < 2 {
            self.info("One bit cannot be split further");
            return;
        }
        let stem = match row {
            SigRow::Signal(_) => sig.name.clone(),
            SigRow::Byte(b) => format!("B{b}"),
        };
        let ann = self.project.annotation(key);
        let mut taken: BTreeSet<String> = ann
            .into_iter()
            .flat_map(|m| &m.signals)
            .enumerate()
            .filter(|(i, _)| Some(*i) != index)
            .map(|(_, s)| s.name.clone())
            .collect();
        // Most significant bit first, numbered by significance.
        let flags: Vec<SignalAnnotation> = (0..sig.length)
            .rev()
            .filter_map(|bit| {
                let start = signal::bit_position(sig.start_bit, sig.byte_order, bit)?;
                let name = unique_name(&format!("{stem}_{bit}"), |n| taken.contains(n));
                taken.insert(name.clone());
                let mut flag = SignalAnnotation::new(name, start, 1, sig.byte_order);
                (flag.tags, flag.confidence, flag.export) = (sig.tags.clone(), sig.confidence, sig.export);
                Some(flag)
            })
            .collect();
        let count = flags.len();
        let at = index.unwrap_or_else(|| ann.map_or(0, |m| m.signals.len()));
        let edit = Edit::message(&self.project, key, |m| {
            let range = if at < m.signals.len() { at..at + 1 } else { at..at };
            m.signals.splice(range, flags);
        });
        if self.commit("split into flags", edit) {
            self.select_signal(at);
            self.info(format!("Split into {count} flags"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cantilever_core::project::ByteOrder;

    #[test]
    fn graph_follows_the_share_of_flags() {
        let flag = |n: &str, bit: u16| SignalAnnotation::new(n, bit, 1, ByteOrder::Intel);
        let byte = |n: &str, b: u16| SignalAnnotation::new(n, b * 8, 8, ByteOrder::Intel);
        let with = |signals: Vec<SignalAnnotation>| MessageAnnotation { signals, ..Default::default() };
        assert_eq!(GraphKind::default_for(None), GraphKind::Line);
        assert_eq!(GraphKind::default_for(Some(&with(vec![]))), GraphKind::Line);
        assert_eq!(GraphKind::default_for(Some(&with(vec![byte("A", 0)]))), GraphKind::Line);
        assert_eq!(GraphKind::default_for(Some(&with(vec![flag("A", 0)]))), GraphKind::Waterfall);
        // Half and half is not "primarily" flags.
        assert_eq!(GraphKind::default_for(Some(&with(vec![flag("A", 0), byte("B", 1)]))), GraphKind::Line);
        let mostly = with(vec![flag("A", 0), flag("B", 1), byte("C", 1)]);
        assert_eq!(GraphKind::default_for(Some(&mostly)), GraphKind::Waterfall);
        // A signed bit and a one-bit-wide float are not flags.
        let mut odd = flag("S", 3);
        odd.signed = true;
        assert_eq!(GraphKind::default_for(Some(&with(vec![odd]))), GraphKind::Line);
        for kind in GraphKind::ALL {
            assert_eq!(GraphKind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(GraphKind::from_name("pie"), None);
        assert!(GraphKind::Line.over_time() && GraphKind::Waterfall.over_time() && !GraphKind::Histogram.over_time());
    }

    #[test]
    fn scales_and_name_stems() {
        assert_eq!(parse_scale("0.25"), Some(0.25));
        assert_eq!(parse_scale(" 1/256 "), Some(0.00390625));
        assert_eq!(parse_scale("-2"), Some(-2.0));
        assert_eq!(parse_scale("3 / 4"), Some(0.75));
        for bad in ["", "0", "1/0", "0/5", "x", "1/", "/2", "inf", "1/2/3"] {
            assert_eq!(parse_scale(bad), None, "{bad}");
        }
        assert_eq!(name_stem("Wheel_2"), "Wheel");
        assert_eq!(name_stem("Wheel_FL"), "Wheel_FL");
        assert_eq!(name_stem("Signal"), "Signal");
        assert_eq!(name_stem("_7"), "_7");
        assert_eq!(name_stem("A_"), "A_");
    }

    #[test]
    fn lanes_read_bytes_signals_and_multiplexed_signals() {
        let data = [0x02, 0x10, 0xFF];
        assert_eq!(LaneSource::Byte(1).value(&data), Some(16.0));
        assert_eq!(LaneSource::Byte(3).value(&data), None);
        let mut sig = SignalAnnotation::new("S", 8, 8, ByteOrder::Intel);
        sig.factor = 0.5;
        sig.offset = 1.0;
        let lane = |signal: &SignalAnnotation, selector: Option<&SignalAnnotation>| LaneSource::Signal {
            signal: Box::new(signal.clone()),
            selector: selector.cloned().map(Box::new),
        };
        let plain = lane(&sig, None);
        assert_eq!((plain.unscaled(&data), plain.value(&data), plain.scale(4.0)), (Some(16.0), Some(9.0), 3.0));
        // Present only while the selector in the low nibble of byte 0 reads 2.
        let mut selector = SignalAnnotation::new("Mode", 0, 4, ByteOrder::Intel);
        selector.multiplex = Some(Multiplex::Multiplexor);
        sig.multiplex = Some(Multiplex::Multiplexed(2));
        let muxed = lane(&sig, Some(&selector));
        assert_eq!(muxed.value(&data), Some(9.0));
        assert_eq!(muxed.value(&[0x03, 0x10]), None);
        sig.multiplex = Some(Multiplex::Multiplexed(3));
        assert_eq!(lane(&sig, Some(&selector)).value(&data), None);
    }
}
