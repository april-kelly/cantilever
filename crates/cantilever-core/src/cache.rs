//! Optional binary cache of parsed captures (`.cantilever-cache/`).
//!
//! Re-parsing a large text log dominates the time to reopen a project. The
//! cache stores the parsed frames and payload bytes; the index and
//! statistics are rebuilt on load, which is fast. An entry is only used
//! when the log's size and modification time still match.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::capture::{Capture, CaptureId, CaptureParts, LoadError, LoadOptions, Progress, default_label, load_capture};
use crate::frame::{Frame, FrameKind, MessageKey};
use crate::parser::{LineError, ParseError, ParsedLog, TimestampMode};

const MAGIC: &[u8; 8] = b"CNTLVRC\x01";
const TRAILER: &[u8; 4] = b"END.";
const FRAME_BYTES: usize = 21;
/// Directory name used for caches next to a project or log.
pub const CACHE_DIR: &str = ".cantilever-cache";

/// Identity of a log file as far as cache validity is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: u128,
}

impl FileStamp {
    pub fn of(path: &Path) -> io::Result<FileStamp> {
        let meta = std::fs::metadata(path)?;
        let mtime_ns = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        Ok(FileStamp { size: meta.len(), mtime_ns })
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3))
}

/// Cache file for `log` loaded with `opts`, inside `cache_dir`.
pub fn cache_path(cache_dir: &Path, log: &Path, opts: &LoadOptions) -> PathBuf {
    let abs = std::path::absolute(log).unwrap_or_else(|_| log.to_path_buf());
    let mode = match opts.timestamps {
        TimestampMode::Auto => "auto",
        TimestampMode::Absolute => "abs",
        TimestampMode::Delta => "delta",
    };
    let identity = format!("{}\0{}\0{}", abs.display(), opts.iface_filter.as_deref().unwrap_or(""), mode);
    let stem = log.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem: String =
        stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    cache_dir.join(format!("{stem}.{:016x}.ccap", fnv1a(identity.as_bytes())))
}

fn line_error_code(e: LineError) -> u8 {
    match e {
        LineError::NoTimestamp => 0,
        LineError::BadTimestamp => 1,
        LineError::MissingInterface => 2,
        LineError::MissingFrame => 3,
        LineError::BadId => 4,
        LineError::IdOutOfRange => 5,
        LineError::BadLength => 6,
        LineError::BadData => 7,
        LineError::PayloadTooLong => 8,
        LineError::PayloadTooShort => 9,
        LineError::TrailingText => 10,
        LineError::TooManyInterfaces => 11,
        LineError::LineTooLong => 12,
        LineError::CaptureFull => 13,
    }
}

fn line_error_from(code: u8) -> Option<LineError> {
    Some(match code {
        0 => LineError::NoTimestamp,
        1 => LineError::BadTimestamp,
        2 => LineError::MissingInterface,
        3 => LineError::MissingFrame,
        4 => LineError::BadId,
        5 => LineError::IdOutOfRange,
        6 => LineError::BadLength,
        7 => LineError::BadData,
        8 => LineError::PayloadTooLong,
        9 => LineError::PayloadTooShort,
        10 => LineError::TrailingText,
        11 => LineError::TooManyInterfaces,
        12 => LineError::LineTooLong,
        13 => LineError::CaptureFull,
        _ => return None,
    })
}

fn put_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    w.write_all(&(s.len() as u32).to_le_bytes())?;
    w.write_all(s.as_bytes())
}

