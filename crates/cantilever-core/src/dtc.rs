//! J1939 diagnostics (SAE J1939-73): the trouble codes ECUs list in their
//! diagnostic messages, when a capture has them listed, and tables of what
//! the codes mean.
//!
//! A diagnostic message that lists trouble codes (DM1 and its relatives) is
//! two bytes of lamp status followed by four bytes per code. A single code
//! fits one frame; more of them arrive through the transport protocol, which
//! [`J1939Analysis`] reassembles.
//!
//! No SAE definitions are bundled. What the 32 failure modes are is said
//! here in a few words of our own; what an SPN stands for is for the user to
//! say, or to import from a table.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::capture::Capture;
use crate::frame::FrameKind;
use crate::j1939::{J1939Analysis, J1939Id};
use crate::project::{DtcDef, DtcId, MAX_FMI, MAX_SPN, Project};
use crate::undo::Edit;

/// One trouble code as an ECU lists it: four bytes of a diagnostic message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Dtc {
    /// Suspect parameter number: what is in trouble.
    pub spn: u32,
    /// Failure mode identifier: in what way.
    pub fmi: u8,
    /// How often the fault has occurred, where the ECU counts (it stops at 126).
    pub count: Option<u8>,
    /// The SPN conversion method bit. An ECU that sets it lays the SPN out
    /// the way an older version of the standard did, and does not say which:
    /// see [`Dtc::older_spns`].
    pub cm: bool,
}

impl Dtc {
    /// Read a code the way the standard has laid it out since 1996 (its
    /// "version 4"): the SPN's low 16 bits first, low byte first, then its
    /// top three bits above the failure mode.
    pub fn from_bytes(b: [u8; 4]) -> Dtc {
        let count = b[3] & 0x7F;
        Dtc {
            spn: b[0] as u32 | (b[1] as u32) << 8 | ((b[2] >> 5) as u32) << 16,
            fmi: b[2] & 0x1F,
            count: (count != 0x7F).then_some(count),
            cm: b[3] & 0x80 != 0,
        }
    }

    pub fn to_bytes(&self) -> [u8; 4] {
        let spn = self.spn & MAX_SPN;
        [
            spn as u8,
            (spn >> 8) as u8,
            ((spn >> 16) as u8) << 5 | (self.fmi & MAX_FMI),
            (self.cm as u8) << 7 | self.count.map_or(0x7F, |c| c.min(126)),
        ]
    }

    pub fn id(&self) -> DtcId {
        DtcId { spn: self.spn, fmi: self.fmi }
    }

    /// Whether the four bytes say that there is no code: all zeros, as the
    /// standard has it, or all ones.
    pub fn is_none(&self) -> bool {
        self.spn == 0 || (self.spn == MAX_SPN && self.fmi == MAX_FMI)
    }

    /// The SPN as it reads if the ECU laid the code out the way versions 1
    /// and 2 of the standard did, in that order. This is of interest when
    /// [`cm`](Self::cm) is set: version 3 reads like the present one.
    pub fn older_spns(&self) -> [u32; 2] {
        let (first, second, last) = (self.spn & 0xFF, self.spn >> 8 & 0xFF, self.spn >> 16);
        [first << 11 | second << 3 | last, second << 11 | first << 3 | last]
    }
}

/// What a failure mode identifier says is wrong, in a few words.
pub fn fmi_text(fmi: u8) -> &'static str {
    match fmi {
        0 => "above normal range (most severe)",
        1 => "below normal range (most severe)",
        2 => "erratic, intermittent or incorrect",
        3 => "voltage above normal or shorted high",
        4 => "voltage below normal or shorted low",
        5 => "current below normal or open circuit",
        6 => "current above normal or grounded",
        7 => "mechanical system not responding",
        8 => "abnormal frequency, pulse width or period",
        9 => "abnormal update rate",
        10 => "abnormal rate of change",
        11 => "root cause not known",
        12 => "bad intelligent device or component",
        13 => "out of calibration",
        14 => "special instructions",
        15 => "above normal range (least severe)",
        16 => "above normal range (moderately severe)",
        17 => "below normal range (least severe)",
        18 => "below normal range (moderately severe)",
        19 => "received network data in error",
        20 => "data drifted high",
        21 => "data drifted low",
        31 => "condition exists",
        _ => "reserved",
    }
}

/// What one of the four lamps of an ECU is told to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Lamp {
    #[default]
    Off,
    On,
    SlowFlash,
    FastFlash,
    /// The ECU does not say (it has no such lamp).
    Unknown,
}

impl Lamp {
    pub fn is_lit(self) -> bool {
        matches!(self, Lamp::On | Lamp::SlowFlash | Lamp::FastFlash)
    }

    pub fn text(self) -> &'static str {
        match self {
            Lamp::Off => "off",
            Lamp::On => "on",
            Lamp::SlowFlash => "flashing slowly",
            Lamp::FastFlash => "flashing fast",
            Lamp::Unknown => "not available",
        }
    }
}

/// The lamp status an ECU sends at the head of every list of trouble codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Lamps {
    /// Malfunction indicator lamp: an emissions-related fault.
    pub mil: Lamp,
    /// Red stop lamp: stop the vehicle.
    pub red_stop: Lamp,
    /// Amber warning lamp: a fault that does not need the vehicle stopped.
    pub amber: Lamp,
    /// Protect lamp: a fault outside the electronics, such as a fluid out of range.
    pub protect: Lamp,
}

impl Lamps {
    /// From the two bytes of lamp status: which lamps are on, and how they flash.
    pub fn from_bytes(status: u8, flash: u8) -> Lamps {
        let lamp = |shift: u8| match (status >> shift & 3, flash >> shift & 3) {
            (0, _) => Lamp::Off,
            (1, 0) => Lamp::SlowFlash,
            (1, 1) => Lamp::FastFlash,
            // The flash bits all set, as ECUs older than the flash codes send them, mean a steady light.
            (1, _) => Lamp::On,
            _ => Lamp::Unknown,
        };
        Lamps { mil: lamp(6), red_stop: lamp(4), amber: lamp(2), protect: lamp(0) }
    }

    /// The four lamps in the order of their bits, each with the letter it
    /// goes by in a table and its name.
    pub fn all(&self) -> [(char, &'static str, Lamp); 4] {
        [
            ('M', "malfunction indicator", self.mil),
            ('R', "red stop", self.red_stop),
            ('A', "amber warning", self.amber),
            ('P', "protect", self.protect),
        ]
    }

    pub fn any_lit(&self) -> bool {
        self.all().iter().any(|(.., lamp)| lamp.is_lit())
    }

    /// The lamps that are lit, in words: `red stop on, amber warning
    /// flashing fast`. Nothing when none is.
    pub fn describe(&self) -> String {
        let lit: Vec<String> = self
            .all()
            .iter()
            .filter(|(.., lamp)| lamp.is_lit())
            .map(|(_, name, lamp)| format!("{name} {}", lamp.text()))
            .collect();
        lit.join(", ")
    }
}

/// What a diagnostic message says of the codes it lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Listing {
    /// The fault is there now.
    Active,
    /// Detected, and not yet confirmed.
    Pending,
    /// Kept until the ECU itself has seen the fault gone.
    Permanent,
    /// The fault was there and is not now.
    Previous,
}

