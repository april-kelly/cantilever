//! Captures: parsed logs with their per-message index, statistics and
//! playback checkpoints.
//!
//! A capture built from a file is immutable. One that is recorded live
//! ([`Capture::live`]) takes in frames as they arrive and is complete after
//! each of them, so that everything that reads a capture reads a live one the
//! same way; once [sealed](Capture::seal) it is immutable too.

use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::frame::{CANFD_MAX_DLEN, Frame, FrameKind, KeyMap, MessageKey, flags};
use crate::parser::{self, ParseError, ParseOptions, ParsedLog, TimestampMode};
use crate::stats::{MessageStats, StatsAccum, compute_stats, frame_bus_bits};

/// Identifies a capture within a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct CaptureId(pub u32);

/// Sentinel for "no frame yet" in [`KeyCursor`].
pub const NONE: u32 = u32::MAX;

/// A snapshot of the playback-relevant state is stored every this many frames.
pub const CHECKPOINT_INTERVAL: usize = 32_768;

/// Per-key playback state: what the bus looked like for one key after a
/// given number of frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyCursor {
    /// Most recent frame of any kind, or [`NONE`].
    pub last: u32,
    /// Most recent data frame, or [`NONE`].
    pub last_data: u32,
    /// Most recent data frame whose payload differed from its predecessor.
    pub last_change: u32,
    /// Frames seen so far.
    pub count: u32,
}

impl KeyCursor {
    pub const EMPTY: KeyCursor = KeyCursor { last: NONE, last_data: NONE, last_change: NONE, count: 0 };

    #[inline]
    pub fn apply(&mut self, index: u32, frame: &Frame) {
        self.last = index;
        self.count += 1;
        if frame.kind == FrameKind::Data {
            self.last_data = index;
            if frame.flags & flags::CHANGED != 0 {
                self.last_change = index;
            }
        }
    }
}

impl Default for KeyCursor {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// A frame as it was received: when, what, and its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received<'a> {
    /// Microseconds since the epoch.
    pub abs_us: u64,
    pub key: MessageKey,
    pub kind: FrameKind,
    /// See [`flags`]. Whether the payload changed is not known yet.
    pub flags: u8,
    /// Payload length in bytes; for remote frames the requested DLC.
    pub len: u8,
    /// Empty for remote frames.
    pub data: &'a [u8],
}

impl Received<'_> {
    /// Append the frame as the line `candump -L` would write for it.
    pub fn write_log_line(&self, iface: &str, out: &mut String) {
        let frame =
            Frame { ts_us: 0, data_off: 0, key: self.key, iface: 0, kind: self.kind, len: self.len, flags: self.flags };
        parser::format_log_line(self.abs_us, iface, &frame, self.data, out);
    }
}

/// Frames in the order they arrived from a bus, before they are part of a
/// capture: what a reader hands over at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameBatch {
    frames: Vec<Arrival>,
    payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Arrival {
    abs_us: u64,
    /// Where the payload starts in the batch.
    off: usize,
    key: MessageKey,
    kind: FrameKind,
    len: u8,
    flags: u8,
}

impl FrameBatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a frame received at `abs_us` (microseconds since the epoch).
    /// `len` is the payload length, or the requested DLC of a remote frame;
    /// a data or error frame carries no more than `data` holds.
    pub fn push(&mut self, abs_us: u64, key: MessageKey, kind: FrameKind, flags: u8, len: u8, data: &[u8]) {
        let (len, stored) = match kind {
            FrameKind::Remote => (len, 0),
            _ => {
                let n = (len as usize).min(data.len()).min(CANFD_MAX_DLEN);
                (n as u8, n)
            }
        };
        let off = self.payload.len();
        self.payload.extend_from_slice(&data[..stored]);
        self.frames.push(Arrival { abs_us, off, key, kind, len, flags: flags & !flags::CHANGED });
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.payload.clear();
    }

    /// The frames, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = Received<'_>> + '_ {
        self.frames.iter().map(|a| {
            let stored = if a.kind == FrameKind::Remote { 0 } else { a.len as usize };
            Received {
                abs_us: a.abs_us,
                key: a.key,
                kind: a.kind,
                flags: a.flags,
                len: a.len,
                data: &self.payload[a.off..a.off + stored],
            }
        })
    }
}

/// What a capture that is still receiving frames keeps besides what it
/// shows: enough to take in the next frame without looking at the earlier
/// ones again.
#[derive(Clone, Debug, Default)]
struct Growth {
    /// Per dense key id, the state after every frame so far.
    cursors: Vec<KeyCursor>,
    /// Per dense key id, the running state behind its statistics.
    accum: Vec<StatsAccum>,
    /// When the bus was last heard from, frame or not (microseconds since the epoch).
    heard_abs_us: u64,
}

