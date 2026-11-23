//! Export behaviour: golden file, validation, scope and naming rules, and
//! cross-validation of the output with the independent `can-dbc` parser.

mod common;

use std::collections::BTreeSet;

use can_dbc::{
    AttributeValue, ByteOrder as DbcOrder, Dbc, MessageId, MultiplexIndicator, SignalExtendedValueType, ValueType,
};
use cantilever_core::frame::MessageKey;
use cantilever_core::project::{
    ByteOrder, Confidence, DbcEncoding, ExportScope, MessageAnnotation, Multiplex, Protocol, SignalAnnotation,
};
use cantilever_dbc::{ExportInput, Severity, export};
use common::*;

fn run(p: &cantilever_core::Project) -> cantilever_dbc::Exported {
    let obs = observed();
    export(&ExportInput { project: p, observed: &obs, filter_matches: None }).unwrap_or_else(|r| {
        panic!("export failed: {:#?}", r.issues);
    })
}

fn errors(p: &cantilever_core::Project) -> Vec<String> {
    let obs = observed();
    match export(&ExportInput { project: p, observed: &obs, filter_matches: None }) {
        Ok(_) => Vec::new(),
        Err(r) => r.errors().map(|i| i.to_string()).collect(),
    }
}

#[test]
fn golden_file() {
    let out = run(&sample_project());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sample.dbc");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &out.text).unwrap();
    }
    let golden = std::fs::read_to_string(&path).expect("golden file (run with UPDATE_GOLDEN=1 to create)");
    assert_eq!(out.text, golden, "export differs from tests/data/sample.dbc (UPDATE_GOLDEN=1 regenerates it)");
}

#[test]
fn output_is_deterministic() {
    let a = run(&sample_project());
    let b = run(&sample_project());
    assert_eq!(a.bytes, b.bytes);
    // Messages are ordered by identifier.
    let ids: Vec<u64> = a
        .text
        .lines()
        .filter_map(|l| l.strip_prefix("BO_ "))
        .map(|l| l.split(' ').next().unwrap().parse().unwrap())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_by_key(|id| (id & 0x1FFF_FFFF, id >> 31));
    assert_eq!(ids, sorted);
}

