//! Parser for candump logs.
//!
//! Two line shapes are understood:
//!
//! * the log format written by `candump -l` / `candump -L`:
//!   `(1700000000.123456) can0 123#DEADBEEF`
//! * the human-readable console output, as long as it carries a timestamp
//!   (`-ta`, `-td`, `-tz` or `-tA`):
//!   `(1700000000.123456)  can0  123   [4]  DE AD BE EF`
//!
//! Malformed lines are counted, remembered with their line number and
//! skipped; they are never fatal.

use std::fmt;
use std::io::{self, Read};

use memchr::memchr;

use crate::frame::{CAN_MAX_DLEN, CANFD_MAX_DLEN, EFF_MASK, ERR_FLAG, Frame, FrameKind, MessageKey, SFF_MASK, flags};

/// How timestamps in the log should be interpreted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimestampMode {
    /// Absolute, unless a human-readable log is clearly a `-td` delta log.
    #[default]
    Auto,
    /// Every timestamp is a point in time (epoch, zero-based or dated).
    Absolute,
    /// Every timestamp is the delay since the previous frame (`candump -td`).
    Delta,
}

#[derive(Clone, Debug)]
pub struct ParseOptions {
    pub timestamps: TimestampMode,
    /// Keep only frames from this interface.
    pub iface_filter: Option<String>,
    /// How many malformed lines to remember in detail (all are counted).
    pub max_stored_errors: usize,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { timestamps: TimestampMode::Auto, iface_filter: None, max_stored_errors: 1000 }
    }
}

/// Why a line could not be turned into a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineError {
    /// The line does not start with a `(timestamp)`.
    NoTimestamp,
    BadTimestamp,
    MissingInterface,
    MissingFrame,
    BadId,
    IdOutOfRange,
    BadLength,
    BadData,
    /// More payload bytes than the frame type allows.
    PayloadTooLong,
    /// Fewer payload bytes than the announced length.
    PayloadTooShort,
    TrailingText,
    TooManyInterfaces,
    LineTooLong,
    /// The capture hit the 2^32 frame or payload-byte limit.
    CaptureFull,
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LineError::NoTimestamp => "no (timestamp) at start of line; capture with candump -L or -ta",
            LineError::BadTimestamp => "malformed timestamp",
            LineError::MissingInterface => "missing interface name",
            LineError::MissingFrame => "missing frame after interface",
            LineError::BadId => "malformed CAN identifier",
            LineError::IdOutOfRange => "CAN identifier out of range",
            LineError::BadLength => "malformed length field",
            LineError::BadData => "malformed payload",
            LineError::PayloadTooLong => "payload longer than the frame type allows",
            LineError::PayloadTooShort => "payload shorter than the announced length",
            LineError::TrailingText => "unexpected text after the frame",
            LineError::TooManyInterfaces => "more than 255 distinct interfaces",
            LineError::LineTooLong => "line too long",
            LineError::CaptureFull => "capture size limit reached; remaining lines ignored",
        })
    }
}

/// A malformed line, kept for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line number in the (decompressed) file.
    pub line: u64,
    pub kind: LineError,
    /// The start of the offending line.
    pub excerpt: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}: {}", self.line, self.kind, self.excerpt)
    }
}

/// Result of parsing one log.
#[derive(Debug, Default)]
pub struct ParsedLog {
    /// Frames sorted by time; `ts_us` is relative to the first frame.
    pub frames: Vec<Frame>,
    pub payload: Vec<u8>,
    pub interfaces: Vec<String>,
    pub errors: Vec<ParseError>,
    /// Total malformed lines (may exceed `errors.len()`).
    pub error_count: u64,
    pub line_count: u64,
    /// Absolute timestamp of the first frame in microseconds.
    pub start_abs_us: u64,
    /// Timestamps were treated as `-td` deltas.
    pub delta_timestamps: bool,
    /// Frames were not in time order in the file and had to be sorted.
    pub reordered: bool,
    /// Parsing stopped early because a size limit was hit.
    pub truncated: bool,
}

const fn build_hex_table() -> [u8; 256] {
    let mut t = [0xFFu8; 256];
    let mut i = 0;
    while i < 10 {
        t[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0;
    while i < 6 {
        t[b'a' as usize + i] = 10 + i as u8;
        t[b'A' as usize + i] = 10 + i as u8;
        i += 1;
    }
    t
}

static HEX: [u8; 256] = build_hex_table();

#[inline(always)]
fn hexval(b: u8) -> u8 {
    HEX[b as usize]
}

#[inline(always)]
fn is_ws(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_uint(b: &[u8]) -> Option<u64> {
    if b.is_empty() {
        return None;
    }
    let mut v: u64 = 0;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as u64)?;
    }
    Some(v)
}

/// Fractional seconds (digits after the dot) to microseconds.
fn parse_frac_us(b: &[u8]) -> Option<u64> {
    let mut frac = 0u64;
    let mut digits = 0;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        if digits < 6 {
            frac = frac * 10 + (c - b'0') as u64;
            digits += 1;
        }
    }
    while digits < 6 {
        frac *= 10;
        digits += 1;
    }
    Some(frac)
}