impl Listing {
    pub fn text(self) -> &'static str {
        match self {
            Listing::Active => "active",
            Listing::Pending => "pending",
            Listing::Permanent => "permanent",
            Listing::Previous => "previously active",
        }
    }
}

/// The diagnostic messages that list trouble codes, all in the layout of DM1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dm {
    /// Active trouble codes: sent once a second while there are any, and on every change.
    Dm1,
    /// Previously active trouble codes, on request.
    Dm2,
    /// Emission-related pending trouble codes.
    Dm6,
    /// Emission-related active trouble codes.
    Dm12,
    /// Emission-related previously active trouble codes.
    Dm23,
    /// All pending trouble codes.
    Dm27,
    /// Permanent trouble codes.
    Dm28,
}

impl Dm {
    pub const ALL: [Dm; 7] = [Dm::Dm1, Dm::Dm2, Dm::Dm6, Dm::Dm12, Dm::Dm23, Dm::Dm27, Dm::Dm28];

    pub fn pgn(self) -> u32 {
        match self {
            Dm::Dm1 => 0xFECA,
            Dm::Dm2 => 0xFECB,
            Dm::Dm6 => 0xFECF,
            Dm::Dm12 => 0xFED4,
            Dm::Dm23 => 0xFDB5,
            Dm::Dm27 => 0xFD82,
            Dm::Dm28 => 0xFD80,
        }
    }

    pub fn from_pgn(pgn: u32) -> Option<Dm> {
        Self::ALL.into_iter().find(|dm| dm.pgn() == pgn)
    }

    pub fn name(self) -> &'static str {
        match self {
            Dm::Dm1 => "DM1",
            Dm::Dm2 => "DM2",
            Dm::Dm6 => "DM6",
            Dm::Dm12 => "DM12",
            Dm::Dm23 => "DM23",
            Dm::Dm27 => "DM27",
            Dm::Dm28 => "DM28",
        }
    }

    /// What the message says of the codes it lists.
    pub fn listing(self) -> Listing {
        match self {
            Dm::Dm1 | Dm::Dm12 => Listing::Active,
            Dm::Dm6 | Dm::Dm27 => Listing::Pending,
            Dm::Dm28 => Listing::Permanent,
            Dm::Dm2 | Dm::Dm23 => Listing::Previous,
        }
    }

    /// The same in words, with what sets the message apart from its relatives.
    pub fn listing_text(self) -> &'static str {
        match self {
            Dm::Dm1 => "active",
            Dm::Dm2 => "previously active",
            Dm::Dm6 => "pending (emissions)",
            Dm::Dm12 => "active (emissions)",
            Dm::Dm23 => "previously active (emissions)",
            Dm::Dm27 => "pending",
            Dm::Dm28 => "permanent",
        }
    }
}

/// Read the payload of a diagnostic message that lists trouble codes: the
/// lamps, and the codes there are. `None` when it is too short to say
/// anything.
pub fn parse_report(data: &[u8]) -> Option<(Lamps, Vec<Dtc>)> {
    let lamps = Lamps::from_bytes(*data.first()?, *data.get(1)?);
    let codes = data[2..].as_chunks::<4>().0.iter().map(|b| Dtc::from_bytes(*b)).filter(|dtc| !dtc.is_none()).collect();
    Some((lamps, codes))
}

/// A stretch of a capture over which an ECU kept listing a trouble code in
/// one kind of diagnostic message: from the first message with the code to
/// the last one before a message without it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    /// Source address of the ECU.
    pub sa: u8,
    pub dm: Dm,
    pub spn: u32,
    pub fmi: u8,
    /// The conversion method bit as last sent.
    pub cm: bool,
    /// Capture-local time of the first message that listed the code.
    pub first_ts_us: u64,
    /// Frame of that message: the last one, when it came in several.
    pub first_frame: u32,
    /// Time and frame of the last message that listed it.
    pub last_ts_us: u64,
    pub last_frame: u32,
    /// Messages that listed it.
    pub reports: u32,
    /// Occurrence count in the first and in the last of them.
    pub count_first: Option<u8>,
    pub count_last: Option<u8>,
    /// The lamps of the ECU as the last of them had them.
    pub lamps: Lamps,
    /// Time and frame of the first message of the kind that no longer listed
    /// the code; `None` while the capture has it listed to its end.
    pub ended: Option<(u64, u32)>,
}

impl Episode {
    pub fn id(&self) -> DtcId {
        DtcId { spn: self.spn, fmi: self.fmi }
    }

    /// Whether the ECU had the code listed at capture-local time `ts`: the
    /// last message of the kind it had sent by then is one with the code.
    pub fn listed_at(&self, ts: u64) -> bool {
        self.first_ts_us <= ts && self.ended.is_none_or(|(end, _)| ts < end)
    }
}

/// What an ECU sent of one kind of diagnostic message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    /// Messages of the kind it sent.
    pub reports: u32,
    pub first_ts_us: u64,
    pub last_ts_us: u64,
    /// Codes in the last of them.
    pub listed: usize,
    /// The lamp status whenever it changed: time, and the lamps from then on.
    pub lamps: Vec<(u64, Lamps)>,
}

impl Sender {
    /// The lamps as the last message by capture-local time `ts` had them.
    pub fn lamps_at(&self, ts: u64) -> Option<Lamps> {
        let after = self.lamps.partition_point(|(at, _)| *at <= ts);
        after.checked_sub(1).map(|i| self.lamps[i].1)
    }
}

/// The trouble codes a capture has ECUs listing, and when.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DtcAnalysis {
    /// In the order in which they began.
    pub episodes: Vec<Episode>,
    /// Who sent which kind of diagnostic message, by source address.
    pub senders: BTreeMap<(u8, Dm), Sender>,
    /// Where a scan that is [continued](Self::extend) picks up.
    scan: Scan,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Scan {
    /// Frames examined so far.
    frames: usize,
    /// Transport sessions examined so far.
    sessions: usize,
    /// Per ECU and kind of message: the episodes its last message continued.
    open: BTreeMap<(u8, Dm), Vec<usize>>,
}

impl DtcAnalysis {
    /// Scan a capture for diagnostic messages that list trouble codes.
    /// `transport` is the capture's own J1939 analysis: a list of more than
    /// one code arrives in several frames.
    pub fn analyze(capture: &Capture, transport: &J1939Analysis) -> DtcAnalysis {
        let mut out = DtcAnalysis::default();
        out.extend(capture, transport);
        out
    }

    /// How many frames of the capture have been scanned.
    pub fn scanned(&self) -> usize {
        self.scan.frames
    }