#[test]
fn can_dbc_parses_the_export_and_agrees() {
    let p = sample_project();
    let out = run(&p);
    let dbc = Dbc::try_from(out.text.as_str()).unwrap_or_else(|e| panic!("can-dbc rejected the export: {e}"));

    assert_eq!(dbc.nodes.iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), vec!["ABS", "ECM", "Dash"]);
    assert_eq!(dbc.messages.len(), 5);

    let brake = dbc.messages.iter().find(|m| m.name == "BrakeStatus").unwrap();
    assert_eq!(brake.id, MessageId::Standard(0x1A0));
    assert_eq!(brake.size, 8);
    assert_eq!(brake.transmitter.as_deref(), Some("ABS"));
    let pedal = brake.signals.iter().find(|s| s.name == "PedalPos").unwrap();
    assert_eq!((pedal.start_bit, pedal.size), (8, 8));
    assert_eq!(pedal.byte_order, DbcOrder::LittleEndian);
    assert_eq!(pedal.value_type, ValueType::Unsigned);
    assert_eq!((pedal.factor, pedal.offset), (0.4, 0.0));
    assert_eq!(pedal.unit, "%");
    assert_eq!(pedal.receivers, vec!["ECM", "Dash"]);
    // Motorola: internal LSB at bit 24 with 12 bits is written MSB-first as 19.
    let pressure = brake.signals.iter().find(|s| s.name == "Pressure").unwrap();
    assert_eq!((pressure.start_bit, pressure.size), (19, 12));
    assert_eq!(pressure.byte_order, DbcOrder::BigEndian);
    assert_eq!((pressure.factor, pressure.offset), (0.25, -10.0));
    let temp = brake.signals.iter().find(|s| s.name == "Temp").unwrap();
    assert_eq!(temp.value_type, ValueType::Signed);
    assert_eq!(temp.unit, "°C");

    assert_eq!(
        dbc.message_comment(MessageId::Standard(0x1A0)),
        Some(
            "Changes when the pedal is pressed.\nByte 3 \\\"unknown\\\".\n[byte 3] looks like a rolling counter\n[bits 44-47] status nibble?"
        )
    );
    assert_eq!(dbc.signal_comment(MessageId::Standard(0x1A0), "PedalPos"), Some("Pedal travel"));
    let vals = dbc.value_descriptions_for_signal(MessageId::Standard(0x1A0), "State").unwrap();
    assert_eq!(
        vals.iter().map(|v| (v.id, v.description.as_str())).collect::<Vec<_>>(),
        vec![(3, "Fault"), (1, "On"), (0, "Off")]
    );

    // Multiplexing.
    let engine = dbc.messages.iter().find(|m| m.name == "EngineData").unwrap();
    let mux: Vec<(&str, MultiplexIndicator)> =
        engine.signals.iter().map(|s| (s.name.as_str(), s.multiplexer_indicator)).collect();
    assert_eq!(
        mux,
        vec![
            ("Mode", MultiplexIndicator::Multiplexor),
            ("Rpm", MultiplexIndicator::MultiplexedSignal(0)),
            ("Torque", MultiplexIndicator::MultiplexedSignal(1)),
        ]
    );
    // Motorola 16 bits with LSB at bit 16 (byte 2 bit 0): bytes 1-2, DBC start 15.
    assert_eq!(engine.signals[1].start_bit, 15);

    // Extended identifiers carry bit 31; FD messages are 64 bytes long.
    let ccvs = dbc.messages.iter().find(|m| m.name == "CCVS").unwrap();
    assert_eq!(ccvs.id, MessageId::Extended(0x18FEF100));
    assert_eq!(ccvs.id.raw(), 0x98FEF100);
    let fd = dbc.messages.iter().find(|m| m.name == "FdBlob").unwrap();
    assert_eq!(fd.size, 64);
    let wide = fd.signals.iter().find(|s| s.name == "Wide").unwrap();
    assert_eq!((wide.start_bit, wide.size), (8 * 8 + 7, 64));
    // Floats: declared after the signals, written with a `-` as CANdb++ does.
    let float_type = |name: &str| dbc.extended_value_type_for_signal(MessageId::Standard(0x123), name).copied();
    assert_eq!(float_type("Volts"), Some(SignalExtendedValueType::IEEEfloat32Bit));
    assert_eq!(float_type("Energy"), Some(SignalExtendedValueType::IEEEdouble64bit));
    assert_eq!(float_type("Wide"), None);
    let volts = fd.signals.iter().find(|s| s.name == "Volts").unwrap();
    assert_eq!((volts.start_bit, volts.size, volts.value_type), (16 * 8, 32, ValueType::Signed));
    assert!(out.text.contains("SIG_VALTYPE_ 291 Volts : 1;\nSIG_VALTYPE_ 291 Energy : 2;\n"), "{}", out.text);
    assert!(dbc.messages.iter().any(|m| m.name == "MSG_3E8"));

    // Attributes.
    let msg_attr = |id: MessageId, name: &str| dbc.message_attribute(id, name).cloned();
    assert_eq!(msg_attr(MessageId::Standard(0x1A0), "CantileverTags"), Some(AttributeValue::String("brake".into())));
    assert_eq!(msg_attr(MessageId::Standard(0x1A0), "CantileverConfidence"), Some(AttributeValue::Uint(2)));
    assert_eq!(msg_attr(MessageId::Extended(0x18FEF100), "VFrameFormat"), Some(AttributeValue::Uint(3)));
    assert_eq!(msg_attr(MessageId::Standard(0x123), "VFrameFormat"), Some(AttributeValue::Uint(14)));
    assert_eq!(
        dbc.signal_attribute(MessageId::Extended(0x18FEF100), "WheelBasedSpeed", "SPN"),
        Some(&AttributeValue::Uint(84))
    );
    assert_eq!(
        dbc.signal_attribute(MessageId::Standard(0x1A0), "PedalPos", "CantileverSigConfidence"),
        Some(&AttributeValue::Uint(1))
    );
    assert!(
        dbc.attribute_values_database
            .iter()
            .any(|a| a.name == "ProtocolType" && a.value == AttributeValue::String("J1939".into()))
    );
    assert!(
        dbc.attribute_values_database
            .iter()
            .any(|a| a.name == "BusType" && a.value == AttributeValue::String("CAN FD".into()))
    );
    let node_attr = |node: &str, name: &str| {
        dbc.attribute_values_node.iter().find(|a| a.node_name == node && a.name == name).map(|a| a.value.clone())
    };
    assert_eq!(node_attr("ABS", "NmStationAddress"), Some(AttributeValue::Uint(11)));
    assert_eq!(node_attr("ABS", "NmJ1939AAC"), Some(AttributeValue::Uint(1)));
    assert_eq!(node_attr("ABS", "NmJ1939IdentityNumber"), Some(AttributeValue::Uint(0x0789)));
    assert_eq!(node_attr("ECM", "NmStationAddress"), Some(AttributeValue::Uint(0)));
    assert_eq!(node_attr("ECM", "NmJ1939AAC"), None);

    // Every attribute that is used is also defined, and names are unique.
    let defined: Vec<&str> = dbc
        .attribute_definitions
        .iter()
        .map(|d| match d {
            can_dbc::AttributeDefinition::Message(n, _)
            | can_dbc::AttributeDefinition::Node(n, _)
            | can_dbc::AttributeDefinition::Signal(n, _)
            | can_dbc::AttributeDefinition::EnvironmentVariable(n, _)
            | can_dbc::AttributeDefinition::Plain(n, _) => n.as_str(),
        })
        .collect();
    assert_eq!(defined.iter().collect::<BTreeSet<_>>().len(), defined.len(), "duplicate attribute definitions");
    for used in dbc
        .attribute_values_message
        .iter()
        .map(|a| &a.name)
        .chain(dbc.attribute_values_signal.iter().map(|a| &a.name))
        .chain(dbc.attribute_values_node.iter().map(|a| &a.name))
        .chain(dbc.attribute_values_database.iter().map(|a| &a.name))
    {
        assert!(defined.contains(&used.as_str()), "attribute {used} used but not defined");
        assert!(dbc.attribute_defaults.iter().any(|d| &d.name == used), "attribute {used} has no default");
    }
}

