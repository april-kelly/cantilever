//! DBC export.
//!
//! Writes a Vector-style DBC that preserves every exported annotation.
//! Information DBC has no native slot for travels in comments (byte notes)
//! and custom attributes (tags, confidence).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use cantilever_core::Capture;
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::Name;
use cantilever_core::project::{
    ByteOrder, Confidence, ExportScope, FLOAT_LENGTHS_TEXT, MAX_IDENTIFIER_LEN, MessageAnnotation, Multiplex, Project,
    Protocol, SignalAnnotation, is_valid_identifier, sanitize_identifier, unique_name,
};
use cantilever_core::signal;

use crate::encoding;

/// Message-level tag list (comma separated).
pub const ATTR_MSG_TAGS: &str = "CantileverTags";
/// Signal-level tag list. DBC attribute names are global, so signals get their own.
pub const ATTR_SIG_TAGS: &str = "CantileverSigTags";
pub const ATTR_MSG_CONFIDENCE: &str = "CantileverConfidence";
pub const ATTR_SIG_CONFIDENCE: &str = "CantileverSigConfidence";
pub const ATTR_CYCLE_TIME: &str = "GenMsgCycleTime";
pub const ATTR_FRAME_FORMAT: &str = "VFrameFormat";
pub const ATTR_BUS_TYPE: &str = "BusType";
pub const ATTR_PROTOCOL_TYPE: &str = "ProtocolType";
pub const ATTR_SPN: &str = "SPN";
pub const ATTR_STATION_ADDRESS: &str = "NmStationAddress";
/// Placeholder node name used by DBC for "nobody".
pub const NO_NODE: &str = "Vector__XXX";

/// The widths of the floats a DBC file can declare: IEEE 754 single and
/// double precision (`SIG_VALTYPE_` 1 and 2).
pub const DBC_FLOAT_LENGTHS: [u16; 2] = [32, 64];

/// Values of the `VFrameFormat` enum, by index (Vector convention).
pub const FRAME_FORMATS: [&str; 16] = [
    "StandardCAN",
    "ExtendedCAN",
    "reserved",
    "J1939PG",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "StandardCAN_FD",
    "ExtendedCAN_FD",
];
const FF_EXTENDED: usize = 1;
const FF_J1939: usize = 3;
const FF_STANDARD_FD: usize = 14;
const FF_EXTENDED_FD: usize = 15;

/// J1939 NAME fields as node attributes: (attribute, maximum, accessor).
/// A NAME field as a node attribute: attribute name, largest value, accessor.
pub(crate) type NameAttr = (&'static str, u32, fn(&Name) -> u32);

pub(crate) const NAME_ATTRS: [NameAttr; 9] = [
    ("NmJ1939AAC", 1, |n| n.arbitrary_address_capable() as u32),
    ("NmJ1939IndustryGroup", 7, Name::industry_group),
    ("NmJ1939System", 127, Name::vehicle_system),
    ("NmJ1939SystemInstance", 15, Name::vehicle_system_instance),
    ("NmJ1939Function", 255, Name::function),
    ("NmJ1939FunctionInstance", 31, Name::function_instance),
    ("NmJ1939ECUInstance", 7, Name::ecu_instance),
    ("NmJ1939ManufacturerCode", 2047, Name::manufacturer_code),
    ("NmJ1939IdentityNumber", 2_097_151, Name::identity_number),
];

/// What the loaded captures say about a message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// Longest payload seen, in bytes.
    pub len: u8,
    /// Mean period rounded to milliseconds.
    pub cycle_time_ms: Option<u32>,
}

