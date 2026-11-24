//! J1939 support: identifier decomposition, address claims, transport
//! protocol reassembly and user-supplied PGN/SPN name tables.
//!
//! No SAE definitions are bundled; only the protocol-level PGNs needed to
//! interpret the bus (transport, address claim, request) are known here.

use std::collections::BTreeMap;

use crate::capture::Capture;
use crate::frame::{FrameKind, MessageKey};
use crate::project::{ByteOrder, NodeDef, Project, SignalAnnotation, sanitize_identifier, unique_name};
use crate::undo::Edit;

pub const PGN_ADDRESS_CLAIM: u32 = 0xEE00;
pub const PGN_TP_CM: u32 = 0xEC00;
pub const PGN_TP_DT: u32 = 0xEB00;
pub const PGN_REQUEST: u32 = 0xEA00;
pub const PGN_ACK: u32 = 0xE800;
/// Global (broadcast) destination address.
pub const ADDR_GLOBAL: u8 = 0xFF;
/// "Cannot claim" / null source address.
pub const ADDR_NULL: u8 = 0xFE;

/// The fields of a 29-bit J1939 identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct J1939Id {
    /// 0 (highest) to 7.
    pub priority: u8,
    /// Extended data page.
    pub edp: bool,
    /// Data page.
    pub dp: bool,
    /// PDU format.
    pub pf: u8,
    /// PDU specific: destination address (PDU1) or group extension (PDU2).
    pub ps: u8,
    /// Source address.
    pub sa: u8,
    /// Parameter group number; excludes `ps` for PDU1 messages.
    pub pgn: u32,
    /// Destination address, present for PDU1 (`pf < 240`) only.
    pub da: Option<u8>,
}

impl J1939Id {
    pub fn from_can_id(id: u32) -> Self {
        let priority = (id >> 26 & 0x7) as u8;
        let edp = id >> 25 & 1 != 0;
        let dp = id >> 24 & 1 != 0;
        let pf = (id >> 16) as u8;
        let ps = (id >> 8) as u8;
        let sa = id as u8;
        let page = (edp as u32) << 17 | (dp as u32) << 16;
        let (pgn, da) =
            if pf < 240 { (page | (pf as u32) << 8, Some(ps)) } else { (page | (pf as u32) << 8 | ps as u32, None) };
        Self { priority, edp, dp, pf, ps, sa, pgn, da }
    }

    /// Whether the message is destination-specific (PDU1).
    pub fn is_pdu1(&self) -> bool {
        self.pf < 240
    }

    /// Assemble a 29-bit identifier. `da` is ignored for PDU2 PGNs.
    pub fn build(priority: u8, pgn: u32, da: u8, sa: u8) -> u32 {
        let pf = (pgn >> 8) as u8;
        let base = ((priority as u32 & 7) << 26) | ((pgn & 0x3_FF00) << 8) | sa as u32;
        if pf < 240 { base | (da as u32) << 8 } else { base | (pgn & 0xFF) << 8 }
    }

    pub fn to_can_id(&self) -> u32 {
        Self::build(self.priority, self.pgn, self.da.unwrap_or(0), self.sa)
    }
}

/// PGN of a message key, when it is a 29-bit identifier.
pub fn pgn_of(key: MessageKey) -> Option<u32> {
    key.extended.then(|| J1939Id::from_can_id(key.id).pgn)
}

/// Names of the protocol-level PGNs.
pub fn protocol_pgn_name(pgn: u32) -> Option<&'static str> {
    match pgn {
        PGN_ADDRESS_CLAIM => Some("AddressClaimed"),
        PGN_TP_CM => Some("TP.CM"),
        PGN_TP_DT => Some("TP.DT"),
        PGN_REQUEST => Some("Request"),
        PGN_ACK => Some("Acknowledgement"),
        _ => None,
    }
}

/// A 64-bit J1939 NAME as sent in an address claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(pub u64);

impl Name {
    pub fn from_payload(data: &[u8]) -> Option<Name> {
        Some(Name(u64::from_le_bytes(data.get(..8)?.try_into().ok()?)))
    }

    fn field(&self, shift: u32, bits: u32) -> u32 {
        (self.0 >> shift & ((1u64 << bits) - 1)) as u32
    }

    pub fn identity_number(&self) -> u32 {
        self.field(0, 21)
    }

    pub fn manufacturer_code(&self) -> u32 {
        self.field(21, 11)
    }

    pub fn ecu_instance(&self) -> u32 {
        self.field(32, 3)
    }

    pub fn function_instance(&self) -> u32 {
        self.field(35, 5)
    }

    pub fn function(&self) -> u32 {
        self.field(40, 8)
    }

    pub fn vehicle_system(&self) -> u32 {
        self.field(49, 7)
    }

    pub fn vehicle_system_instance(&self) -> u32 {
        self.field(56, 4)
    }

    pub fn industry_group(&self) -> u32 {
        self.field(60, 3)
    }

    pub fn arbitrary_address_capable(&self) -> bool {
        self.field(63, 1) != 0
    }

    /// One-line summary for display.
    pub fn summary(&self) -> String {
        format!(
            "mfr {} fn {} id {} ig {}{}",
            self.manufacturer_code(),
            self.function(),
            self.identity_number(),
            self.industry_group(),
            if self.arbitrary_address_capable() { " AAC" } else { "" }
        )
    }
}