#[test]
fn report_counts_and_summary() {
    let mut p = sample_project();
    let out = run(&p);
    assert_eq!((out.report.messages, out.report.signals, out.report.stubs), (5, 12, 0));
    assert_eq!(out.report.encoding, "cp1252");
    assert!(out.report.issues.is_empty(), "{:?}", out.report.issues);
    assert!(out.report.renames.is_empty());
    assert_eq!(out.report.summary(), "5 messages, 12 signals");

    // Guess-confidence items are left out unless enabled.
    p.dbc_settings.include_guesses = false;
    p.messages.get_mut(&TAGGED_ONLY).unwrap().confidence = Confidence::Guess;
    let out = run(&p);
    assert_eq!((out.report.messages, out.report.signals), (4, 11));
    assert_eq!((out.report.skipped_guess_messages, out.report.skipped_guess_signals), (1, 1));
    assert!(!out.text.contains("PedalPos"));
    assert!(!out.text.contains("MSG_3E8"));
    assert_eq!(
        out.report.summary(),
        "4 messages, 11 signals; skipped 2 guess-confidence items (1 messages, 1 signals)"
    );
}

#[test]
fn stubs_and_scopes() {
    let mut p = sample_project();
    p.dbc_settings.include_stubs = true;
    let out = run(&p);
    assert_eq!((out.report.messages, out.report.stubs), (6, 1));
    assert!(out.text.contains("BO_ 1365 MSG_555: 3 Vector__XXX"));

    // Only messages tagged "brake" (stubs carry no tags).
    p.dbc_settings.scope = ExportScope::Tagged("brake".into());
    let out = run(&p);
    assert_eq!(out.report.messages, 1);
    assert!(out.text.contains("BrakeStatus") && !out.text.contains("EngineData"));
    // A signal-level tag selects its message too.
    p.dbc_settings.scope = ExportScope::Tagged("todo".into());
    assert_eq!(run(&p).report.messages, 2);

    // Filter scope uses the evaluated match set, including stubs when enabled.
    p.dbc_settings.scope = ExportScope::Filter("id:0x100-0x5FF".into());
    let obs = observed();
    let matches: BTreeSet<MessageKey> = [BRAKE, FD, STUB, MessageKey::standard(0x7FF)].into();
    let out = export(&ExportInput { project: &p, observed: &obs, filter_matches: Some(&matches) }).unwrap();
    assert_eq!((out.report.messages, out.report.stubs), (3, 1));
    p.dbc_settings.include_stubs = false;
    let out = export(&ExportInput { project: &p, observed: &obs, filter_matches: Some(&matches) }).unwrap();
    assert_eq!(out.report.messages, 2);
    // Without an evaluated set the export refuses rather than guessing.
    assert!(errors(&p).iter().any(|e| e.contains("was not evaluated")));
}

