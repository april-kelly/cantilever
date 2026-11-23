//! DBC import: turn a DBC file into annotations that can be merged into a
//! project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use can_dbc::{
    AttributeDefinition, AttributeValue, AttributeValueType, Comment, Dbc, MessageId, MultiplexIndicator, NumericValue,
    SignalExtendedValueType, ValueDescription,
};
use cantilever_core::frame::MessageKey;
use cantilever_core::project::{
    BitSpan, ByteOrder, Confidence, MessageAnnotation, Multiplex, NodeDef, Protocol, SignalAnnotation,
};
use cantilever_core::signal;

use crate::encoding;
use crate::export::{
    ATTR_CYCLE_TIME, ATTR_FRAME_FORMAT, ATTR_MSG_CONFIDENCE, ATTR_MSG_TAGS, ATTR_PROTOCOL_TYPE, ATTR_SIG_CONFIDENCE,
    ATTR_SIG_TAGS, ATTR_SPN, ATTR_STATION_ADDRESS, FRAME_FORMATS, NAME_ATTRS, NO_NODE, auto_name,
};

#[derive(Clone, Debug)]
pub struct ImportOptions {
    /// Messages whose name matches this pattern for their own ID are
    /// treated as unnamed (they were auto-named on export).
    pub name_pattern: String,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self { name_pattern: "MSG_{id}".to_string() }
    }
}

/// The annotations found in a DBC file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imported {
    pub messages: BTreeMap<MessageKey, MessageAnnotation>,
    pub nodes: Vec<NodeDef>,
    /// Set when the file declares itself as J1939.
    pub protocol: Option<Protocol>,
    /// Things that were skipped or approximated.
    pub warnings: Vec<String>,
    /// Text encoding the file was read with.
    pub encoding: &'static str,
}

impl Imported {
    /// Every tag used by the imported annotations.
    pub fn tags(&self) -> BTreeSet<String> {
        self.messages
            .values()
            .flat_map(|m| m.tags.iter().chain(m.signals.iter().flat_map(|s| s.tags.iter())))
            .cloned()
            .collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("not a valid DBC file: {0}")]
    Parse(String),
}

fn unescape(s: &str) -> String {
    s.replace("\\\"", "\"")
}

fn num(v: &NumericValue) -> f64 {
    match *v {
        NumericValue::Uint(u) => u as f64,
        NumericValue::Int(i) => i as f64,
        NumericValue::Double(d) => d,
    }
}

fn attr_int(v: &AttributeValue) -> Option<i64> {
    match v {
        AttributeValue::Uint(u) => i64::try_from(*u).ok(),
        AttributeValue::Int(i) => Some(*i),
        AttributeValue::Double(d) => Some(*d as i64),
        AttributeValue::String(s) => s.trim().parse().ok(),
    }
}

/// Resolve an enum attribute value (index or literal) to its label.
fn attr_enum(v: &AttributeValue, labels: &[String]) -> Option<String> {
    match v {
        AttributeValue::String(s) => Some(s.clone()),
        other => attr_int(other).and_then(|i| usize::try_from(i).ok()).and_then(|i| labels.get(i).cloned()),
    }
}

fn split_tags(v: &AttributeValue) -> BTreeSet<String> {
    match v {
        AttributeValue::String(s) => {
            unescape(s).split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect()
        }
        _ => BTreeSet::new(),
    }
}

fn confidence_from(label: &str) -> Confidence {
    Confidence::ALL.into_iter().find(|c| c.name().eq_ignore_ascii_case(label)).unwrap_or_default()
}

/// Split a message comment into the free-text description and the
/// trailing `[byte 3] …` note lines written by the exporter.
fn split_comment(comment: &str) -> (Option<String>, BTreeMap<BitSpan, String>) {
    let mut lines: Vec<&str> = comment.lines().collect();
    let mut notes = BTreeMap::new();
    while let Some(last) = lines.last() {
        let parsed = last
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("] "))
            .and_then(|(span, text)| BitSpan::parse_description(span).map(|s| (s, text.to_string())));
        match parsed {
            Some((span, text)) => {
                notes.insert(span, text);
                lines.pop();
            }
            None => break,
        }
    }
    let description = lines.join("\n");
    ((!description.is_empty()).then_some(description), notes)
}