/// `YYYY-MM-DD HH:MM:SS.ffffff` (candump `-tA`), interpreted as UTC.
fn parse_date_ts(b: &[u8]) -> Option<u64> {
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year = parse_uint(&b[0..4])? as i64;
    let month = parse_uint(&b[5..7])? as i64;
    let day = parse_uint(&b[8..10])? as i64;
    let hour = parse_uint(&b[11..13])?;
    let min = parse_uint(&b[14..16])?;
    let sec = parse_uint(&b[17..19])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let frac = match b.get(19) {
        None => 0,
        Some(b'.') => parse_frac_us(&b[20..])?,
        Some(_) => return None,
    };
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let secs = days as u64 * 86_400 + hour * 3600 + min * 60 + sec;
    secs.checked_mul(1_000_000)?.checked_add(frac)
}

/// Parse the text between the parentheses of a candump timestamp.
fn parse_ts(inner: &[u8]) -> Option<u64> {
    if inner.len() > 10 && inner[4] == b'-' {
        return parse_date_ts(inner);
    }
    let dot = memchr(b'.', inner);
    let (secs, frac) = match dot {
        Some(d) => (parse_uint(&inner[..d])?, parse_frac_us(&inner[d + 1..])?),
        None => (parse_uint(inner)?, 0),
    };
    secs.checked_mul(1_000_000)?.checked_add(frac)
}

/// Decoded identifier field: key bits plus whether it was an error frame.
struct IdField {
    id: u32,
    extended: bool,
    error: bool,
}

fn parse_id(tok: &[u8]) -> Result<IdField, LineError> {
    if tok.is_empty() || tok.len() > 8 {
        return Err(LineError::BadId);
    }
    let mut v: u32 = 0;
    for &c in tok {
        let h = hexval(c);
        if h > 15 {
            return Err(LineError::BadId);
        }
        v = (v << 4) | h as u32;
    }
    if tok.len() <= 3 {
        if v > SFF_MASK {
            return Err(LineError::IdOutOfRange);
        }
        Ok(IdField { id: v, extended: false, error: false })
    } else if v & ERR_FLAG != 0 && v & !(EFF_MASK | ERR_FLAG) == 0 {
        Ok(IdField { id: v & EFF_MASK, extended: true, error: true })
    } else if v > EFF_MASK {
        Err(LineError::IdOutOfRange)
    } else {
        Ok(IdField { id: v, extended: true, error: false })
    }
}

/// Incremental line consumer that accumulates frames.
pub struct LogBuilder {
    frames: Vec<Frame>,
    payload: Vec<u8>,
    interfaces: Vec<Vec<u8>>,
    last_iface: usize,
    iface_filter: Option<Vec<u8>>,
    errors: Vec<ParseError>,
    error_count: u64,
    line_no: u64,
    human_lines: u64,
    max_errors: usize,
    truncated: bool,
    mode: TimestampMode,
}

impl LogBuilder {
    pub fn new(opts: &ParseOptions) -> Self {
        Self {
            frames: Vec::new(),
            payload: Vec::new(),
            interfaces: Vec::new(),
            last_iface: 0,
            iface_filter: opts.iface_filter.as_ref().map(|s| s.as_bytes().to_vec()),
            errors: Vec::new(),
            error_count: 0,
            line_no: 0,
            human_lines: 0,
            max_errors: opts.max_stored_errors,
            truncated: false,
            mode: opts.timestamps,
        }
    }

