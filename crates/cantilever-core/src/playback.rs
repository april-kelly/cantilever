//! Playback engine: a virtual clock that pulls frames from one or more
//! [`FrameSource`]s and tracks the bus state at the playhead.
//!
//! The engine never reads files or buses directly: every source is a
//! [`CaptureSource`] over a capture, which is either a parsed file or a
//! recording in progress. The second kind grows while it is played (see
//! [`Engine::grow`]); a source over it is [live](SourceKind::Live), and
//! playback that reaches its end waits there for more instead of stopping.
//!
//! All times here are *timeline* microseconds: each source shifts its
//! capture-local timestamps by its alignment offset.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::capture::{Capture, CaptureId, KeyCursor};
use crate::frame::{Frame, FrameKind, MessageKey};
use crate::project::TimeAlign;

/// Selectable playback speeds; one step beyond the last entry is "max".
pub const SPEEDS: [f64; 10] = [0.01, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 50.0, 100.0];
/// The same speeds as exact ratios, so the clock never drifts.
const SPEED_RATIOS: [(u64, u64); 10] =
    [(1, 100), (1, 10), (1, 4), (1, 2), (1, 1), (2, 1), (5, 1), (10, 1), (50, 1), (100, 1)];
/// Index of 1x in [`SPEEDS`].
pub const SPEED_1X: usize = 4;
/// Frames applied per source per tick at "max" speed.
pub const MAX_SPEED_FRAMES_PER_TICK: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A finished recording.
    File,
    /// A source that is still receiving frames.
    Live,
}

/// A span on the timeline, inclusive of both ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TimeRange {
    pub start_us: u64,
    pub end_us: u64,
}

impl TimeRange {
    pub fn duration_us(&self) -> u64 {
        self.end_us.saturating_sub(self.start_us)
    }

    pub fn contains(&self, ts: u64) -> bool {
        ts >= self.start_us && ts <= self.end_us
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("frame source closed: {0}")]
    Closed(String),
    #[error("frame source I/O error: {0}")]
    Io(String),
}

/// Something that can deliver frames in time order.
pub trait FrameSource: Send {
    fn id(&self) -> CaptureId;
    fn kind(&self) -> SourceKind;
    /// The capture backing this source (growing over time for live sources).
    fn capture(&self) -> &Capture;
    /// Shift from capture-local time to timeline time.
    fn shift_us(&self) -> u64;
    fn set_shift_us(&mut self, shift_us: u64);
    /// Index of the next frame [`poll`](Self::poll) will deliver.
    fn cursor(&self) -> usize;
    /// Move the cursor to an exact frame position.
    fn set_cursor(&mut self, index: usize);
    /// Append every not-yet-delivered frame with timeline time `<= until_us`
    /// to `out`, in order. Delivered frames carry timeline timestamps; their
    /// `data_off` refers to this source's capture.
    fn poll(&mut self, until_us: u64, out: &mut Vec<Frame>) -> Result<(), SourceError>;
    /// Position the cursor just after the last frame with timeline time
    /// `<= ts_us`. Live sources may only seek within what they have buffered.
    fn seek(&mut self, ts_us: u64) -> Result<(), SourceError>;
    /// Timeline span covered so far (grows for live sources).
    fn extent(&self) -> TimeRange;

    /// Timeline time of the frame at `index`.
    fn frame_time(&self, index: usize) -> Option<u64> {
        self.capture().frames.get(index).map(|f| f.ts_us + self.shift_us())
    }

    /// Read from `capture` from now on, and give back what was read from
    /// until now. `capture` is a later version of the same recording: what
    /// has been delivered stays as it was. A source that cannot change
    /// captures gives `capture` itself back.
    fn swap_capture(&mut self, capture: Arc<Capture>) -> Arc<Capture> {
        capture
    }
}

/// A source backed by a capture: a parsed file, or a recording that is
/// still growing and whose source is live for as long as it does.
pub struct CaptureSource {
    capture: Arc<Capture>,
    shift_us: u64,
    cursor: usize,
}

impl CaptureSource {
    pub fn new(capture: Arc<Capture>, shift_us: u64) -> Self {
        Self { capture, shift_us, cursor: 0 }
    }

    pub fn capture_arc(&self) -> &Arc<Capture> {
        &self.capture
    }
}

impl FrameSource for CaptureSource {
    fn id(&self) -> CaptureId {
        self.capture.id
    }

    fn kind(&self) -> SourceKind {
        if self.capture.is_growing() { SourceKind::Live } else { SourceKind::File }
    }

    fn capture(&self) -> &Capture {
        &self.capture
    }

    fn shift_us(&self) -> u64 {
        self.shift_us
    }

    fn set_shift_us(&mut self, shift_us: u64) {
        self.shift_us = shift_us;
    }

    fn cursor(&self) -> usize {
        self.cursor
    }

    fn set_cursor(&mut self, index: usize) {
        self.cursor = index.min(self.capture.frames.len());
    }

    fn poll(&mut self, until_us: u64, out: &mut Vec<Frame>) -> Result<(), SourceError> {
        let frames = &self.capture.frames;
        let Some(local) = until_us.checked_sub(self.shift_us) else { return Ok(()) };
        while let Some(f) = frames.get(self.cursor) {
            if f.ts_us > local {
                break;
            }
            let mut g = *f;
            g.ts_us += self.shift_us;
            out.push(g);
            self.cursor += 1;
        }
        Ok(())
    }

    fn seek(&mut self, ts_us: u64) -> Result<(), SourceError> {
        self.cursor = match ts_us.checked_sub(self.shift_us) {
            Some(local) => self.capture.position_at(local),
            None => 0,
        };
        Ok(())
    }

    fn extent(&self) -> TimeRange {
        // A recording in progress reaches to where its bus was last listened to.
        TimeRange { start_us: self.shift_us, end_us: self.shift_us + self.capture.live_edge_us() }
    }

    fn swap_capture(&mut self, capture: Arc<Capture>) -> Arc<Capture> {
        std::mem::replace(&mut self.capture, capture)
    }
}

/// What a source reads from while its capture is being extended.
static VACANT: LazyLock<Arc<Capture>> =
    LazyLock::new(|| Arc::new(Capture::from_parsed(CaptureId(u32::MAX), "", Default::default())));

/// A frame delivered by a [`MergeSource`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergedFrame {
    /// Which source it came from.
    pub source: usize,
    /// Its index in that source's capture.
    pub index: usize,
    /// The frame, with a timeline timestamp.
    pub frame: Frame,
}