/// A reassembled transport-protocol message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TpMessage {
    /// PGN of the carried message.
    pub pgn: u32,
    pub sa: u8,
    /// Destination address ([`ADDR_GLOBAL`] for BAM).
    pub da: u8,
    pub priority: u8,
    /// Broadcast announce (as opposed to an RTS/CTS session).
    pub bam: bool,
    /// Frame index of the opening TP.CM.
    pub first_frame: u32,
    /// Frame index of the final TP.DT.
    pub last_frame: u32,
    /// Capture-local time of the opening frame.
    pub start_ts_us: u64,
    /// Number of CAN frames that made up the session.
    pub frame_count: u32,
    pub data: Vec<u8>,
}

impl TpMessage {
    /// The identifier the carried message would have had as a single frame.
    pub fn virtual_key(&self) -> MessageKey {
        MessageKey::extended(J1939Id::build(self.priority, self.pgn, self.da, self.sa))
    }
}

/// What part a frame plays in transport-protocol traffic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TpRole {
    /// Not part of a completed session.
    None,
    /// Part of the completed session with this index; hidden when collapsed.
    Member(u32),
    /// Last data frame of the session; shown as the reassembled message.
    Final(u32),
}

/// Result of scanning a capture for J1939 network traffic.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct J1939Analysis {
    /// Latest claimed NAME per source address.
    pub claims: BTreeMap<u8, Name>,
    /// Completed transport sessions in order of completion.
    pub messages: Vec<TpMessage>,
    /// `(frame index, session index, is_final)` sorted by frame index.
    roles: Vec<(u32, u32, bool)>,
    /// Sessions that were started but never completed.
    pub incomplete_sessions: u32,
    /// Where a scan that is [continued](Self::extend) picks up.
    scan: Scan,
}

/// What a scan knows at the frame it has reached.
#[derive(Clone, Debug, Default, PartialEq)]
struct Scan {
    /// Frames examined so far.
    frames: usize,
    /// Open sessions keyed by (sender, receiver).
    open: BTreeMap<(u8, u8), Session>,
    /// Most recently completed session per (sender, receiver), awaiting its EndOfMsgACK.
    done: BTreeMap<(u8, u8), u32>,
    /// Sessions that were replaced or aborted before they completed.
    abandoned: u32,
}

#[derive(Clone, Debug, PartialEq)]
struct Session {
    pgn: u32,
    size: usize,
    packets: usize,
    received: Vec<bool>,
    got: usize,
    data: Vec<u8>,
    members: Vec<u32>,
    bam: bool,
    priority: u8,
    start_ts: u64,
}

impl J1939Analysis {
    /// Scan a capture for address claims and transport-protocol sessions.
    pub fn analyze(capture: &Capture) -> J1939Analysis {
        let mut out = J1939Analysis::default();
        out.extend(capture);
        out
    }

    /// How many frames of the capture have been scanned.
    pub fn scanned(&self) -> usize {
        self.scan.frames
    }