    /// Frames accepted so far.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    fn record_error(&mut self, kind: LineError, line: &[u8]) {
        self.error_count += 1;
        if self.errors.len() < self.max_errors {
            let cut = line.len().min(80);
            let mut excerpt: String =
                String::from_utf8_lossy(&line[..cut]).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            if line.len() > cut {
                excerpt.push('…');
            }
            self.errors.push(ParseError { line: self.line_no, kind, excerpt });
        }
    }

    /// Record an over-long line that was skipped by the reader.
    fn push_overlong(&mut self, head: &[u8]) {
        self.line_no += 1;
        self.record_error(LineError::LineTooLong, head);
    }

    /// Feed one line (without its newline).
    pub fn push_line(&mut self, line: &[u8]) {
        self.line_no += 1;
        let mut end = line.len();
        while end > 0 && (is_ws(line[end - 1]) || line[end - 1] == b'\r') {
            end -= 1;
        }
        let line = &line[..end];
        if line.is_empty() || line.iter().all(|&b| is_ws(b)) {
            return;
        }
        if self.truncated {
            return;
        }
        let payload_mark = self.payload.len();
        if let Err(kind) = self.parse_line(line) {
            self.payload.truncate(payload_mark);
            if kind == LineError::CaptureFull {
                self.truncated = true;
            }
            self.record_error(kind, line);
        }
    }

    fn intern_iface(&mut self, name: &[u8]) -> Result<u8, LineError> {
        if let Some(cur) = self.interfaces.get(self.last_iface)
            && cur.as_slice() == name
        {
            return Ok(self.last_iface as u8);
        }
        if let Some(pos) = self.interfaces.iter().position(|i| i.as_slice() == name) {
            self.last_iface = pos;
            return Ok(pos as u8);
        }
        if self.interfaces.len() >= 255 {
            return Err(LineError::TooManyInterfaces);
        }
        self.interfaces.push(name.to_vec());
        self.last_iface = self.interfaces.len() - 1;
        Ok(self.last_iface as u8)
    }

    /// Decode a run of hex byte pairs (log format) into the arena.
    fn decode_log_payload(&mut self, hex: &[u8], max: usize) -> Result<u8, LineError> {
        self.payload.reserve(CANFD_MAX_DLEN);
        let mut j = 0;
        let mut count = 0usize;
        let n = hex.len();
        while j < n {
            let c = hex[j];
            if c == b'.' {
                j += 1;
                continue;
            }
            if c == b'_' {
                // Optional raw-DLC suffix for classic frames (`_9`..`_F`).
                if j + 2 == n && hexval(hex[j + 1]) <= 15 {
                    break;
                }
                return Err(LineError::BadData);
            }
            if j + 1 >= n {
                return Err(LineError::BadData);
            }
            let hi = hexval(c);
            let lo = hexval(hex[j + 1]);
            if (hi | lo) > 15 {
                return Err(LineError::BadData);
            }
            if count == max {
                return Err(LineError::PayloadTooLong);
            }
            self.payload.push((hi << 4) | lo);
            count += 1;
            j += 2;
        }
        Ok(count as u8)
    }

    #[inline]
    fn parse_line(&mut self, line: &[u8]) -> Result<(), LineError> {
        let n = line.len();
        let mut i = 0;
        while i < n && is_ws(line[i]) {
            i += 1;
        }
        if i >= n || line[i] != b'(' {
            return Err(LineError::NoTimestamp);
        }
        let close = i + memchr(b')', &line[i..]).ok_or(LineError::BadTimestamp)?;
        let ts = parse_ts(&line[i + 1..close]).ok_or(LineError::BadTimestamp)?;
        i = close + 1;
        while i < n && is_ws(line[i]) {
            i += 1;
        }
        let s = i;
        while i < n && !is_ws(line[i]) {
            i += 1;
        }
        let iface = &line[s..i];
        if iface.is_empty() {
            return Err(LineError::MissingInterface);
        }
        while i < n && is_ws(line[i]) {
            i += 1;
        }
        if i >= n {
            return Err(LineError::MissingFrame);
        }
        let s = i;
        while i < n && !is_ws(line[i]) {
            i += 1;
        }
        let tok = &line[s..i];

        let mut fl = 0u8;
        let mut fd = false;
        let kind;
        let len;
        let idf;
        let data_off = self.payload.len();

        if let Some(hash) = memchr(b'#', tok) {
            // Log format: ID#DATA, ID##<flags>DATA, ID#R[len]
            idf = parse_id(&tok[..hash])?;
            let after = &tok[hash + 1..];
            if after.first() == Some(&b'#') {
                fd = true;
                let flag_nibble = after.get(1).map(|&c| hexval(c)).filter(|&h| h <= 15).ok_or(LineError::BadData)?;
                if flag_nibble & 0x1 != 0 {
                    fl |= flags::BRS;
                }
                if flag_nibble & 0x2 != 0 {
                    fl |= flags::ESI;
                }
                len = self.decode_log_payload(&after[2..], CANFD_MAX_DLEN)?;
                kind = FrameKind::Data;
            } else if matches!(after.first(), Some(b'R' | b'r')) {
                let rest = &after[1..];
                // Optional requested length, optionally followed by a raw-DLC suffix.
                let rest = match memchr(b'_', rest) {
                    Some(u) if u + 2 == rest.len() && hexval(rest[u + 1]) <= 15 => &rest[..u],
                    Some(_) => return Err(LineError::BadLength),
                    None => rest,
                };
                len = match rest {
                    [] => 0,
                    [d] if d.is_ascii_digit() && *d <= b'8' => d - b'0',
                    _ => return Err(LineError::BadLength),
                };
                kind = FrameKind::Remote;
            } else {
                len = self.decode_log_payload(after, CAN_MAX_DLEN)?;
                kind = FrameKind::Data;
            }
            // Optional direction marker written by `candump -x`.
            while i < n && is_ws(line[i]) {
                i += 1;
            }
            if i < n {
                match &line[i..] {
                    b"T" => fl |= flags::TX,
                    b"R" => {}
                    _ => return Err(LineError::TrailingText),
                }
            }
        } else {
            // Human-readable console format.
            let mut tok = tok;
            let next = |i: &mut usize| -> &[u8] {
                while *i < n && is_ws(line[*i]) {
                    *i += 1;
                }
                let s = *i;
                while *i < n && !is_ws(line[*i]) {
                    *i += 1;
                }
                &line[s..*i]
            };
            if tok == b"TX" || tok == b"RX" {
                if tok == b"TX" {
                    fl |= flags::TX;
                }
                let brs = next(&mut i);
                let esi = next(&mut i);
                match (brs, esi) {
                    ([b'B' | b'-'], [b'E' | b'-']) => {
                        if brs == b"B" {
                            fl |= flags::BRS;
                        }
                        if esi == b"E" {
                            fl |= flags::ESI;
                        }
                    }
                    _ => return Err(LineError::MissingFrame),
                }
                tok = next(&mut i);
            }
            idf = parse_id(tok)?;
            let lt = next(&mut i);
            let announced = match lt {
                [b'[', d, b']'] if d.is_ascii_digit() => (d - b'0') as usize,
                [b'[', a, b, b']'] if a.is_ascii_digit() && b.is_ascii_digit() => {
                    fd = true;
                    ((a - b'0') * 10 + (b - b'0')) as usize
                }
                _ => return Err(LineError::BadLength),
            };
            if announced > if fd { CANFD_MAX_DLEN } else { CAN_MAX_DLEN } {
                return Err(LineError::PayloadTooLong);
            }
            while i < n && is_ws(line[i]) {
                i += 1;
            }
            if line[i..].starts_with(b"remote request") {
                kind = FrameKind::Remote;
                len = announced as u8;
            } else {
                self.payload.reserve(CANFD_MAX_DLEN);
                for _ in 0..announced {
                    while i < n && is_ws(line[i]) {
                        i += 1;
                    }
                    if i + 1 >= n {
                        return Err(LineError::PayloadTooShort);
                    }
                    let hi = hexval(line[i]);
                    let lo = hexval(line[i + 1]);
                    if (hi | lo) > 15 {
                        return Err(LineError::BadData);
                    }
                    if i + 2 < n && !is_ws(line[i + 2]) {
                        return Err(LineError::BadData);
                    }
                    self.payload.push((hi << 4) | lo);
                    i += 2;
                }
                kind = FrameKind::Data;
                len = announced as u8;
                // Anything after the payload (ASCII column, ERRORFRAME) is ignored.
            }
            self.human_lines += 1;
        }

        if let Some(filter) = &self.iface_filter
            && filter.as_slice() != iface
        {
            self.payload.truncate(data_off);
            return Ok(());
        }
        if self.frames.len() >= u32::MAX as usize - 1 || self.payload.len() > u32::MAX as usize {
            return Err(LineError::CaptureFull);
        }
        let iface_idx = self.intern_iface(iface)?;
        let kind = if idf.error { FrameKind::Error } else { kind };
        self.frames.push(Frame {
            ts_us: ts,
            data_off: data_off as u32,
            key: MessageKey { id: idf.id, extended: idf.extended, fd: fd && !idf.error },
            iface: iface_idx,
            kind,
            len,
            flags: fl,
        });
        Ok(())
    }

    /// Finish parsing: resolve delta timestamps, sort and rebase to the first frame.
    pub fn finish(mut self) -> ParsedLog {
        let mut delta = false;
        match self.mode {
            TimestampMode::Delta => delta = true,
            TimestampMode::Absolute => {}
            TimestampMode::Auto => {
                // `-td` and `-tz` print the same shape; a delta log jumps
                // backwards constantly, a zero-based one essentially never.
                if self.human_lines > 0 && self.frames.len() >= 3 {
                    let decreases = self.frames.windows(2).filter(|w| w[1].ts_us < w[0].ts_us).count();
                    delta = decreases * 10 > self.frames.len();
                }
            }
        }
        if delta {
            let mut acc = 0u64;
            for (i, f) in self.frames.iter_mut().enumerate() {
                if i > 0 {
                    acc = acc.saturating_add(f.ts_us);
                }
                f.ts_us = acc;
            }
        }
        let reordered = !self.frames.is_sorted_by_key(|f| f.ts_us);
        if reordered {
            self.frames.sort_by_key(|f| f.ts_us);
        }
        let start = self.frames.first().map_or(0, |f| f.ts_us);
        for f in &mut self.frames {
            f.ts_us -= start;
        }
        self.frames.shrink_to_fit();
        self.payload.shrink_to_fit();
        ParsedLog {
            frames: self.frames,
            payload: self.payload,
            interfaces: self.interfaces.iter().map(|i| String::from_utf8_lossy(i).into_owned()).collect(),
            errors: self.errors,
            error_count: self.error_count,
            line_count: self.line_no,
            start_abs_us: start,
            delta_timestamps: delta,
            reordered,
            truncated: self.truncated,
        }
    }
}