/// K-way merge of several sources by timeline time. Frames with equal
/// timestamps are delivered in source order.
pub struct MergeSource {
    sources: Vec<Box<dyn FrameSource>>,
    bufs: Vec<Vec<Frame>>,
}

impl MergeSource {
    pub fn new(sources: Vec<Box<dyn FrameSource>>) -> Self {
        let bufs = sources.iter().map(|_| Vec::new()).collect();
        Self { sources, bufs }
    }

    pub fn len(&self) -> usize {
        self.sources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn source(&self, i: usize) -> &dyn FrameSource {
        self.sources[i].as_ref()
    }

    pub fn source_mut(&mut self, i: usize) -> &mut dyn FrameSource {
        self.sources[i].as_mut()
    }

    /// Deliver, in time order, every pending frame with time `<= until_us`
    /// from the sources enabled in `enabled`.
    pub fn poll(&mut self, until_us: u64, enabled: &[bool], out: &mut Vec<MergedFrame>) -> Result<(), SourceError> {
        let mut starts = vec![0usize; self.sources.len()];
        let mut live = 0;
        let mut only = 0;
        for (i, src) in self.sources.iter_mut().enumerate() {
            self.bufs[i].clear();
            if !enabled.get(i).copied().unwrap_or(false) {
                continue;
            }
            starts[i] = src.cursor();
            src.poll(until_us, &mut self.bufs[i])?;
            if !self.bufs[i].is_empty() {
                live += 1;
                only = i;
            }
        }
        if live == 1 {
            out.extend(self.bufs[only].iter().enumerate().map(|(j, f)| MergedFrame {
                source: only,
                index: starts[only] + j,
                frame: *f,
            }));
            return Ok(());
        }
        let mut heads = vec![0usize; self.sources.len()];
        loop {
            let mut best: Option<(u64, usize)> = None;
            for (i, buf) in self.bufs.iter().enumerate() {
                if let Some(f) = buf.get(heads[i])
                    && best.is_none_or(|(ts, _)| f.ts_us < ts)
                {
                    best = Some((f.ts_us, i));
                }
            }
            let Some((_, i)) = best else { break };
            out.push(MergedFrame { source: i, index: starts[i] + heads[i], frame: self.bufs[i][heads[i]] });
            heads[i] += 1;
        }
        Ok(())
    }

    /// The enabled source whose next frame is earliest, with that frame's time.
    pub fn next_frame(&self, enabled: &[bool]) -> Option<(usize, u64)> {
        let mut best: Option<(usize, u64)> = None;
        for (i, src) in self.sources.iter().enumerate() {
            if !enabled.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(ts) = src.frame_time(src.cursor())
                && best.is_none_or(|(_, b)| ts < b)
            {
                best = Some((i, ts));
            }
        }
        best
    }

    /// The enabled source whose most recently delivered frame is latest
    /// (ties go to the higher source index, mirroring [`next_frame`](Self::next_frame)).
    pub fn prev_frame(&self, enabled: &[bool]) -> Option<(usize, u64)> {
        let mut best: Option<(usize, u64)> = None;
        for (i, src) in self.sources.iter().enumerate() {
            if !enabled.get(i).copied().unwrap_or(false) || src.cursor() == 0 {
                continue;
            }
            if let Some(ts) = src.frame_time(src.cursor() - 1)
                && best.is_none_or(|(_, b)| ts >= b)
            {
                best = Some((i, ts));
            }
        }
        best
    }

    /// Union of the enabled sources' extents.
    pub fn extent(&self, enabled: &[bool]) -> TimeRange {
        let mut range: Option<TimeRange> = None;
        for (i, src) in self.sources.iter().enumerate() {
            if !enabled.get(i).copied().unwrap_or(false) {
                continue;
            }
            let e = src.extent();
            range = Some(match range {
                None => e,
                Some(r) => TimeRange { start_us: r.start_us.min(e.start_us), end_us: r.end_us.max(e.end_us) },
            });
        }
        range.unwrap_or_default()
    }
}

/// Timeline shifts for a set of captures.
///
/// `captures` holds `(absolute start, manual offset)` per capture. The
/// earliest capture always ends up at shift 0.
pub fn compute_shifts(captures: &[(u64, i64)], align: TimeAlign) -> Vec<u64> {
    let min_start = captures.iter().map(|c| c.0).min().unwrap_or(0);
    let raw: Vec<i128> = captures
        .iter()
        .map(|&(start, offset)| {
            let base = match align {
                TimeAlign::FirstFrame => 0,
                TimeAlign::Absolute => (start - min_start) as i128,
            };
            base + offset as i128
        })
        .collect();
    let origin = raw.iter().copied().min().unwrap_or(0);
    raw.iter().map(|r| (r - origin) as u64).collect()
}

/// Transport state that survives rebuilding an engine with different sources.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    pub playhead_us: u64,
    pub state: PlayState,
    pub speed_index: usize,
    pub looping: bool,
    /// Playback was keeping up with a live source.
    pub following: bool,
}

/// The playback engine.
pub struct Engine {
    merge: MergeSource,
    /// Per source: bus state per dense key id at the source's cursor.
    monitors: Vec<Vec<KeyCursor>>,
    enabled: Vec<bool>,
    playhead_us: u64,
    /// Remainder of the clock division not yet applied to the playhead
    /// (in nanoseconds times the speed numerator).
    carry: u64,
    state: PlayState,
    speed_index: usize,
    looping: bool,
    /// Playback has caught up with a live source and stays with it: the
    /// playhead is wherever the newest frames are, however the clock here
    /// and the time stamps there compare.
    following: bool,
    scratch: Vec<MergedFrame>,
}

impl Engine {
    pub fn new(sources: Vec<Box<dyn FrameSource>>) -> Self {
        let monitors = sources.iter().map(|s| vec![KeyCursor::EMPTY; s.capture().key_count()]).collect();
        let enabled = vec![true; sources.len()];
        let mut engine = Self {
            merge: MergeSource::new(sources),
            monitors,
            enabled,
            playhead_us: 0,
            carry: 0,
            state: PlayState::Stopped,
            speed_index: SPEED_1X,
            looping: false,
            following: false,
            scratch: Vec::new(),
        };
        engine.seek_internal(0);
        engine
    }

    pub fn source_count(&self) -> usize {
        self.merge.len()
    }

    pub fn source(&self, i: usize) -> &dyn FrameSource {
        self.merge.source(i)
    }

    pub fn capture(&self, i: usize) -> &Capture {
        self.merge.source(i).capture()
    }

    /// Index of the source backed by capture `id`.
    pub fn source_of(&self, id: CaptureId) -> Option<usize> {
        (0..self.merge.len()).find(|&i| self.merge.source(i).id() == id)
    }