    /// Whether no ECU sent a diagnostic message.
    pub fn is_empty(&self) -> bool {
        self.senders.is_empty()
    }

    /// Scan the frames `capture` has gained since it was last scanned; the
    /// result is what scanning all of it at once gives. `transport` has to
    /// be the analysis of the same capture, and is followed as far as it
    /// has come.
    pub fn extend(&mut self, capture: &Capture, transport: &J1939Analysis) {
        let upto = capture.frames.len().min(transport.scanned());
        let from = self.scan.frames.min(upto);
        // What reports there are since: single frames, found through the
        // index of their IDs, and sessions, each at the frame that completed it.
        let mut reports: Vec<(u32, Dm, u8, Option<usize>)> = Vec::new();
        for &key in capture.keys().iter().filter(|key| key.extended) {
            let id = J1939Id::from_can_id(key.id);
            let (Some(dm), Some(index)) = (Dm::from_pgn(id.pgn), capture.index(key)) else { continue };
            let new = &index[index.partition_point(|&i| (i as usize) < from)..];
            reports.extend(new.iter().filter(|&&i| (i as usize) < upto).map(|&i| (i, dm, id.sa, None)));
        }
        for (m, message) in transport.messages.iter().enumerate().skip(self.scan.sessions) {
            if let Some(dm) = Dm::from_pgn(message.pgn) {
                reports.push((message.last_frame, dm, message.sa, Some(m)));
            }
        }
        reports.sort_unstable_by_key(|report| report.0);
        for (frame, dm, sa, session) in reports {
            let Some(f) = capture.frames.get(frame as usize) else { continue };
            let data = match session {
                Some(m) => transport.messages[m].data.as_slice(),
                None if f.kind == FrameKind::Data => capture.data(f),
                None => continue,
            };
            if let Some((lamps, codes)) = parse_report(data) {
                self.report(f.ts_us, frame, sa, dm, lamps, &codes);
            }
        }
        self.scan.frames = upto;
        self.scan.sessions = transport.messages.len();
    }

    /// Take in one diagnostic message.
    fn report(&mut self, ts: u64, frame: u32, sa: u8, dm: Dm, lamps: Lamps, codes: &[Dtc]) {
        let open = self.scan.open.entry((sa, dm)).or_default();
        let mut listed: Vec<usize> = Vec::with_capacity(codes.len());
        for dtc in codes {
            let same = |e: &usize| self.episodes[*e].id() == dtc.id();
            // A code listed twice in one message is listed once.
            if listed.iter().any(same) {
                continue;
            }
            match open.iter().copied().find(same) {
                Some(e) => {
                    let episode = &mut self.episodes[e];
                    (episode.last_ts_us, episode.last_frame) = (ts, frame);
                    episode.reports += 1;
                    (episode.count_last, episode.cm, episode.lamps) = (dtc.count, dtc.cm, lamps);
                    listed.push(e);
                }
                None => {
                    listed.push(self.episodes.len());
                    self.episodes.push(Episode {
                        sa,
                        dm,
                        spn: dtc.spn,
                        fmi: dtc.fmi,
                        cm: dtc.cm,
                        first_ts_us: ts,
                        first_frame: frame,
                        last_ts_us: ts,
                        last_frame: frame,
                        reports: 1,
                        count_first: dtc.count,
                        count_last: dtc.count,
                        lamps,
                        ended: None,
                    });
                }
            }
        }
        // What the message before listed and this one does not has ended here.
        for e in open.iter().filter(|e| !listed.contains(e)) {
            self.episodes[*e].ended = Some((ts, frame));
        }
        *open = listed;
        let sender = self.senders.entry((sa, dm)).or_insert_with(|| Sender {
            reports: 0,
            first_ts_us: ts,
            last_ts_us: ts,
            listed: 0,
            lamps: Vec::new(),
        });
        sender.reports += 1;
        sender.last_ts_us = ts;
        sender.listed = codes.len();
        if sender.lamps.last().is_none_or(|(_, last)| *last != lamps) {
            sender.lamps.push((ts, lamps));
        }
    }
}

// ------------------------------------------------------------------ tables

/// What trouble codes mean, as a table has it: names of SPNs, and names and
/// descriptions of particular codes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DtcTable {
    pub spn_names: BTreeMap<u32, String>,
    pub codes: BTreeMap<DtcId, DtcDef>,
}

impl DtcTable {
    pub fn is_empty(&self) -> bool {
        self.spn_names.is_empty() && self.codes.is_empty()
    }
}

/// A table that was read, and what of the file was left out of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadTable {
    pub table: DtcTable,
    /// Rows that say nothing usable, each with its line and the reason.
    pub skipped: Vec<String>,
}

/// The columns of a table of trouble codes, as [`write_table`] writes them.
/// The first five are what [`read_table`] reads; the others say what a
/// capture had of the code.
pub const TABLE_COLUMNS: [&str; 15] = [
    "spn",
    "fmi",
    "spn_name",
    "name",
    "description",
    "failure_mode",
    "capture",
    "ecu",
    "ecu_name",
    "listed_as",
    "occurrence_count",
    "first_seen_s",
    "last_seen_s",
    "reports",
    "lamps",
];

/// What a capture had of a trouble code, for a row of a written table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Label of the capture.
    pub capture: String,
    /// Source address of the ECU, and its name where it has one.
    pub sa: u8,
    pub ecu_name: String,
    /// The ways in which it was listed, e.g. `active + previously active`.
    pub listed_as: String,
    pub count: Option<u8>,
    /// Capture-local times of the first and the last message that listed it.
    pub first_ts_us: u64,
    pub last_ts_us: u64,
    pub reports: u32,
    /// The lamps that were lit with it, in words.
    pub lamps: String,
}

/// One row of a written table: an SPN (without a failure mode) or a code,
/// with what is known of it and, where a capture had it, what was seen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableRow {
    pub spn: u32,
    pub fmi: Option<u8>,
    pub spn_name: String,
    pub name: String,
    pub description: String,
    pub seen: Option<Seen>,
}

fn csv_field(text: &str) -> String {
    let quote = text.contains([',', ';', '"', '\n', '\r', '\t']) || text.starts_with(' ') || text.ends_with(' ');
    if quote { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() }
}

fn seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// Write rows as CSV under [`TABLE_COLUMNS`].
pub fn write_table(rows: &[TableRow]) -> String {
    let mut out = TABLE_COLUMNS.join(",");
    out.push('\n');
    for row in rows {
        let fmi = row.fmi.map(|fmi| fmi.to_string()).unwrap_or_default();
        let failure = row.fmi.map(fmi_text).unwrap_or_default();
        let _ = write!(
            out,
            "{},{fmi},{},{},{},{}",
            row.spn,
            csv_field(&row.spn_name),
            csv_field(&row.name),
            csv_field(&row.description),
            csv_field(failure)
        );
        match &row.seen {
            Some(seen) => {
                let _ = writeln!(
                    out,
                    ",{},0x{:02X},{},{},{},{},{},{},{}",
                    csv_field(&seen.capture),
                    seen.sa,
                    csv_field(&seen.ecu_name),
                    csv_field(&seen.listed_as),
                    seen.count.map(|c| c.to_string()).unwrap_or_default(),
                    seconds(seen.first_ts_us),
                    seconds(seen.last_ts_us),
                    seen.reports,
                    csv_field(&seen.lamps)
                );
            }
            None => out.push_str(",,,,,,,,,\n"),
        }
    }
    out
}