/// A parsed log file, or a recording in progress.
#[derive(Clone)]
pub struct Capture {
    pub id: CaptureId,
    pub path: PathBuf,
    /// Default label (the file stem); the project may override it.
    pub label: String,
    pub interfaces: Vec<String>,
    /// All frames, sorted by `ts_us` (relative to the first frame).
    pub frames: Vec<Frame>,
    /// Packed payload bytes.
    pub payload: Vec<u8>,
    /// Keys in order of first appearance; the position is the key's dense id.
    key_order: Vec<MessageKey>,
    key_ids: KeyMap<u32>,
    /// Frame indices per dense key id.
    index: Vec<Vec<u32>>,
    stats: Vec<MessageStats>,
    /// Keys sorted by identifier.
    sorted_keys: Vec<MessageKey>,
    /// `checkpoints[k]` is the state after `(k + 1) * CHECKPOINT_INTERVAL` frames.
    checkpoints: Vec<Vec<KeyCursor>>,
    pub parse_errors: Vec<ParseError>,
    pub parse_error_count: u64,
    pub line_count: u64,
    /// Absolute timestamp of the first frame (microseconds).
    pub start_abs_us: u64,
    /// Timestamp of the last frame relative to the first.
    pub duration_us: u64,
    pub data_frames: u64,
    pub remote_frames: u64,
    pub error_frames: u64,
    /// Estimated bits on the wire for all frames.
    pub bus_bits: u64,
    pub delta_timestamps: bool,
    pub reordered: bool,
    pub truncated: bool,
    /// Size of the file on disk, when loaded from one.
    pub file_size: u64,
    /// Hex SHA-256 of the file on disk, when loaded from one.
    pub sha256: Option<String>,
    /// Present while frames can still be appended.
    growth: Option<Box<Growth>>,
}

impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capture")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("frames", &self.frames.len())
            .field("keys", &self.key_order.len())
            .finish()
    }
}

/// Raw pieces a capture is assembled from.
pub struct CaptureParts {
    pub id: CaptureId,
    pub path: PathBuf,
    pub label: String,
    pub parsed: ParsedLog,
    pub file_size: u64,
    pub sha256: Option<String>,
}

impl Capture {
    /// Build the index, change flags, checkpoints and statistics.
    pub fn build(parts: CaptureParts) -> Capture {
        let CaptureParts { id, path, label, parsed, file_size, sha256 } = parts;
        let ParsedLog {
            mut frames,
            payload,
            interfaces,
            errors,
            error_count,
            line_count,
            start_abs_us,
            delta_timestamps,
            reordered,
            truncated,
        } = parsed;

        let mut key_order: Vec<MessageKey> = Vec::new();
        let mut key_ids: KeyMap<u32> = KeyMap::default();
        let mut index: Vec<Vec<u32>> = Vec::new();
        let mut cursors: Vec<KeyCursor> = Vec::new();
        let mut checkpoints: Vec<Vec<KeyCursor>> = Vec::with_capacity(frames.len() / CHECKPOINT_INTERVAL);
        let (mut data_frames, mut remote_frames, mut error_frames) = (0u64, 0u64, 0u64);
        let mut error_bits = 0u64;

        for i in 0..frames.len() {
            let f = frames[i];
            if f.kind == FrameKind::Error {
                error_frames += 1;
                error_bits += crate::stats::frame_bus_bits(&f, &[]) as u64;
            } else {
                let dense = *key_ids.entry(f.key).or_insert_with(|| {
                    key_order.push(f.key);
                    index.push(Vec::new());
                    cursors.push(KeyCursor::EMPTY);
                    (key_order.len() - 1) as u32
                }) as usize;
                let cur = &mut cursors[dense];
                if f.kind == FrameKind::Data {
                    data_frames += 1;
                    let changed = match cur.last_data {
                        NONE => true,
                        prev => {
                            let p = &frames[prev as usize];
                            p.len != f.len
                                || payload[p.data_off as usize..p.data_off as usize + p.len as usize]
                                    != payload[f.data_off as usize..f.data_off as usize + f.len as usize]
                        }
                    };
                    if changed {
                        frames[i].flags |= flags::CHANGED;
                    }
                } else {
                    remote_frames += 1;
                }
                cur.apply(i as u32, &frames[i]);
                index[dense].push(i as u32);
            }
            if (i + 1) % CHECKPOINT_INTERVAL == 0 {
                checkpoints.push(cursors.clone());
            }
        }
        for v in &mut index {
            v.shrink_to_fit();
        }

        let stats: Vec<MessageStats> =
            index.par_iter().map(|indices| compute_stats(&frames, &payload, indices)).collect();
        let bus_bits = stats.iter().map(|s| s.bus_bits).sum::<u64>() + error_bits;
        let mut sorted_keys = key_order.clone();
        sorted_keys.sort_unstable();
        let duration_us = frames.last().map_or(0, |f| f.ts_us);

        Capture {
            id,
            path,
            label,
            interfaces,
            frames,
            payload,
            key_order,
            key_ids,
            index,
            stats,
            sorted_keys,
            checkpoints,
            parse_errors: errors,
            parse_error_count: error_count,
            line_count,
            start_abs_us,
            duration_us,
            data_frames,
            remote_frames,
            error_frames,
            bus_bits,
            delta_timestamps,
            reordered,
            truncated,
            file_size,
            sha256,
            growth: None,
        }
    }

    /// A capture without frames yet, to [`append`](Self::append) the frames
    /// of interface `iface` to as they arrive. `path` is where they are
    /// being recorded.
    pub fn live(id: CaptureId, label: &str, path: PathBuf, iface: &str) -> Capture {
        let parsed = ParsedLog { interfaces: vec![iface.to_string()], ..Default::default() };
        let mut capture =
            Self::build(CaptureParts { id, path, label: label.to_string(), parsed, file_size: 0, sha256: None });
        capture.growth = Some(Box::default());
        capture
    }

    /// Whether frames can still be appended.
    pub fn is_growing(&self) -> bool {
        self.growth.is_some()
    }