    pub fn is_enabled(&self, i: usize) -> bool {
        self.enabled.get(i).copied().unwrap_or(false)
    }

    /// Choose which sources take part in playback. Newly enabled sources
    /// are brought to the playhead.
    pub fn set_enabled(&mut self, enabled: &[bool]) {
        for i in 0..self.merge.len() {
            let on = enabled.get(i).copied().unwrap_or(false);
            if on && !self.enabled[i] {
                self.enabled[i] = true;
                self.sync_source(i);
            } else {
                self.enabled[i] = on;
            }
        }
        let end = self.extent().end_us;
        if self.playhead_us > end {
            self.seek_internal(end);
        }
    }

    pub fn playhead_us(&self) -> u64 {
        self.playhead_us
    }

    pub fn state(&self) -> PlayState {
        self.state
    }

    pub fn is_playing(&self) -> bool {
        self.state == PlayState::Playing
    }

    pub fn looping(&self) -> bool {
        self.looping
    }

    pub fn set_looping(&mut self, on: bool) {
        self.looping = on;
    }

    /// Timeline span of the enabled sources.
    pub fn extent(&self) -> TimeRange {
        self.merge.extent(&self.enabled)
    }

    /// Current speed factor, or `None` for "max".
    pub fn speed(&self) -> Option<f64> {
        SPEEDS.get(self.speed_index).copied()
    }

    pub fn speed_index(&self) -> usize {
        self.speed_index
    }

    pub fn set_speed_index(&mut self, index: usize) {
        self.speed_index = index.min(SPEEDS.len());
        self.carry = 0;
    }

    pub fn faster(&mut self) {
        self.set_speed_index(self.speed_index + 1);
    }

    pub fn slower(&mut self) {
        self.set_speed_index(self.speed_index.saturating_sub(1));
    }

    pub fn reset_speed(&mut self) {
        self.set_speed_index(SPEED_1X);
    }

    /// Text for the transport bar, e.g. `x2`, `x0.25` or `max`.
    pub fn speed_label(&self) -> String {
        match self.speed() {
            Some(f) => format!("x{f}"),
            None => "max".to_string(),
        }
    }

    /// Bus state of source `i` at the playhead, indexed by dense key id.
    pub fn monitor(&self, i: usize) -> &[KeyCursor] {
        &self.monitors[i]
    }

    /// State of one key in source `i`.
    pub fn key_state(&self, i: usize, key: MessageKey) -> Option<KeyCursor> {
        let dense = self.capture(i).key_id(key)?;
        self.monitors[i].get(dense as usize).copied()
    }

    /// Number of frames of source `i` at or before the playhead.
    pub fn cursor(&self, i: usize) -> usize {
        self.merge.source(i).cursor()
    }

    /// Playhead in the local time of source `i` (`None` before its start).
    pub fn local_time(&self, i: usize) -> Option<u64> {
        self.playhead_us.checked_sub(self.merge.source(i).shift_us())
    }

    pub fn play(&mut self) {
        let range = self.extent();
        if self.merge.is_empty() {
            return;
        }
        let live = self.has_live_source();
        if self.playhead_us >= range.end_us && !live {
            self.seek_internal(range.start_us);
        }
        self.state = PlayState::Playing;
        // Started where a live source ends, playback is with it from the start.
        self.following = live && self.playhead_us >= range.end_us;
    }

    pub fn pause(&mut self) {
        if self.state == PlayState::Playing {
            self.state = PlayState::Paused;
        }
        self.following = false;
    }

    pub fn toggle_play(&mut self) {
        if self.state == PlayState::Playing { self.pause() } else { self.play() }
    }

    /// Pause and rewind to the start.
    pub fn stop(&mut self) {
        self.seek_internal(0);
        self.state = PlayState::Stopped;
        self.following = false;
    }

    /// Whether a source that takes part in playback is still receiving frames.
    pub fn has_live_source(&self) -> bool {
        (0..self.merge.len()).any(|i| self.enabled[i] && self.merge.source(i).kind() == SourceKind::Live)
    }

    /// Whether playback is keeping up with a live source: what the playhead
    /// shows is what is on the bus. It does once it has reached the end of
    /// such a source, and until it is paused or moved away from there.
    pub fn is_following(&self) -> bool {
        self.state == PlayState::Playing && self.following && self.has_live_source()
    }

    /// Let `grow` extend the capture behind source `i`, of which `capture`
    /// is the caller's reference, and have the source read the result.
    ///
    /// The source gives up its own reference while that happens, so that a
    /// capture nobody else holds grows in place. Whoever else does hold it
    /// (a worker thread reading it) keeps the version it has: the capture is
    /// then copied once, and it is the copy that grows.
    pub fn grow<R>(&mut self, i: usize, capture: &mut Arc<Capture>, grow: impl FnOnce(&mut Capture) -> R) -> R {
        drop(self.merge.source_mut(i).swap_capture(Arc::clone(&VACANT)));
        let result = grow(Arc::make_mut(capture));
        self.merge.source_mut(i).swap_capture(Arc::clone(capture));
        result
    }

    /// Advance the virtual clock by `wall_elapsed * speed` and apply every
    /// frame up to the new playhead. Returns true when anything changed.
    pub fn tick(&mut self, wall_elapsed: Duration) -> bool {
        if self.state != PlayState::Playing {
            return false;
        }
        let range = self.extent();
        let live = self.has_live_source();
        let mut target = match SPEED_RATIOS.get(self.speed_index) {
            // With a live source, time is what that source says it is.
            _ if self.following && live => range.end_us,
            Some(&(num, den)) => {
                let total = wall_elapsed.as_nanos() * num as u128 + self.carry as u128;
                let unit = den as u128 * 1000;
                self.carry = (total % unit) as u64;
                self.playhead_us.saturating_add((total / unit).min(u64::MAX as u128) as u64)
            }
            None => {
                // As fast as possible: bound the work per tick by frame count.
                let mut t = range.end_us;
                for i in 0..self.merge.len() {
                    if !self.enabled[i] {
                        continue;
                    }
                    let src = self.merge.source(i);
                    if let Some(ts) = src.frame_time(src.cursor() + MAX_SPEED_FRAMES_PER_TICK - 1) {
                        t = t.min(ts);
                    }
                }
                t.max(self.playhead_us)
            }
        };
        let at_end = target >= range.end_us;
        if at_end {
            target = range.end_us;
        }
        let moved = target != self.playhead_us;
        self.advance_to(target);
        if at_end {
            self.carry = 0;
            if live {
                // Caught up with a live source: stay with it.
                self.following = true;
            } else if self.looping && range.duration_us() > 0 {
                self.seek_internal(range.start_us);
                return true;
            } else {
                self.state = PlayState::Paused;
                return true;
            }
        }
        moved
    }