#[test]
fn cycle_times() {
    let mut p = sample_project();
    assert!(!run(&p).text.contains("GenMsgCycleTime"));
    p.dbc_settings.emit_cycle_time = true;
    // Not observed, but carried over from an earlier import.
    p.messages.get_mut(&FD).unwrap().cycle_time_ms = Some(500);
    let out = run(&p);
    assert!(out.text.contains("BA_DEF_ BO_  \"GenMsgCycleTime\" INT 0 65535;"));
    assert!(out.text.contains("BA_ \"GenMsgCycleTime\" BO_ 416 20;"));
    assert!(out.text.contains("BA_ \"GenMsgCycleTime\" BO_ 2566844672 100;"));
    assert!(out.text.contains("BA_ \"GenMsgCycleTime\" BO_ 291 500;"));
    assert!(!out.text.contains("BA_ \"GenMsgCycleTime\" BO_ 1000 "));
}

#[test]
fn dlc_sources() {
    let mut p = sample_project();
    // Observed length wins over the stored hint.
    p.messages.get_mut(&BRAKE).unwrap().dlc = Some(4);
    assert!(run(&p).text.contains("BO_ 416 BrakeStatus: 8 ABS"));
    // Neither observed nor hinted: sized to hold the signals, at least 8.
    let k = MessageKey::standard(0x700);
    let mut m = MessageAnnotation { name: Some("Unseen".into()), ..Default::default() };
    m.signals.push(SignalAnnotation::new("S", 0, 8, ByteOrder::Intel));
    p.messages.insert(k, m);
    assert!(run(&p).text.contains("BO_ 1792 Unseen: 8 Vector__XXX"));
    let kfd = MessageKey::extended(0x1234567).with_fd(true);
    let mut m = MessageAnnotation { name: Some("UnseenFd".into()), ..Default::default() };
    m.signals.push(SignalAnnotation::new("S", 17 * 8, 8, ByteOrder::Intel));
    p.messages.insert(kfd, m);
    assert!(run(&p).text.contains(&format!("BO_ {} UnseenFd: 20 Vector__XXX", 0x1234567u32 | 0x8000_0000)));
    assert!(run(&p).text.contains(&format!("BA_ \"VFrameFormat\" BO_ {} 15;", 0x1234567u32 | 0x8000_0000)));
}

#[test]
fn identifiers_are_sanitised_and_deduplicated() {
    let mut p = sample_project();
    p.messages.get_mut(&ENGINE).unwrap().name = Some("Brake Status!".into());
    p.messages.get_mut(&SPEED).unwrap().name = Some("BrakeStatus".into());
    p.messages.get_mut(&FD).unwrap().name = Some("9lives".into());
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    brake.signals[1].name = "Pedal Pos".into(); // sanitises to Pedal_Pos
    brake.signals[2].name = "PedalPos".into(); // duplicate of signal 0
    brake.transmitter = Some("ABS unit".into());
    brake.signals[0].receivers = vec!["ABS unit".into(), "New-Node".into()];
    let out = run(&p);
    let renames: Vec<(&str, &str, &str)> =
        out.report.renames.iter().map(|r| (r.what, r.from.as_str(), r.to.as_str())).collect();
    assert_eq!(
        renames,
        vec![
            ("message", "Brake Status!", "Brake_Status"),
            ("message", "9lives", "_9lives"),
            ("node", "ABS unit", "ABS_unit"),
            ("node", "New-Node", "New_Node"),
            ("signal", "Pedal Pos", "Pedal_Pos"),
            ("signal", "PedalPos", "PedalPos_2"),
            ("message", "BrakeStatus", "BrakeStatus_2"),
        ]
    );
    assert!(out.text.contains("BU_: ABS ECM Dash ABS_unit New_Node"));
    assert!(out.text.contains("BO_ 416 BrakeStatus: 8 ABS_unit"));
    assert!(out.text.contains("\"%\" ABS_unit,New_Node"));
    assert!(out.text.contains("VAL_ 416 PedalPos_2 3 \"Fault\""));
    Dbc::try_from(out.text.as_str()).expect("still valid DBC");
    assert!(out.report.summary().contains("7 identifiers adjusted"));

    // Long names are allowed but flagged.
    p.messages.get_mut(&ENGINE).unwrap().name = Some("A".repeat(40));
    let out = run(&p);
    assert!(out.report.warnings().any(|w| w.message.contains("longer than 32 characters")));
}