/// Parse a complete log held in memory.
pub fn parse_bytes(data: &[u8], opts: &ParseOptions) -> ParsedLog {
    let mut b = LogBuilder::new(opts);
    let mut start = 0;
    for nl in memchr::memchr_iter(b'\n', data) {
        b.push_line(&data[start..nl]);
        start = nl + 1;
    }
    if start < data.len() {
        b.push_line(&data[start..]);
    }
    b.finish()
}

/// Parse a complete log held in a string.
pub fn parse_str(text: &str, opts: &ParseOptions) -> ParsedLog {
    parse_bytes(text.as_bytes(), opts)
}

const CHUNK: usize = 1 << 20;
/// Lines longer than this are treated as garbage and skipped.
const MAX_LINE: usize = 1 << 16;

/// Parse a log from a stream without holding the whole file in memory.
///
/// `on_chunk` is called after each chunk with the number of frames parsed so far.
pub fn parse_reader<R: Read>(
    mut reader: R,
    opts: &ParseOptions,
    mut on_chunk: impl FnMut(usize),
) -> io::Result<ParsedLog> {
    let mut b = LogBuilder::new(opts);
    let mut buf = vec![0u8; CHUNK + MAX_LINE];
    let mut filled = 0usize;
    // True while skipping the remainder of an over-long line.
    let mut discarding = false;
    loop {
        let read = match reader.read(&mut buf[filled..]) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if read == 0 {
            break;
        }
        filled += read;
        let mut start = 0;
        if discarding {
            match memchr(b'\n', &buf[..filled]) {
                Some(nl) => {
                    start = nl + 1;
                    discarding = false;
                }
                None => {
                    filled = 0;
                    continue;
                }
            }
        }
        let mut last = start;
        for nl in memchr::memchr_iter(b'\n', &buf[start..filled]) {
            let nl = start + nl;
            b.push_line(&buf[last..nl]);
            last = nl + 1;
        }
        if filled - last > MAX_LINE {
            b.push_overlong(&buf[last..last + 80]);
            discarding = true;
            filled = 0;
        } else {
            buf.copy_within(last..filled, 0);
            filled -= last;
        }
        on_chunk(b.frame_count());
    }
    if filled > 0 && !discarding {
        b.push_line(&buf[..filled]);
    }
    on_chunk(b.frame_count());
    Ok(b.finish())
}

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Append `value` as exactly `digits` upper-case hex digits.
fn push_hex(out: &mut String, value: u32, digits: u32) {
    for shift in (0..digits).rev() {
        out.push(HEX_DIGITS[((value >> (shift * 4)) & 0xF) as usize] as char);
    }
}