/// Gather [`Observed`] facts from captures (earlier captures win for the cycle time).
pub fn observe(captures: &[&Capture]) -> BTreeMap<MessageKey, Observed> {
    let mut out: BTreeMap<MessageKey, Observed> = BTreeMap::new();
    for cap in captures {
        for &key in cap.keys() {
            let Some(stats) = cap.stats(key) else { continue };
            let entry = out.entry(key).or_default();
            entry.len = entry.len.max(stats.max_len);
            if entry.cycle_time_ms.is_none() && stats.count >= 2 {
                let ms = (stats.period_mean_us / 1000.0).round();
                if (1.0..=65_535.0).contains(&ms) {
                    entry.cycle_time_ms = Some(ms as u32);
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Blocks the export.
    Error,
    /// Shown to the user, who may accept it.
    Warning,
}

/// A validation finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub key: Option<MessageKey>,
    /// Signal name as it appears in the project.
    pub signal: Option<String>,
    pub message: String,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.severity {
            Severity::Error => "error: ",
            Severity::Warning => "warning: ",
        })?;
        if let Some(k) = self.key {
            write!(f, "0x{}", k.id_hex())?;
            if let Some(s) = &self.signal {
                write!(f, " {s}")?;
            }
            f.write_str(": ")?;
        }
        f.write_str(&self.message)
    }
}

/// An identifier that had to be changed to be valid and unique.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    pub key: Option<MessageKey>,
    /// `"message"`, `"signal"` or `"node"`.
    pub what: &'static str,
    pub from: String,
    pub to: String,
}

/// Everything worth telling the user about an export.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub messages: usize,
    pub signals: usize,
    /// Unannotated messages written as empty stubs.
    pub stubs: usize,
    pub skipped_guess_messages: usize,
    pub skipped_guess_signals: usize,
    /// Signals left out because they are marked as not exported.
    pub skipped_alternative_signals: usize,
    pub renames: Vec<Rename>,
    pub issues: Vec<Issue>,
    /// Encoding of the written file.
    pub encoding: &'static str,
}

impl ExportReport {
    pub fn errors(&self) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(|i| i.severity == Severity::Error)
    }

    pub fn warnings(&self) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(|i| i.severity == Severity::Warning)
    }

    pub fn has_errors(&self) -> bool {
        self.errors().next().is_some()
    }

    /// One-line outcome for status bars and the CLI.
    pub fn summary(&self) -> String {
        let mut s = format!("{} messages, {} signals", self.messages, self.signals);
        if self.stubs > 0 {
            let _ = write!(s, " ({} stubs)", self.stubs);
        }
        let skipped = self.skipped_guess_messages + self.skipped_guess_signals;
        if skipped > 0 {
            let _ = write!(
                s,
                "; skipped {} guess-confidence items ({} messages, {} signals)",
                skipped, self.skipped_guess_messages, self.skipped_guess_signals
            );
        }
        if self.skipped_alternative_signals > 0 {
            let _ = write!(s, "; {} signals not marked for export", self.skipped_alternative_signals);
        }
        if !self.renames.is_empty() {
            let _ = write!(s, "; {} identifiers adjusted", self.renames.len());
        }
        let (e, w) = (self.errors().count(), self.warnings().count());
        if e > 0 {
            let _ = write!(s, "; {e} errors");
        }
        if w > 0 {
            let _ = write!(s, "; {w} warnings");
        }
        s
    }
}

pub struct ExportInput<'a> {
    pub project: &'a Project,
    pub observed: &'a BTreeMap<MessageKey, Observed>,
    /// Keys matching the filter, for [`ExportScope::Filter`].
    pub filter_matches: Option<&'a BTreeSet<MessageKey>>,
}

/// A successful export.
#[derive(Clone, Debug, PartialEq)]
pub struct Exported {
    pub text: String,
    /// `text` in the chosen encoding; this is what goes to disk.
    pub bytes: Vec<u8>,
    pub report: ExportReport,
}

/// Name given to a message without one.
pub fn auto_name(pattern: &str, key: MessageKey) -> String {
    let pattern = if pattern.contains("{id}") { pattern } else { "MSG_{id}" };
    sanitize_identifier(&pattern.replace("{id}", &key.id_hex()))
}

/// The identifier as written in `BO_` lines (bit 31 marks extended IDs).
pub fn dbc_id(key: MessageKey) -> u32 {
    if key.extended { key.id | 0x8000_0000 } else { key.id }
}