#[test]
fn validation_errors_block_export() {
    // Overlapping exported signals.
    let mut p = sample_project();
    p.messages.get_mut(&BRAKE).unwrap().signals.push(SignalAnnotation::new("Clash", 12, 4, ByteOrder::Intel));
    let e = errors(&p);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].contains("0x1A0 PedalPos: overlaps `Clash`"), "{e:?}");
    // ...unless one of them is marked as an alternative.
    p.messages.get_mut(&BRAKE).unwrap().signals.last_mut().unwrap().export = false;
    let out = run(&p);
    assert_eq!(out.report.skipped_alternative_signals, 1);
    assert!(!out.text.contains("Clash"));

    // Signal past the end of the message.
    let mut p = sample_project();
    p.messages.get_mut(&BRAKE).unwrap().signals.push(SignalAnnotation::new("Far", 64, 8, ByteOrder::Intel));
    assert!(errors(&p).iter().any(|e| e.contains("Far: needs 9 bytes but the message is 8 bytes long")));

    // Impossible layouts and lengths.
    let mut p = sample_project();
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    brake.signals = vec![
        SignalAnnotation::new("TooLong", 0, 65, ByteOrder::Intel),
        SignalAnnotation::new("Empty", 8, 0, ByteOrder::Intel),
        SignalAnnotation::new("OffFront", 16, 30, ByteOrder::Motorola),
    ];
    let e = errors(&p);
    assert!(e.iter().any(|x| x.contains("TooLong: length 65 is outside 1..=64 bits")), "{e:?}");
    assert!(e.iter().any(|x| x.contains("Empty: length 0")), "{e:?}");
    assert!(e.iter().any(|x| x.contains("OffFront: Motorola signal is longer")), "{e:?}");

    // A float of a width no float has.
    let mut p = sample_project();
    let mut odd = SignalAnnotation::new("Odd", 40, 20, ByteOrder::Intel);
    odd.float = true;
    p.messages.get_mut(&BRAKE).unwrap().signals.push(odd);
    let e = errors(&p);
    assert!(
        e.iter().any(|x| x.contains("Odd: a float signal is 8, 10, 12, 14, 16, 32 or 64 bits long, not 20")),
        "{e:?}"
    );

    // Multiplexing mistakes.
    let mut p = sample_project();
    p.messages.get_mut(&ENGINE).unwrap().signals[0].multiplex = None;
    assert!(errors(&p).iter().any(|e| e.contains("multiplexed signals but no multiplexor")));
    let mut p = sample_project();
    p.messages.get_mut(&ENGINE).unwrap().signals[1].multiplex = Some(Multiplex::Multiplexor);
    assert!(errors(&p).iter().any(|e| e.contains("more than one multiplexor")));

    // Non-finite scaling.
    let mut p = sample_project();
    p.messages.get_mut(&BRAKE).unwrap().signals[0].factor = f64::NAN;
    assert!(errors(&p).iter().any(|e| e.contains("factor and offset must be finite")));

    // Errors come back as a report with nothing written.
    let obs = observed();
    let report = export(&ExportInput { project: &p, observed: &obs, filter_matches: None }).unwrap_err();
    assert!(report.has_errors());
    assert!(report.errors().all(|i| i.severity == Severity::Error));
}

#[test]
fn warnings_do_not_block() {
    let mut p = sample_project();
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    brake.signals[0].factor = 0.0;
    brake.signals[1].min = Some(5.0);
    brake.signals[1].max = Some(1.0);
    brake.signals[2].min = Some(1.0);
    let out = run(&p);
    let w: Vec<String> = out.report.warnings().map(|i| i.to_string()).collect();
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w[0].contains("PedalPos: factor is 0"));
    assert!(w[1].contains("Pressure: minimum 5 is above maximum 1"));
    assert!(w[2].contains("State: only one of minimum/maximum is set"));
    assert!(out.text.contains("[1|0]"));
    // A value table on a float is written, with a word of caution.
    let mut p = sample_project();
    let volts = p.messages.get_mut(&FD).unwrap().signals.iter_mut().find(|s| s.name == "Volts").unwrap();
    volts.value_table.insert(0, "Zero".into());
    let out = run(&p);
    let w: Vec<String> = out.report.warnings().map(|i| i.to_string()).collect();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("Volts: a value table names integers"), "{w:?}");
    assert!(out.text.contains("VAL_ 291 Volts 0 \"Zero\" ;"));
}