    /// Take in frames that have arrived, in order. Index, change flags,
    /// statistics and checkpoints are complete again afterwards, exactly as
    /// if the capture had been built from all of its frames at once.
    ///
    /// Time starts at the first frame, as it does in a capture read from a
    /// file, and never runs backwards even if the clock of the host does.
    /// Returns how many frames were taken: all of them, unless the capture
    /// is sealed or has reached the size limit (it is `truncated` then).
    pub fn append(&mut self, batch: &FrameBatch) -> usize {
        let Some(growth) = self.growth.as_deref_mut() else { return 0 };
        let mut taken = 0;
        for r in batch.iter() {
            if self.frames.len() >= u32::MAX as usize - 1 || self.payload.len() + r.data.len() > u32::MAX as usize {
                self.truncated = true;
                break;
            }
            if self.frames.is_empty() {
                self.start_abs_us = r.abs_us;
            }
            growth.heard_abs_us = growth.heard_abs_us.max(r.abs_us);
            let ts_us = r.abs_us.saturating_sub(self.start_abs_us).max(self.duration_us);
            let index = self.frames.len() as u32;
            let data_off = self.payload.len();
            let mut frame = Frame {
                ts_us,
                data_off: data_off as u32,
                key: r.key,
                iface: 0,
                kind: r.kind,
                len: r.len,
                flags: r.flags & !flags::CHANGED,
            };
            self.payload.extend_from_slice(r.data);
            if frame.kind == FrameKind::Error {
                self.error_frames += 1;
                self.bus_bits += frame_bus_bits(&frame, &[]) as u64;
            } else {
                let dense = match self.key_ids.get(&frame.key) {
                    Some(&dense) => dense as usize,
                    None => {
                        let dense = self.key_order.len();
                        self.key_ids.insert(frame.key, dense as u32);
                        self.key_order.push(frame.key);
                        let at = self.sorted_keys.partition_point(|k| *k < frame.key);
                        self.sorted_keys.insert(at, frame.key);
                        self.index.push(Vec::new());
                        self.stats.push(MessageStats::default());
                        growth.cursors.push(KeyCursor::EMPTY);
                        growth.accum.push(StatsAccum::default());
                        dense
                    }
                };
                let data = &self.payload[data_off..];
                let prev = match growth.cursors[dense].last_data {
                    NONE => None,
                    prev => {
                        let p = &self.frames[prev as usize];
                        Some(&self.payload[p.data_off as usize..p.data_off as usize + p.len as usize])
                    }
                };
                if frame.kind == FrameKind::Data {
                    self.data_frames += 1;
                    if prev != Some(data) {
                        frame.flags |= flags::CHANGED;
                    }
                } else {
                    self.remote_frames += 1;
                }
                self.bus_bits += frame_bus_bits(&frame, data) as u64;
                growth.accum[dense].push(&mut self.stats[dense], &frame, data, prev);
                growth.cursors[dense].apply(index, &frame);
                self.index[dense].push(index);
            }
            self.frames.push(frame);
            self.duration_us = ts_us;
            if self.frames.len().is_multiple_of(CHECKPOINT_INTERVAL) {
                self.checkpoints.push(growth.cursors.clone());
            }
            taken += 1;
        }
        taken
    }

    /// Note that the bus was listened to until `abs_us` (microseconds since
    /// the epoch), whether or not anything was heard.
    pub fn heard_until(&mut self, abs_us: u64) {
        if let Some(growth) = &mut self.growth {
            growth.heard_abs_us = growth.heard_abs_us.max(abs_us);
        }
    }

    /// How far the capture reaches in its own time: to the last frame, or
    /// while it is growing to the moment the bus was last listened to, which
    /// on a quiet bus is later.
    pub fn live_edge_us(&self) -> u64 {
        match &self.growth {
            Some(growth) if !self.frames.is_empty() => {
                self.duration_us.max(growth.heard_abs_us.saturating_sub(self.start_abs_us))
            }
            _ => self.duration_us,
        }
    }

    /// End the recording: no more frames are taken, and the capture is what
    /// reading its recording from a file would give.
    pub fn seal(&mut self) {
        self.growth = None;
        self.frames.shrink_to_fit();
        self.payload.shrink_to_fit();
        for v in &mut self.index {
            v.shrink_to_fit();
        }
    }

    /// Parse a log held in a string (tests, samples).
    pub fn from_text(id: CaptureId, label: &str, text: &str) -> Capture {
        Self::from_parsed(id, label, parser::parse_str(text, &ParseOptions::default()))
    }

    pub fn from_parsed(id: CaptureId, label: &str, parsed: ParsedLog) -> Capture {
        Self::build(CaptureParts {
            id,
            path: PathBuf::from(label),
            label: label.to_string(),
            parsed,
            file_size: 0,
            sha256: None,
        })
    }

    /// Payload bytes of a frame.
    #[inline]
    pub fn data(&self, frame: &Frame) -> &[u8] {
        let off = frame.data_off as usize;
        &self.payload[off..off + frame.payload_len()]
    }

    /// Payload bytes of the frame at `index`.
    #[inline]
    pub fn data_at(&self, index: u32) -> &[u8] {
        self.data(&self.frames[index as usize])
    }

    /// Message keys sorted by identifier.
    pub fn keys(&self) -> &[MessageKey] {
        &self.sorted_keys
    }

    /// Message keys in order of first appearance (dense id order).
    pub fn keys_by_appearance(&self) -> &[MessageKey] {
        &self.key_order
    }

    pub fn key_count(&self) -> usize {
        self.key_order.len()
    }

    #[inline]
    pub fn key_id(&self, key: MessageKey) -> Option<u32> {
        self.key_ids.get(&key).copied()
    }

    pub fn contains(&self, key: MessageKey) -> bool {
        self.key_ids.contains_key(&key)
    }