fn num(v: f64) -> String {
    if !v.is_finite() || v == 0.0 { "0".to_string() } else { format!("{v}") }
}

/// Escape text for a DBC string literal.
fn esc(text: &str) -> String {
    let mut out = text.replace('\r', "").replace('"', "\\\"");
    // A trailing backslash would swallow the closing quote.
    if out.ends_with('\\') {
        out.push(' ');
    }
    out
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Smallest valid CAN FD payload length that holds `bytes`.
fn fd_len(bytes: usize) -> u8 {
    [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24, 32, 48, 64].into_iter().find(|&l| l >= bytes).unwrap_or(64) as u8
}

struct OutSignal<'a> {
    sig: &'a SignalAnnotation,
    name: String,
    start: u16,
    receivers: Vec<String>,
}

struct OutMessage<'a> {
    key: MessageKey,
    name: String,
    dlc: u8,
    transmitter: Option<String>,
    ann: Option<&'a MessageAnnotation>,
    signals: Vec<OutSignal<'a>>,
    cycle: Option<u32>,
}

/// Maps project node names to the (valid, unique) names used in the file.
struct Nodes {
    order: Vec<String>,
    by_original: BTreeMap<String, String>,
}

impl Nodes {
    fn resolve(&mut self, original: &str, renames: &mut Vec<Rename>) -> String {
        if let Some(n) = self.by_original.get(original) {
            return n.clone();
        }
        let clean = if is_valid_identifier(original) { original.to_string() } else { sanitize_identifier(original) };
        let name = unique_name(&clean, |c| c == NO_NODE || self.order.iter().any(|n| n == c));
        if name != original {
            renames.push(Rename { key: None, what: "node", from: original.to_string(), to: name.clone() });
        }
        self.order.push(name.clone());
        self.by_original.insert(original.to_string(), name.clone());
        name
    }
}