#[test]
fn floats_a_dbc_cannot_declare_are_left_out() {
    // DBC knows single and double precision. Anything shorter is said to be missing
    // rather than written as an integer that means something else.
    let plain = run(&sample_project());
    let mut p = sample_project();
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    let mut half = SignalAnnotation::new("Half", 40, 16, ByteOrder::Intel);
    half.float = true;
    let mut short = SignalAnnotation::new("Short", 56, 8, ByteOrder::Motorola);
    short.float = true;
    short.exponent_bits = Some(4);
    brake.signals.extend([half, short]);
    let out = run(&p);
    let w: Vec<String> = out.report.warnings().map(|i| i.to_string()).collect();
    assert_eq!(w.len(), 2, "{w:?}");
    assert_eq!(
        w[0],
        "warning: 0x1A0 Half: DBC files have floats of 32 and 64 bits only; this 16-bit float is left out"
    );
    assert!(
        w[1].contains("Short: DBC files have floats of 32 and 64 bits only; this 8-bit float is left out"),
        "{w:?}"
    );
    assert!(!out.text.contains("Half") && !out.text.contains("Short"), "{}", out.text);
    // Everything else is written as it would be without them.
    assert_eq!(out.text, plain.text);
    assert_eq!(out.report.signals, plain.report.signals);
    assert!(out.report.summary().ends_with("; 2 warnings"), "{}", out.report.summary());
    // One that overlaps an exported signal is no clash either: it is not there.
    let mut p = sample_project();
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    let (start, order) = (brake.signals[0].start_bit, brake.signals[0].byte_order);
    let mut over = SignalAnnotation::new("Over", start, 8, order);
    over.float = true;
    brake.signals.push(over);
    assert_eq!(run(&p).text, plain.text);
}

#[test]
fn text_escaping_and_encodings() {
    let mut p = sample_project();
    p.protocol = Protocol::Raw;
    let brake = p.messages.get_mut(&BRAKE).unwrap();
    brake.description = Some("say \"hi\" \\ path\\".into());
    brake.signals[0].unit = Some("Ω  per\nm".into());
    // A backslash right before the closing quote would escape it: a space is appended.
    brake.signals[0].description = Some("ends with \\".into());
    let out = run(&p);
    assert!(out.text.contains("CM_ BO_ 416 \"say \\\"hi\\\" \\ path\\\n[byte 3]"), "{}", out.text);
    assert!(out.text.contains("CM_ SG_ 416 PedalPos \"ends with \\ \";"), "{}", out.text);
    assert!(out.text.contains("\"Ω per m\""));
    // Ω is not in Windows-1252, so automatic encoding falls back to UTF-8.
    assert_eq!(out.report.encoding, "utf-8");
    assert_eq!(out.bytes, out.text.as_bytes());
    Dbc::try_from(out.text.as_str()).expect("escaped text still parses");
    assert!(!out.text.contains("ProtocolType"));
    assert!(out.text.contains("BA_ \"VFrameFormat\" BO_ 2566844672 1;"));

    p.dbc_settings.encoding = DbcEncoding::Cp1252;
    let out = run(&p);
    assert_eq!(out.report.encoding, "cp1252");
    assert!(out.report.warnings().any(|w| w.message.contains("1 characters cannot be written")));
    assert!(out.bytes.windows(7).any(|w| w == b"\"? per "));

    p.dbc_settings.encoding = DbcEncoding::Utf8;
    p.messages.get_mut(&BRAKE).unwrap().signals[0].unit = Some("%".into());
    let out = run(&p);
    assert_eq!(out.report.encoding, "utf-8");
    assert!(out.bytes.windows(3).any(|w| w == "°C".as_bytes()));
}

#[test]
fn empty_project_exports_a_valid_skeleton() {
    let p = cantilever_core::Project::new();
    let obs = Default::default();
    let out = export(&ExportInput { project: &p, observed: &obs, filter_matches: None }).unwrap();
    assert_eq!(out.report.messages, 0);
    let dbc = Dbc::try_from(out.text.as_str()).unwrap();
    assert!(dbc.messages.is_empty());
}
