//! Project -> DBC -> project must preserve every exported annotation.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use cantilever_core::frame::MessageKey;
use cantilever_core::project::{
    BitSpan, ByteOrder, Confidence, MessageAnnotation, Multiplex, NodeDef, Project, Protocol, SignalAnnotation,
};
use cantilever_core::signal;
use cantilever_dbc::merge::{self, Resolution};
use cantilever_dbc::{ExportInput, ImportOptions, Imported, export, import_bytes};
use common::*;
use proptest::prelude::*;

fn round_trip(p: &Project) -> Imported {
    let obs = BTreeMap::new();
    let out = export(&ExportInput { project: p, observed: &obs, filter_matches: None })
        .unwrap_or_else(|r| panic!("export failed: {:#?}", r.issues));
    import_bytes(&out.bytes, &ImportOptions::default()).unwrap_or_else(|e| panic!("import failed: {e}\n{}", out.text))
}

#[test]
fn sample_project_round_trips_exactly() {
    let p = sample_project();
    let imp = round_trip(&p);
    assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
    assert_eq!(imp.protocol, Some(Protocol::J1939));
    assert_eq!(imp.messages, p.messages);
    assert_eq!(imp.nodes, p.nodes);
    assert_eq!(imp.tags(), p.tags.iter().map(|t| t.name.clone()).collect::<BTreeSet<_>>());
}

#[test]
fn reimporting_an_export_into_its_project_changes_nothing() {
    let p = sample_project();
    let imp = round_trip(&p);
    let plan = merge::plan(&p, &imp);
    assert!(plan.added.is_empty() && plan.filled.is_empty() && plan.conflicts.is_empty(), "{plan:#?}");
    assert_eq!(plan.unchanged, p.messages.len());
    assert!(merge::apply(&p, &imp, &plan, &[]).is_none());
}

#[test]
fn import_into_empty_project_recreates_annotations() {
    let p = sample_project();
    let imp = round_trip(&p);
    let mut fresh = Project::new();
    let plan = merge::plan(&fresh, &imp);
    assert_eq!(plan.added.len(), p.messages.len());
    merge::apply(&fresh, &imp, &plan, &[Resolution::KeepMine]).unwrap().apply(&mut fresh, true);
    assert_eq!(fresh.messages, p.messages);
    assert_eq!(fresh.nodes, p.nodes);
    // Tag definitions are recreated (colours are not part of a DBC).
    assert_eq!(
        fresh.tags.iter().map(|t| t.name.as_str()).collect::<BTreeSet<_>>(),
        p.tags.iter().map(|t| t.name.as_str()).collect::<BTreeSet<_>>()
    );
}

#[test]
fn unset_lengths_come_back_as_the_exported_length() {
    let mut p = sample_project();
    for m in p.messages.values_mut() {
        m.dlc = None;
    }
    let imp = round_trip(&p);
    for (key, m) in &imp.messages {
        let mut expect = p.messages[key].clone();
        expect.dlc = m.dlc;
        assert_eq!(*m, expect);
        assert!(m.dlc.is_some());
    }
    // 8 bytes by default, 64 for the FD message with a signal in its last byte.
    assert_eq!(imp.messages[&BRAKE].dlc, Some(8));
    assert_eq!(imp.messages[&FD].dlc, Some(64));
}

#[test]
fn cycle_times_round_trip_when_emitted() {
    let mut p = sample_project();
    p.dbc_settings.emit_cycle_time = true;
    let obs = observed();
    let out = export(&ExportInput { project: &p, observed: &obs, filter_matches: None }).unwrap();
    let imp = import_bytes(&out.bytes, &ImportOptions::default()).unwrap();
    assert_eq!(imp.messages[&BRAKE].cycle_time_ms, Some(20));
    assert_eq!(imp.messages[&SPEED].cycle_time_ms, Some(100));
    assert_eq!(imp.messages[&FD].cycle_time_ms, None);
    // Everything else is untouched.
    let mut brake = imp.messages[&BRAKE].clone();
    brake.cycle_time_ms = None;
    assert_eq!(brake, p.messages[&BRAKE]);
}