    /// Apply all frames up to `target` (which must not be before the playhead).
    fn advance_to(&mut self, target: u64) {
        self.scratch.clear();
        let mut scratch = std::mem::take(&mut self.scratch);
        // Sources report errors only for live inputs; a failed poll simply delivers nothing.
        let _ = self.merge.poll(target, &self.enabled, &mut scratch);
        for m in &scratch {
            self.apply(m.source, m.index, &m.frame);
        }
        self.scratch = scratch;
        self.playhead_us = target;
    }

    fn apply(&mut self, source: usize, index: usize, frame: &Frame) {
        if frame.kind == FrameKind::Error {
            return;
        }
        let Some(dense) = self.merge.source(source).capture().key_id(frame.key) else { return };
        let monitor = &mut self.monitors[source];
        if dense as usize >= monitor.len() {
            monitor.resize(dense as usize + 1, KeyCursor::EMPTY);
        }
        monitor[dense as usize].apply(index as u32, frame);
    }

    /// Rebuild the monitor of source `i` for its current cursor.
    fn rebuild_monitor(&mut self, i: usize) {
        let src = self.merge.source(i);
        let cursor = src.cursor();
        let mut monitor = std::mem::take(&mut self.monitors[i]);
        src.capture().cursors_at(cursor, &mut monitor);
        self.monitors[i] = monitor;
    }

    /// Bring source `i` to the playhead.
    fn sync_source(&mut self, i: usize) {
        let _ = self.merge.source_mut(i).seek(self.playhead_us);
        self.rebuild_monitor(i);
    }

    fn seek_internal(&mut self, target: u64) {
        self.playhead_us = target;
        self.carry = 0;
        for i in 0..self.merge.len() {
            if self.enabled[i] {
                self.sync_source(i);
            }
        }
    }

    /// Jump to a timeline position (clamped to the extent).
    pub fn seek(&mut self, target_us: u64) {
        let range = self.extent();
        self.seek_internal(target_us.min(range.end_us));
        if self.state == PlayState::Stopped {
            self.state = PlayState::Paused;
        }
        // Anywhere but the end of a live source is behind it.
        self.following = self.following && target_us >= range.end_us;
    }

    /// Jump relative to the playhead.
    pub fn seek_by(&mut self, delta_us: i64) {
        let target = if delta_us >= 0 {
            self.playhead_us.saturating_add(delta_us as u64)
        } else {
            self.playhead_us.saturating_sub(delta_us.unsigned_abs())
        };
        self.seek(target);
    }

    /// Step one frame forwards or backwards in merged order. Pauses playback.
    /// Returns false at either end.
    pub fn step_frame(&mut self, forward: bool) -> bool {
        self.pause_for_step();
        if forward {
            let Some((i, ts)) = self.merge.next_frame(&self.enabled) else { return false };
            let index = self.merge.source(i).cursor();
            let frame = self.merge.source(i).capture().frames[index];
            self.merge.source_mut(i).set_cursor(index + 1);
            self.apply(i, index, &frame);
            self.playhead_us = ts;
        } else {
            let Some((i, _)) = self.merge.prev_frame(&self.enabled) else { return false };
            let index = self.merge.source(i).cursor() - 1;
            self.merge.source_mut(i).set_cursor(index);
            self.rebuild_monitor(i);
            self.playhead_us = self.merge.prev_frame(&self.enabled).map_or(0, |(_, ts)| ts);
        }
        self.carry = 0;
        true
    }

    /// Step to the next or previous frame of `key` in source `source`.
    /// Other sources follow by time. Returns false when there is none.
    pub fn step_key(&mut self, source: usize, key: MessageKey, forward: bool) -> bool {
        self.pause_for_step();
        if source >= self.merge.len() || !self.enabled[source] {
            return false;
        }
        let src = self.merge.source(source);
        let cursor = src.cursor() as u32;
        let Some(index) = src.capture().index(key) else { return false };
        let target = if forward {
            let p = index.partition_point(|&i| i < cursor);
            index.get(p).copied()
        } else {
            // Strictly before the most recently applied frame.
            let p = index.partition_point(|&i| i + 1 < cursor);
            p.checked_sub(1).map(|p| index[p])
        };
        match target {
            Some(frame_index) => {
                self.seek_to_frame(source, frame_index as usize);
                true
            }
            None => false,
        }
    }

    /// Position the playhead exactly on frame `index` of `source`: that
    /// frame is the last one applied there; other sources follow by time.
    pub fn seek_to_frame(&mut self, source: usize, index: usize) {
        let Some(ts) = self.merge.source(source).frame_time(index) else { return };
        self.playhead_us = ts;
        self.carry = 0;
        for i in 0..self.merge.len() {
            if !self.enabled[i] {
                continue;
            }
            if i == source {
                self.merge.source_mut(i).set_cursor(index + 1);
                self.rebuild_monitor(i);
            } else {
                self.sync_source(i);
            }
        }
        if self.state == PlayState::Stopped {
            self.state = PlayState::Paused;
        }
    }

    fn pause_for_step(&mut self) {
        if self.state != PlayState::Paused {
            self.state = PlayState::Paused;
        }
        self.following = false;
    }

    /// Snapshot of the transport state.
    pub fn transport(&self) -> Transport {
        Transport {
            playhead_us: self.playhead_us,
            state: self.state,
            speed_index: self.speed_index,
            looping: self.looping,
            following: self.following,
        }
    }

    /// Restore a transport snapshot (the playhead is clamped to the extent).
    pub fn restore(&mut self, t: Transport) {
        self.speed_index = t.speed_index.min(SPEEDS.len());
        self.looping = t.looping;
        let end = self.extent().end_us;
        // What was keeping up with a live source goes on doing so, wherever that source is by now.
        self.following = t.following && t.state == PlayState::Playing && self.has_live_source();
        self.seek_internal(if self.following { end } else { t.playhead_us.min(end) });
        self.state = if self.merge.is_empty() { PlayState::Stopped } else { t.state };
    }