    /// Frame indices of a key, in time order.
    pub fn index(&self, key: MessageKey) -> Option<&[u32]> {
        self.key_id(key).map(|d| self.index[d as usize].as_slice())
    }

    pub fn index_by_id(&self, dense: u32) -> &[u32] {
        &self.index[dense as usize]
    }

    pub fn stats(&self, key: MessageKey) -> Option<&MessageStats> {
        self.key_id(key).map(|d| &self.stats[d as usize])
    }

    pub fn stats_by_id(&self, dense: u32) -> &MessageStats {
        &self.stats[dense as usize]
    }

    pub fn iface_name(&self, frame: &Frame) -> &str {
        self.interfaces.get(frame.iface as usize).map_or("?", |s| s.as_str())
    }

    /// Number of frames with `ts_us <= ts`.
    pub fn position_at(&self, ts: u64) -> usize {
        self.frames.partition_point(|f| f.ts_us <= ts)
    }

    /// Per-key cursors after the first `pos` frames, restored from the
    /// nearest checkpoint plus a short replay.
    pub fn cursors_at(&self, pos: usize, out: &mut Vec<KeyCursor>) {
        let pos = pos.min(self.frames.len());
        let k = pos / CHECKPOINT_INTERVAL;
        out.clear();
        if k > 0 {
            out.extend_from_slice(&self.checkpoints[k - 1]);
        }
        out.resize(self.key_order.len(), KeyCursor::EMPTY);
        self.advance_cursors(k * CHECKPOINT_INTERVAL..pos, out);
    }

    /// Apply the frames in `range` to `cursors` (which must be sized to the key count).
    pub fn advance_cursors(&self, range: std::ops::Range<usize>, cursors: &mut [KeyCursor]) {
        for i in range {
            let f = &self.frames[i];
            if f.kind == FrameKind::Error {
                continue;
            }
            if let Some(&dense) = self.key_ids.get(&f.key) {
                cursors[dense as usize].apply(i as u32, f);
            }
        }
    }

    /// Mean bus load in percent for the given bitrate.
    pub fn bus_load_percent(&self, bitrate: u32) -> Option<f64> {
        if bitrate == 0 || self.duration_us == 0 {
            return None;
        }
        Some(self.bus_bits as f64 / (self.duration_us as f64 / 1e6) / bitrate as f64 * 100.0)
    }

    /// One capture per interface, in interface order.
    pub fn split_by_interface(&self, mut next_id: impl FnMut() -> CaptureId) -> Vec<Capture> {
        (0..self.interfaces.len())
            .map(|iface| {
                let mut frames = Vec::new();
                let mut payload = Vec::new();
                for f in self.frames.iter().filter(|f| f.iface as usize == iface) {
                    let mut g = *f;
                    g.iface = 0;
                    g.flags &= !flags::CHANGED;
                    g.data_off = payload.len() as u32;
                    payload.extend_from_slice(self.data(f));
                    frames.push(g);
                }
                let first = frames.first().map_or(0, |f| f.ts_us);
                for f in &mut frames {
                    f.ts_us -= first;
                }
                let name = &self.interfaces[iface];
                Capture::build(CaptureParts {
                    id: next_id(),
                    path: self.path.clone(),
                    label: format!("{}:{}", self.label, name),
                    parsed: ParsedLog {
                        frames,
                        payload,
                        interfaces: vec![name.clone()],
                        errors: Vec::new(),
                        error_count: 0,
                        line_count: self.line_count,
                        start_abs_us: self.start_abs_us + first,
                        delta_timestamps: self.delta_timestamps,
                        reordered: self.reordered,
                        truncated: self.truncated,
                    },
                    file_size: self.file_size,
                    sha256: self.sha256.clone(),
                })
            })
            .collect()
    }

    /// Write the capture in `candump -L` format.
    pub fn write_log(&self, mut w: impl io::Write) -> io::Result<()> {
        let mut line = String::new();
        for f in &self.frames {
            line.clear();
            parser::format_log_line(self.start_abs_us + f.ts_us, self.iface_name(f), f, self.data(f), &mut line);
            w.write_all(line.as_bytes())?;
        }
        // A buffered writer would otherwise swallow the last write error on drop.
        w.flush()
    }
}

/// Progress of a background load, shared with the UI.
#[derive(Default, Debug)]
pub struct Progress {
    pub bytes_read: AtomicU64,
    pub total_bytes: AtomicU64,
    pub frames: AtomicU64,
}

impl Progress {
    /// Fraction of the file consumed so far, 0..=1.
    pub fn fraction(&self) -> f64 {
        let total = self.total_bytes.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.bytes_read.load(Ordering::Relaxed) as f64 / total as f64).min(1.0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct LoadOptions {
    pub timestamps: TimestampMode,
    /// Keep only frames from this interface.
    pub iface_filter: Option<String>,
    /// Label to use instead of the file stem.
    pub label: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path}: no CAN frames found ({errors} malformed lines; first: {first})")]
    NoFrames { path: PathBuf, errors: u64, first: String },
}

/// Reader wrapper that hashes and counts everything read from disk.
struct Tap<'a, R> {
    inner: R,
    hasher: &'a mut Sha256,
    progress: Option<&'a Progress>,
}

impl<R: Read> Read for Tap<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        if let Some(p) = self.progress {
            p.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(n)
    }
}