/// Dedicated bit-numbering cases: a value written through the internal
/// layout must be read back identically through the layout that survives
/// a trip through DBC text.
#[test]
fn intel_and_motorola_layouts_survive_dbc() {
    let cases: &[(u16, u16, ByteOrder, u16)] = &[
        // (internal start, length, order, expected DBC start)
        (0, 1, ByteOrder::Intel, 0),
        (7, 1, ByteOrder::Motorola, 7),
        (0, 8, ByteOrder::Intel, 0),
        (0, 8, ByteOrder::Motorola, 7),
        (8, 16, ByteOrder::Intel, 8),
        (8, 16, ByteOrder::Motorola, 7),
        (20, 12, ByteOrder::Intel, 20),
        (24, 12, ByteOrder::Motorola, 19),
        (12, 12, ByteOrder::Motorola, 7),
        (5, 3, ByteOrder::Intel, 5),
        (5, 3, ByteOrder::Motorola, 7),
        (61, 3, ByteOrder::Motorola, 63),
        (0, 64, ByteOrder::Intel, 0),
        (56, 64, ByteOrder::Motorola, 7),
        (30, 20, ByteOrder::Motorola, 1),
        (3, 33, ByteOrder::Intel, 3),
    ];
    for (i, &(start, length, order, dbc_start)) in cases.iter().enumerate() {
        let key = MessageKey::standard(0x100 + i as u32);
        let mut p = Project::new();
        let mut m = MessageAnnotation { name: Some(format!("M{i}")), dlc: Some(8), ..Default::default() };
        m.signals.push(SignalAnnotation::new("S", start, length, order));
        p.messages.insert(key, m);
        let obs = BTreeMap::new();
        let out = export(&ExportInput { project: &p, observed: &obs, filter_matches: None }).unwrap();
        let line = out.text.lines().find(|l| l.starts_with(" SG_ S ")).unwrap();
        let expect = format!(" SG_ S : {dbc_start}|{length}@{}+", if order == ByteOrder::Intel { 1 } else { 0 });
        assert!(line.starts_with(&expect), "case {i}: `{line}` should start with `{expect}`");

        let imp = import_bytes(&out.bytes, &ImportOptions::default()).unwrap();
        let back = &imp.messages[&key].signals[0];
        assert_eq!((back.start_bit, back.length, back.byte_order), (start, length, order), "case {i}");

        // Same bits, same value.
        let raw = 0xA5A5_5A5A_C3C3_3C3Cu64 & if length == 64 { u64::MAX } else { (1 << length) - 1 };
        let mut data = [0u8; 8];
        assert!(signal::insert_raw(&mut data, start, length, order, raw), "case {i}");
        assert_eq!(signal::extract_raw(&data, back.start_bit, back.length, back.byte_order), Some(raw), "case {i}");
    }
}

fn ident() -> impl Strategy<Value = String> {
    "[A-Za-z_][A-Za-z0-9_]{0,12}"
}

/// Free text as the UI stores it: no carriage returns, no blank edges, and
/// (so it cannot swallow the closing quote) no backslash at the very end.
fn text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just("word".to_string()),
            Just("\"quoted\"".to_string()),
            Just("a\\b".to_string()),
            Just("°C µ".to_string()),
            Just("Ω".to_string()),
            Just("[not a note]".to_string()),
            Just("x;y".to_string()),
            "[a-zA-Z0-9 ,.:/()+-]{1,12}".prop_map(|s| s.trim().to_string()).prop_filter("non-empty", |s| !s.is_empty()),
        ],
        1..5,
    )
    .prop_flat_map(|parts| (Just(parts), any::<bool>()))
    .prop_map(|(parts, multiline)| parts.join(if multiline { "\n" } else { " " }))
    .prop_filter("no note-like last line", |s| !s.lines().last().unwrap_or("").starts_with("[b"))
}