    /// Change a source's timeline shift and resynchronise it.
    pub fn set_shift(&mut self, source: usize, shift_us: u64) {
        self.merge.source_mut(source).set_shift_us(shift_us);
        let end = self.extent().end_us;
        if self.playhead_us > end {
            self.playhead_us = end;
        }
        let playhead = self.playhead_us;
        self.seek_internal(playhead);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CHECKPOINT_INTERVAL, CaptureBuilder};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const A: MessageKey = MessageKey::standard(0x100);
    const B: MessageKey = MessageKey::standard(0x200);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// 0x100 every 10 ms with a counter payload, 0x200 every 25 ms static.
    fn simple(id: u32, dur_ms: u64) -> Arc<Capture> {
        let mut b = CaptureBuilder::new();
        let mut t = 0;
        while t <= dur_ms {
            if t % 10 == 0 {
                b.data(t * 1000, A, &[(t / 10) as u8]);
            }
            if t % 25 == 0 {
                b.data(t * 1000, B, &[0xAA]);
            }
            t += 5;
        }
        Arc::new(b.build(CaptureId(id), "simple"))
    }

    fn engine(caps: &[(Arc<Capture>, u64)]) -> Engine {
        Engine::new(
            caps.iter()
                .map(|(c, shift)| Box::new(CaptureSource::new(c.clone(), *shift)) as Box<dyn FrameSource>)
                .collect(),
        )
    }

    fn counts(e: &Engine, source: usize) -> (u32, u32) {
        (e.key_state(source, A).map_or(0, |k| k.count), e.key_state(source, B).map_or(0, |k| k.count))
    }

    #[test]
    fn clock_advances_by_wall_time_times_speed() {
        let cap = simple(1, 1000);
        let mut e = engine(&[(cap, 0)]);
        assert_eq!(e.state(), PlayState::Stopped);
        assert!(!e.tick(ms(100)), "stopped engine must not move");
        e.play();
        assert!(e.tick(ms(100)));
        assert_eq!(e.playhead_us(), 100_000);
        // Frames at t=0..=100 ms: 0x100 x11, 0x200 x5.
        assert_eq!(counts(&e, 0), (11, 5));

        e.faster(); // x2
        assert_eq!(e.speed(), Some(2.0));
        e.tick(ms(100));
        assert_eq!(e.playhead_us(), 300_000);

        e.set_speed_index(3); // x0.5
        e.tick(ms(100));
        assert_eq!(e.playhead_us(), 350_000);
        e.reset_speed();
        assert_eq!(e.speed(), Some(1.0));
        assert_eq!(e.speed_label(), "x1");
        e.pause();
        assert!(!e.tick(ms(100)));
        assert_eq!(e.playhead_us(), 350_000);
    }

    #[test]
    fn slow_speeds_accumulate_fractions() {
        let cap = simple(1, 1000);
        let mut e = engine(&[(cap, 0)]);
        e.set_speed_index(0); // x0.01
        e.play();
        // 33 µs of wall time at 0.01x is 0.33 µs: nothing visible for two ticks.
        for _ in 0..100 {
            e.tick(Duration::from_micros(33));
        }
        assert_eq!(e.playhead_us(), 33);
    }

    #[test]
    fn speed_limits_and_max() {
        let cap = simple(1, 1000);
        let mut e = engine(&[(cap.clone(), 0)]);
        for _ in 0..20 {
            e.slower();
        }
        assert_eq!(e.speed(), Some(0.01));
        for _ in 0..20 {
            e.faster();
        }
        assert_eq!(e.speed(), None);
        assert_eq!(e.speed_label(), "max");
        e.play();
        // Max speed finishes a small capture in one tick regardless of wall time.
        e.tick(Duration::ZERO);
        assert_eq!(e.playhead_us(), cap.duration_us);
        assert_eq!(e.state(), PlayState::Paused);
        assert_eq!(e.cursor(0), cap.frames.len());
    }

    #[test]
    fn playback_ends_paused_at_last_frame_then_restarts() {
        let cap = simple(1, 100);
        let mut e = engine(&[(cap.clone(), 0)]);
        e.play();
        assert!(e.tick(ms(5000)));
        assert_eq!(e.state(), PlayState::Paused);
        assert_eq!(e.playhead_us(), 100_000);
        assert_eq!(e.cursor(0), cap.frames.len());
        // Play again from the end restarts at the beginning.
        e.play();
        assert_eq!(e.playhead_us(), 0);
        assert_eq!(e.state(), PlayState::Playing);
        e.stop();
        assert_eq!(e.state(), PlayState::Stopped);
        assert_eq!(e.playhead_us(), 0);
    }

    #[test]
    fn looping_wraps_around() {
        let cap = simple(1, 100);
        let mut e = engine(&[(cap, 0)]);
        e.set_looping(true);
        e.play();
        e.tick(ms(150));
        assert_eq!(e.state(), PlayState::Playing);
        assert_eq!(e.playhead_us(), 0);
        // Only the frames at t = 0 are applied after the wrap.
        assert_eq!(counts(&e, 0), (1, 1));
        e.tick(ms(50));
        assert_eq!(e.playhead_us(), 50_000);
        assert_eq!(counts(&e, 0), (6, 3));
    }

    #[test]
    fn seek_rebuilds_state_in_both_directions() {
        let cap = simple(1, 1000);
        let mut e = engine(&[(cap.clone(), 0)]);
        e.seek(500_000);
        assert_eq!(e.state(), PlayState::Paused);
        assert_eq!(counts(&e, 0), (51, 21));
        let last = e.key_state(0, A).unwrap();
        assert_eq!(cap.data_at(last.last_data), &[50]);
        e.seek(95_000);
        assert_eq!(counts(&e, 0), (10, 4));
        e.seek_by(-1_000_000);
        assert_eq!(e.playhead_us(), 0);
        assert_eq!(counts(&e, 0), (1, 1));
        e.seek_by(10_000_000);
        assert_eq!(e.playhead_us(), 1_000_000);
        assert_eq!(e.cursor(0), cap.frames.len());
        // Static key: last change stays at its first frame.
        let b = e.key_state(0, B).unwrap();
        assert_eq!(cap.frames[b.last_change as usize].ts_us, 0);
        assert_eq!(cap.frames[b.last as usize].ts_us, 1_000_000);
    }

    #[test]
    fn seek_across_checkpoints_matches_continuous_play() {
        let mut b = CaptureBuilder::new();
        let n = CHECKPOINT_INTERVAL * 2 + 500;
        for i in 0..n {
            b.data(i as u64 * 10, MessageKey::standard(0x100 + (i % 5) as u32), &[(i / 97) as u8]);
        }
        let cap = Arc::new(b.build(CaptureId(1), "long"));
        let mut played = engine(&[(cap.clone(), 0)]);
        played.play();
        let mut jumped = engine(&[(cap.clone(), 0)]);
        for target in [10u64, 250_000, 330_000, 660_005] {
            // Arrive by continuous playback in uneven ticks.
            while played.playhead_us() < target {
                let remaining = target - played.playhead_us();
                played.tick(Duration::from_micros(remaining.min(7_777)));
            }
            // Jump there from far away (forces checkpoint restore + replay).
            jumped.seek(cap.duration_us);
            jumped.seek(target);
            assert_eq!(played.playhead_us(), target);
            assert_eq!(played.monitor(0), jumped.monitor(0), "target {target}");
            assert_eq!(played.cursor(0), jumped.cursor(0));
        }
    }