/// Default label for a capture file: the file name without log/compression extensions.
pub fn default_label(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "capture".into());
    let mut stem = name.as_str();
    for ext in [".gz", ".zst", ".zstd"] {
        if let Some(s) = stem.strip_suffix(ext) {
            stem = s;
            break;
        }
    }
    match stem.rfind('.') {
        Some(dot) if dot > 0 => stem[..dot].to_string(),
        _ => stem.to_string(),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Parse a log file from disk without building the index (gzip and zstd are
/// detected by their magic bytes and decompressed transparently).
pub fn parse_file(
    path: &Path,
    opts: &LoadOptions,
    progress: Option<&Progress>,
) -> Result<(ParsedLog, u64, String), LoadError> {
    let io_err = |source| LoadError::Io { path: path.to_path_buf(), source };
    let file = File::open(path).map_err(io_err)?;
    let file_size = file.metadata().map_err(io_err)?.len();
    if let Some(p) = progress {
        p.total_bytes.store(file_size, Ordering::Relaxed);
        p.bytes_read.store(0, Ordering::Relaxed);
    }
    let mut hasher = Sha256::new();
    let tap = Tap { inner: file, hasher: &mut hasher, progress };
    let mut reader = BufReader::with_capacity(1 << 16, tap);
    let magic = reader.fill_buf().map_err(io_err)?;
    let popts = ParseOptions {
        timestamps: opts.timestamps,
        iface_filter: opts.iface_filter.clone(),
        ..ParseOptions::default()
    };
    let on_chunk = |frames: usize| {
        if let Some(p) = progress {
            p.frames.store(frames as u64, Ordering::Relaxed);
        }
    };
    let parsed = if magic.starts_with(&[0x1F, 0x8B]) {
        parser::parse_reader(flate2::bufread::MultiGzDecoder::new(reader), &popts, on_chunk)
    } else if magic.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        let decoder = zstd::stream::read::Decoder::with_buffer(reader).map_err(io_err)?;
        parser::parse_reader(decoder, &popts, on_chunk)
    } else {
        parser::parse_reader(reader, &popts, on_chunk)
    }
    .map_err(io_err)?;
    let digest = hex(&hasher.finalize());
    Ok((parsed, file_size, digest))
}

/// Load and index a capture file.
pub fn load_capture(
    path: &Path,
    id: CaptureId,
    opts: &LoadOptions,
    progress: Option<&Progress>,
) -> Result<Capture, LoadError> {
    let (parsed, file_size, sha256) = parse_file(path, opts, progress)?;
    if parsed.frames.is_empty() {
        return Err(LoadError::NoFrames {
            path: path.to_path_buf(),
            errors: parsed.error_count,
            first: parsed.errors.first().map_or_else(|| "file is empty".to_string(), |e| e.to_string()),
        });
    }
    Ok(Capture::build(CaptureParts {
        id,
        path: path.to_path_buf(),
        label: opts.label.clone().unwrap_or_else(|| default_label(path)),
        parsed,
        file_size,
        sha256: Some(sha256),
    }))
}

/// Programmatic capture construction for tests and synthetic data.
#[derive(Default)]
pub struct CaptureBuilder {
    frames: Vec<Frame>,
    payload: Vec<u8>,
    interfaces: Vec<String>,
    start_abs_us: u64,
}

impl CaptureBuilder {
    pub fn new() -> Self {
        Self { interfaces: vec!["can0".into()], ..Default::default() }
    }

    pub fn start_abs_us(mut self, us: u64) -> Self {
        self.start_abs_us = us;
        self
    }

    fn iface(&mut self, name: &str) -> u8 {
        match self.interfaces.iter().position(|i| i == name) {
            Some(p) => p as u8,
            None => {
                self.interfaces.push(name.to_string());
                (self.interfaces.len() - 1) as u8
            }
        }
    }

    /// Add a data frame on the default interface.
    pub fn data(&mut self, ts_us: u64, key: MessageKey, data: &[u8]) -> &mut Self {
        self.data_on("can0", ts_us, key, data)
    }

    pub fn data_on(&mut self, iface: &str, ts_us: u64, key: MessageKey, data: &[u8]) -> &mut Self {
        let iface = self.iface(iface);
        self.frames.push(Frame {
            ts_us,
            data_off: self.payload.len() as u32,
            key,
            iface,
            kind: FrameKind::Data,
            len: data.len() as u8,
            flags: 0,
        });
        self.payload.extend_from_slice(data);
        self
    }

    pub fn remote(&mut self, ts_us: u64, key: MessageKey, dlc: u8) -> &mut Self {
        self.frames.push(Frame {
            ts_us,
            data_off: self.payload.len() as u32,
            key,
            iface: 0,
            kind: FrameKind::Remote,
            len: dlc,
            flags: 0,
        });
        self
    }

    pub fn error(&mut self, ts_us: u64, class: u32, data: &[u8]) -> &mut Self {
        self.frames.push(Frame {
            ts_us,
            data_off: self.payload.len() as u32,
            key: MessageKey::extended(class),
            iface: 0,
            kind: FrameKind::Error,
            len: data.len() as u8,
            flags: 0,
        });
        self.payload.extend_from_slice(data);
        self
    }

    pub fn build(&mut self, id: CaptureId, label: &str) -> Capture {
        let mut frames = std::mem::take(&mut self.frames);
        frames.sort_by_key(|f| f.ts_us);
        let first = frames.first().map_or(0, |f| f.ts_us);
        for f in &mut frames {
            f.ts_us -= first;
        }
        Capture::from_parsed(
            id,
            label,
            ParsedLog {
                frames,
                payload: std::mem::take(&mut self.payload),
                interfaces: self.interfaces.clone(),
                start_abs_us: self.start_abs_us + first,
                ..Default::default()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K1: MessageKey = MessageKey::standard(0x100);
    const K2: MessageKey = MessageKey::standard(0x200);

    #[test]
    fn index_stats_and_counts() {
        let cap = Capture::from_text(
            CaptureId(1),
            "t",
            "(10.000000) can0 100#00\n\
             (10.010000) can0 200#AA\n\
             (10.020000) can0 100#01\n\
             (10.030000) can0 100#R1\n\
             (10.040000) can0 20000004#0000000000000000\n\
             (10.050000) can1 100#01\n",
        );
        assert_eq!(cap.frames.len(), 6);
        assert_eq!(cap.keys(), &[K1, K2]);
        assert_eq!(cap.index(K1).unwrap(), &[0, 2, 3, 5]);
        assert_eq!(cap.index(K2).unwrap(), &[1]);
        assert_eq!((cap.data_frames, cap.remote_frames, cap.error_frames), (4, 1, 1));
        let s = cap.stats(K1).unwrap();
        assert_eq!(s.count, 4);
        assert_eq!(s.rtr_count, 1);
        assert_eq!(s.unique_payloads, 2);
        assert_eq!(s.ifaces, vec![0, 1]);
        assert_eq!(cap.duration_us, 50_000);
        assert_eq!(cap.start_abs_us, 10_000_000);
        assert!(cap.stats(MessageKey::standard(0x999)).is_none());
        // Change flags: first frame of a key and real changes only.
        let changed: Vec<bool> = cap.frames.iter().map(|f| f.changed()).collect();
        assert_eq!(changed, vec![true, true, true, false, false, false]);
        assert!(cap.bus_bits > 0);
        assert!(cap.bus_load_percent(500_000).unwrap() > 0.0);
        assert!(cap.bus_load_percent(0).is_none());
    }

    #[test]
    fn cursors_match_linear_replay_everywhere() {
        // Enough frames for several checkpoints, with keys appearing late.
        let mut b = CaptureBuilder::new();
        let n = CHECKPOINT_INTERVAL * 3 + 1234;
        for i in 0..n {
            let key = MessageKey::standard((i % 7) as u32 + if i > CHECKPOINT_INTERVAL { 0x10 } else { 0 });
            b.data(i as u64 * 100, key, &[(i / 50) as u8, 0x55]);
        }
        let cap = b.build(CaptureId(0), "big");
        assert_eq!(cap.frames.len(), n);
        let mut fast = Vec::new();
        for pos in [
            0,
            1,
            CHECKPOINT_INTERVAL - 1,
            CHECKPOINT_INTERVAL,
            CHECKPOINT_INTERVAL + 1,
            2 * CHECKPOINT_INTERVAL + 77,
            n - 1,
            n,
            n + 500,
        ] {
            cap.cursors_at(pos, &mut fast);
            let mut slow = vec![KeyCursor::EMPTY; cap.key_count()];
            cap.advance_cursors(0..pos.min(n), &mut slow);
            assert_eq!(fast, slow, "pos {pos}");
        }
        // Spot-check semantics at the end.
        cap.cursors_at(n, &mut fast);
        let total: u32 = fast.iter().map(|c| c.count).sum();
        assert_eq!(total as usize, n);
    }

    /// Everything a capture holds, whether it was built at once or grew.
    fn assert_same(grown: &Capture, built: &Capture) {
        assert_eq!(grown.frames, built.frames);
        assert_eq!(grown.payload, built.payload);
        assert_eq!(grown.key_order, built.key_order);
        assert_eq!(grown.sorted_keys, built.sorted_keys);
        assert_eq!(grown.key_ids, built.key_ids);
        assert_eq!(grown.index, built.index);
        assert_eq!(grown.stats, built.stats);
        assert_eq!(grown.checkpoints, built.checkpoints);
        assert_eq!(grown.interfaces, built.interfaces);
        assert_eq!((grown.start_abs_us, grown.duration_us), (built.start_abs_us, built.duration_us));
        assert_eq!(
            (grown.data_frames, grown.remote_frames, grown.error_frames, grown.bus_bits),
            (built.data_frames, built.remote_frames, built.error_frames, built.bus_bits)
        );
    }

    /// The frames of `built` received again, in batches of the sizes `chunks` gives.
    fn regrow(built: &Capture, mut chunks: impl FnMut() -> usize) -> Capture {
        let mut live = Capture::live(built.id, &built.label, built.path.clone(), &built.interfaces[0]);
        let mut batch = FrameBatch::new();
        let mut frames = built.frames.iter().peekable();
        while frames.peek().is_some() {
            batch.clear();
            for f in frames.by_ref().take(chunks().max(1)) {
                batch.push(built.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, built.data(f));
            }
            assert_eq!(live.append(&batch), batch.len());
            // Complete after every batch, not just at the end.
            assert_eq!(live.checkpoints.len(), live.frames.len() / CHECKPOINT_INTERVAL);
            assert_eq!(live.duration_us, live.frames.last().unwrap().ts_us);
        }
        live
    }

    #[test]
    fn a_capture_that_grew_equals_one_built_at_once() {
        // Real traffic: classic, extended, J1939 transport sessions.
        for name in ["idle.log", "brake.log", "j1939.log", "human_ta.log"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data").join(name);
            let built = load_capture(&path, CaptureId(7), &LoadOptions::default(), None).unwrap();
            assert_eq!(built.interfaces.len(), 1, "{name}");
            for chunk in [1, 7, 4096] {
                let grown = regrow(&built, || chunk);
                assert!(grown.is_growing());
                assert_same(&grown, &built);
            }
        }
        // Long enough for several checkpoints, with keys that appear late,
        // remote requests, error frames and frames that share a timestamp.
        let mut b = CaptureBuilder::new().start_abs_us(1_700_000_000_000_000);
        let n = CHECKPOINT_INTERVAL * 2 + 1234;
        for i in 0..n {
            let ts = (i as u64 / 3) * 100;
            let key = MessageKey::standard((i % 7) as u32 + if i > CHECKPOINT_INTERVAL { 0x10 } else { 0 });
            match i % 97 {
                5 => b.remote(ts, key, 4),
                11 => b.error(ts, 0x80, &[0; 8]),
                _ => b.data(ts, key, &[(i / 50) as u8, 0x55, (i % 3) as u8][..1 + i % 3]),
            };
        }
        let built = b.build(CaptureId(3), "big");
        assert_eq!(built.frames.len(), n);
        let mut sizes = [1usize, 30_000, 2, 5_000, 40_000].into_iter().cycle();
        let mut grown = regrow(&built, || sizes.next().unwrap());
        assert_same(&grown, &built);
        // Playback state can be restored anywhere while it grows, and sealing changes nothing.
        let (mut a, mut z) = (Vec::new(), Vec::new());
        for pos in [0, 1, CHECKPOINT_INTERVAL, CHECKPOINT_INTERVAL + 1, n - 1, n] {
            grown.cursors_at(pos, &mut a);
            built.cursors_at(pos, &mut z);
            assert_eq!(a, z, "pos {pos}");
        }
        grown.seal();
        assert!(!grown.is_growing());
        assert_same(&grown, &built);
    }

    proptest::proptest! {
        #[test]
        fn growing_in_any_batches_gives_the_same_capture(
            frames in proptest::collection::vec(
                (0usize..4, 0usize..6, 0u8..12, proptest::collection::vec(0u8..3, 0..10)),
                1..300,
            ),
            chunks in proptest::collection::vec(1usize..40, 1..8),
        ) {
            const KEYS: [MessageKey; 6] = [
                MessageKey::standard(0x100),
                MessageKey::standard(0x101),
                MessageKey::extended(0x18FE_F100),
                MessageKey::extended(0x100),
                MessageKey::standard(0x123).with_fd(true),
                MessageKey::standard(0x7FF),
            ];
            let mut b = CaptureBuilder::new().start_abs_us(42);
            let mut ts = 0;
            for (gap, key, kind, data) in &frames {
                ts += [0u64, 1, 250, 10_000][*gap];
                let key = KEYS[*key];
                match kind {
                    0 => b.remote(ts, key, data.len().min(8) as u8),
                    1 => b.error(ts, 0x04, &[0; 8]),
                    _ => b.data(ts, key, &data[..data.len().min(if key.fd { 64 } else { 8 })]),
                };
            }
            let built = b.build(CaptureId(1), "p");
            let mut sizes = chunks.iter().copied().cycle();
            let grown = regrow(&built, || sizes.next().unwrap());
            assert_same(&grown, &built);
        }
    }

    #[test]
    fn a_growing_capture_keeps_time_and_stops_when_sealed() {
        let mut live = Capture::live(CaptureId(9), "can0", PathBuf::from("can0.log"), "can0");
        assert!(live.is_growing() && live.frames.is_empty());
        assert_eq!(live.interfaces, vec!["can0"]);
        // Nothing heard yet: there is no time to speak of.
        live.heard_until(5_000_000);
        assert_eq!((live.duration_us, live.live_edge_us()), (0, 0));
        let mut batch = FrameBatch::new();
        batch.push(10_000_000, K1, FrameKind::Data, flags::CHANGED | flags::TX, 2, &[1, 2, 3]);
        batch.push(10_000_500, K2, FrameKind::Remote, 0, 4, &[9, 9, 9, 9]);
        // The host's clock steps back: the capture's time stands still instead.
        batch.push(9_999_000, K1, FrameKind::Data, 0, 2, &[1, 2]);
        batch.push(10_002_000, K1, FrameKind::Data, 0, 8, &[1]);
        assert_eq!((batch.len(), live.append(&batch)), (4, 4));
        assert_eq!(live.start_abs_us, 10_000_000);
        assert_eq!(live.frames.iter().map(|f| f.ts_us).collect::<Vec<_>>(), vec![0, 500, 500, 2_000]);
        // A frame carries no more than it was given, and a remote frame nothing.
        assert_eq!(live.frames.iter().map(|f| f.len).collect::<Vec<_>>(), vec![2, 4, 2, 1]);
        assert_eq!(live.payload, vec![1, 2, 1, 2, 1]);
        // What the reader knew about changes is not taken over; what it knew about direction is.
        let changed: Vec<bool> = live.frames.iter().map(|f| f.changed()).collect();
        assert_eq!(changed, vec![true, false, false, true]);
        assert_eq!(live.frames[0].flags & flags::TX, flags::TX);
        assert_eq!((live.data_frames, live.remote_frames), (3, 1));
        assert_eq!(live.keys(), &[K1, K2]);
        assert_eq!(live.stats(K1).unwrap().unique_payloads, 2);

        // The edge is the last frame until the bus is known to have been quiet for longer.
        assert_eq!(live.live_edge_us(), 2_000);
        live.heard_until(10_750_000);
        assert_eq!((live.duration_us, live.live_edge_us()), (2_000, 750_000));
        live.heard_until(10_100_000);
        assert_eq!(live.live_edge_us(), 750_000);

        live.seal();
        assert_eq!(live.live_edge_us(), 2_000);
        assert_eq!(live.append(&batch), 0);
        live.heard_until(99_000_000);
        assert_eq!((live.frames.len(), live.live_edge_us()), (4, 2_000));
        // A copy is a capture of its own.
        let copy = live.clone();
        assert_same(&copy, &live);
    }

    #[test]
    fn received_frames_are_written_like_candump() {
        let mut batch = FrameBatch::new();
        batch.push(1_700_000_000_123_456, K1, FrameKind::Data, flags::TX, 2, &[0xDE, 0xAD]);
        batch.push(1_700_000_000_223_456, MessageKey::extended(0x18FE_F100), FrameKind::Remote, 0, 8, &[]);
        batch.push(1_700_000_000_323_456, MessageKey::extended(0x80), FrameKind::Error, 0, 8, &[0; 8]);
        batch.push(1_700_000_000_423_456, K2.with_fd(true), FrameKind::Data, flags::BRS, 3, &[1, 2, 3]);
        let mut text = String::new();
        for frame in batch.iter() {
            frame.write_log_line("can0", &mut text);
        }
        assert_eq!(
            text,
            "(1700000000.123456) can0 100#DEAD T\n\
             (1700000000.223456) can0 18FEF100#R8\n\
             (1700000000.323456) can0 20000080#0000000000000000\n\
             (1700000000.423456) can0 200##1010203\n"
        );
        // Read back, the log is the capture that received the frames.
        let mut live = Capture::live(CaptureId(1), "t", PathBuf::from("t"), "can0");
        live.append(&batch);
        assert_same(&live, &Capture::from_text(CaptureId(1), "t", &text));
        assert!(FrameBatch::new().is_empty());
    }

    #[test]
    fn split_by_interface_partitions_frames() {
        let cap = Capture::from_text(
            CaptureId(1),
            "multi",
            "(1.0) can0 100#00\n(1.5) can1 200#11\n(2.0) can0 100#01\n(2.5) can1 200#11\n",
        );
        let mut next = 10;
        let parts = cap.split_by_interface(|| {
            next += 1;
            CaptureId(next)
        });
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].label, "multi:can0");
        assert_eq!(parts[1].label, "multi:can1");
        assert_eq!(parts[0].frames.len(), 2);
        assert_eq!(parts[1].keys(), &[K2]);
        assert_eq!(parts[1].start_abs_us, 1_500_000);
        assert_eq!(parts[1].frames[1].ts_us, 1_000_000);
        assert_eq!(parts[1].data(&parts[1].frames[0]), &[0x11]);
        assert_eq!(parts[1].interfaces, vec!["can1"]);
        // Change flags are recomputed per split capture.
        assert!(parts[1].frames[0].changed() && !parts[1].frames[1].changed());
    }

    #[test]
    fn write_log_round_trips() {
        let text = "(1700000000.000000) can0 100#0011\n(1700000000.500000) can1 18FEF100#FF\n";
        let cap = Capture::from_text(CaptureId(1), "t", text);
        let mut out = Vec::new();
        cap.write_log(&mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), text);
    }

    #[test]
    fn default_labels() {
        assert_eq!(default_label(Path::new("/tmp/idle.log")), "idle");
        assert_eq!(default_label(Path::new("brake.log.gz")), "brake");
        assert_eq!(default_label(Path::new("x.candump.zst")), "x");
        assert_eq!(default_label(Path::new("noext")), "noext");
        assert_eq!(default_label(Path::new(".hidden")), ".hidden");
    }

    #[test]
    fn load_plain_gzip_and_zstd() {
        let dir = std::env::temp_dir().join(format!("cantilever-core-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "(1.000000) can0 123#DEADBEEF\n(1.100000) can0 124#00\nnot a frame\n";
        let plain = dir.join("a.log");
        std::fs::write(&plain, text).unwrap();
        let gz = dir.join("b.log.gz");
        {
            use std::io::Write;
            let mut enc = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
            enc.write_all(text.as_bytes()).unwrap();
            enc.finish().unwrap();
        }
        let zst = dir.join("c.log.zst");
        std::fs::write(&zst, zstd::stream::encode_all(text.as_bytes(), 3).unwrap()).unwrap();

        let progress = Progress::default();
        let a = load_capture(&plain, CaptureId(1), &LoadOptions::default(), Some(&progress)).unwrap();
        assert_eq!(progress.fraction(), 1.0);
        assert_eq!(progress.frames.load(Ordering::Relaxed), 2);
        let b = load_capture(&gz, CaptureId(2), &LoadOptions::default(), None).unwrap();
        let c = load_capture(&zst, CaptureId(3), &LoadOptions::default(), None).unwrap();
        for cap in [&a, &b, &c] {
            assert_eq!(cap.frames.len(), 2);
            assert_eq!(cap.parse_error_count, 1);
            assert_eq!(cap.parse_errors[0].line, 3);
            assert_eq!(cap.data(&cap.frames[0]), &[0xDE, 0xAD, 0xBE, 0xEF]);
        }
        assert_eq!(a.label, "a");
        assert_eq!(b.label, "b");
        assert_eq!(a.sha256.as_deref().map(str::len), Some(64));
        assert_ne!(a.sha256, b.sha256);
        assert_eq!(a.file_size, text.len() as u64);

        let empty = dir.join("empty.log");
        std::fs::write(&empty, "hello\n").unwrap();
        let err = load_capture(&empty, CaptureId(4), &LoadOptions::default(), None).unwrap_err();
        assert!(matches!(err, LoadError::NoFrames { errors: 1, .. }), "{err}");
        let missing = load_capture(&dir.join("nope.log"), CaptureId(5), &LoadOptions::default(), None).unwrap_err();
        assert!(matches!(missing, LoadError::Io { .. }));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