    /// Scan the frames `capture` has gained since it was last scanned; the
    /// result is what scanning all of it at once gives. Returns the index of
    /// the first frame whose [`role`](Self::role) is not what it was (a
    /// session that completes makes members of frames seen long before), or
    /// the number of frames when no role changed.
    pub fn extend(&mut self, capture: &Capture) -> usize {
        let from = self.scan.frames.min(capture.frames.len());
        let out = self;
        let Scan { open, done, abandoned, .. } = &mut out.scan;
        let mut roles: Vec<(u32, u32, bool)> = Vec::new();

        for (i, f) in capture.frames.iter().enumerate().skip(from) {
            if !f.key.extended || f.kind != FrameKind::Data {
                continue;
            }
            let id = J1939Id::from_can_id(f.key.id);
            let data = capture.data(f);
            match id.pgn {
                PGN_ADDRESS_CLAIM => {
                    if id.sa != ADDR_NULL
                        && let Some(name) = Name::from_payload(data)
                    {
                        out.claims.insert(id.sa, name);
                    }
                }
                PGN_TP_CM if data.len() >= 8 => {
                    let da = id.ps;
                    match data[0] {
                        16 | 32 => {
                            let size = u16::from_le_bytes([data[1], data[2]]) as usize;
                            let packets = data[3] as usize;
                            let pgn = data[5] as u32 | (data[6] as u32) << 8 | (data[7] as u32) << 16;
                            if open.remove(&(id.sa, da)).is_some() {
                                *abandoned += 1;
                            }
                            done.remove(&(id.sa, da));
                            if packets == 0 || size == 0 || size > packets * 7 {
                                continue;
                            }
                            open.insert(
                                (id.sa, da),
                                Session {
                                    pgn,
                                    size,
                                    packets,
                                    received: vec![false; packets],
                                    got: 0,
                                    data: vec![0xFF; packets * 7],
                                    members: vec![i as u32],
                                    bam: data[0] == 32,
                                    priority: id.priority,
                                    start_ts: f.ts_us,
                                },
                            );
                        }
                        // CTS travels from the receiver back to the sender.
                        17 => {
                            if let Some(s) = open.get_mut(&(da, id.sa)) {
                                s.members.push(i as u32);
                            }
                        }
                        19 => {
                            if let Some(msg) = done.remove(&(da, id.sa)) {
                                roles.push((i as u32, msg, false));
                                out.messages[msg as usize].frame_count += 1;
                            }
                        }
                        255 => {
                            for key in [(id.sa, da), (da, id.sa)] {
                                if open.remove(&key).is_some() {
                                    *abandoned += 1;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                PGN_TP_DT if !data.is_empty() => {
                    let key = (id.sa, id.ps);
                    let Some(s) = open.get_mut(&key) else { continue };
                    let seq = data[0] as usize;
                    if seq == 0 || seq > s.packets {
                        continue;
                    }
                    let chunk = &data[1..];
                    let at = (seq - 1) * 7;
                    s.data[at..at + chunk.len().min(7)].copy_from_slice(&chunk[..chunk.len().min(7)]);
                    s.members.push(i as u32);
                    if !s.received[seq - 1] {
                        s.received[seq - 1] = true;
                        s.got += 1;
                    }
                    if s.got == s.packets {
                        let mut s = open.remove(&key).unwrap();
                        s.data.truncate(s.size);
                        let msg = out.messages.len() as u32;
                        for &m in &s.members {
                            roles.push((m, msg, m == i as u32));
                        }
                        out.messages.push(TpMessage {
                            pgn: s.pgn,
                            sa: id.sa,
                            da: id.ps,
                            priority: s.priority,
                            bam: s.bam,
                            first_frame: s.members[0],
                            last_frame: i as u32,
                            start_ts_us: s.start_ts,
                            frame_count: s.members.len() as u32,
                            data: s.data,
                        });
                        if !s.bam {
                            done.insert(key, msg);
                        }
                    }
                }
                _ => {}
            }
        }
        out.incomplete_sessions = *abandoned + open.len() as u32;
        out.scan.frames = capture.frames.len();
        // Only the roles from the earliest new one on can be affected: put
        // those back in order together with the new ones.
        let Some(earliest) = roles.iter().map(|r| r.0).min() else { return capture.frames.len() };
        let at = out.roles.partition_point(|r| r.0 < earliest);
        roles.extend(out.roles.drain(at..));
        roles.sort_unstable();
        roles.dedup_by_key(|r| r.0);
        out.roles.extend(roles);
        earliest as usize
    }

    /// Role of the frame at `index`.
    pub fn role(&self, index: u32) -> TpRole {
        match self.roles.binary_search_by_key(&index, |r| r.0) {
            Ok(pos) => {
                let (_, msg, is_final) = self.roles[pos];
                if is_final { TpRole::Final(msg) } else { TpRole::Member(msg) }
            }
            Err(_) => TpRole::None,
        }
    }

    pub fn has_transport(&self) -> bool {
        !self.messages.is_empty()
    }
}

/// One signal definition from a user-supplied name table.
#[derive(Clone, Debug, PartialEq)]
pub struct SpnDef {
    pub spn: u32,
    pub name: String,
    /// Position of the least significant bit (`byte * 8 + bit`, zero-based).
    pub start_bit: u16,
    pub length: u16,
    pub factor: f64,
    pub offset: f64,
    pub unit: String,
}

/// PGN and SPN names loaded from a user CSV.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameTable {
    pub pgns: BTreeMap<u32, String>,
    pub spns: BTreeMap<u32, Vec<SpnDef>>,
}

fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn parse_u32(s: &str) -> Option<u32> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// Start position: a zero-based bit index, or J1939's 1-based `byte.bit`.
fn parse_start_bit(s: &str) -> Option<u16> {
    match s.trim().split_once('.') {
        Some((byte, bit)) => {
            let (byte, bit): (u16, u16) = (byte.parse().ok()?, bit.parse().ok()?);
            if byte == 0 || bit == 0 || bit > 8 || byte > 64 {
                return None;
            }
            Some((byte - 1) * 8 + (bit - 1))
        }
        None => s.trim().parse().ok(),
    }
}

impl NameTable {
    /// Parse a CSV with two kinds of rows:
    ///
    /// ```text
    /// pgn,name
    /// pgn,spn,name,start_bit,length,factor,offset,unit
    /// ```
    ///
    /// Numbers may be decimal or `0x` hex; `start_bit` may also be written
    /// as J1939's 1-based `byte.bit`. Blank lines, `#` comments and header
    /// rows are skipped.
    pub fn parse(text: &str) -> Result<NameTable, String> {
        let mut table = NameTable::default();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields = split_csv(line);
            let Some(pgn) = parse_u32(&fields[0]) else {
                // A header row (first field is not a number) is fine anywhere.
                if fields[0].chars().all(|c| c.is_ascii_alphabetic() || c == '_' || c == ' ') {
                    continue;
                }
                return Err(format!("line {}: invalid PGN `{}`", n + 1, fields[0]));
            };
            let bad = |what: &str, v: &str| format!("line {}: invalid {what} `{v}`", n + 1);
            match fields.len() {
                2 => {
                    table.pgns.insert(pgn, fields[1].clone());
                }
                8 => {
                    let def = SpnDef {
                        spn: parse_u32(&fields[1]).ok_or_else(|| bad("SPN", &fields[1]))?,
                        name: fields[2].clone(),
                        start_bit: parse_start_bit(&fields[3]).ok_or_else(|| bad("start bit", &fields[3]))?,
                        length: fields[4]
                            .parse()
                            .ok()
                            .filter(|l| (1..=64).contains(l))
                            .ok_or_else(|| bad("length", &fields[4]))?,
                        factor: fields[5].parse().map_err(|_| bad("factor", &fields[5]))?,
                        offset: fields[6].parse().map_err(|_| bad("offset", &fields[6]))?,
                        unit: fields[7].clone(),
                    };
                    table.spns.entry(pgn).or_default().push(def);
                }
                k => return Err(format!("line {}: expected 2 or 8 fields, found {k}", n + 1)),
            }
        }
        Ok(table)
    }

    pub fn load(path: &std::path::Path) -> Result<NameTable, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn is_empty(&self) -> bool {
        self.pgns.is_empty() && self.spns.is_empty()
    }

    pub fn pgn_name(&self, pgn: u32) -> Option<&str> {
        self.pgns.get(&pgn).map(String::as_str)
    }

    /// Edit that labels `key` from the table: names the message if it is
    /// unnamed and adds signals for SPNs it does not have yet.
    pub fn apply(&self, project: &Project, key: MessageKey) -> Option<Edit> {
        let pgn = pgn_of(key)?;
        let pgn_name = self.pgn_name(pgn);
        let spns = self.spns.get(&pgn);
        if pgn_name.is_none() && spns.is_none() {
            return None;
        }
        let sa = J1939Id::from_can_id(key.id).sa;
        let taken = |n: &str| project.messages.iter().any(|(k, m)| *k != key && m.name.as_deref() == Some(n));
        Edit::message(project, key, |m| {
            if m.name.is_none()
                && let Some(n) = pgn_name
            {
                let base = sanitize_identifier(n);
                m.name = Some(if taken(&base) { unique_name(&format!("{base}_{sa:02X}"), taken) } else { base });
            }
            for def in spns.into_iter().flatten() {
                if m.signals.iter().any(|s| s.spn == Some(def.spn)) {
                    continue;
                }
                let name = m.unique_signal_name(&sanitize_identifier(&def.name));
                let mut sig = SignalAnnotation::new(name, def.start_bit, def.length, ByteOrder::Intel);
                sig.factor = def.factor;
                sig.offset = def.offset;
                sig.unit = (!def.unit.is_empty()).then(|| def.unit.clone());
                sig.spn = Some(def.spn);
                if sanitize_identifier(&def.name) != def.name {
                    sig.description = Some(def.name.clone());
                }
                m.signals.push(sig);
            }
        })
    }
}

/// Edit that copies the name, description, tags and signals of `source` to
/// every other key in `candidates` with the same PGN. Copies are named
/// `<name>_<SA>` so message names stay unique.
pub fn apply_to_pgn(project: &Project, source: MessageKey, candidates: &[MessageKey]) -> Option<Edit> {
    let pgn = pgn_of(source)?;
    let src = project.annotation(source)?.clone();
    Edit::diff(project, |p| {
        for &key in candidates {
            if key == source || pgn_of(key) != Some(pgn) {
                continue;
            }
            let sa = J1939Id::from_can_id(key.id).sa;
            let name = src.name.as_ref().map(|n| {
                let base = format!("{n}_{sa:02X}");
                unique_name(&base, |c| p.messages.iter().any(|(k, m)| *k != key && m.name.as_deref() == Some(c)))
            });
            let m = p.messages.entry(key).or_default();
            if name.is_some() {
                m.name = name;
            }
            m.description = src.description.clone();
            m.tags = src.tags.clone();
            m.signals = src.signals.clone();
        }
    })
}

/// Default node name for a source address.
pub fn node_name_for(sa: u8) -> String {
    format!("ECU_{sa:02X}")
}

/// Edit that creates a node for every claimed address that has none and
/// assigns it as transmitter of that address's unassigned messages.
pub fn nodes_from_claims(project: &Project, claims: &BTreeMap<u8, Name>, keys: &[MessageKey]) -> Option<Edit> {
    Edit::diff(project, |p| {
        for (&sa, name) in claims {
            match p.nodes.iter_mut().find(|n| n.address == Some(sa)) {
                Some(node) => node.j1939_name = Some(name.0),
                None => {
                    let node_name = unique_name(&node_name_for(sa), |c| p.node(c).is_some());
                    p.nodes.push(NodeDef {
                        name: node_name,
                        address: Some(sa),
                        j1939_name: Some(name.0),
                        description: None,
                    });
                }
            }
        }
        for &key in keys {
            if !key.extended {
                continue;
            }
            let sa = J1939Id::from_can_id(key.id).sa;
            let Some(node) = p.nodes.iter().find(|n| n.address == Some(sa)).map(|n| n.name.clone()) else {
                continue;
            };
            if let Some(m) = p.messages.get_mut(&key)
                && m.transmitter.is_none()
            {
                m.transmitter = Some(node);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureBuilder, CaptureId};

    #[test]
    fn decompose_pdu2() {
        // Priority 6, PGN 0xFEF1 (65265), SA 0x00.
        let id = J1939Id::from_can_id(0x18FEF100);
        assert_eq!(id.priority, 6);
        assert_eq!(id.pgn, 0xFEF1);
        assert_eq!(id.pf, 0xFE);
        assert_eq!(id.ps, 0xF1);
        assert_eq!(id.sa, 0x00);
        assert_eq!(id.da, None);
        assert!(!id.is_pdu1() && !id.edp && !id.dp);
        assert_eq!(id.to_can_id(), 0x18FEF100);
    }

    #[test]
    fn decompose_pdu1() {
        // Request (0xEA00) to global from 0x21: PS is the destination, not part of the PGN.
        let id = J1939Id::from_can_id(0x18EAFF21);
        assert_eq!(id.pgn, 0xEA00);
        assert_eq!(id.da, Some(0xFF));
        assert_eq!(id.sa, 0x21);
        assert!(id.is_pdu1());
        assert_eq!(id.to_can_id(), 0x18EAFF21);
        // Boundary: PF 239 is PDU1, PF 240 is PDU2.
        assert_eq!(J1939Id::from_can_id(0x18EF1234).pgn, 0xEF00);
        assert_eq!(J1939Id::from_can_id(0x18F01234).pgn, 0xF012);
        assert_eq!(J1939Id::from_can_id(0x18F01234).da, None);
    }

    #[test]
    fn decompose_data_pages_and_priority() {
        let id = J1939Id::from_can_id(0x1DFEF100);
        assert_eq!(id.priority, 7);
        assert!(id.dp && !id.edp);
        assert_eq!(id.pgn, 0x1FEF1);
        assert_eq!(id.to_can_id(), 0x1DFEF100);
        let id = J1939Id::from_can_id(0x02EA0511);
        assert_eq!(id.priority, 0);
        assert!(id.edp && !id.dp);
        assert_eq!(id.pgn, 0x2EA00);
        assert_eq!(id.da, Some(0x05));
        assert_eq!(id.to_can_id(), 0x02EA0511);
    }

    #[test]
    fn build_round_trips_all_fields() {
        for id in [0u32, 0x18FEF100, 0x18EAFF21, 0x1CECFF80, 0x0CF00400, 0x1FFFFFFF, 0x01234567] {
            assert_eq!(J1939Id::from_can_id(id).to_can_id(), id, "{id:08X}");
        }
    }

    #[test]
    fn name_fields() {
        // identity 0x1ABCDE, manufacturer 0x123, function 0x80, industry group 2, AAC set.
        let raw =
            0x1ABCDEu64 | 0x123 << 21 | 5 << 32 | 9 << 35 | 0x80 << 40 | 0x33 << 49 | 0xA << 56 | 2 << 60 | 1 << 63;
        let n = Name(raw);
        assert_eq!(n.identity_number(), 0x1ABCDE);
        assert_eq!(n.manufacturer_code(), 0x123);
        assert_eq!(n.ecu_instance(), 5);
        assert_eq!(n.function_instance(), 9);
        assert_eq!(n.function(), 0x80);
        assert_eq!(n.vehicle_system(), 0x33);
        assert_eq!(n.vehicle_system_instance(), 0xA);
        assert_eq!(n.industry_group(), 2);
        assert!(n.arbitrary_address_capable());
        assert_eq!(Name::from_payload(&raw.to_le_bytes()), Some(n));
        assert_eq!(Name::from_payload(&[0; 4]), None);
    }

    fn tp_id(pgn: u32, da: u8, sa: u8) -> MessageKey {
        MessageKey::extended(J1939Id::build(7, pgn, da, sa))
    }

    #[test]
    fn bam_reassembly() {
        let payload: Vec<u8> = (1..=17).collect();
        let mut b = CaptureBuilder::new();
        // Unrelated traffic interleaved.
        b.data(0, MessageKey::extended(0x18FEF100), &[0; 8]);
        // BAM: 17 bytes, 3 packets, PGN 0xFECA.
        b.data(1000, tp_id(PGN_TP_CM, 0xFF, 0x80), &[32, 17, 0, 3, 0xFF, 0xCA, 0xFE, 0x00]);
        b.data(2000, tp_id(PGN_TP_DT, 0xFF, 0x80), &[1, 1, 2, 3, 4, 5, 6, 7]);
        b.data(2500, MessageKey::extended(0x18FEF100), &[0; 8]);
        b.data(3000, tp_id(PGN_TP_DT, 0xFF, 0x80), &[2, 8, 9, 10, 11, 12, 13, 14]);
        b.data(4000, tp_id(PGN_TP_DT, 0xFF, 0x80), &[3, 15, 16, 17, 0xFF, 0xFF, 0xFF, 0xFF]);
        let cap = b.build(CaptureId(0), "bam");
        let a = J1939Analysis::analyze(&cap);
        assert_eq!(a.messages.len(), 1);
        let m = &a.messages[0];
        assert_eq!((m.pgn, m.sa, m.da, m.bam), (0xFECA, 0x80, 0xFF, true));
        assert_eq!(m.data, payload);
        assert_eq!((m.first_frame, m.last_frame, m.frame_count), (1, 5, 4));
        assert_eq!(m.start_ts_us, 1000);
        assert_eq!(m.virtual_key(), MessageKey::extended(0x1CFECA80));
        assert_eq!(a.role(0), TpRole::None);
        assert_eq!(a.role(1), TpRole::Member(0));
        assert_eq!(a.role(2), TpRole::Member(0));
        assert_eq!(a.role(3), TpRole::None);
        assert_eq!(a.role(4), TpRole::Member(0));
        assert_eq!(a.role(5), TpRole::Final(0));
        assert_eq!(a.incomplete_sessions, 0);
        assert!(a.has_transport());
    }

    #[test]
    fn rts_cts_reassembly_with_ack() {
        let mut b = CaptureBuilder::new();
        let (tx, rx) = (0x10u8, 0x20u8);
        // RTS: 9 bytes, 2 packets, PGN 0xD300 to 0x20.
        b.data(0, tp_id(PGN_TP_CM, rx, tx), &[16, 9, 0, 2, 2, 0x00, 0xD3, 0x00]);
        b.data(100, tp_id(PGN_TP_CM, tx, rx), &[17, 2, 1, 0xFF, 0xFF, 0x00, 0xD3, 0x00]); // CTS
        b.data(200, tp_id(PGN_TP_DT, rx, tx), &[1, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7]);
        b.data(300, tp_id(PGN_TP_DT, rx, tx), &[2, 0xA8, 0xA9, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        b.data(400, tp_id(PGN_TP_CM, tx, rx), &[19, 9, 0, 2, 0xFF, 0x00, 0xD3, 0x00]); // EndOfMsgACK
        let cap = b.build(CaptureId(0), "rts");
        let a = J1939Analysis::analyze(&cap);
        assert_eq!(a.messages.len(), 1);
        let m = &a.messages[0];
        assert_eq!((m.pgn, m.sa, m.da, m.bam), (0xD300, tx, rx, false));
        assert_eq!(m.data, vec![0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9]);
        assert_eq!(m.frame_count, 5);
        assert_eq!(
            (0..5).map(|i| a.role(i)).collect::<Vec<_>>(),
            vec![TpRole::Member(0), TpRole::Member(0), TpRole::Member(0), TpRole::Final(0), TpRole::Member(0)]
        );
        // PDU1 virtual key keeps the destination.
        assert_eq!(J1939Id::from_can_id(m.virtual_key().id).da, Some(rx));
    }

    #[test]
    fn incomplete_aborted_and_out_of_order_sessions() {
        let mut b = CaptureBuilder::new();
        // Session A: never finishes (restarted).
        b.data(0, tp_id(PGN_TP_CM, 0xFF, 0x01), &[32, 14, 0, 2, 0xFF, 0x11, 0xFE, 0x00]);
        b.data(10, tp_id(PGN_TP_DT, 0xFF, 0x01), &[1, 1, 1, 1, 1, 1, 1, 1]);
        // Restart from the same sender: packets arrive out of order and duplicated.
        b.data(20, tp_id(PGN_TP_CM, 0xFF, 0x01), &[32, 14, 0, 2, 0xFF, 0x22, 0xFE, 0x00]);
        b.data(30, tp_id(PGN_TP_DT, 0xFF, 0x01), &[2, 8, 9, 10, 11, 12, 13, 14]);
        b.data(40, tp_id(PGN_TP_DT, 0xFF, 0x01), &[2, 8, 9, 10, 11, 12, 13, 14]);
        b.data(45, tp_id(PGN_TP_DT, 0xFF, 0x01), &[9, 0, 0, 0, 0, 0, 0, 0]); // bogus sequence number
        b.data(50, tp_id(PGN_TP_DT, 0xFF, 0x01), &[1, 1, 2, 3, 4, 5, 6, 7]);
        // Session B: aborted by the receiver.
        b.data(60, tp_id(PGN_TP_CM, 0x30, 0x02), &[16, 9, 0, 2, 2, 0x00, 0xD3, 0x00]);
        b.data(70, tp_id(PGN_TP_CM, 0x02, 0x30), &[255, 1, 0xFF, 0xFF, 0xFF, 0x00, 0xD3, 0x00]);
        b.data(80, tp_id(PGN_TP_DT, 0x30, 0x02), &[1, 0, 0, 0, 0, 0, 0, 0]);
        // Stray data packet with no session, and a malformed announce.
        b.data(90, tp_id(PGN_TP_DT, 0xFF, 0x05), &[1, 0, 0, 0, 0, 0, 0, 0]);
        b.data(95, tp_id(PGN_TP_CM, 0xFF, 0x06), &[32, 200, 0, 2, 0xFF, 0, 0, 0]); // size > packets * 7
        // Session C: left open at the end of the capture.
        b.data(100, tp_id(PGN_TP_CM, 0xFF, 0x07), &[32, 14, 0, 2, 0xFF, 0x33, 0xFE, 0x00]);
        let cap = b.build(CaptureId(0), "messy");
        let a = J1939Analysis::analyze(&cap);
        assert_eq!(a.messages.len(), 1);
        assert_eq!(a.messages[0].pgn, 0xFE22);
        assert_eq!(a.messages[0].data, (1..=14).collect::<Vec<u8>>());
        assert_eq!(a.incomplete_sessions, 3);
        assert_eq!(a.role(0), TpRole::None);
        assert_eq!(a.role(1), TpRole::None);
        assert_eq!(a.role(6), TpRole::Final(0));
        assert_eq!(a.role(9), TpRole::None);
    }

    #[test]
    fn address_claims() {
        let mut b = CaptureBuilder::new();
        b.data(0, tp_id(PGN_ADDRESS_CLAIM, 0xFF, 0x80), &0x8000_0000_0000_0001u64.to_le_bytes());
        b.data(10, tp_id(PGN_ADDRESS_CLAIM, 0xFF, 0x80), &0x8000_0000_0000_0002u64.to_le_bytes());
        b.data(20, tp_id(PGN_ADDRESS_CLAIM, 0xFF, 0x21), &7u64.to_le_bytes());
        b.data(30, tp_id(PGN_ADDRESS_CLAIM, 0xFF, ADDR_NULL), &9u64.to_le_bytes());
        let cap = b.build(CaptureId(0), "claims");
        let a = J1939Analysis::analyze(&cap);
        assert_eq!(a.claims.len(), 2);
        assert_eq!(a.claims[&0x80], Name(0x8000_0000_0000_0002));
        assert_eq!(a.claims[&0x21], Name(7));
    }

    #[test]
    fn name_table_parsing() {
        let t = NameTable::parse(
            "pgn,name\n\
             # comment\n\
             65265,Cruise Control/Vehicle Speed\n\
             0xF004,\"Engine, Electronic Controller 1\"\n\
             \n\
             pgn,spn,name,start_bit,length,factor,offset,unit\n\
             65265,84,Wheel-Based Vehicle Speed,8,16,0.00390625,0,km/h\n\
             0xF004,190,Engine Speed,4.1,16,0.125,0,rpm\n\
             0xF004,513,\"Actual Torque, Percent\",3.1,8,1,-125,%\n",
        )
        .unwrap();
        assert_eq!(t.pgn_name(65265), Some("Cruise Control/Vehicle Speed"));
        assert_eq!(t.pgn_name(0xF004), Some("Engine, Electronic Controller 1"));
        assert_eq!(t.spns[&0xF004].len(), 2);
        let speed = &t.spns[&0xF004][0];
        assert_eq!((speed.spn, speed.start_bit, speed.length), (190, 24, 16));
        assert_eq!(t.spns[&0xF004][1].offset, -125.0);
        assert_eq!(t.spns[&0xF004][1].name, "Actual Torque, Percent");
        assert!(!t.is_empty());

        for (bad, needle) in [
            ("65265,a,b", "expected 2 or 8 fields"),
            ("12x,name", "invalid PGN"),
            ("1,2,n,x,8,1,0,u", "invalid start bit"),
            ("1,2,n,0,99,1,0,u", "invalid length"),
            ("1,2,n,0,8,fast,0,u", "invalid factor"),
            ("1,2,n,0.1,8,1,0,u", "invalid start bit"),
        ] {
            let err = NameTable::parse(bad).unwrap_err();
            assert!(err.contains(needle) && err.contains("line 1"), "{bad}: {err}");
        }
    }

    #[test]
    fn name_table_applies_names_and_signals() {
        let t = NameTable::parse(
            "0xF004,Electronic Engine Controller 1\n\
             0xF004,190,Engine Speed,4.1,16,0.125,0,rpm\n\
             0xF004,513,Actual Torque,3.1,8,1,-125,%\n",
        )
        .unwrap();
        let mut p = Project::new();
        let key = MessageKey::extended(0x0CF00400);
        let edit = t.apply(&p, key).unwrap();
        edit.apply(&mut p, true);
        let m = p.annotation(key).unwrap();
        assert_eq!(m.name.as_deref(), Some("Electronic_Engine_Controller_1"));
        assert_eq!(m.signals.len(), 2);
        assert_eq!(m.signals[0].name, "Engine_Speed");
        assert_eq!(m.signals[0].spn, Some(190));
        assert_eq!(m.signals[0].unit.as_deref(), Some("rpm"));
        assert_eq!(m.signals[0].description.as_deref(), Some("Engine Speed"));
        assert_eq!(m.signals[1].offset, -125.0);
        // Applying again changes nothing; a second source address gets a distinct name.
        assert!(t.apply(&p, key).is_none());
        let other = MessageKey::extended(0x0CF00421);
        t.apply(&p, other).unwrap().apply(&mut p, true);
        assert_eq!(p.name(other), Some("Electronic_Engine_Controller_1_21"));
        // Unknown PGNs and standard IDs are left alone.
        assert!(t.apply(&p, MessageKey::extended(0x18FEF100)).is_none());
        assert!(t.apply(&p, MessageKey::standard(0x100)).is_none());
    }

    #[test]
    fn apply_to_pgn_copies_annotation() {
        let mut p = Project::new();
        let src = MessageKey::extended(0x18FEF100);
        let same_a = MessageKey::extended(0x18FEF121);
        let same_b = MessageKey::extended(0x0CFEF180); // other priority, same PGN
        let other = MessageKey::extended(0x18FEF200);
        Edit::message(&p, src, |m| {
            m.name = Some("VehicleSpeed".into());
            m.description = Some("speed".into());
            m.tags.insert("drive".into());
            m.transmitter = Some("ECM".into());
            m.signals.push(SignalAnnotation::new("Speed", 8, 16, ByteOrder::Intel));
        })
        .unwrap()
        .apply(&mut p, true);
        let edit = apply_to_pgn(&p, src, &[src, same_a, same_b, other, MessageKey::standard(0x1)]).unwrap();
        edit.apply(&mut p, true);
        assert_eq!(p.name(same_a), Some("VehicleSpeed_21"));
        assert_eq!(p.name(same_b), Some("VehicleSpeed_80"));
        let a = p.annotation(same_a).unwrap();
        assert_eq!(a.signals.len(), 1);
        assert!(a.tags.contains("drive"));
        assert_eq!(a.description.as_deref(), Some("speed"));
        assert_eq!(a.transmitter, None);
        assert!(p.annotation(other).is_none());
        assert_eq!(p.name(src), Some("VehicleSpeed"));
        // Undo restores everything.
        edit.apply(&mut p, false);
        assert!(p.annotation(same_a).is_none() && p.annotation(same_b).is_none());
        assert!(apply_to_pgn(&p, MessageKey::extended(0x18FEF300), &[same_a]).is_none());
    }

    /// Many senders in overlapping, restarted, aborted and acknowledged
    /// sessions, with other traffic in between.
    fn busy_transport() -> Capture {
        let mut b = CaptureBuilder::new();
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        // Per sender: packets of its session still to send.
        let mut sending: [(u8, u8, u8); 4] = [(0, 0, 0); 4];
        for t in 0..1500u64 {
            let ts = t * 500;
            let sa = next(4) as u8;
            let (total, sent, da) = &mut sending[sa as usize];
            match next(10) {
                0 => {
                    // A new session, whether or not the last one finished.
                    *total = 1 + next(4) as u8;
                    *sent = 0;
                    *da = if next(2) == 0 { 0xFF } else { 0x20 + next(2) as u8 };
                    let control = if *da == 0xFF { 32 } else { 16 };
                    let size = *total as u16 * 7 - next(7) as u16;
                    let [lo, hi] = size.to_le_bytes();
                    b.data(ts, tp_id(PGN_TP_CM, *da, sa), &[control, lo, hi, *total, 0xFF, 0xCA, 0xFE, 0x00]);
                }
                1 if *da != 0xFF && *total > 0 => {
                    // The receiver speaks: clear to send, acknowledge, or abort.
                    let control = [17, 19, 19, 255][next(4) as usize];
                    b.data(ts, tp_id(PGN_TP_CM, sa, *da), &[control, 1, 1, 0xFF, 0xFF, 0xCA, 0xFE, 0x00]);
                }
                2..=6 if *sent < *total => {
                    *sent += 1;
                    // Now and then a packet is repeated or out of range.
                    let seq = if next(12) == 0 { next(8) as u8 } else { *sent };
                    b.data(ts, tp_id(PGN_TP_DT, *da, sa), &[seq, t as u8, 2, 3, 4, 5, 6, 7]);
                }
                7 => {
                    b.data(ts, tp_id(PGN_ADDRESS_CLAIM, 0xFF, sa), &[t as u8, 2, 3, 4, 5, 6, 7, 0x80]);
                }
                _ => {
                    b.data(ts, MessageKey::extended(0x18FE_F100 + sa as u32), &[t as u8; 8]);
                }
            }
        }
        b.build(CaptureId(4), "busy")
    }

    #[test]
    fn a_scan_that_is_continued_equals_a_scan_of_everything() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/j1939.log");
        let sample = crate::capture::load_capture(&path, CaptureId(1), &Default::default(), None).unwrap();
        let busy = busy_transport();
        let whole = J1939Analysis::analyze(&busy);
        assert!(whole.messages.len() > 20 && whole.incomplete_sessions > 5, "{whole:?}");
        assert!(whole.messages.iter().any(|m| m.bam) && whole.messages.iter().any(|m| !m.bam));

        for full in [&sample, &busy] {
            for chunk in [1usize, 2, 5, 13, 400] {
                let mut live = Capture::live(full.id, &full.label, full.path.clone(), "can0");
                let mut scan = J1939Analysis::default();
                let mut batch = crate::capture::FrameBatch::new();
                for frames in full.frames.chunks(chunk) {
                    batch.clear();
                    for f in frames {
                        batch.push(full.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, full.data(f));
                    }
                    live.append(&batch);
                    let before: Vec<TpRole> = (0..live.frames.len() as u32).map(|i| scan.role(i)).collect();
                    let changed = scan.extend(&live);
                    assert_eq!(scan, J1939Analysis::analyze(&live), "after {} frames", live.frames.len());
                    assert_eq!(scan.scanned(), live.frames.len());
                    // Nothing before the frame it names has a new role, and that frame does.
                    for (i, role) in before.iter().enumerate().take(changed) {
                        assert_eq!(scan.role(i as u32), *role, "frame {i}, chunk {chunk}");
                    }
                    if changed < live.frames.len() {
                        assert_ne!(scan.role(changed as u32), before[changed]);
                    }
                    // Nothing new, nothing changes.
                    assert_eq!(scan.extend(&live), live.frames.len());
                }
                assert_eq!(scan, J1939Analysis::analyze(full));
            }
        }
    }

    #[test]
    fn nodes_from_address_claims() {
        let mut p = Project::new();
        p.nodes.push(NodeDef { name: "Engine".into(), address: Some(0x00), ..Default::default() });
        let k0 = MessageKey::extended(0x18FEF100);
        let k21 = MessageKey::extended(0x18FEF121);
        for k in [k0, k21] {
            Edit::message(&p, k, |m| m.name = Some(format!("M{:02X}", k.id & 0xFF))).unwrap().apply(&mut p, true);
        }
        let claims: BTreeMap<u8, Name> = [(0x00, Name(11)), (0x21, Name(22))].into();
        nodes_from_claims(&p, &claims, &[k0, k21]).unwrap().apply(&mut p, true);
        assert_eq!(p.nodes.len(), 2);
        assert_eq!(p.node("Engine").unwrap().j1939_name, Some(11));
        assert_eq!(p.node("ECU_21").unwrap().address, Some(0x21));
        assert_eq!(p.annotation(k0).unwrap().transmitter.as_deref(), Some("Engine"));
        assert_eq!(p.annotation(k21).unwrap().transmitter.as_deref(), Some("ECU_21"));
        assert!(nodes_from_claims(&p, &claims, &[k0, k21]).is_none());
    }
}