    #[test]
    fn step_frame_walks_every_frame_and_back() {
        let cap = simple(1, 50);
        let mut e = engine(&[(cap.clone(), 0)]);
        // At t=0 both keys have a frame: stepping applies them one at a time.
        e.stop();
        e.merge.source_mut(0).set_cursor(0);
        e.rebuild_monitor(0);
        assert!(e.step_frame(true));
        assert_eq!(e.cursor(0), 1);
        assert_eq!(e.playhead_us(), 0);
        assert_eq!(e.state(), PlayState::Paused);
        let mut steps = 1;
        while e.step_frame(true) {
            steps += 1;
            assert_eq!(e.playhead_us(), cap.frames[e.cursor(0) - 1].ts_us);
        }
        assert_eq!(steps, cap.frames.len());
        assert!(!e.step_frame(true));
        // Walk all the way back; state always equals a rebuild at that position.
        let mut expect = Vec::new();
        while e.step_frame(false) {
            cap.cursors_at(e.cursor(0), &mut expect);
            assert_eq!(e.monitor(0), expect.as_slice());
        }
        assert_eq!(e.cursor(0), 0);
        assert_eq!(e.playhead_us(), 0);
        assert!(!e.step_frame(false));
    }

    #[test]
    fn step_key_moves_between_frames_of_one_id() {
        let cap = simple(1, 100);
        let mut e = engine(&[(cap.clone(), 0)]);
        e.seek(30_000);
        assert!(e.step_key(0, B, true));
        assert_eq!(e.playhead_us(), 50_000);
        assert!(e.step_key(0, B, true));
        assert_eq!(e.playhead_us(), 75_000);
        assert!(e.step_key(0, B, false));
        assert_eq!(e.playhead_us(), 50_000);
        assert!(e.step_key(0, B, false));
        assert_eq!(e.playhead_us(), 25_000);
        assert!(e.step_key(0, B, false));
        assert_eq!(e.playhead_us(), 0);
        assert!(!e.step_key(0, B, false));
        assert!(!e.step_key(0, MessageKey::standard(0x7FF), true));
        // The stepped-to frame is the last one applied.
        e.step_key(0, A, true);
        let st = e.key_state(0, A).unwrap();
        assert_eq!(st.last as usize, e.cursor(0) - 1);
    }

    #[test]
    fn merge_orders_frames_across_sources_with_offsets() {
        let mut b1 = CaptureBuilder::new();
        for t in [0u64, 10, 20, 30] {
            b1.data(t, A, &[t as u8]);
        }
        let mut b2 = CaptureBuilder::new();
        for t in [0u64, 10, 20] {
            b2.data(t, B, &[t as u8]);
        }
        let c1 = Arc::new(b1.build(CaptureId(1), "one"));
        let c2 = Arc::new(b2.build(CaptureId(2), "two"));
        // Second capture shifted by 5 µs: frames interleave; then by 10: ties.
        for (shift, expect) in [
            (5u64, vec![(0, 0), (1, 5), (0, 10), (1, 15), (0, 20), (1, 25), (0, 30)]),
            (10, vec![(0, 0), (0, 10), (1, 10), (0, 20), (1, 20), (0, 30), (1, 30)]),
        ] {
            let mut m = MergeSource::new(vec![
                Box::new(CaptureSource::new(c1.clone(), 0)),
                Box::new(CaptureSource::new(c2.clone(), shift)),
            ]);
            let mut out = Vec::new();
            m.poll(12, &[true, true], &mut out).unwrap();
            m.poll(1000, &[true, true], &mut out).unwrap();
            let got: Vec<(usize, u64)> = out.iter().map(|f| (f.source, f.frame.ts_us)).collect();
            assert_eq!(got, expect, "shift {shift}");
            // Indices refer to each source's own capture.
            let idx: Vec<usize> = out.iter().filter(|f| f.source == 1).map(|f| f.index).collect();
            assert_eq!(idx, vec![0, 1, 2]);
            assert_eq!(m.extent(&[true, true]), TimeRange { start_us: 0, end_us: 30.max(20 + shift) });
            assert_eq!(m.extent(&[false, true]), TimeRange { start_us: shift, end_us: 20 + shift });
        }
        // Disabled sources deliver nothing.
        let mut m = MergeSource::new(vec![Box::new(CaptureSource::new(c1, 0)), Box::new(CaptureSource::new(c2, 0))]);
        let mut out = Vec::new();
        m.poll(1000, &[false, true], &mut out).unwrap();
        assert!(out.iter().all(|f| f.source == 1) && out.len() == 3);
    }

    #[test]
    fn engine_plays_shifted_captures_together() {
        let c1 = simple(1, 100);
        let c2 = simple(2, 100);
        let mut e = engine(&[(c1, 0), (c2, 50_000)]);
        assert_eq!(e.extent(), TimeRange { start_us: 0, end_us: 150_000 });
        e.play();
        e.tick(ms(40));
        assert_eq!(counts(&e, 0), (5, 2));
        assert_eq!(counts(&e, 1), (0, 0));
        assert_eq!(e.local_time(1), None);
        e.tick(ms(30));
        assert_eq!(e.local_time(1), Some(20_000));
        assert_eq!(counts(&e, 1), (3, 1));
        e.tick(ms(1000));
        assert_eq!(e.playhead_us(), 150_000);
        assert_eq!(e.state(), PlayState::Paused);
        // First capture froze at its last state while the second continued.
        assert_eq!(counts(&e, 0), (11, 5));
        assert_eq!(counts(&e, 1), (11, 5));

        // Changing the shift resynchronises.
        e.seek(60_000);
        e.set_shift(1, 0);
        assert_eq!(counts(&e, 1), (7, 3));
        assert_eq!(e.extent().end_us, 100_000);
    }