/// Split delimited text into records of fields, each with the line it
/// starts on. Fields in double quotes may hold the delimiter, line breaks
/// and, doubled, quotes; the others are trimmed.
fn records(text: &str, delimiter: char) -> Vec<(usize, Vec<String>)> {
    let mut out = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field = String::new();
    // Whether the field is (or was) in quotes: such a field is kept as it is.
    let (mut quoted, mut was_quoted) = (false, false);
    let (mut line, mut started) = (1, 1);
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let finish = |field: &mut String, was_quoted: &mut bool, fields: &mut Vec<String>| {
        let text = std::mem::take(field);
        fields.push(if std::mem::take(was_quoted) { text } else { text.trim().to_string() });
    };
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.trim().is_empty() && !was_quoted => {
                field.clear();
                (quoted, was_quoted) = (true, true);
            }
            '\n' if quoted => {
                field.push('\n');
                line += 1;
            }
            '\r' if !quoted => {}
            '\n' => {
                finish(&mut field, &mut was_quoted, &mut fields);
                out.push((started, std::mem::take(&mut fields)));
                line += 1;
                started = line;
            }
            c if c == delimiter && !quoted => finish(&mut field, &mut was_quoted, &mut fields),
            // What follows a closing quote up to the delimiter is not part of the field.
            _ if was_quoted && !quoted => {}
            c => field.push(c),
        }
    }
    if !field.is_empty() || was_quoted || !fields.is_empty() {
        finish(&mut field, &mut was_quoted, &mut fields);
        out.push((started, fields));
    }
    out.retain(|(_, fields)| fields.iter().any(|f| !f.is_empty()));
    out
}

/// The delimiter of a table: whichever of comma, semicolon and tab its
/// first line has most of.
fn delimiter_of(text: &str) -> char {
    let first = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
    let count = |d: char| first.matches(d).count();
    [',', ';', '\t'].into_iter().max_by_key(|&d| (count(d), d == ',')).unwrap_or(',')
}

/// A number as a table has it: decimal, or hexadecimal after `0x`.
pub fn parse_number(text: &str) -> Option<u32> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// What a column of a table holds, going by its heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Spn,
    Fmi,
    SpnName,
    Name,
    Description,
}

impl Column {
    fn of(heading: &str) -> Option<Column> {
        let heading = heading.trim().to_lowercase().replace(['_', '-'], " ");
        match heading.as_str() {
            "spn" | "suspect parameter number" => Some(Column::Spn),
            "fmi" | "failure mode identifier" => Some(Column::Fmi),
            "spn name" | "spn text" | "parameter" | "parameter name" | "component" => Some(Column::SpnName),
            "name" | "title" | "text" | "label" | "code name" | "dtc name" | "fault" => Some(Column::Name),
            "description" | "desc" | "meaning" | "notes" | "note" | "comment" | "comments" | "details" | "remarks" => {
                Some(Column::Description)
            }
            _ => None,
        }
    }
}

/// A name is one line: line breaks and runs of blanks become single spaces.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Read a table of trouble codes: delimited text (commas, semicolons or
/// tabs) whose first row names its columns.
///
/// ```text
/// spn,fmi,spn_name,name,description
/// 100,,Engine oil pressure,,
/// 100,1,,Oil pressure critically low,"Seen with the sender unplugged."
/// ```
///
/// `spn` is needed and the other columns are optional, in any order; columns
/// with other headings are passed over (so a table that [`write_table`]
/// wrote reads back). A row without an FMI names its SPN, from `spn_name` or
/// else `name`. A table with a single column of text (`description`, say)
/// has the names of its codes there. Without a heading row the columns are
/// taken to be `spn,fmi,name,description`. Numbers are decimal or `0x` hex.
/// Rows that say nothing usable are left out and reported.
pub fn read_table(text: &str) -> Result<ReadTable, String> {
    let rows = records(text, delimiter_of(text));
    let Some((_, first)) = rows.first() else { return Err("the file is empty".into()) };
    // A first row that begins with a number is data: the columns are the usual ones.
    let headed = parse_number(&first[0]).is_none();
    let columns: Vec<Option<Column>> = match headed {
        true => first.iter().map(|heading| Column::of(heading)).collect(),
        false => vec![Some(Column::Spn), Some(Column::Fmi), Some(Column::Name), Some(Column::Description)],
    };
    let at = |column: Column| columns.iter().position(|c| *c == Some(column));
    let Some(spn_at) = at(Column::Spn) else {
        return Err("no `spn` column: the first row names the columns, such as spn,fmi,name,description".into());
    };
    let (fmi_at, spn_name_at) = (at(Column::Fmi), at(Column::SpnName));
    // The only column of text there is holds the names.
    let (name_at, description_at) = match (at(Column::Name), at(Column::Description)) {
        (None, Some(only)) => (Some(only), None),
        both => both,
    };

    let mut out = ReadTable::default();
    for (line, fields) in rows.iter().skip(headed as usize) {
        let cell = |at: Option<usize>| at.and_then(|i| fields.get(i)).map_or("", String::as_str);
        let spn_text = cell(Some(spn_at));
        let spn = match parse_number(spn_text) {
            Some(spn) if (1..=MAX_SPN).contains(&spn) => spn,
            Some(spn) => {
                out.skipped.push(format!("line {line}: {spn} is not an SPN (1 to {MAX_SPN})"));
                continue;
            }
            None => {
                out.skipped.push(format!("line {line}: `{spn_text}` is not an SPN"));
                continue;
            }
        };
        let spn_name = one_line(cell(spn_name_at));
        // A description keeps its lines, whichever way the file ends them.
        let (name, description) = (one_line(cell(name_at)), cell(description_at).trim().replace("\r\n", "\n"));
        let fmi_text = cell(fmi_at);
        if fmi_text.is_empty() {
            // The row is about the SPN as such.
            let spn_name = if spn_name.is_empty() { name } else { spn_name };
            if spn_name.is_empty() {
                out.skipped.push(format!("line {line}: SPN {spn} has no name here"));
            } else {
                out.table.spn_names.insert(spn, spn_name);
            }
            if !description.is_empty() {
                out.skipped.push(format!("line {line}: a description goes with a code, and SPN {spn} has no FMI here"));
            }
            continue;
        }
        let fmi = match parse_number(fmi_text) {
            Some(fmi) if fmi <= MAX_FMI as u32 => fmi as u8,
            _ => {
                out.skipped.push(format!("line {line}: `{fmi_text}` is not an FMI (0 to {MAX_FMI})"));
                continue;
            }
        };
        if !spn_name.is_empty() {
            out.table.spn_names.insert(spn, spn_name);
        }
        if name.is_empty() && description.is_empty() {
            continue;
        }
        let def = out.table.codes.entry(DtcId { spn, fmi }).or_default();
        if !name.is_empty() {
            def.name = Some(name);
        }
        if !description.is_empty() {
            def.description = Some(description);
        }
    }
    if out.table.is_empty() && out.skipped.is_empty() {
        return Err("the table names no SPN and no code".into());
    }
    Ok(out)
}