/// Append `value` in decimal, zero-padded to at least `min_digits`.
fn push_dec(out: &mut String, mut value: u64, min_digits: usize) {
    let mut buf = [b'0'; 20];
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    start = start.min(buf.len() - min_digits.min(buf.len()));
    out.extend(buf[start..].iter().map(|&b| b as char));
}

/// Format a frame the way `candump -L` writes it (used for tests, sample
/// data and saving captures).
///
/// Saving a capture formats every frame, so this avoids the formatting
/// machinery of `write!` for the parts that repeat millions of times.
pub fn format_log_line(abs_ts_us: u64, iface: &str, frame: &Frame, payload: &[u8], out: &mut String) {
    out.push('(');
    push_dec(out, abs_ts_us / 1_000_000, 1);
    out.push('.');
    push_dec(out, abs_ts_us % 1_000_000, 6);
    out.push_str(") ");
    out.push_str(iface);
    out.push(' ');
    match frame.kind {
        FrameKind::Error => push_hex(out, frame.key.id | ERR_FLAG, 8),
        _ if frame.key.extended || frame.key.id > 0xFFF => push_hex(out, frame.key.id, 8),
        _ => push_hex(out, frame.key.id, 3),
    }
    out.push('#');
    if frame.kind == FrameKind::Remote {
        out.push('R');
        if frame.len > 0 {
            push_dec(out, frame.len as u64, 1);
        }
    } else {
        if frame.key.fd && frame.kind == FrameKind::Data {
            let nib = (frame.flags & flags::BRS != 0) as u8 | (((frame.flags & flags::ESI != 0) as u8) << 1);
            out.push('#');
            push_hex(out, nib as u32, 1);
        }
        out.reserve(payload.len() * 2 + 4);
        for &b in payload {
            push_hex(out, b as u32, 2);
        }
    }
    if frame.flags & flags::TX != 0 {
        out.push_str(" T");
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting_helpers() {
        let mut s = String::new();
        push_dec(&mut s, 0, 1);
        s.push(' ');
        push_dec(&mut s, 42, 6);
        s.push(' ');
        push_dec(&mut s, 1_234_567, 6);
        s.push(' ');
        push_dec(&mut s, u64::MAX, 1);
        s.push(' ');
        push_dec(&mut s, 7, 99);
        assert_eq!(s, "0 000042 1234567 18446744073709551615 00000000000000000007");
        let mut s = String::new();
        push_hex(&mut s, 0x7FF, 3);
        s.push(' ');
        push_hex(&mut s, 0x1F, 8);
        s.push(' ');
        push_hex(&mut s, 0xA, 2);
        s.push(' ');
        push_hex(&mut s, 0xDEAD_BEEF, 8);
        assert_eq!(s, "7FF 0000001F 0A DEADBEEF");
    }

    #[test]
    fn formatting_matches_candump() {
        let line = |ts, iface: &str, key, kind, len, flags, data: &[u8]| {
            let mut out = String::new();
            let frame = Frame { ts_us: 0, data_off: 0, key, iface: 0, kind, len, flags };
            format_log_line(ts, iface, &frame, data, &mut out);
            out
        };
        let std = MessageKey::standard(0x123);
        assert_eq!(
            line(1_700_000_000_123_456, "can0", std, FrameKind::Data, 4, 0, &[0xDE, 0xAD, 0xBE, 0xEF]),
            "(1700000000.123456) can0 123#DEADBEEF\n"
        );
        assert_eq!(line(5, "vcan1", MessageKey::standard(0x7), FrameKind::Data, 0, 0, &[]), "(0.000005) vcan1 007#\n");
        let ext = MessageKey::extended(0x18FE_F100);
        assert_eq!(
            line(1_000_000, "can0", ext, FrameKind::Data, 1, flags::TX, &[0x0A]),
            "(1.000000) can0 18FEF100#0A T\n"
        );
        assert_eq!(
            line(0, "can0", MessageKey::extended(0x1), FrameKind::Data, 0, 0, &[]),
            "(0.000000) can0 00000001#\n"
        );
        assert_eq!(line(0, "can0", std, FrameKind::Remote, 0, 0, &[]), "(0.000000) can0 123#R\n");
        assert_eq!(line(0, "can0", std, FrameKind::Remote, 8, 0, &[]), "(0.000000) can0 123#R8\n");
        let fd = MessageKey { id: 0x123, extended: false, fd: true };
        assert_eq!(
            line(0, "can0", fd, FrameKind::Data, 2, flags::BRS | flags::ESI, &[1, 2]),
            "(0.000000) can0 123##30102\n"
        );
        assert_eq!(line(0, "can0", fd, FrameKind::Data, 0, 0, &[]), "(0.000000) can0 123##0\n");
        let err = MessageKey::extended(0x80);
        assert_eq!(
            line(0, "can0", err, FrameKind::Error, 8, 0, &[0; 8]),
            "(0.000000) can0 20000080#0000000000000000\n"
        );
    }

    fn parse(text: &str) -> ParsedLog {
        parse_str(text, &ParseOptions::default())
    }

    fn data(log: &ParsedLog, i: usize) -> &[u8] {
        let f = &log.frames[i];
        &log.payload[f.data_off as usize..f.data_off as usize + f.payload_len()]
    }

    #[test]
    fn log_standard_frame() {
        let log = parse("(1700000000.123456) can0 123#DEADBEEF\n");
        assert_eq!(log.error_count, 0);
        assert_eq!(log.frames.len(), 1);
        let f = log.frames[0];
        assert_eq!(f.key, MessageKey::standard(0x123));
        assert_eq!(f.kind, FrameKind::Data);
        assert_eq!(f.len, 4);
        assert_eq!(f.ts_us, 0);
        assert_eq!(log.start_abs_us, 1_700_000_000_123_456);
        assert_eq!(data(&log, 0), &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(log.interfaces, vec!["can0"]);
    }

    #[test]
    fn log_extended_frame() {
        let log = parse("(1700000000.123456) can0 18FEF100#0102030405060708\n");
        let f = log.frames[0];
        assert_eq!(f.key, MessageKey::extended(0x18FEF100));
        assert_eq!(data(&log, 0), &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn log_extended_with_small_value() {
        let log = parse("(1.0) can0 00000123#11\n");
        assert_eq!(log.frames[0].key, MessageKey::extended(0x123));
    }

    #[test]
    fn log_fd_frame() {
        let log = parse("(1700000000.123456) can0 123##1AABBCCDD\n");
        let f = log.frames[0];
        assert_eq!(f.key, MessageKey::standard(0x123).with_fd(true));
        assert_eq!(f.flags & flags::BRS, flags::BRS);
        assert_eq!(f.flags & flags::ESI, 0);
        assert_eq!(data(&log, 0), &[0xAA, 0xBB, 0xCC, 0xDD]);
        // 64-byte FD payload.
        let line = format!("(2.0) can0 1ABCDEF0##3{}\n", "5A".repeat(64));
        let log = parse(&line);
        assert_eq!(log.error_count, 0);
        assert_eq!(log.frames[0].len, 64);
        assert_eq!(log.frames[0].flags & (flags::BRS | flags::ESI), flags::BRS | flags::ESI);
        assert!(log.frames[0].key.extended && log.frames[0].key.fd);
        // FD with empty payload.
        let log = parse("(2.0) can0 123##0\n");
        assert_eq!(log.frames[0].len, 0);
        assert!(log.frames[0].key.fd);
    }

    #[test]
    fn log_rtr_frames() {
        let log = parse("(1.0) can0 123#R\n(2.0) can0 124#R4\n(3.0) can0 18FEF100#R8\n");
        assert_eq!(log.error_count, 0);
        assert_eq!(log.frames[0].kind, FrameKind::Remote);
        assert_eq!(log.frames[0].len, 0);
        assert_eq!(log.frames[1].len, 4);
        assert_eq!(log.frames[1].payload_len(), 0);
        assert_eq!(log.frames[2].key, MessageKey::extended(0x18FEF100));
        assert_eq!(log.frames[2].len, 8);
    }

    #[test]
    fn log_error_frame() {
        let log = parse("(1700000000.123456) can0 20000080#0000000000000000\n");
        let f = log.frames[0];
        assert_eq!(f.kind, FrameKind::Error);
        assert_eq!(f.key.id, 0x80);
        assert_eq!(f.len, 8);
    }

    #[test]
    fn log_empty_payload_and_separators() {
        let log = parse("(1.0) can0 123#\n(2.0) can0 123#11.22.33\n(3.0) can0 123#1122334455667788_E\n");
        assert_eq!(log.error_count, 0, "{:?}", log.errors);
        assert_eq!(log.frames[0].len, 0);
        assert_eq!(data(&log, 1), &[0x11, 0x22, 0x33]);
        assert_eq!(log.frames[2].len, 8);
    }

    #[test]
    fn log_direction_marker() {
        let log = parse("(1.0) can0 123#11 T\n(2.0) can0 123#22 R\n(3.0) can0 123#33 X\n");
        assert_eq!(log.frames.len(), 2);
        assert_eq!(log.frames[0].flags & flags::TX, flags::TX);
        assert_eq!(log.frames[1].flags & flags::TX, 0);
        assert_eq!(log.error_count, 1);
        assert_eq!(log.errors[0].kind, LineError::TrailingText);
        assert_eq!(log.errors[0].line, 3);
    }

    #[test]
    fn human_readable_absolute() {
        let log = parse(
            " (1700000000.123456)  can0  123   [4]  DE AD BE EF\n \
             (1700000000.223456)  can0  18FEF100   [8]  01 02 03 04 05 06 07 08\n",
        );
        assert_eq!(log.error_count, 0, "{:?}", log.errors);
        assert_eq!(log.frames[0].key, MessageKey::standard(0x123));
        assert_eq!(data(&log, 0), &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(log.frames[1].key, MessageKey::extended(0x18FEF100));
        assert_eq!(log.frames[1].ts_us, 100_000);
        assert!(!log.delta_timestamps);
    }

    #[test]
    fn human_readable_fd_rtr_ascii_and_extra() {
        let log = parse(
            " (1.000000)  can0  123  [04]  DE AD BE EF\n \
             (1.100000)  can0  123   [0]  remote request\n \
             (1.200000)  can0  123   [2]  remote request\n \
             (1.300000)  can0  123   [4]  41 42 43 44   'ABCD'\n \
             (1.400000)  can0  TX B E  123  [02]  11 22\n \
             (1.500000)  can0  RX - -  18FEF100   [1]  FF\n \
             (1.600000)  can0  20000004   [8]  00 04 00 00 00 00 00 00   ERRORFRAME\n",
        );
        assert_eq!(log.error_count, 0, "{:?}", log.errors);
        assert!(log.frames[0].key.fd);
        assert_eq!(log.frames[1].kind, FrameKind::Remote);
        assert_eq!(log.frames[2].len, 2);
        assert_eq!(data(&log, 3), b"ABCD");
        assert_eq!(log.frames[4].flags, flags::TX | flags::BRS | flags::ESI);
        assert!(log.frames[4].key.fd);
        assert_eq!(log.frames[5].key, MessageKey::extended(0x18FEF100));
        assert_eq!(log.frames[6].kind, FrameKind::Error);
    }

    #[test]
    fn human_readable_dated() {
        let log = parse(" (2023-11-14 22:13:20.123456)  can0  123   [1]  01\n");
        assert_eq!(log.error_count, 0, "{:?}", log.errors);
        assert_eq!(log.start_abs_us, 1_700_000_000_123_456);
    }

    #[test]
    fn human_readable_delta_is_detected() {
        // candump -td: each stamp is the gap since the previous frame.
        let log = parse(
            " (000.000000)  can0  100   [1]  00\n \
             (000.010000)  can0  100   [1]  01\n \
             (000.005000)  can0  200   [1]  02\n \
             (000.010000)  can0  100   [1]  03\n \
             (000.002000)  can0  200   [1]  04\n",
        );
        assert!(log.delta_timestamps);
        let ts: Vec<u64> = log.frames.iter().map(|f| f.ts_us).collect();
        assert_eq!(ts, vec![0, 10_000, 15_000, 25_000, 27_000]);
        assert_eq!(log.start_abs_us, 0);
    }

    #[test]
    fn human_readable_zero_based_stays_absolute() {
        let log = parse(
            " (000.000000)  can0  100   [1]  00\n \
             (000.010000)  can0  100   [1]  01\n \
             (000.020000)  can0  100   [1]  02\n \
             (000.030000)  can0  100   [1]  03\n",
        );
        assert!(!log.delta_timestamps);
        assert_eq!(log.frames[3].ts_us, 30_000);
    }

    #[test]
    fn explicit_delta_mode() {
        let opts = ParseOptions { timestamps: TimestampMode::Delta, ..Default::default() };
        let log = parse_str("(0.5) can0 1#00\n(0.5) can0 1#01\n(0.25) can0 1#02\n", &opts);
        let ts: Vec<u64> = log.frames.iter().map(|f| f.ts_us).collect();
        assert_eq!(ts, vec![0, 500_000, 750_000]);
    }

    #[test]
    fn malformed_lines_are_counted_not_fatal() {
        let text = "\
garbage here
(1.0) can0 123#11
(1.1) can0
(1.2) can0 123#1
(1.3) can0 123#GG
(1.4) can0 800#11
(1.5) can0 123#112233445566778899
(bad) can0 123#11
(1.7) can0 FFFFFFFF#11
(1.8) can0 123  [9]  00
(1.9) can0 123  [2]  00

(2.0) can0 124#22
";
        let log = parse(text);
        assert_eq!(log.frames.len(), 2);
        assert_eq!(log.line_count, 13);
        let kinds: Vec<(u64, LineError)> = log.errors.iter().map(|e| (e.line, e.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                (1, LineError::NoTimestamp),
                (3, LineError::MissingFrame),
                (4, LineError::BadData),
                (5, LineError::BadData),
                (6, LineError::IdOutOfRange),
                (7, LineError::PayloadTooLong),
                (8, LineError::BadTimestamp),
                (9, LineError::IdOutOfRange),
                (10, LineError::PayloadTooLong),
                (11, LineError::PayloadTooShort),
            ]
        );
        assert_eq!(log.error_count, 10);
        // Payload arena only holds bytes of accepted frames.
        assert_eq!(log.payload, vec![0x11, 0x22]);
    }

    #[test]
    fn stored_errors_are_capped_but_counted() {
        let opts = ParseOptions { max_stored_errors: 3, ..Default::default() };
        let log = parse_str(&"junk\n".repeat(10), &opts);
        assert_eq!(log.errors.len(), 3);
        assert_eq!(log.error_count, 10);
    }

    #[test]
    fn interfaces_and_filter() {
        let text = "(1.0) can0 1#00\n(1.1) can1 2#00\n(1.2) can0 3#00\n(1.3) vcan7 4#00\n";
        let log = parse(text);
        assert_eq!(log.interfaces, vec!["can0", "can1", "vcan7"]);
        assert_eq!(log.frames.iter().map(|f| f.iface).collect::<Vec<_>>(), vec![0, 1, 0, 2]);
        let opts = ParseOptions { iface_filter: Some("can1".into()), ..Default::default() };
        let log = parse_str(text, &opts);
        assert_eq!(log.frames.len(), 1);
        assert_eq!(log.interfaces, vec!["can1"]);
        assert_eq!(log.error_count, 0);
    }

    #[test]
    fn out_of_order_frames_are_sorted() {
        let log = parse("(2.0) can0 2#00\n(1.0) can0 1#00\n(3.0) can0 3#00\n");
        assert!(log.reordered);
        assert_eq!(log.frames.iter().map(|f| f.key.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(log.frames.iter().map(|f| f.ts_us).collect::<Vec<_>>(), vec![0, 1_000_000, 2_000_000]);
    }

    #[test]
    fn crlf_and_missing_final_newline() {
        let log = parse("(1.0) can0 1#00\r\n(2.0) can0 2#11");
        assert_eq!(log.frames.len(), 2);
        assert_eq!(log.error_count, 0);
    }

    #[test]
    fn timestamp_fraction_widths() {
        let log = parse("(1.5) can0 1#00\n(2) can0 1#00\n(2.123456789) can0 1#00\n");
        assert_eq!(log.error_count, 0);
        assert_eq!(log.frames[1].ts_us, 500_000);
        assert_eq!(log.frames[2].ts_us, 623_456);
    }

    #[test]
    fn reader_matches_in_memory_parse() {
        let mut text = String::new();
        for i in 0..50_000u32 {
            text.push_str(&format!("(1700000000.{:06}) can{} {:03X}#{:08X}\n", i, i % 2, i % 0x7FF, i));
        }
        text.push_str("(1700000001.000000) can0 123#11"); // no trailing newline
        let a = parse(&text);
        // A reader that returns awkward chunk sizes.
        struct Dribble<'a>(&'a [u8], usize);
        impl Read for Dribble<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.1.min(buf.len()).min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                self.1 = self.1 % 4093 + 7;
                Ok(n)
            }
        }
        let b = parse_reader(Dribble(text.as_bytes(), 1), &ParseOptions::default(), |_| {}).unwrap();
        assert_eq!(a.frames, b.frames);
        assert_eq!(a.payload, b.payload);
        assert_eq!(a.line_count, b.line_count);
        assert_eq!(b.frames.len(), 50_001);
    }

    #[test]
    fn overlong_line_is_skipped() {
        let mut text = String::from("(1.0) can0 1#00\n");
        text.push_str(&"x".repeat(3 * (1 << 20)));
        text.push_str("\n(2.0) can0 2#11\n");
        let log = parse_reader(text.as_bytes(), &ParseOptions::default(), |_| {}).unwrap();
        assert_eq!(log.frames.len(), 2);
        assert_eq!(log.error_count, 1);
        assert_eq!(log.errors[0].kind, LineError::LineTooLong);
        assert_eq!(log.errors[0].line, 2);
        assert_eq!(log.line_count, 3);
    }

    #[test]
    fn format_round_trips() {
        let text = "(1700000000.123456) can0 123#DEADBEEF\n\
                    (1700000000.223456) can1 18FEF100#0102030405060708\n\
                    (1700000000.323456) can0 123##1AABBCCDD\n\
                    (1700000000.423456) can0 123#R\n\
                    (1700000000.523456) can0 123#R4\n\
                    (1700000000.623456) can0 20000080#0000000000000000\n\
                    (1700000000.723456) can0 7FF# T\n";
        let log = parse(text);
        assert_eq!(log.error_count, 0, "{:?}", log.errors);
        let mut out = String::new();
        for (i, f) in log.frames.iter().enumerate() {
            format_log_line(log.start_abs_us + f.ts_us, &log.interfaces[f.iface as usize], f, data(&log, i), &mut out);
        }
        assert_eq!(out, text);
    }
}