fn one_line_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9]{1,8}( [a-zA-Z0-9?\"°]{1,8}){0,3}"
}

prop_compose! {
    fn arb_signal(name: String, start: u16, length: u16, order: ByteOrder)
                 (signed in any::<bool>(),
                  factor in prop_oneof![Just(1.0), Just(0.5), Just(0.125), Just(0.01), Just(2.0), Just(0.000001), Just(123.456)],
                  offset in prop_oneof![Just(0.0), Just(-40.0), Just(1000.5)],
                  range in proptest::option::of((-1000.0f64..1000.0, 0.5f64..5000.0)),
                  unit in proptest::option::of(prop_oneof![Just("rpm"), Just("°C"), Just("km/h"), Just("%"), Just("Ω")]),
                  description in proptest::option::of(text()),
                  spn in proptest::option::of(1u32..524_287),
                  confidence in 0usize..4,
                  tags in proptest::collection::btree_set("[a-z]{1,6}", 0..3),
                  table in proptest::collection::btree_map(-4i64..40, one_line_text(), 0..4),
                  receivers in proptest::sample::subsequence(vec!["NodeA".to_string(), "NodeB".to_string()], 0..=2))
                 -> SignalAnnotation {
        let mut s = SignalAnnotation::new(name.clone(), start, length, order);
        s.signed = signed;
        s.factor = factor;
        s.offset = offset;
        if let Some((lo, span)) = range {
            s.min = Some(lo);
            s.max = Some(lo + span);
        }
        s.unit = unit.map(str::to_string);
        s.description = description;
        s.spn = spn;
        s.confidence = Confidence::from_index(confidence).unwrap();
        s.tags = tags;
        s.value_table = table;
        s.receivers = receivers;
        s
    }
}

/// Signals laid out on distinct bytes so they never overlap.
fn arb_signals(bytes: usize) -> impl Strategy<Value = Vec<SignalAnnotation>> {
    proptest::collection::vec((any::<bool>(), 1u16..=16, 0u16..8, any::<bool>()), 0..=(bytes / 2).min(6)).prop_flat_map(
        |specs| {
            let strategies: Vec<_> = specs
                .into_iter()
                .enumerate()
                .map(|(i, (motorola, length, bit, mux))| {
                    // Each signal owns bytes 2i and 2i+1.
                    let base = (i as u16) * 16;
                    let order = if motorola { ByteOrder::Motorola } else { ByteOrder::Intel };
                    let start = match order {
                        // LSB anywhere that keeps the field inside the pair.
                        ByteOrder::Intel => base + bit.min(16 - length),
                        // Motorola: LSB in the second byte so up to 16 bits fit.
                        ByteOrder::Motorola => {
                            if length <= 8 {
                                base + bit.min(8 - length.min(8))
                            } else {
                                base + 8 + (16 - length).min(bit)
                            }
                        }
                    };
                    let _ = mux;
                    arb_signal(format!("Sig{i}"), start, length, order)
                })
                .collect();
            strategies
        },
    )
}

prop_compose! {
    fn arb_message(fd: bool)
                  (name in proptest::option::of(ident()),
                   description in proptest::option::of(text()),
                   tags in proptest::collection::btree_set("[a-z]{1,6}", 0..3),
                   transmitter in proptest::option::of(prop_oneof![Just("NodeA"), Just("NodeB")]),
                   confidence in 0usize..4,
                   notes in proptest::collection::btree_map(0u8..8, one_line_text(), 0..3),
                   bit_notes in proptest::collection::btree_map((0u16..60, 1u16..4), one_line_text(), 0..2),
                   float in proptest::option::of((any::<bool>(), any::<bool>(), prop_oneof![Just(1.0), Just(0.01)])),
                   mut signals in arb_signals(if fd { 64 } else { 8 }))
                  -> MessageAnnotation {
        // The integer signals use the first twelve bytes; a float goes behind them where there is room.
        if let (true, Some((double, motorola, factor))) = (fd, float) {
            let length: u16 = if double { 64 } else { 32 };
            let (order, start) = if motorola {
                (ByteOrder::Motorola, 48 * 8 + length - 8)
            } else {
                (ByteOrder::Intel, 48 * 8)
            };
            let mut s = SignalAnnotation::new("Float", start, length, order);
            s.float = true;
            s.factor = factor;
            signals.push(s);
        }
        let mut m = MessageAnnotation {
            name,
            description,
            tags,
            transmitter: transmitter.map(str::to_string),
            confidence: Confidence::from_index(confidence).unwrap(),
            dlc: Some(if fd { 64 } else { 8 }),
            signals,
            ..Default::default()
        };
        for (byte, note) in notes {
            m.byte_notes.insert(BitSpan::byte(byte), note);
        }
        for ((start, len), note) in bit_notes {
            m.byte_notes.insert(BitSpan::bits(start, start + len - 1), note);
        }
        m
    }
}

fn arb_key() -> impl Strategy<Value = MessageKey> {
    (any::<bool>(), any::<bool>(), any::<u32>()).prop_map(|(ext, fd, id)| {
        if ext { MessageKey::extended(id & 0x1FFF_FFFF) } else { MessageKey::standard(id & 0x7FF) }.with_fd(fd)
    })
}

fn arb_project() -> impl Strategy<Value = Project> {
    (proptest::collection::btree_set(arb_key(), 0..6), any::<bool>())
        .prop_flat_map(|(keys, j1939)| {
            // The FD flag is part of the key but not of the DBC identifier:
            // keep at most one variant per identifier, as on a real bus.
            let mut seen = BTreeSet::new();
            let keys: Vec<MessageKey> = keys.into_iter().filter(|k| seen.insert((k.id, k.extended))).collect();
            let messages: Vec<_> = keys.iter().map(|k| arb_message(k.fd)).collect();
            (Just(keys), messages, Just(j1939))
        })
        .prop_map(|(keys, messages, j1939)| {
            let mut p = Project::new();
            p.dbc_settings.include_guesses = true;
            if j1939 {
                p.protocol = Protocol::J1939;
            }
            p.nodes = vec![
                NodeDef { name: "NodeA".into(), address: Some(0x11), ..Default::default() },
                NodeDef { name: "NodeB".into(), description: Some("second \"node\"".into()), ..Default::default() },
            ];
            let mut used = BTreeSet::new();
            for (i, (key, mut m)) in keys.into_iter().zip(messages).enumerate() {
                // Message names must be unique and must not look auto-generated.
                if let Some(n) = &mut m.name
                    && (n.starts_with("MSG_") || !used.insert(n.clone()))
                {
                    *n = format!("{n}_u{i}");
                    used.insert(n.clone());
                }
                p.messages.insert(key, m);
            }
            p.normalise();
            p
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn any_valid_project_round_trips(p in arb_project()) {
        let obs = BTreeMap::new();
        let out = match export(&ExportInput { project: &p, observed: &obs, filter_matches: None }) {
            Ok(out) => out,
            Err(r) => return Err(TestCaseError::fail(format!("export failed: {:?}", r.issues))),
        };
        prop_assert!(out.report.renames.is_empty(), "{:?}", out.report.renames);
        // The independent parser accepts it.
        prop_assert!(can_dbc::Dbc::try_from(out.text.as_str()).is_ok(), "can-dbc rejected:\n{}", out.text);
        let imp = import_bytes(&out.bytes, &ImportOptions::default()).map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
        prop_assert_eq!(&imp.messages, &p.messages, "\n{}", out.text);
        prop_assert_eq!(&imp.nodes, &p.nodes);
        if !p.messages.is_empty() || p.protocol == Protocol::J1939 {
            prop_assert_eq!(imp.protocol.is_some(), p.protocol == Protocol::J1939);
        }
        // Exporting what was imported gives byte-identical output.
        let mut again = p.clone();
        again.messages = imp.messages.clone();
        again.nodes = imp.nodes.clone();
        let out2 = export(&ExportInput { project: &again, observed: &obs, filter_matches: None }).unwrap();
        prop_assert_eq!(out.bytes, out2.bytes);
    }

    #[test]
    fn multiplexed_layouts_round_trip(values in proptest::collection::btree_set(0u32..16, 1..5)) {
        let mut p = Project::new();
        let mut m = MessageAnnotation { name: Some("Muxed".into()), dlc: Some(8), ..Default::default() };
        let mut selector = SignalAnnotation::new("Sel", 0, 4, ByteOrder::Intel);
        selector.multiplex = Some(Multiplex::Multiplexor);
        m.signals.push(selector);
        // All variants share the same bits; only the selector value differs.
        for v in &values {
            let mut s = SignalAnnotation::new(format!("V{v}"), 8, 16, ByteOrder::Intel);
            s.multiplex = Some(Multiplex::Multiplexed(*v));
            m.signals.push(s);
        }
        p.messages.insert(MessageKey::standard(0x321), m);
        let imp = round_trip(&p);
        prop_assert_eq!(&imp.messages, &p.messages);
    }
}