/// Something a table says differently from the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// What it is about, e.g. `SPN 100` or `SPN 100 FMI 1 description`.
    pub what: String,
    pub mine: String,
    pub theirs: String,
}

/// What merging a table into a project comes to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergePlan {
    /// SPN names and codes the project does not have yet.
    pub new_names: usize,
    pub new_codes: usize,
    /// Names and descriptions of codes the project has that it lacks so far.
    pub filled: usize,
    /// What the project already says the same.
    pub unchanged: usize,
    /// Where the project says something else.
    pub differences: Vec<Difference>,
}

/// Compare a table with what the project knows.
pub fn plan_merge(project: &Project, table: &DtcTable) -> MergePlan {
    let mut plan = MergePlan::default();
    for (spn, theirs) in &table.spn_names {
        match project.spn_name(*spn) {
            None => plan.new_names += 1,
            Some(mine) if mine == theirs => plan.unchanged += 1,
            Some(mine) => plan.differences.push(Difference {
                what: format!("SPN {spn}"),
                mine: mine.to_string(),
                theirs: theirs.clone(),
            }),
        }
    }
    for (id, theirs) in &table.codes {
        let Some(mine) = project.dtc(*id) else {
            plan.new_codes += 1;
            continue;
        };
        for (what, mine, theirs) in
            [("name", &mine.name, &theirs.name), ("description", &mine.description, &theirs.description)]
        {
            match (mine, theirs) {
                (_, None) => {}
                (None, Some(_)) => plan.filled += 1,
                (Some(mine), Some(theirs)) if mine == theirs => plan.unchanged += 1,
                (Some(mine), Some(theirs)) => plan.differences.push(Difference {
                    what: format!("{id} {what}"),
                    mine: mine.clone(),
                    theirs: theirs.clone(),
                }),
            }
        }
    }
    plan
}