/// Write a cache entry for `capture`, atomically.
pub fn write_cache(path: &Path, capture: &Capture, stamp: FileStamp) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let result = (|| {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(MAGIC)?;
        w.write_all(&stamp.size.to_le_bytes())?;
        w.write_all(&stamp.mtime_ns.to_le_bytes())?;
        put_str(&mut w, capture.sha256.as_deref().unwrap_or(""))?;
        w.write_all(&capture.start_abs_us.to_le_bytes())?;
        w.write_all(&capture.line_count.to_le_bytes())?;
        w.write_all(&capture.parse_error_count.to_le_bytes())?;
        let flags = capture.delta_timestamps as u8 | (capture.reordered as u8) << 1 | (capture.truncated as u8) << 2;
        w.write_all(&[flags])?;
        w.write_all(&(capture.interfaces.len() as u32).to_le_bytes())?;
        for i in &capture.interfaces {
            put_str(&mut w, i)?;
        }
        w.write_all(&(capture.parse_errors.len() as u32).to_le_bytes())?;
        for e in &capture.parse_errors {
            w.write_all(&e.line.to_le_bytes())?;
            w.write_all(&[line_error_code(e.kind)])?;
            put_str(&mut w, &e.excerpt)?;
        }
        w.write_all(&(capture.frames.len() as u64).to_le_bytes())?;
        w.write_all(&(capture.payload.len() as u64).to_le_bytes())?;
        for f in &capture.frames {
            let mut rec = [0u8; FRAME_BYTES];
            rec[0..8].copy_from_slice(&f.ts_us.to_le_bytes());
            rec[8..12].copy_from_slice(&f.data_off.to_le_bytes());
            rec[12..16].copy_from_slice(&f.key.id.to_le_bytes());
            rec[16] = f.key.extended as u8 | (f.key.fd as u8) << 1;
            rec[17] = f.iface;
            rec[18] = f.kind as u8;
            rec[19] = f.len;
            rec[20] = f.flags;
            w.write_all(&rec)?;
        }
        w.write_all(&capture.payload)?;
        w.write_all(TRAILER)?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

struct Rd<R> {
    r: R,
}

impl<R: Read> Rd<R> {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.r.read_exact(&mut b)?;
        Ok(b)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }

    fn string(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        if len > 1 << 16 {
            return Err(invalid("string too long"));
        }
        let mut buf = vec![0u8; len];
        self.r.read_exact(&mut buf)?;
        String::from_utf8(buf).map_err(|_| invalid("invalid UTF-8"))
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("corrupt cache: {msg}"))
}

/// Read a cache entry. Returns `Ok(None)` when the entry does not match
/// `stamp` (the log changed since it was cached).
pub fn read_cache(path: &Path, stamp: FileStamp) -> io::Result<Option<(ParsedLog, String)>> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut r = Rd { r: BufReader::with_capacity(1 << 20, file) };
    if &r.bytes::<8>()? != MAGIC {
        return Err(invalid("bad magic"));
    }
    let size = r.u64()?;
    let mtime_ns = u128::from_le_bytes(r.bytes()?);
    if (FileStamp { size, mtime_ns }) != stamp {
        return Ok(None);
    }
    let sha256 = r.string()?;
    let start_abs_us = r.u64()?;
    let line_count = r.u64()?;
    let error_count = r.u64()?;
    let [flags] = r.bytes::<1>()?;
    let n_ifaces = r.u32()? as usize;
    if n_ifaces > 256 {
        return Err(invalid("too many interfaces"));
    }
    let interfaces = (0..n_ifaces).map(|_| r.string()).collect::<io::Result<Vec<_>>>()?;
    let n_errors = r.u32()? as usize;
    if n_errors > 1 << 20 {
        return Err(invalid("too many errors"));
    }
    let mut errors = Vec::with_capacity(n_errors);
    for _ in 0..n_errors {
        let line = r.u64()?;
        let [code] = r.bytes::<1>()?;
        let kind = line_error_from(code).ok_or_else(|| invalid("unknown error kind"))?;
        errors.push(ParseError { line, kind, excerpt: r.string()? });
    }
    let n_frames = r.u64()?;
    let payload_len = r.u64()?;
    // The declared sizes must fit in what is left of the file.
    let need = n_frames.checked_mul(FRAME_BYTES as u64).and_then(|f| f.checked_add(payload_len));
    if need.is_none_or(|n| n > file_len) || n_frames >= u32::MAX as u64 || payload_len > u32::MAX as u64 {
        return Err(invalid("implausible sizes"));
    }
    let mut frames = Vec::with_capacity(n_frames as usize);
    let mut prev_ts = 0u64;
    for _ in 0..n_frames {
        let rec = r.bytes::<FRAME_BYTES>()?;
        let ts_us = u64::from_le_bytes(rec[0..8].try_into().unwrap());
        let data_off = u32::from_le_bytes(rec[8..12].try_into().unwrap());
        let id = u32::from_le_bytes(rec[12..16].try_into().unwrap());
        let kind = match rec[18] {
            0 => FrameKind::Data,
            1 => FrameKind::Remote,
            2 => FrameKind::Error,
            _ => return Err(invalid("unknown frame kind")),
        };
        let frame = Frame {
            ts_us,
            data_off,
            key: MessageKey { id, extended: rec[16] & 1 != 0, fd: rec[16] & 2 != 0 },
            iface: rec[17],
            kind,
            len: rec[19],
            flags: rec[20],
        };
        if ts_us < prev_ts
            || frame.len > 64
            || frame.iface as usize >= n_ifaces.max(1)
            || data_off as u64 + frame.payload_len() as u64 > payload_len
        {
            return Err(invalid("inconsistent frame"));
        }
        prev_ts = ts_us;
        frames.push(frame);
    }
    let mut payload = vec![0u8; payload_len as usize];
    r.r.read_exact(&mut payload)?;
    if &r.bytes::<4>()? != TRAILER {
        return Err(invalid("missing trailer"));
    }
    Ok(Some((
        ParsedLog {
            frames,
            payload,
            interfaces,
            errors,
            error_count,
            line_count,
            start_abs_us,
            delta_timestamps: flags & 1 != 0,
            reordered: flags & 2 != 0,
            truncated: flags & 4 != 0,
        },
        sha256,
    )))
}