/// Parse DBC text.
pub fn import_str(text: &str, opts: &ImportOptions) -> Result<Imported, ImportError> {
    let mut owned;
    let text = if text.ends_with('\n') {
        text
    } else {
        owned = text.to_string();
        owned.push('\n');
        owned.as_str()
    };
    let dbc = Dbc::try_from(text).map_err(|e| {
        let msg = e.to_string();
        // Parser errors can quote the whole file; keep the message readable.
        ImportError::Parse(msg.lines().take(6).collect::<Vec<_>>().join("\n"))
    })?;
    Ok(convert(&dbc, opts))
}

/// Parse DBC bytes in UTF-8 or Windows-1252.
pub fn import_bytes(bytes: &[u8], opts: &ImportOptions) -> Result<Imported, ImportError> {
    let (text, used) = encoding::decode_auto(bytes);
    let mut imported = import_str(&text, opts)?;
    imported.encoding = used;
    Ok(imported)
}

pub fn import_file(path: &Path, opts: &ImportOptions) -> Result<Imported, ImportError> {
    let bytes = std::fs::read(path).map_err(|source| ImportError::Io { path: path.to_path_buf(), source })?;
    import_bytes(&bytes, opts)
}

fn convert(dbc: &Dbc, opts: &ImportOptions) -> Imported {
    let mut out = Imported { encoding: "utf-8", ..Default::default() };

    // Enum labels of the attributes we interpret.
    let mut enums: BTreeMap<&str, &[String]> = BTreeMap::new();
    for def in &dbc.attribute_definitions {
        let (name, ty) = match def {
            AttributeDefinition::Message(n, t)
            | AttributeDefinition::Node(n, t)
            | AttributeDefinition::Signal(n, t)
            | AttributeDefinition::EnvironmentVariable(n, t)
            | AttributeDefinition::Plain(n, t) => (n, t),
        };
        if let AttributeValueType::Enum(labels) = ty {
            enums.insert(name.as_str(), labels.as_slice());
        }
    }
    let default_formats: Vec<String> = FRAME_FORMATS.iter().map(|s| s.to_string()).collect();
    let default_conf: Vec<String> = Confidence::ALL.iter().map(|c| c.name().to_string()).collect();
    let labels = |attr: &str, fallback: &'_ [String]| -> Vec<String> {
        enums.get(attr).map(|l| l.to_vec()).unwrap_or_else(|| fallback.to_vec())
    };
    let format_labels = labels(ATTR_FRAME_FORMAT, &default_formats);
    let msg_conf_labels = labels(ATTR_MSG_CONFIDENCE, &default_conf);
    let sig_conf_labels = labels(ATTR_SIG_CONFIDENCE, &default_conf);

    // Frame format decides the FD flag, which is part of the message key.
    let default_format = dbc
        .attribute_defaults
        .iter()
        .find(|d| d.name == ATTR_FRAME_FORMAT)
        .and_then(|d| attr_enum(&d.value, &format_labels))
        .unwrap_or_default();
    let mut formats: BTreeMap<u32, String> = BTreeMap::new();
    for a in dbc.attribute_values_message.iter().filter(|a| a.name == ATTR_FRAME_FORMAT) {
        if let Some(label) = attr_enum(&a.value, &format_labels) {
            formats.insert(a.message_id.raw(), label);
        }
    }
    let mut j1939 = dbc.attribute_values_database.iter().any(|a| {
        a.name == ATTR_PROTOCOL_TYPE && matches!(&a.value, AttributeValue::String(s) if s.eq_ignore_ascii_case("J1939"))
    });

    let mut key_of: BTreeMap<u32, MessageKey> = BTreeMap::new();
    for m in &dbc.messages {
        if m.name == "VECTOR__INDEPENDENT_SIG_MSG" {
            continue;
        }
        let format = formats.get(&m.id.raw()).unwrap_or(&default_format);
        let fd = format.ends_with("_FD");
        j1939 |= format == "J1939PG";
        let key = match m.id {
            MessageId::Standard(id) if id as u32 <= cantilever_core::frame::SFF_MASK => MessageKey::standard(id as u32),
            MessageId::Standard(id) => {
                out.warnings
                    .push(format!("message `{}`: identifier 0x{id:X} is not a valid 11-bit ID; skipped", m.name));
                continue;
            }
            MessageId::Extended(id) => MessageKey::extended(id & cantilever_core::frame::EFF_MASK),
        }
        .with_fd(fd);
        if out.messages.contains_key(&key) {
            out.warnings.push(format!("message `{}`: duplicate identifier 0x{}; skipped", m.name, key.id_hex()));
            continue;
        }
        key_of.insert(m.id.raw(), key);

        let mut ann = MessageAnnotation {
            name: (m.name != auto_name(&opts.name_pattern, key)).then(|| m.name.clone()),
            dlc: Some(m.size.min(64) as u8),
            transmitter: m.transmitter.clone().filter(|t| t != NO_NODE),
            ..Default::default()
        };
        for s in &m.signals {
            let order = match s.byte_order {
                can_dbc::ByteOrder::LittleEndian => ByteOrder::Intel,
                can_dbc::ByteOrder::BigEndian => ByteOrder::Motorola,
            };
            let (Ok(dbc_start), Ok(length)) = (u16::try_from(s.start_bit), u16::try_from(s.size)) else {
                out.warnings.push(format!("signal `{}` of `{}`: position out of range; skipped", s.name, m.name));
                continue;
            };
            let start = (1..=64)
                .contains(&length)
                .then(|| signal::from_dbc_start_bit(dbc_start, length, order))
                .flatten()
                .filter(|&st| signal::signal_bits(st, length, order).is_some());
            let Some(start) = start else {
                out.warnings.push(format!(
                    "signal `{}` of `{}`: {}|{} is not a layout cantilever can represent; skipped",
                    s.name, m.name, s.start_bit, s.size
                ));
                continue;
            };
            let mut sig = SignalAnnotation::new(s.name.clone(), start, length, order);
            sig.signed = s.value_type == can_dbc::ValueType::Signed;
            sig.factor = s.factor;
            sig.offset = s.offset;
            let (lo, hi) = (num(&s.min), num(&s.max));
            if lo != 0.0 || hi != 0.0 {
                sig.min = Some(lo);
                sig.max = Some(hi);
            }
            let unit = unescape(&s.unit);
            sig.unit = (!unit.is_empty()).then_some(unit);
            sig.receivers = s.receivers.iter().filter(|r| r.as_str() != NO_NODE).cloned().collect();
            sig.multiplex = match s.multiplexer_indicator {
                MultiplexIndicator::Plain => None,
                MultiplexIndicator::Multiplexor => Some(Multiplex::Multiplexor),
                MultiplexIndicator::MultiplexedSignal(v) => Some(Multiplex::Multiplexed(v as u32)),
                MultiplexIndicator::MultiplexorAndMultiplexedSignal(v) => {
                    out.warnings.push(format!(
                        "signal `{}` of `{}`: nested multiplexing is not supported; imported as m{v}",
                        s.name, m.name
                    ));
                    Some(Multiplex::Multiplexed(v as u32))
                }
            };
            ann.signals.push(sig);
        }
        out.messages.insert(key, ann);
    }

    // Comments.
    let mut node_comments: BTreeMap<&str, String> = BTreeMap::new();
    for c in &dbc.comments {
        match c {
            Comment::Message { id, comment } => {
                if let Some(m) = key_of.get(&id.raw()).and_then(|k| out.messages.get_mut(k)) {
                    let (description, notes) = split_comment(&unescape(comment));
                    m.description = description;
                    m.byte_notes = notes;
                }
            }
            Comment::Signal { message_id, name, comment } => {
                if let Some(s) = key_of
                    .get(&message_id.raw())
                    .and_then(|k| out.messages.get_mut(k))
                    .and_then(|m| m.signals.iter_mut().find(|s| &s.name == name))
                {
                    let text = unescape(comment);
                    s.description = (!text.is_empty()).then_some(text);
                }
            }
            Comment::Node { name, comment } => {
                node_comments.insert(name.as_str(), unescape(comment));
            }
            Comment::EnvVar { .. } | Comment::Plain { .. } => {}
        }
    }

    // Value tables.
    for v in &dbc.value_descriptions {
        if let ValueDescription::Signal { message_id, name, value_descriptions } = v
            && let Some(s) = key_of
                .get(&message_id.raw())
                .and_then(|k| out.messages.get_mut(k))
                .and_then(|m| m.signals.iter_mut().find(|s| &s.name == name))
        {
            for d in value_descriptions {
                s.value_table.insert(d.id, unescape(&d.description));
            }
        }
    }

    // Message attributes.
    for a in &dbc.attribute_values_message {
        let Some(m) = key_of.get(&a.message_id.raw()).and_then(|k| out.messages.get_mut(k)) else { continue };
        match a.name.as_str() {
            ATTR_MSG_TAGS => m.tags = split_tags(&a.value),
            ATTR_MSG_CONFIDENCE => {
                m.confidence = attr_enum(&a.value, &msg_conf_labels).map(|l| confidence_from(&l)).unwrap_or_default();
            }
            ATTR_CYCLE_TIME => {
                m.cycle_time_ms = attr_int(&a.value).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
            }
            _ => {}
        }
    }

    // Signal attributes.
    for a in &dbc.attribute_values_signal {
        let Some(s) = key_of
            .get(&a.message_id.raw())
            .and_then(|k| out.messages.get_mut(k))
            .and_then(|m| m.signals.iter_mut().find(|s| s.name == a.signal_name))
        else {
            continue;
        };
        match a.name.as_str() {
            ATTR_SIG_TAGS => s.tags = split_tags(&a.value),
            ATTR_SIG_CONFIDENCE => {
                s.confidence = attr_enum(&a.value, &sig_conf_labels).map(|l| confidence_from(&l)).unwrap_or_default();
            }
            ATTR_SPN => s.spn = attr_int(&a.value).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            _ => {}
        }
    }

    // Floating-point signals.
    for t in &dbc.signal_extended_value_type_list {
        let length = match t.signal_extended_value_type {
            SignalExtendedValueType::SignedOrUnsignedInteger => continue,
            SignalExtendedValueType::IEEEfloat32Bit => 32,
            SignalExtendedValueType::IEEEdouble64bit => 64,
        };
        let Some(s) = key_of
            .get(&t.message_id.raw())
            .and_then(|k| out.messages.get_mut(k))
            .and_then(|m| m.signals.iter_mut().find(|s| s.name == t.signal_name))
        else {
            continue;
        };
        if s.length == length {
            s.float = true;
            // The sign of a float is part of its bits.
            s.signed = false;
        } else {
            out.warnings.push(format!(
                "signal `{}`: declared as a {length}-bit float but is {} bits long; imported as an integer",
                t.signal_name, s.length
            ));
        }
    }

    // Unsupported constructs are reported, not silently dropped.
    if !dbc.extended_multiplex.is_empty() {
        out.warnings.push(format!(
            "{} extended multiplexing definitions (SG_MUL_VAL_) were ignored",
            dbc.extended_multiplex.len()
        ));
    }
    if !dbc.environment_variables.is_empty() {
        out.warnings.push(format!("{} environment variables were ignored", dbc.environment_variables.len()));
    }

    // Nodes.
    for n in &dbc.nodes {
        if n.0 == NO_NODE {
            continue;
        }
        let mut node = NodeDef { name: n.0.clone(), ..Default::default() };
        node.description = node_comments.get(n.0.as_str()).filter(|d| !d.is_empty()).cloned();
        let mut name_bits: Option<u64> = None;
        for a in dbc.attribute_values_node.iter().filter(|a| a.node_name == n.0) {
            let Some(v) = attr_int(&a.value) else { continue };
            if a.name == ATTR_STATION_ADDRESS {
                node.address = u8::try_from(v).ok();
                continue;
            }
            let shift = match a.name.as_str() {
                "NmJ1939IdentityNumber" => 0,
                "NmJ1939ManufacturerCode" => 21,
                "NmJ1939ECUInstance" => 32,
                "NmJ1939FunctionInstance" => 35,
                "NmJ1939Function" => 40,
                "NmJ1939System" => 49,
                "NmJ1939SystemInstance" => 56,
                "NmJ1939IndustryGroup" => 60,
                "NmJ1939AAC" => 63,
                _ => continue,
            };
            let max = NAME_ATTRS.iter().find(|(n, _, _)| *n == a.name).map_or(0, |(_, max, _)| *max as u64);
            *name_bits.get_or_insert(0) |= (v as u64 & max) << shift;
        }
        node.j1939_name = name_bits;
        out.nodes.push(node);
    }

    out.protocol = j1939.then_some(Protocol::J1939);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_splitting() {
        let (d, n) = split_comment("Free text\nsecond line\n[byte 3] counter\n[bits 12-15] status?");
        assert_eq!(d.as_deref(), Some("Free text\nsecond line"));
        assert_eq!(n.len(), 2);
        assert_eq!(n[&BitSpan::byte(3)], "counter");
        assert_eq!(n[&BitSpan::bits(12, 15)], "status?");
        let (d, n) = split_comment("[byte 0] only a note");
        assert_eq!(d, None);
        assert_eq!(n.len(), 1);
        // A bracketed line in the middle of the text is just text.
        let (d, n) = split_comment("[byte 1] not a note here\nplain");
        assert_eq!(d.as_deref(), Some("[byte 1] not a note here\nplain"));
        assert!(n.is_empty());
        assert_eq!(split_comment(""), (None, BTreeMap::new()));
    }

    #[test]
    fn rejects_garbage() {
        let err = import_str("this is not a dbc file", &ImportOptions::default()).unwrap_err();
        assert!(matches!(err, ImportError::Parse(_)));
        assert!(matches!(
            import_file(Path::new("/nonexistent/x.dbc"), &ImportOptions::default()),
            Err(ImportError::Io { .. })
        ));
    }

    #[test]
    fn imports_a_third_party_file() {
        // Shape of a file written by another tool: CRLF, index and string
        // enum values, Vector__XXX receivers, a float signal, cp1252 bytes.
        let text = "VERSION \"1.0\"\r\n\r\nNS_ :\r\n\tCM_\r\n\r\nBS_:\r\n\r\nBU_: ECM TCM\r\n\r\n\
BO_ 256 EngineData: 8 ECM\r\n \
SG_ EngineSpeed : 7|16@0+ (0.125,0) [0|8031.875] \"rpm\" TCM,Vector__XXX\r\n \
SG_ Mode M : 16|4@1+ (1,0) [0|0] \"\" Vector__XXX\r\n \
SG_ Temp m1 : 24|8@1- (1,-40) [-40|215] \"\u{b0}C\" TCM\r\n \
SG_ Ratio m2 : 24|32@1- (1,0) [0|0] \"\" TCM\r\n\r\n\
BO_ 2566844672 CCVS: 8 Vector__XXX\r\n \
SG_ Speed : 8|16@1+ (0.00390625,0) [0|250.996] \"km/h\" Vector__XXX\r\n\r\n\
BO_ 3221225472 VECTOR__INDEPENDENT_SIG_MSG: 0 Vector__XXX\r\n \
SG_ Orphan : 0|8@1+ (1,0) [0|0] \"\" Vector__XXX\r\n\r\n\
CM_ BU_ ECM \"Engine control module\";\r\n\
CM_ BO_ 256 \"Engine \\\"fast\\\" data\";\r\n\
CM_ SG_ 256 EngineSpeed \"Crank speed\";\r\n\
BA_DEF_ BO_  \"GenMsgCycleTime\" INT 0 65535;\r\n\
BA_DEF_ BO_  \"VFrameFormat\" ENUM  \"StandardCAN\",\"ExtendedCAN\",\"reserved\",\"J1939PG\";\r\n\
BA_DEF_  \"ProtocolType\" STRING ;\r\n\
BA_DEF_DEF_  \"GenMsgCycleTime\" 0;\r\n\
BA_DEF_DEF_  \"VFrameFormat\" \"StandardCAN\";\r\n\
BA_ \"ProtocolType\" \"J1939\";\r\n\
BA_ \"GenMsgCycleTime\" BO_ 256 20;\r\n\
BA_ \"VFrameFormat\" BO_ 2566844672 3;\r\n\
VAL_ 256 Mode 2 \"Sport\" 1 \"Eco\" 0 \"Off\" ;\r\n\
SIG_VALTYPE_ 256 Ratio : 1;\r\n";
        let bytes = encoding::encode_cp1252(text).unwrap();
        let imp = import_bytes(&bytes, &ImportOptions::default()).unwrap();
        assert_eq!(imp.encoding, "cp1252");
        assert_eq!(imp.protocol, Some(Protocol::J1939));
        assert_eq!(imp.messages.len(), 2);
        assert_eq!(imp.nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), vec!["ECM", "TCM"]);
        assert_eq!(imp.nodes[0].description.as_deref(), Some("Engine control module"));

        let eng = &imp.messages[&MessageKey::standard(0x100)];
        assert_eq!(eng.name.as_deref(), Some("EngineData"));
        assert_eq!(eng.description.as_deref(), Some("Engine \"fast\" data"));
        assert_eq!(eng.transmitter.as_deref(), Some("ECM"));
        assert_eq!(eng.dlc, Some(8));
        assert_eq!(eng.cycle_time_ms, Some(20));
        let speed = eng.signal("EngineSpeed").unwrap();
        // Motorola 7|16: bytes 0-1, least significant bit at byte 1 bit 0.
        assert_eq!((speed.start_bit, speed.length, speed.byte_order), (8, 16, ByteOrder::Motorola));
        assert_eq!(speed.factor, 0.125);
        assert_eq!((speed.min, speed.max), (Some(0.0), Some(8031.875)));
        assert_eq!(speed.receivers, vec!["TCM"]);
        assert_eq!(speed.description.as_deref(), Some("Crank speed"));
        let mode = eng.signal("Mode").unwrap();
        assert_eq!(mode.multiplex, Some(Multiplex::Multiplexor));
        assert_eq!(mode.value_table.len(), 3);
        assert_eq!(mode.value_table[&2], "Sport");
        assert_eq!((mode.min, mode.max), (None, None));
        let temp = eng.signal("Temp").unwrap();
        assert!(temp.signed && !temp.float);
        // `SIG_VALTYPE_ … : 1` makes the 32-bit signal a float; its `-` is not a sign flag.
        let ratio = eng.signal("Ratio").unwrap();
        assert!(ratio.float && !ratio.signed);
        assert_eq!((ratio.start_bit, ratio.length), (24, 32));
        assert_eq!(temp.offset, -40.0);
        assert_eq!(temp.unit.as_deref(), Some("°C"));
        assert_eq!(temp.multiplex, Some(Multiplex::Multiplexed(1)));

        let ccvs = &imp.messages[&MessageKey::extended(0x18FEF100)];
        assert_eq!(ccvs.name.as_deref(), Some("CCVS"));
        assert_eq!(ccvs.transmitter, None);
        assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
    }

    #[test]
    fn float_declarations() {
        let text = "VERSION \"\"\n\nBU_:\n\nBO_ 256 M: 16 Vector__XXX\n \
SG_ Single : 0|32@1- (1,0) [0|0] \"\" Vector__XXX\n \
SG_ Double : 39|64@0- (0.5,1) [0|0] \"V\" Vector__XXX\n \
SG_ Plain : 96|16@1- (1,0) [0|0] \"\" Vector__XXX\n \
SG_ Wrong : 112|16@1+ (1,0) [0|0] \"\" Vector__XXX\n\n\
SIG_VALTYPE_ 256 Single : 1;\nSIG_VALTYPE_ 256 Double : 2;\nSIG_VALTYPE_ 256 Plain : 0;\n\
SIG_VALTYPE_ 256 Wrong : 1;\nSIG_VALTYPE_ 256 Missing : 1;\nSIG_VALTYPE_ 999 Single : 1;\n";
        let imp = import_str(text, &ImportOptions::default()).unwrap();
        let m = &imp.messages[&MessageKey::standard(0x100)];
        let get = |n: &str| m.signal(n).unwrap();
        assert!(get("Single").float && get("Double").float);
        assert_eq!(get("Double").byte_order, ByteOrder::Motorola);
        assert_eq!((get("Double").factor, get("Double").offset), (0.5, 1.0));
        // An explicit integer declaration changes nothing; the sign stays a sign.
        assert!(!get("Plain").float && get("Plain").signed);
        // A 16-bit "float" has no format: it stays an integer, and the user is told.
        assert!(!get("Wrong").float);
        assert_eq!(imp.warnings.len(), 1, "{:?}", imp.warnings);
        assert!(imp.warnings[0].contains("`Wrong`") && imp.warnings[0].contains("32-bit float"), "{:?}", imp.warnings);
    }

    #[test]
    fn auto_named_messages_come_back_unnamed() {
        let text = "VERSION \"\"\n\nBU_:\n\nBO_ 416 MSG_1A0: 8 Vector__XXX\n\nBO_ 417 MSG_1A0_custom: 8 Vector__XXX\n";
        let imp = import_str(text, &ImportOptions::default()).unwrap();
        assert_eq!(imp.messages[&MessageKey::standard(0x1A0)].name, None);
        assert_eq!(imp.messages[&MessageKey::standard(0x1A1)].name.as_deref(), Some("MSG_1A0_custom"));
        let custom = ImportOptions { name_pattern: "ID{id}".into() };
        let imp = import_str(text, &custom).unwrap();
        assert_eq!(imp.messages[&MessageKey::standard(0x1A0)].name.as_deref(), Some("MSG_1A0"));
    }
}