/// Edit that merges a table into the project. What the project lacks is
/// added; where it says something else, the table's word replaces it only
/// when `replace` says so. A table never takes anything away.
pub fn merge_table(project: &Project, table: &DtcTable, replace: bool) -> Option<Edit> {
    Edit::diff(project, |p| {
        for (spn, name) in &table.spn_names {
            if replace || p.spn_name(*spn).is_none() {
                p.set_spn_name(*spn, name);
            }
        }
        for (id, theirs) in &table.codes {
            p.edit_dtc(*id, |mine| {
                for (mine, theirs) in [(&mut mine.name, &theirs.name), (&mut mine.description, &theirs.description)] {
                    if theirs.is_some() && (replace || mine.is_none()) {
                        mine.clone_from(theirs);
                    }
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureBuilder, CaptureId, FrameBatch};
    use crate::frame::MessageKey;
    use crate::j1939::{PGN_TP_CM, PGN_TP_DT};

    fn key(pgn: u32, da: u8, sa: u8) -> MessageKey {
        MessageKey::extended(J1939Id::build(6, pgn, da, sa))
    }

    /// The payload of a list of trouble codes with the amber lamp lit.
    fn list(codes: &[(u32, u8, u8)]) -> Vec<u8> {
        let mut out = vec![0x04, 0xFF];
        for &(spn, fmi, count) in codes {
            out.extend(Dtc { spn, fmi, count: Some(count), cm: false }.to_bytes());
        }
        if codes.is_empty() {
            out.extend([0, 0, 0, 0]);
        }
        while out.len() < 8 {
            out.push(0xFF);
        }
        out
    }

    /// Send a list from `sa` at `ts`: in one frame, or announced to all and
    /// sent in packets a millisecond apart.
    fn send(b: &mut CaptureBuilder, ts: u64, dm: Dm, sa: u8, codes: &[(u32, u8, u8)]) {
        let data = list(codes);
        if data.len() <= 8 {
            b.data(ts, key(dm.pgn(), 0xFF, sa), &data);
            return;
        }
        let packets = data.len().div_ceil(7);
        let pgn = dm.pgn().to_le_bytes();
        b.data(ts, key(PGN_TP_CM, 0xFF, sa), &[32, data.len() as u8, 0, packets as u8, 0xFF, pgn[0], pgn[1], pgn[2]]);
        for (n, chunk) in data.chunks(7).enumerate() {
            let mut packet = vec![n as u8 + 1];
            packet.extend(chunk);
            packet.resize(8, 0xFF);
            b.data(ts + 1000 * (n as u64 + 1), key(PGN_TP_DT, 0xFF, sa), &packet);
        }
    }

    #[test]
    fn codes_round_trip_through_their_four_bytes() {
        // SPN 0x7F123 (proprietary), FMI 31, 126 occurrences.
        let dtc = Dtc { spn: 0x7F123, fmi: 31, count: Some(126), cm: false };
        assert_eq!(dtc.to_bytes(), [0x23, 0xF1, 0xFF, 0x7E]);
        assert_eq!(Dtc::from_bytes(dtc.to_bytes()), dtc);
        // SPN 100 (0x64), FMI 1, 3 occurrences: the textbook example.
        let dtc = Dtc::from_bytes([0x64, 0x00, 0x01, 0x03]);
        assert_eq!((dtc.spn, dtc.fmi, dtc.count, dtc.cm), (100, 1, Some(3), false));
        assert_eq!(dtc.id().to_string(), "SPN 100 FMI 1");
        // An ECU that does not count says 127; the top bit is the conversion method.
        let dtc = Dtc::from_bytes([0x64, 0x00, 0x01, 0xFF]);
        assert_eq!((dtc.count, dtc.cm), (None, true));
        assert_eq!(Dtc::from_bytes(dtc.to_bytes()), dtc);
        for spn in [1, 190, 0xFFFF, 0x10000, MAX_SPN] {
            for fmi in [0, 5, 31] {
                let dtc = Dtc { spn, fmi, count: Some(0), cm: spn % 2 == 0 };
                assert_eq!(Dtc::from_bytes(dtc.to_bytes()), dtc);
            }
        }
        assert!(Dtc::from_bytes([0, 0, 0, 0]).is_none() && Dtc::from_bytes([0xFF; 4]).is_none());
        assert!(!Dtc::from_bytes([0x64, 0, 1, 1]).is_none());
        // The same bytes read the way versions 1 and 2 of the standard laid the SPN out:
        // most significant byte first, and the first two bytes the other way round.
        let dtc = Dtc::from_bytes([0x12, 0x34, 0xA5, 0x81]);
        assert_eq!(dtc.spn, 0x5_3412);
        assert_eq!(dtc.older_spns(), [0x12 << 11 | 0x34 << 3 | 5, 0x34 << 11 | 0x12 << 3 | 5]);
    }

    #[test]
    fn lamps_and_failure_modes() {
        // Amber on (steady: flash bits all set), the others off.
        let lamps = Lamps::from_bytes(0x04, 0xFF);
        assert_eq!(
            (lamps.amber, lamps.mil, lamps.red_stop, lamps.protect),
            (Lamp::On, Lamp::Off, Lamp::Off, Lamp::Off)
        );
        assert_eq!(lamps.describe(), "amber warning on");
        // MIL flashing slowly, red stop flashing fast, protect not available.
        let lamps = Lamps::from_bytes(0b01_01_00_11, 0b00_01_11_11);
        assert_eq!(
            (lamps.mil, lamps.red_stop, lamps.amber, lamps.protect),
            (Lamp::SlowFlash, Lamp::FastFlash, Lamp::Off, Lamp::Unknown)
        );
        assert_eq!(lamps.describe(), "malfunction indicator flashing slowly, red stop flashing fast");
        assert!(lamps.any_lit() && !Lamps::default().any_lit());
        assert_eq!(Lamps::default().describe(), "");
        assert_eq!(lamps.all().map(|(letter, ..)| letter), ['M', 'R', 'A', 'P']);
        assert_eq!(fmi_text(1), "below normal range (most severe)");
        assert_eq!(fmi_text(31), "condition exists");
        assert_eq!(fmi_text(25), "reserved");
        assert!((0..=MAX_FMI).all(|fmi| !fmi_text(fmi).is_empty()));
    }

    #[test]
    fn diagnostic_messages_are_known_by_their_pgns() {
        assert_eq!(Dm::Dm1.pgn(), 65226);
        assert_eq!(Dm::Dm2.pgn(), 65227);
        assert_eq!(Dm::Dm6.pgn(), 65231);
        assert_eq!(Dm::Dm12.pgn(), 65236);
        assert_eq!(Dm::Dm23.pgn(), 64949);
        assert_eq!(Dm::Dm27.pgn(), 64898);
        assert_eq!(Dm::Dm28.pgn(), 64896);
        for dm in Dm::ALL {
            assert_eq!(Dm::from_pgn(dm.pgn()), Some(dm));
            assert!(dm.listing_text().starts_with(dm.listing().text()), "{}", dm.name());
            // Each is a group extension of its own: the PGN says which message it is.
            assert!(dm.pgn() >> 8 & 0xFF >= 240);
        }
        assert_eq!(Dm::from_pgn(0xFEF1), None);
    }

    #[test]
    fn reports_are_read_whatever_their_length() {
        // One frame: one code and two bytes of padding.
        let (lamps, codes) = parse_report(&[0x04, 0xFF, 0x64, 0x00, 0x01, 0x03, 0xFF, 0xFF]).unwrap();
        assert_eq!(lamps.amber, Lamp::On);
        assert_eq!(codes, [Dtc { spn: 100, fmi: 1, count: Some(3), cm: false }]);
        // No codes: zeros, or nothing after the lamps.
        assert_eq!(parse_report(&[0, 0xFF, 0, 0, 0, 0, 0xFF, 0xFF]).unwrap().1, []);
        assert_eq!(parse_report(&[0, 0xFF]).unwrap().1, []);
        assert_eq!(parse_report(&[0]), None);
        // Reassembled: as many codes as there are whole groups of four bytes.
        let data = list(&[(100, 1, 3), (110, 0, 1), (520_200, 31, 9)]);
        assert_eq!(data.len(), 14);
        let (_, codes) = parse_report(&data).unwrap();
        assert_eq!(
            codes.iter().map(|c| (c.spn, c.fmi, c.count)).collect::<Vec<_>>(),
            [(100, 1, Some(3)), (110, 0, Some(1)), (520_200, 31, Some(9))]
        );
        let (_, codes) = parse_report(&(1..=17).collect::<Vec<u8>>()).unwrap();
        assert_eq!(codes.len(), 3, "three bytes too many are not a code");
    }

    /// An engine that reports one fault, then two, then the second alone,
    /// and brakes with a fault of their own throughout.
    fn story() -> Capture {
        let mut b = CaptureBuilder::new();
        let second = 1_000_000;
        for t in 0..10u64 {
            let engine: &[(u32, u8, u8)] = match t {
                0..=1 => &[],
                2..=3 => &[(100, 1, 3)],
                4..=6 => &[(100, 1, 3), (110, 0, 1)],
                _ => &[(110, 0, 1)],
            };
            send(&mut b, t * second, Dm::Dm1, 0x00, engine);
            send(&mut b, t * second + 500, Dm::Dm1, 0x0B, &[(520_200, 31, 12)]);
            // Traffic that is nothing of the kind.
            b.data(t * second + 700, MessageKey::extended(0x18FEF100), &[t as u8; 8]);
            b.data(t * second + 800, MessageKey::standard(0x123), &[0x04, 0xFF, 0x64, 0, 1, 3, 0xFF, 0xFF]);
        }
        // Asked for what was active before, the engine answers once.
        send(&mut b, 9 * second + 100_000, Dm::Dm2, 0x00, &[(100, 1, 3), (190, 2, 1)]);
        b.build(CaptureId(7), "story")
    }

    #[test]
    fn episodes_of_a_capture() {
        let cap = story();
        let tp = J1939Analysis::analyze(&cap);
        let a = DtcAnalysis::analyze(&cap, &tp);
        assert_eq!(a.scanned(), cap.frames.len());
        let second = 1_000_000;
        let of = |sa: u8, dm: Dm, spn: u32| -> Vec<&Episode> {
            a.episodes.iter().filter(|e| (e.sa, e.dm, e.spn) == (sa, dm, spn)).collect()
        };
        // SPN 100: in single frames at 2 s and 3 s, in sessions from 4 s to 6 s, gone at 7 s.
        let [low] = of(0x00, Dm::Dm1, 100)[..] else { panic!("{:?}", a.episodes) };
        assert_eq!((low.fmi, low.reports, low.count_first, low.count_last), (1, 5, Some(3), Some(3)));
        assert_eq!(low.first_ts_us, 2 * second);
        // A list in several frames is at hand when its last packet is.
        assert_eq!(low.last_ts_us, 6 * second + 2000);
        assert_eq!(low.ended.map(|(ts, _)| ts), Some(7 * second));
        assert!(!low.listed_at(2 * second - 1) && low.listed_at(2 * second) && low.listed_at(7 * second - 1));
        assert!(!low.listed_at(7 * second));
        assert_eq!(low.lamps.amber, Lamp::On);
        // SPN 110 begins with the first session and is still listed at the end.
        let [high] = of(0x00, Dm::Dm1, 110)[..] else { panic!() };
        assert_eq!((high.first_ts_us, high.reports, high.ended), (4 * second + 2000, 6, None));
        assert!(high.listed_at(u64::MAX));
        // The brakes list theirs from the first message to the last.
        let [brake] = of(0x0B, Dm::Dm1, 520_200)[..] else { panic!() };
        assert_eq!((brake.reports, brake.first_ts_us, brake.ended), (10, 500, None));
        // The answer about earlier faults is a list of its own.
        assert_eq!(of(0x00, Dm::Dm2, 100).len(), 1);
        assert_eq!(of(0x00, Dm::Dm2, 190)[0].fmi, 2);
        assert_eq!(a.episodes.len(), 5);
        // Frames that only look the part (an 11-bit ID, another PGN) are not reports.
        assert_eq!(a.senders.keys().copied().collect::<Vec<_>>(), [(0x00, Dm::Dm1), (0x00, Dm::Dm2), (0x0B, Dm::Dm1)]);
        let engine = &a.senders[&(0x00, Dm::Dm1)];
        assert_eq!((engine.reports, engine.listed, engine.first_ts_us), (10, 1, 0));
        assert_eq!(engine.lamps.len(), 1, "the lamps never changed");
        assert_eq!(engine.lamps_at(0).map(|l| l.amber), Some(Lamp::On));
        assert_eq!(a.senders[&(0x0B, Dm::Dm1)].lamps_at(499), None);
        assert!(!a.is_empty() && DtcAnalysis::default().is_empty());
    }

    #[test]
    fn a_code_that_comes_back_is_a_new_episode() {
        let mut b = CaptureBuilder::new();
        for (t, codes) in
            [&[(100u32, 1u8, 3u8)][..], &[], &[(100, 1, 4)], &[(100, 1, 4), (100, 1, 4)], &[]].into_iter().enumerate()
        {
            send(&mut b, t as u64 * 10_000, Dm::Dm1, 0x00, codes);
        }
        // Lamp status alone changes too.
        b.data(90_000, key(Dm::Dm1.pgn(), 0xFF, 0x00), &[0x10, 0xFF, 0, 0, 0, 0, 0xFF, 0xFF]);
        let cap = b.build(CaptureId(1), "again");
        let a = DtcAnalysis::analyze(&cap, &J1939Analysis::analyze(&cap));
        let got: Vec<_> = a.episodes.iter().map(|e| (e.first_ts_us, e.last_ts_us, e.reports, e.count_last)).collect();
        // Listed twice in one message, it is listed once.
        assert_eq!(got, [(0, 0, 1, Some(3)), (20_000, 32_000, 2, Some(4))]);
        assert_eq!(a.episodes[0].ended, Some((10_000, 1)));
        assert_eq!(a.episodes[1].ended.map(|(ts, _)| ts), Some(40_000));
        let sender = &a.senders[&(0x00, Dm::Dm1)];
        assert_eq!(
            sender.lamps.iter().map(|(ts, l)| (*ts, l.amber, l.red_stop)).collect::<Vec<_>>(),
            [(0, Lamp::On, Lamp::Off), (90_000, Lamp::Off, Lamp::On)]
        );
        assert_eq!(sender.lamps_at(89_999).map(|l| l.amber), Some(Lamp::On));
        assert_eq!(sender.lamps_at(90_000).map(|l| l.red_stop), Some(Lamp::On));
    }

    #[test]
    fn a_scan_that_is_continued_equals_a_scan_of_everything() {
        let full = story();
        let whole = DtcAnalysis::analyze(&full, &J1939Analysis::analyze(&full));
        for chunk in [1usize, 3, 7, 50] {
            let mut live = Capture::live(full.id, &full.label, full.path.clone(), "can0");
            let (mut tp, mut scan) = (J1939Analysis::default(), DtcAnalysis::default());
            let mut batch = FrameBatch::new();
            for frames in full.frames.chunks(chunk) {
                batch.clear();
                for f in frames {
                    batch.push(full.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, full.data(f));
                }
                live.append(&batch);
                tp.extend(&live);
                scan.extend(&live, &tp);
                assert_eq!(scan, DtcAnalysis::analyze(&live, &tp), "after {} frames", live.frames.len());
                // Nothing new, nothing changes.
                let before = scan.clone();
                scan.extend(&live, &tp);
                assert_eq!(scan, before);
            }
            assert_eq!(scan, whole, "in chunks of {chunk}");
        }
        // A scan never runs ahead of the transport analysis it reads sessions from.
        let mut behind = DtcAnalysis::default();
        behind.extend(&full, &J1939Analysis::default());
        assert_eq!((behind.scanned(), behind.episodes.len()), (0, 0));
    }

    #[test]
    fn the_sample_log_has_a_list_in_a_session() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/j1939.log");
        let cap = crate::capture::load_capture(&path, CaptureId(1), &Default::default(), None).unwrap();
        let a = DtcAnalysis::analyze(&cap, &J1939Analysis::analyze(&cap));
        assert_eq!(a.senders.len(), 1);
        let codes: Vec<(u32, u8, Option<u8>)> = a.episodes.iter().map(|e| (e.spn, e.fmi, e.count_last)).collect();
        assert_eq!(codes, [(0x0403, 5, Some(6)), (0x0807, 9, Some(10)), (0x0C0B, 13, Some(14))]);
    }

    #[test]
    fn tables_are_read() {
        let read = read_table(
            "spn,fmi,spn_name,name,description\n\
             100,,Engine oil pressure,,\n\
             100,1,,Oil pressure critically low,\"Seen with the sender unplugged.\nRed lamp, \"\"STOP\"\".\"\n\
             0x6E,0,Coolant temperature,,\n\
             \n\
             520200,31,,  Door  switch\t stuck ,\n",
        )
        .unwrap();
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        let t = read.table;
        assert_eq!(
            t.spn_names,
            BTreeMap::from([(100, "Engine oil pressure".into()), (110, "Coolant temperature".into())])
        );
        assert_eq!(t.codes.len(), 2, "a code with nothing to say of it is no entry");
        let low = &t.codes[&DtcId::new(100, 1)];
        assert_eq!(low.name.as_deref(), Some("Oil pressure critically low"));
        assert_eq!(low.description.as_deref(), Some("Seen with the sender unplugged.\nRed lamp, \"STOP\"."));
        assert_eq!(t.codes[&DtcId::new(520_200, 31)].name.as_deref(), Some("Door switch stuck"));

        // Other headings, other order, semicolons, a byte order mark, columns nobody asked for.
        let read = read_table("\u{feff}FMI;Lamp;SPN;Meaning\r\n3;amber;629;Controller fault\r\n;;84;Vehicle speed\r\n")
            .unwrap();
        assert_eq!(read.table.codes[&DtcId::new(629, 3)].name.as_deref(), Some("Controller fault"));
        assert_eq!(read.table.spn_names[&84], "Vehicle speed", "a row without FMI names the SPN");
        // Tabs, and no heading at all: SPN, FMI, name, description.
        let read = read_table("100\t1\tLow oil\tStop the engine\n100\t\tOil pressure\n").unwrap();
        assert_eq!(read.table.codes[&DtcId::new(100, 1)].description.as_deref(), Some("Stop the engine"));
        assert_eq!(read.table.spn_names[&100], "Oil pressure");
        // Names of SPNs and nothing else.
        let read = read_table("spn,name\n190,Engine speed\n84,Vehicle speed\n").unwrap();
        assert_eq!((read.table.spn_names.len(), read.table.codes.len()), (2, 0));

        // What cannot be used is left out and said, with its line.
        let read = read_table(
            "spn,fmi,name,description\n\
             engine faults,,,\n\
             100,40,Bad,\n\
             0,1,Zero,\n\
             600000,1,Too large,\n\
             101,,,only a description\n\
             102,2,\"Fine,\nreally\",\n",
        )
        .unwrap();
        assert_eq!(read.table.codes.len(), 1);
        assert_eq!(read.table.codes[&DtcId::new(102, 2)].name.as_deref(), Some("Fine, really"), "a name is one line");
        assert_eq!(
            read.skipped,
            [
                "line 2: `engine faults` is not an SPN",
                "line 3: `40` is not an FMI (0 to 31)",
                "line 4: 0 is not an SPN (1 to 524287)",
                "line 5: 600000 is not an SPN (1 to 524287)",
                "line 6: SPN 101 has no name here",
                "line 6: a description goes with a code, and SPN 101 has no FMI here",
            ]
        );
        assert!(read_table("").unwrap_err().contains("empty"));
        assert!(read_table("code,text\n1,x\n").unwrap_err().contains("no `spn` column"));
        assert!(read_table("spn,fmi,name\n").unwrap_err().contains("names no SPN"));
    }

    #[test]
    fn tables_are_written_and_read_back() {
        let seen = Seen {
            capture: "drive".into(),
            sa: 0x0B,
            ecu_name: "Brakes".into(),
            listed_as: "active + previously active".into(),
            count: Some(12),
            first_ts_us: 2_000_000,
            last_ts_us: 6_002_000,
            reports: 5,
            lamps: "red stop on, amber warning on".into(),
        };
        let rows = [
            TableRow { spn: 84, spn_name: "Vehicle speed".into(), ..Default::default() },
            TableRow {
                spn: 100,
                fmi: Some(1),
                spn_name: "Engine oil pressure".into(),
                name: "Low, \"very\" low".into(),
                description: "Two\nlines".into(),
                seen: Some(seen),
            },
            TableRow { spn: 520_200, fmi: Some(31), ..Default::default() },
        ];
        let text = write_table(&rows);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], TABLE_COLUMNS.join(","));
        assert_eq!(lines[1], "84,,Vehicle speed,,,,,,,,,,,,");
        assert_eq!(
            format!("{}\n{}", lines[2], lines[3]),
            "100,1,Engine oil pressure,\"Low, \"\"very\"\" low\",\"Two\nlines\",below normal range (most severe),\
             drive,0x0B,Brakes,active + previously active,12,2.000000,6.002000,5,\"red stop on, amber warning on\""
        );
        assert_eq!(lines[4], "520200,31,,,,condition exists,,,,,,,,,");
        assert!(lines.iter().skip(1).all(|l| !l.is_empty()));
        // What says what a code is reads back; what was seen of it is passed over.
        let read = read_table(&text).unwrap();
        assert!(read.skipped.is_empty(), "{:?}", read.skipped);
        assert_eq!(read.table.spn_names.len(), 2);
        assert_eq!(
            read.table.codes,
            BTreeMap::from([(
                DtcId::new(100, 1),
                DtcDef { name: Some("Low, \"very\" low".into()), description: Some("Two\nlines".into()) }
            )])
        );
    }

    #[test]
    fn merging_a_table_adds_and_asks_before_it_replaces() {
        let mut p = Project::new();
        p.set_spn_name(100, "Oil pressure");
        p.set_spn_name(110, "Coolant temperature");
        p.edit_dtc(DtcId::new(100, 1), |d| d.name = Some("Low oil".into()));
        p.edit_dtc(DtcId::new(110, 0), |d| d.description = Some("mine".into()));
        let table = read_table(
            "spn,fmi,spn_name,name,description\n\
             100,1,Engine oil pressure,Low oil,Stop the engine\n\
             110,0,Coolant temperature,Overheating,theirs\n\
             190,2,Engine speed,Erratic speed,\n",
        )
        .unwrap()
        .table;
        let plan = plan_merge(&p, &table);
        assert_eq!((plan.new_names, plan.new_codes, plan.filled, plan.unchanged), (1, 1, 2, 2));
        assert_eq!(
            plan.differences,
            [
                Difference {
                    what: "SPN 100".into(),
                    mine: "Oil pressure".into(),
                    theirs: "Engine oil pressure".into()
                },
                Difference { what: "SPN 110 FMI 0 description".into(), mine: "mine".into(), theirs: "theirs".into() },
            ]
        );

        // Keeping mine: what was missing is filled in and nothing else changes.
        let mut kept = p.clone();
        let edit = merge_table(&p, &table, false).unwrap();
        edit.apply(&mut kept, true);
        assert_eq!(kept.spn_name(100), Some("Oil pressure"));
        assert_eq!(kept.spn_name(190), Some("Engine speed"));
        assert_eq!(kept.dtc(DtcId::new(100, 1)).unwrap().description.as_deref(), Some("Stop the engine"));
        let coolant = kept.dtc(DtcId::new(110, 0)).unwrap();
        assert_eq!((coolant.name.as_deref(), coolant.description.as_deref()), (Some("Overheating"), Some("mine")));
        assert!(kept.dtc(DtcId::new(190, 2)).is_some());
        assert_eq!(plan_merge(&kept, &table).differences.len(), 2);
        assert!(merge_table(&kept, &table, false).is_none(), "nothing left to add");
        // One step back is the project as it was.
        edit.apply(&mut kept, false);
        assert_eq!(kept, p);

        // Taking theirs.
        let mut taken = p.clone();
        merge_table(&p, &table, true).unwrap().apply(&mut taken, true);
        assert_eq!(taken.spn_name(100), Some("Engine oil pressure"));
        assert_eq!(taken.dtc(DtcId::new(110, 0)).unwrap().description.as_deref(), Some("theirs"));
        assert!(plan_merge(&taken, &table).differences.is_empty());
        // A table never takes away: what it does not mention stays.
        let empty = DtcTable { codes: BTreeMap::from([(DtcId::new(100, 1), DtcDef::default())]), ..Default::default() };
        assert!(merge_table(&taken, &empty, true).is_none());
    }
}