/// Load a capture, using and maintaining the cache in `cache_dir`.
///
/// Cache problems are never fatal: a missing, stale or corrupt entry simply
/// means the log is parsed again (and the entry rewritten).
pub fn load_capture_cached(
    path: &Path,
    id: CaptureId,
    opts: &LoadOptions,
    progress: Option<&Progress>,
    cache_dir: &Path,
) -> Result<Capture, LoadError> {
    let stamp = FileStamp::of(path).ok();
    let entry = cache_path(cache_dir, path, opts);
    if let Some(stamp) = stamp
        && let Ok(Some((parsed, sha256))) = read_cache(&entry, stamp)
        && !parsed.frames.is_empty()
    {
        if let Some(p) = progress {
            use std::sync::atomic::Ordering;
            p.total_bytes.store(stamp.size, Ordering::Relaxed);
            p.bytes_read.store(stamp.size, Ordering::Relaxed);
            p.frames.store(parsed.frames.len() as u64, Ordering::Relaxed);
        }
        return Ok(Capture::build(CaptureParts {
            id,
            path: path.to_path_buf(),
            label: opts.label.clone().unwrap_or_else(|| default_label(path)),
            parsed,
            file_size: stamp.size,
            sha256: (!sha256.is_empty()).then_some(sha256),
        }));
    }
    let capture = load_capture(path, id, opts, progress)?;
    if let Some(stamp) = stamp {
        // Best effort: an unwritable cache directory must not fail the load.
        let _ = write_cache(&entry, &capture, stamp);
    }
    Ok(capture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cantilever-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const LOG: &str = "(1.000000) can0 123#DEADBEEF\n\
                       (1.100000) can1 18FEF100#0102030405060708\n\
                       garbage line\n\
                       (1.200000) can0 123##1AABBCCDD\n\
                       (1.300000) can0 123#R4\n\
                       (1.400000) can0 20000080#0000000000000000\n";

    fn assert_same(a: &Capture, b: &Capture) {
        assert_eq!(a.frames, b.frames);
        assert_eq!(a.payload, b.payload);
        assert_eq!(a.interfaces, b.interfaces);
        assert_eq!(a.parse_errors, b.parse_errors);
        assert_eq!(a.parse_error_count, b.parse_error_count);
        assert_eq!(a.line_count, b.line_count);
        assert_eq!(a.start_abs_us, b.start_abs_us);
        assert_eq!(a.sha256, b.sha256);
        assert_eq!(a.keys(), b.keys());
        assert_eq!(a.file_size, b.file_size);
        assert_eq!(a.label, b.label);
        for k in a.keys() {
            assert_eq!(a.stats(*k), b.stats(*k));
        }
    }

    #[test]
    fn cache_round_trip_and_reuse() {
        let dir = temp_dir("roundtrip");
        let log = dir.join("drive.log");
        std::fs::write(&log, LOG).unwrap();
        let cache = dir.join(CACHE_DIR);
        let opts = LoadOptions::default();
        let fresh = load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap();
        let entry = cache_path(&cache, &log, &opts);
        assert!(entry.exists(), "cache entry written");
        assert!(entry.file_name().unwrap().to_string_lossy().starts_with("drive.log."));

        // Second load comes from the cache: prove it by making the entry the only source of truth.
        let stamp = FileStamp::of(&log).unwrap();
        let (parsed, sha) = read_cache(&entry, stamp).unwrap().expect("stamp matches");
        assert_eq!(parsed.frames.len(), 5);
        assert_eq!(Some(sha), fresh.sha256);
        let progress = Progress::default();
        let cached = load_capture_cached(&log, CaptureId(1), &opts, Some(&progress), &cache).unwrap();
        assert_same(&fresh, &cached);
        assert_eq!(progress.fraction(), 1.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_entries_are_ignored_and_rewritten() {
        let dir = temp_dir("stale");
        let log = dir.join("a.log");
        std::fs::write(&log, LOG).unwrap();
        let cache = dir.join(CACHE_DIR);
        let opts = LoadOptions::default();
        load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap();
        // The log grows: the size no longer matches.
        std::fs::write(&log, format!("{LOG}(1.500000) can0 7FF#00\n")).unwrap();
        let entry = cache_path(&cache, &log, &opts);
        assert!(read_cache(&entry, FileStamp::of(&log).unwrap()).unwrap().is_none());
        let reloaded = load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap();
        assert_eq!(reloaded.frames.len(), 6);
        assert!(read_cache(&entry, FileStamp::of(&log).unwrap()).unwrap().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn corrupt_entries_fall_back_to_parsing() {
        let dir = temp_dir("corrupt");
        let log = dir.join("a.log");
        std::fs::write(&log, LOG).unwrap();
        let cache = dir.join(CACHE_DIR);
        let opts = LoadOptions::default();
        let good = load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap();
        let entry = cache_path(&cache, &log, &opts);
        let stamp = FileStamp::of(&log).unwrap();
        let bytes = std::fs::read(&entry).unwrap();

        // Truncated file.
        std::fs::write(&entry, &bytes[..bytes.len() - 7]).unwrap();
        assert!(read_cache(&entry, stamp).is_err());
        assert_same(&good, &load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap());
        // The fallback rewrote a valid entry.
        assert!(read_cache(&entry, stamp).unwrap().is_some());

        // Wrong magic.
        let mut bad = bytes.clone();
        bad[0] ^= 0xFF;
        std::fs::write(&entry, &bad).unwrap();
        assert!(read_cache(&entry, stamp).is_err());

        // Absurd frame count must not allocate or crash.
        let mut bad = bytes.clone();
        let needle = (good.frames.len() as u64).to_le_bytes();
        let pos = bad.windows(8).rposition(|w| w == needle).unwrap();
        bad[pos..pos + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        std::fs::write(&entry, &bad).unwrap();
        assert!(read_cache(&entry, stamp).is_err());

        // Random garbage.
        std::fs::write(&entry, b"not a cache").unwrap();
        assert!(read_cache(&entry, stamp).is_err());
        assert_same(&good, &load_capture_cached(&log, CaptureId(1), &opts, None, &cache).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn options_select_distinct_entries() {
        let dir = Path::new("/tmp/x/.cantilever-cache");
        let log = Path::new("/tmp/x/a.log");
        let base = cache_path(dir, log, &LoadOptions::default());
        let filtered = cache_path(dir, log, &LoadOptions { iface_filter: Some("can1".into()), ..Default::default() });
        let delta = cache_path(dir, log, &LoadOptions { timestamps: TimestampMode::Delta, ..Default::default() });
        let other = cache_path(dir, Path::new("/tmp/y/a.log"), &LoadOptions::default());
        assert!(base != filtered && base != delta && base != other && filtered != delta);
        // Labels do not affect parsing, so they share an entry.
        assert_eq!(base, cache_path(dir, log, &LoadOptions { label: Some("x".into()), ..Default::default() }));
    }

    #[test]
    fn filtered_load_is_cached_separately() {
        let dir = temp_dir("filter");
        let log = dir.join("a.log");
        std::fs::write(&log, LOG).unwrap();
        let cache = dir.join(CACHE_DIR);
        let all = load_capture_cached(&log, CaptureId(1), &LoadOptions::default(), None, &cache).unwrap();
        let opts = LoadOptions { iface_filter: Some("can1".into()), ..Default::default() };
        let one = load_capture_cached(&log, CaptureId(2), &opts, None, &cache).unwrap();
        let again = load_capture_cached(&log, CaptureId(2), &opts, None, &cache).unwrap();
        assert_eq!(all.frames.len(), 5);
        assert_eq!(one.frames.len(), 1);
        assert_same(&one, &again);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