/// Export a project to DBC.
///
/// Returns `Err` with the report when validation finds errors; warnings are
/// carried in the report of a successful export.
pub fn export(input: &ExportInput) -> Result<Exported, Box<ExportReport>> {
    let p = input.project;
    let settings = &p.dbc_settings;
    let mut report = ExportReport::default();
    let issue = |report: &mut ExportReport, severity, key, signal: Option<&str>, message: String| {
        report.issues.push(Issue { severity, key, signal: signal.map(str::to_string), message });
    };

    // Which messages take part.
    let has_tag =
        |m: &MessageAnnotation, tag: &str| m.tags.contains(tag) || m.signals.iter().any(|s| s.tags.contains(tag));
    let mut keys: BTreeSet<MessageKey> = BTreeSet::new();
    match &settings.scope {
        ExportScope::Annotated => keys.extend(p.messages.keys().copied()),
        ExportScope::Tagged(tag) => {
            keys.extend(p.messages.iter().filter(|(_, m)| has_tag(m, tag)).map(|(k, _)| *k));
        }
        ExportScope::Filter(expr) => match input.filter_matches {
            Some(matches) => keys.extend(matches.iter().filter(|k| p.messages.contains_key(k)).copied()),
            None => issue(
                &mut report,
                Severity::Error,
                None,
                None,
                format!("the filter `{expr}` selecting messages for export was not evaluated"),
            ),
        },
    }
    if settings.include_stubs {
        for key in input.observed.keys() {
            let allowed = match &settings.scope {
                ExportScope::Annotated => true,
                ExportScope::Tagged(_) => false,
                ExportScope::Filter(_) => input.filter_matches.is_some_and(|m| m.contains(key)),
            };
            if allowed && !p.messages.contains_key(key) {
                keys.insert(*key);
            }
        }
    }

    let mut nodes = Nodes { order: Vec::new(), by_original: BTreeMap::new() };
    for n in &p.nodes {
        nodes.resolve(&n.name, &mut report.renames);
    }

    let mut used_names: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<OutMessage> = Vec::new();
    for key in keys {
        let ann = p.messages.get(&key);
        if ann.is_some_and(|m| m.confidence == Confidence::Guess) && !settings.include_guesses {
            report.skipped_guess_messages += 1;
            continue;
        }
        if ann.is_none() {
            report.stubs += 1;
        }
        let wanted = ann.and_then(|m| m.name.clone());
        let base = match &wanted {
            Some(n) if is_valid_identifier(n) => n.clone(),
            Some(n) => sanitize_identifier(n),
            None => auto_name(&settings.name_pattern, key),
        };
        let name = unique_name(&base, |c| used_names.contains(c));
        if let Some(w) = &wanted
            && *w != name
        {
            report.renames.push(Rename { key: Some(key), what: "message", from: w.clone(), to: name.clone() });
        }
        if name.len() > MAX_IDENTIFIER_LEN {
            issue(
                &mut report,
                Severity::Warning,
                Some(key),
                None,
                format!("name `{name}` is longer than {MAX_IDENTIFIER_LEN} characters; some tools truncate it"),
            );
        }
        used_names.insert(name.clone());

        // Signals that take part.
        let mut chosen: Vec<&SignalAnnotation> = Vec::new();
        for sig in ann.into_iter().flat_map(|m| &m.signals) {
            if !sig.export {
                report.skipped_alternative_signals += 1;
            } else if sig.confidence == Confidence::Guess && !settings.include_guesses {
                report.skipped_guess_signals += 1;
            } else {
                chosen.push(sig);
            }
        }

        let observed = input.observed.get(&key);
        let needed = chosen
            .iter()
            .filter_map(|s| signal::required_bytes(s.start_bit, s.length, s.byte_order))
            .max()
            .unwrap_or(0);
        let dlc = match (observed.map(|o| o.len).filter(|&l| l > 0), ann.and_then(|m| m.dlc)) {
            (Some(len), _) => len,
            (None, Some(len)) => len,
            (None, None) if key.fd => fd_len(needed.max(8)),
            (None, None) => needed.clamp(8, 64) as u8,
        };

        let mut signals: Vec<OutSignal> = Vec::new();
        let mut sig_names: BTreeSet<String> = BTreeSet::new();
        for sig in &chosen {
            let sname = Some(sig.name.as_str());
            let base = if is_valid_identifier(&sig.name) { sig.name.clone() } else { sanitize_identifier(&sig.name) };
            let out_name = unique_name(&base, |c| sig_names.contains(c));
            if out_name != sig.name {
                report.renames.push(Rename {
                    key: Some(key),
                    what: "signal",
                    from: sig.name.clone(),
                    to: out_name.clone(),
                });
            }
            sig_names.insert(out_name.clone());
            if out_name.len() > MAX_IDENTIFIER_LEN {
                issue(
                    &mut report,
                    Severity::Warning,
                    Some(key),
                    sname,
                    format!("name `{out_name}` is longer than {MAX_IDENTIFIER_LEN} characters; some tools truncate it"),
                );
            }
            if sig.length == 0 || sig.length > 64 {
                issue(
                    &mut report,
                    Severity::Error,
                    Some(key),
                    sname,
                    format!("length {} is outside 1..=64 bits", sig.length),
                );
                continue;
            }
            if !sig.has_valid_width() {
                issue(
                    &mut report,
                    Severity::Error,
                    Some(key),
                    sname,
                    format!("a float signal is {FLOAT_LENGTHS_TEXT} bits long, not {}", sig.length),
                );
                continue;
            }
            // SIG_VALTYPE_ knows single and double precision and nothing else, and
            // as an integer the signal would mean something it does not.
            if sig.float && !DBC_FLOAT_LENGTHS.contains(&sig.length) {
                issue(
                    &mut report,
                    Severity::Warning,
                    Some(key),
                    sname,
                    format!("DBC files have floats of 32 and 64 bits only; this {}-bit float is left out", sig.length),
                );
                continue;
            }
            if sig.float && !sig.value_table.is_empty() {
                issue(
                    &mut report,
                    Severity::Warning,
                    Some(key),
                    sname,
                    "a value table names integers; other tools may ignore it on a float signal".into(),
                );
            }
            let Some(start) = signal::dbc_start_bit(sig.start_bit, sig.length, sig.byte_order) else {
                issue(
                    &mut report,
                    Severity::Error,
                    Some(key),
                    sname,
                    "Motorola signal is longer than the bytes before its last bit allow".into(),
                );
                continue;
            };
            let bytes = signal::required_bytes(sig.start_bit, sig.length, sig.byte_order).unwrap_or(usize::MAX);
            if bytes > dlc as usize {
                issue(
                    &mut report,
                    Severity::Error,
                    Some(key),
                    sname,
                    format!("needs {bytes} bytes but the message is {dlc} bytes long"),
                );
            }
            if !sig.factor.is_finite() || !sig.offset.is_finite() {
                issue(
                    &mut report,
                    Severity::Error,
                    Some(key),
                    sname,
                    "factor and offset must be finite numbers".into(),
                );
            } else if sig.factor == 0.0 {
                issue(
                    &mut report,
                    Severity::Warning,
                    Some(key),
                    sname,
                    "factor is 0, every value decodes to the offset".into(),
                );
            }
            match (sig.min, sig.max) {
                (Some(lo), Some(hi)) if lo > hi => {
                    issue(
                        &mut report,
                        Severity::Warning,
                        Some(key),
                        sname,
                        format!("minimum {lo} is above maximum {hi}"),
                    );
                }
                (Some(_), None) | (None, Some(_)) => {
                    issue(
                        &mut report,
                        Severity::Warning,
                        Some(key),
                        sname,
                        "only one of minimum/maximum is set; the other is written as 0".into(),
                    );
                }
                _ => {}
            }
            let receivers = sig.receivers.iter().map(|r| nodes.resolve(r, &mut report.renames)).collect();
            signals.push(OutSignal { sig, name: out_name, start, receivers });
        }

        let exported: Vec<SignalAnnotation> = signals.iter().map(|s| s.sig.clone()).collect();
        for (a, b) in signal::overlapping_pairs(&exported) {
            issue(
                &mut report,
                Severity::Error,
                Some(key),
                Some(&exported[a].name),
                format!(
                    "overlaps `{}`; mark one of them as not exported or put them on different multiplexer values",
                    exported[b].name
                ),
            );
        }
        let multiplexors = exported.iter().filter(|s| s.multiplex == Some(Multiplex::Multiplexor)).count();
        let multiplexed = exported.iter().any(|s| matches!(s.multiplex, Some(Multiplex::Multiplexed(_))));
        if multiplexors > 1 {
            issue(&mut report, Severity::Error, Some(key), None, "more than one multiplexor signal".into());
        } else if multiplexed && multiplexors == 0 {
            issue(
                &mut report,
                Severity::Error,
                Some(key),
                None,
                "multiplexed signals but no multiplexor signal".into(),
            );
        }

        let transmitter = ann.and_then(|m| m.transmitter.as_deref()).map(|t| nodes.resolve(t, &mut report.renames));
        let cycle = settings
            .emit_cycle_time
            .then(|| observed.and_then(|o| o.cycle_time_ms).or(ann.and_then(|m| m.cycle_time_ms)))
            .flatten();
        report.signals += signals.len();
        out.push(OutMessage { key, name, dlc, transmitter, ann, signals, cycle });
    }
    report.messages = out.len();

    if report.has_errors() {
        return Err(Box::new(report));
    }

    let j1939 = p.protocol == Protocol::J1939;
    let text = render(p, &nodes, &out, j1939);
    let (bytes, used, lost) = encoding::encode(&text, settings.encoding);
    report.encoding = used;
    if lost > 0 {
        issue(
            &mut report,
            Severity::Warning,
            None,
            None,
            format!("{lost} characters cannot be written in Windows-1252 and were replaced with `?`"),
        );
    }
    Ok(Exported { text, bytes, report })
}