    #[test]
    fn merged_stepping_interleaves_sources_and_reverses_exactly() {
        let c1 = simple(1, 30);
        let c2 = simple(2, 30);
        let mut e = engine(&[(c1.clone(), 0), (c2.clone(), 5_000)]);
        e.stop();
        for i in 0..2 {
            e.merge.source_mut(i).set_cursor(0);
            e.rebuild_monitor(i);
        }
        let mut forward = Vec::new();
        while e.step_frame(true) {
            forward.push((e.cursor(0), e.cursor(1), e.playhead_us()));
        }
        assert_eq!(forward.len(), c1.frames.len() + c2.frames.len());
        assert!(forward.windows(2).all(|w| w[0].2 <= w[1].2), "time never goes backwards");
        // Stepping back visits the same positions in reverse.
        let mut backward = vec![*forward.last().unwrap()];
        while e.step_frame(false) {
            backward.push((e.cursor(0), e.cursor(1), e.playhead_us()));
        }
        backward.pop(); // the state before any frame
        backward.reverse();
        assert_eq!(
            backward.iter().map(|b| (b.0, b.1)).collect::<Vec<_>>(),
            forward.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn disabled_sources_are_ignored_until_enabled() {
        let c1 = simple(1, 100);
        let c2 = simple(2, 200);
        let mut e = engine(&[(c1, 0), (c2, 0)]);
        e.set_enabled(&[true, false]);
        assert_eq!(e.extent().end_us, 100_000);
        e.play();
        e.tick(ms(60));
        assert_eq!(counts(&e, 0), (7, 3));
        e.set_enabled(&[true, true]);
        // The newly enabled source is brought to the playhead.
        assert_eq!(counts(&e, 1), (7, 3));
        assert_eq!(e.extent().end_us, 200_000);
        e.tick(ms(1000));
        assert_eq!(e.playhead_us(), 200_000);
        // Narrowing the selection clamps the playhead.
        e.set_enabled(&[true, false]);
        assert_eq!(e.playhead_us(), 100_000);
    }

    #[test]
    fn shift_computation() {
        // First-frame alignment: only manual offsets matter.
        assert_eq!(compute_shifts(&[(1000, 0), (5000, 0)], TimeAlign::FirstFrame), vec![0, 0]);
        assert_eq!(compute_shifts(&[(1000, 0), (5000, -250)], TimeAlign::FirstFrame), vec![250, 0]);
        assert_eq!(compute_shifts(&[(1000, 300), (5000, 100)], TimeAlign::FirstFrame), vec![200, 0]);
        // Absolute alignment keeps real start differences.
        assert_eq!(compute_shifts(&[(1000, 0), (5000, 0)], TimeAlign::Absolute), vec![0, 4000]);
        assert_eq!(compute_shifts(&[(1000, 0), (5000, -4500)], TimeAlign::Absolute), vec![500, 0]);
        assert_eq!(compute_shifts(&[(7, 123)], TimeAlign::Absolute), vec![0]);
        assert!(compute_shifts(&[], TimeAlign::Absolute).is_empty());
    }

    /// A stand-in for a live bus: frames of a prepared capture become
    /// visible as the test "receives" them.
    struct MockLive {
        capture: Arc<Capture>,
        available: Arc<AtomicUsize>,
        cursor: usize,
    }

    impl FrameSource for MockLive {
        fn id(&self) -> CaptureId {
            self.capture.id
        }
        fn kind(&self) -> SourceKind {
            SourceKind::Live
        }
        fn capture(&self) -> &Capture {
            &self.capture
        }
        fn shift_us(&self) -> u64 {
            0
        }
        fn set_shift_us(&mut self, _: u64) {}
        fn cursor(&self) -> usize {
            self.cursor
        }
        fn set_cursor(&mut self, index: usize) {
            self.cursor = index.min(self.available.load(Ordering::Relaxed));
        }
        fn poll(&mut self, until_us: u64, out: &mut Vec<Frame>) -> Result<(), SourceError> {
            let avail = self.available.load(Ordering::Relaxed);
            while self.cursor < avail && self.capture.frames[self.cursor].ts_us <= until_us {
                out.push(self.capture.frames[self.cursor]);
                self.cursor += 1;
            }
            Ok(())
        }
        fn seek(&mut self, ts_us: u64) -> Result<(), SourceError> {
            self.cursor = self.capture.position_at(ts_us).min(self.available.load(Ordering::Relaxed));
            Ok(())
        }
        fn extent(&self) -> TimeRange {
            let avail = self.available.load(Ordering::Relaxed);
            TimeRange { start_us: 0, end_us: avail.checked_sub(1).map_or(0, |i| self.capture.frames[i].ts_us) }
        }
    }

    #[test]
    fn live_source_grows_during_playback() {
        let cap = simple(1, 200);
        let available = Arc::new(AtomicUsize::new(0));
        let mut e =
            Engine::new(vec![Box::new(MockLive { capture: cap.clone(), available: available.clone(), cursor: 0 })]);
        e.play();
        e.tick(ms(50));
        // Nothing received yet: the engine waits at the live edge, still playing.
        assert_eq!(e.playhead_us(), 0);
        assert_eq!(e.state(), PlayState::Playing);
        assert_eq!(counts(&e, 0), (0, 0));

        assert!(e.is_following());

        // 100 ms worth of frames arrive: playback that waited for them is with them at once,
        // whatever time has passed here in the meantime.
        available.store(cap.position_at(100_000), Ordering::Relaxed);
        assert_eq!(e.extent().end_us, 100_000);
        e.tick(ms(60));
        assert_eq!(e.playhead_us(), 100_000);
        assert_eq!(e.state(), PlayState::Playing);
        assert_eq!(counts(&e, 0), (11, 5));
        // Nothing new: nothing moves.
        assert!(!e.tick(ms(500)));
        assert!(e.is_following());

        // The buffered part can be rewound and replayed like a file, at the speed of the clock,
        // while more arrives.
        e.seek(20_000);
        assert!(!e.is_following());
        assert_eq!(counts(&e, 0), (3, 1));
        available.store(cap.frames.len(), Ordering::Relaxed);
        e.tick(ms(40));
        assert_eq!(e.playhead_us(), 60_000);
        assert_eq!(counts(&e, 0), (7, 3));
        assert!(!e.is_following());
        // Running into the live edge is catching up: from there on playback stays with it.
        e.tick(ms(1000));
        assert_eq!(e.playhead_us(), 200_000);
        assert_eq!(e.cursor(0), cap.frames.len());
        assert_eq!(e.state(), PlayState::Playing);
        assert!(e.is_following());
        // Pausing lets go; playing again from the edge is following again.
        e.pause();
        assert!(!e.is_following());
        e.play();
        assert!(e.is_following());
        e.step_frame(false);
        assert!(!e.is_following());
    }

    /// `n` frames from `start_us`, 1 ms apart: `A` counting up, every fourth one `B` instead.
    fn arrivals(start_us: u64, n: u64) -> crate::capture::FrameBatch {
        let mut batch = crate::capture::FrameBatch::new();
        for i in 0..n {
            let key = if i % 4 == 3 { B } else { A };
            batch.push(start_us + i * 1000, key, FrameKind::Data, 0, 1, &[(i / 2) as u8]);
        }
        batch
    }

    #[test]
    fn a_recording_in_progress_is_played_as_it_grows() {
        const T0: u64 = 1_700_000_000_000_000;
        let mut cap = Arc::new(Capture::live(CaptureId(1), "can0", "can0.log".into(), "can0"));
        let mut e = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0))]);
        assert!(e.has_live_source());
        // Nothing received yet: playback waits at the start.
        e.play();
        assert!(!e.tick(ms(50)));
        assert_eq!((e.playhead_us(), e.state(), e.extent().end_us), (0, PlayState::Playing, 0));
        assert!(e.is_following());

        // 100 frames arrive. Nobody else holds the capture, so it grows where it is.
        let before = Arc::as_ptr(&cap);
        assert_eq!(e.grow(0, &mut cap, |c| c.append(&arrivals(T0, 100))), 100);
        assert_eq!(Arc::as_ptr(&cap), before);
        assert_eq!(Arc::strong_count(&cap), 2, "the engine reads the same capture again");
        assert_eq!(e.capture(0).frames.len(), 100);
        assert_eq!(e.extent().end_us, 99_000);
        // Playback that was waiting is where the news is, however little time passed here.
        // Keys that did not exist when the engine was made are tracked like any other.
        assert!(e.tick(ms(1)));
        assert_eq!((e.playhead_us(), e.state()), (99_000, PlayState::Playing));
        assert_eq!(counts(&e, 0), (75, 25));
        assert!(e.is_following());

        // The bus goes quiet: time goes on, and the playhead with it.
        e.grow(0, &mut cap, |c| c.heard_until(T0 + 400_000));
        assert_eq!(e.extent().end_us, 400_000);
        e.tick(ms(1000));
        assert_eq!(e.playhead_us(), 400_000);
        assert!(e.is_following());

        // Someone else is reading the capture (a worker thread, say): they keep
        // what they have, and the capture that grows is a copy.
        let reader = cap.clone();
        e.grow(0, &mut cap, |c| c.append(&arrivals(T0 + 500_000, 40_000)));
        assert_ne!(Arc::as_ptr(&cap), Arc::as_ptr(&reader));
        assert_eq!((reader.frames.len(), cap.frames.len()), (100, 40_100));
        assert!(std::ptr::eq(e.capture(0), &*cap));
        drop(reader);

        // What has been received can be paused, rewound and replayed like a file,
        // across checkpoints, while more arrives.
        e.pause();
        assert!(!e.is_following());
        e.seek(50_000);
        assert_eq!(counts(&e, 0), (39, 12));
        e.play();
        e.tick(ms(10));
        assert_eq!(e.playhead_us(), 60_000, "behind the bus, time passes as the clock says");
        assert!(!e.is_following());
        e.pause();
        e.grow(0, &mut cap, |c| c.append(&arrivals(T0 + 41_000_000, 10)));
        assert_eq!(e.extent().end_us, 41_009_000);
        e.seek(u64::MAX);
        assert_eq!(e.cursor(0), 40_110);
        let mut expect = Vec::new();
        cap.cursors_at(40_110, &mut expect);
        assert_eq!(e.monitor(0), expect.as_slice());
        e.seek(20_000_000);
        cap.cursors_at(e.cursor(0), &mut expect);
        assert_eq!(e.monitor(0), expect.as_slice());
        // Playing from behind catches up and then follows again; looping does not apply.
        e.set_looping(true);
        e.set_speed_index(SPEEDS.len());
        e.play();
        e.tick(ms(1));
        assert_eq!(e.playhead_us(), 41_009_000);
        assert!(e.is_following());

        // The recording ends: the source is a finished capture from then on.
        e.set_looping(false);
        e.grow(0, &mut cap, |c| c.seal());
        assert!(!e.has_live_source() && !e.is_following());
        e.tick(ms(10));
        assert_eq!(e.state(), PlayState::Paused);
        // Rebuilding the engine from the capture gives the same state.
        let mut again = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0))]);
        again.restore(e.transport());
        assert_eq!(again.monitor(0), e.monitor(0));

        // An engine rebuilt while playback follows a recording goes on following it.
        let mut cap = Arc::new(Capture::live(CaptureId(2), "can1", "can1.log".into(), "can1"));
        let mut e = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0))]);
        e.play();
        e.grow(0, &mut cap, |c| c.append(&arrivals(T0, 10)));
        e.tick(ms(1));
        let transport = e.transport();
        assert!(transport.following);
        drop(e);
        Arc::make_mut(&mut cap).append(&arrivals(T0 + 50_000, 10));
        let mut e = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0))]);
        e.restore(transport);
        assert!(e.is_following());
        assert_eq!((e.playhead_us(), e.cursor(0)), (59_000, 20));
        // One that was behind stays where it was.
        e.seek(5_000);
        let mut behind = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0))]);
        behind.restore(e.transport());
        assert_eq!((behind.playhead_us(), behind.is_following()), (5_000, false));
    }

    #[test]
    fn transport_snapshot_restores_into_a_new_engine() {
        let cap = simple(1, 1000);
        let mut e = engine(&[(cap.clone(), 0)]);
        e.set_looping(true);
        e.faster();
        e.seek(300_000);
        e.play();
        let t = e.transport();
        let mut e2 = engine(&[(cap.clone(), 0), (simple(2, 100), 0)]);
        e2.restore(t);
        assert_eq!(e2.transport(), t);
        assert_eq!(counts(&e2, 0), (31, 13));
        // A shorter engine clamps the playhead.
        let mut e3 = engine(&[(simple(3, 100), 0)]);
        e3.restore(t);
        assert_eq!(e3.playhead_us(), 100_000);
        let mut empty = Engine::new(Vec::new());
        empty.restore(t);
        assert_eq!(empty.state(), PlayState::Stopped);
    }

    #[test]
    fn empty_engine_is_inert() {
        let mut e = Engine::new(Vec::new());
        e.play();
        assert_eq!(e.state(), PlayState::Stopped);
        assert!(!e.tick(ms(10)));
        assert!(!e.step_frame(true));
        assert_eq!(e.extent(), TimeRange::default());
        e.seek(100);
        assert_eq!(e.playhead_us(), 0);
    }
}