fn frame_format(key: MessageKey, j1939: bool) -> usize {
    match (key.fd, key.extended) {
        (true, true) => FF_EXTENDED_FD,
        (true, false) => FF_STANDARD_FD,
        (false, true) if j1939 => FF_J1939,
        (false, true) => FF_EXTENDED,
        (false, false) => 0,
    }
}

fn message_comment(m: &MessageAnnotation) -> String {
    let mut text = m.description.clone().unwrap_or_default();
    for (span, note) in &m.byte_notes {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let _ = write!(text, "[{}] {}", span.describe(), one_line(note));
    }
    text
}

fn render(p: &Project, nodes: &Nodes, messages: &[OutMessage], j1939: bool) -> String {
    let mut o = String::new();
    o.push_str("VERSION \"\"\n\n\nNS_ : \n");
    for sym in [
        "NS_DESC_",
        "CM_",
        "BA_DEF_",
        "BA_",
        "VAL_",
        "CAT_DEF_",
        "CAT_",
        "FILTER",
        "BA_DEF_DEF_",
        "EV_DATA_",
        "ENVVAR_DATA_",
        "SGTYPE_",
        "SGTYPE_VAL_",
        "BA_DEF_SGTYPE_",
        "BA_SGTYPE_",
        "SIG_TYPE_REF_",
        "VAL_TABLE_",
        "SIG_GROUP_",
        "SIG_VALTYPE_",
        "SIGTYPE_VALTYPE_",
        "BO_TX_BU_",
        "BA_DEF_REL_",
        "BA_REL_",
        "BA_DEF_DEF_REL_",
        "BU_SG_REL_",
        "BU_EV_REL_",
        "BU_BO_REL_",
        "SG_MUL_VAL_",
    ] {
        let _ = writeln!(o, "\t{sym}");
    }
    o.push_str("\nBS_:\n\nBU_:");
    for n in &nodes.order {
        let _ = write!(o, " {n}");
    }
    o.push_str("\n\n");

    for m in messages {
        let _ = writeln!(
            o,
            "\nBO_ {} {}: {} {}",
            dbc_id(m.key),
            m.name,
            m.dlc,
            m.transmitter.as_deref().unwrap_or(NO_NODE)
        );
        for s in &m.signals {
            let mux = match s.sig.multiplex {
                Some(mx) => format!(" {mx}"),
                None => String::new(),
            };
            let receivers = if s.receivers.is_empty() { NO_NODE.to_string() } else { s.receivers.join(",") };
            let _ = writeln!(
                o,
                " SG_ {}{} : {}|{}@{}{} ({},{}) [{}|{}] \"{}\" {}",
                s.name,
                mux,
                s.start,
                s.sig.length,
                if s.sig.byte_order == ByteOrder::Intel { 1 } else { 0 },
                // Floats are written as signed, as CANdb++ does.
                if s.sig.signed || s.sig.float { '-' } else { '+' },
                num(s.sig.factor),
                num(s.sig.offset),
                num(s.sig.min.unwrap_or(0.0)),
                num(s.sig.max.unwrap_or(0.0)),
                esc(&one_line(s.sig.unit.as_deref().unwrap_or(""))),
                receivers
            );
        }
    }
    o.push('\n');

    // Comments.
    for n in &p.nodes {
        if let (Some(d), Some(name)) = (&n.description, nodes.by_original.get(&n.name))
            && !d.is_empty()
        {
            let _ = writeln!(o, "CM_ BU_ {} \"{}\";", name, esc(d));
        }
    }
    for m in messages {
        if let Some(ann) = m.ann {
            let comment = message_comment(ann);
            if !comment.is_empty() {
                let _ = writeln!(o, "CM_ BO_ {} \"{}\";", dbc_id(m.key), esc(&comment));
            }
        }
        for s in &m.signals {
            if let Some(d) = s.sig.description.as_deref().filter(|d| !d.is_empty()) {
                let _ = writeln!(o, "CM_ SG_ {} {} \"{}\";", dbc_id(m.key), s.name, esc(d));
            }
        }
    }

    // Attribute definitions (only those that are used).
    let any_fd = messages.iter().any(|m| m.key.fd);
    let need_format = messages.iter().any(|m| frame_format(m.key, j1939) != 0);
    let need_cycle = messages.iter().any(|m| m.cycle.is_some());
    let need_msg_tags = messages.iter().any(|m| m.ann.is_some_and(|a| !a.tags.is_empty()));
    let need_sig_tags = messages.iter().any(|m| m.signals.iter().any(|s| !s.sig.tags.is_empty()));
    let need_msg_conf = messages.iter().any(|m| m.ann.is_some_and(|a| a.confidence != Confidence::Unknown));
    let need_sig_conf = messages.iter().any(|m| m.signals.iter().any(|s| s.sig.confidence != Confidence::Unknown));
    let need_spn = messages.iter().any(|m| m.signals.iter().any(|s| s.sig.spn.is_some()));
    let need_addr = p.nodes.iter().any(|n| n.address.is_some());
    let need_name = p.nodes.iter().any(|n| n.j1939_name.is_some());
    let conf_enum = Confidence::ALL.map(|c| format!("\"{}\"", c.name())).join(",");
    let format_enum = FRAME_FORMATS.map(|f| format!("\"{f}\"")).join(",");

    let _ = writeln!(o, "BA_DEF_  \"{ATTR_BUS_TYPE}\" STRING ;");
    if j1939 {
        let _ = writeln!(o, "BA_DEF_  \"{ATTR_PROTOCOL_TYPE}\" STRING ;");
    }
    if need_addr {
        let _ = writeln!(o, "BA_DEF_ BU_  \"{ATTR_STATION_ADDRESS}\" INT 0 255;");
    }
    if need_name {
        for (attr, max, _) in NAME_ATTRS {
            let _ = writeln!(o, "BA_DEF_ BU_  \"{attr}\" INT 0 {max};");
        }
    }
    if need_format {
        let _ = writeln!(o, "BA_DEF_ BO_  \"{ATTR_FRAME_FORMAT}\" ENUM  {format_enum};");
    }
    if need_cycle {
        let _ = writeln!(o, "BA_DEF_ BO_  \"{ATTR_CYCLE_TIME}\" INT 0 65535;");
    }
    if need_msg_tags {
        let _ = writeln!(o, "BA_DEF_ BO_  \"{ATTR_MSG_TAGS}\" STRING ;");
    }
    if need_msg_conf {
        let _ = writeln!(o, "BA_DEF_ BO_  \"{ATTR_MSG_CONFIDENCE}\" ENUM  {conf_enum};");
    }
    if need_sig_tags {
        let _ = writeln!(o, "BA_DEF_ SG_  \"{ATTR_SIG_TAGS}\" STRING ;");
    }
    if need_sig_conf {
        let _ = writeln!(o, "BA_DEF_ SG_  \"{ATTR_SIG_CONFIDENCE}\" ENUM  {conf_enum};");
    }
    if need_spn {
        let _ = writeln!(o, "BA_DEF_ SG_  \"{ATTR_SPN}\" INT 0 524287;");
    }

    // Defaults.
    let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_BUS_TYPE}\" \"CAN\";");
    if j1939 {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_PROTOCOL_TYPE}\" \"\";");
    }
    if need_addr {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_STATION_ADDRESS}\" 254;");
    }
    if need_name {
        for (attr, _, _) in NAME_ATTRS {
            let _ = writeln!(o, "BA_DEF_DEF_  \"{attr}\" 0;");
        }
    }
    if need_format {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_FRAME_FORMAT}\" \"StandardCAN\";");
    }
    if need_cycle {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_CYCLE_TIME}\" 0;");
    }
    if need_msg_tags {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_MSG_TAGS}\" \"\";");
    }
    if need_msg_conf {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_MSG_CONFIDENCE}\" \"Unknown\";");
    }
    if need_sig_tags {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_SIG_TAGS}\" \"\";");
    }
    if need_sig_conf {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_SIG_CONFIDENCE}\" \"Unknown\";");
    }
    if need_spn {
        let _ = writeln!(o, "BA_DEF_DEF_  \"{ATTR_SPN}\" 0;");
    }

    // Values: network, nodes, messages, signals.
    let _ = writeln!(o, "BA_ \"{ATTR_BUS_TYPE}\" \"{}\";", if any_fd { "CAN FD" } else { "CAN" });
    if j1939 {
        let _ = writeln!(o, "BA_ \"{ATTR_PROTOCOL_TYPE}\" \"J1939\";");
    }
    for n in &p.nodes {
        let Some(name) = nodes.by_original.get(&n.name) else { continue };
        if let Some(addr) = n.address {
            let _ = writeln!(o, "BA_ \"{ATTR_STATION_ADDRESS}\" BU_ {name} {addr};");
        }
        if let Some(raw) = n.j1939_name {
            let nm = Name(raw);
            for (attr, _, get) in NAME_ATTRS {
                let _ = writeln!(o, "BA_ \"{attr}\" BU_ {name} {};", get(&nm));
            }
        }
    }
    for m in messages {
        let id = dbc_id(m.key);
        let ff = frame_format(m.key, j1939);
        if ff != 0 {
            let _ = writeln!(o, "BA_ \"{ATTR_FRAME_FORMAT}\" BO_ {id} {ff};");
        }
        if let Some(c) = m.cycle {
            let _ = writeln!(o, "BA_ \"{ATTR_CYCLE_TIME}\" BO_ {id} {c};");
        }
        if let Some(a) = m.ann {
            if !a.tags.is_empty() {
                let tags: Vec<&str> = a.tags.iter().map(String::as_str).collect();
                let _ = writeln!(o, "BA_ \"{ATTR_MSG_TAGS}\" BO_ {id} \"{}\";", esc(&tags.join(",")));
            }
            if a.confidence != Confidence::Unknown {
                let _ = writeln!(o, "BA_ \"{ATTR_MSG_CONFIDENCE}\" BO_ {id} {};", a.confidence.index());
            }
        }
    }
    for m in messages {
        let id = dbc_id(m.key);
        for s in &m.signals {
            if !s.sig.tags.is_empty() {
                let tags: Vec<&str> = s.sig.tags.iter().map(String::as_str).collect();
                let _ = writeln!(o, "BA_ \"{ATTR_SIG_TAGS}\" SG_ {id} {} \"{}\";", s.name, esc(&tags.join(",")));
            }
            if s.sig.confidence != Confidence::Unknown {
                let _ = writeln!(o, "BA_ \"{ATTR_SIG_CONFIDENCE}\" SG_ {id} {} {};", s.name, s.sig.confidence.index());
            }
            if let Some(spn) = s.sig.spn {
                let _ = writeln!(o, "BA_ \"{ATTR_SPN}\" SG_ {id} {} {spn};", s.name);
            }
        }
    }

    // Value tables, highest value first as is conventional.
    for m in messages {
        for s in &m.signals {
            if s.sig.value_table.is_empty() {
                continue;
            }
            let _ = write!(o, "VAL_ {} {}", dbc_id(m.key), s.name);
            for (v, label) in s.sig.value_table.iter().rev() {
                let _ = write!(o, " {v} \"{}\"", esc(&one_line(label)));
            }
            o.push_str(" ;\n");
        }
    }

    // Floating-point signals: 1 = IEEE single, 2 = IEEE double.
    for m in messages {
        for s in m.signals.iter().filter(|s| s.sig.float) {
            let _ =
                writeln!(o, "SIG_VALTYPE_ {} {} : {};", dbc_id(m.key), s.name, if s.sig.length == 64 { 2 } else { 1 });
        }
    }
    o
}
