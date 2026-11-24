//! J1939: identifier decomposition, grouping, transport collapsing, names, nodes.

mod common;

use cantilever_core::MessageKey;
use cantilever_core::project::Protocol;
use common::{Harness, data};

const EEC1: MessageKey = MessageKey::extended(0x0CF00400);
const CCVS_00: MessageKey = MessageKey::extended(0x18FEF100);
const CCVS_21: MessageKey = MessageKey::extended(0x18FEF121);

/// The table row of an identifier (the Inspector may mention the same ID).
fn row<'a>(screen: &'a str, id: &str) -> &'a str {
    let needle = format!("  {id} ");
    screen.lines().find(|l| l.contains(&needle)).unwrap_or_else(|| panic!("no row for {id} in\n{screen}"))
}

fn has_row(screen: &str, id: &str) -> bool {
    screen.lines().any(|l| l.contains(&format!("  {id} ")) || l.contains(&format!("· {id} ")))
}

fn j1939() -> Harness {
    let mut h = Harness::with(130, 40, &["j1939.log"]);
    h.command("protocol j1939");
    // With the Inspector, which is hidden until asked for; Esc gives the keys back to the table.
    h.keys("end i esc");
    h
}

#[test]
fn loading_a_29_bit_capture_suggests_j1939() {
    let mut h = Harness::new(130, 40);
    h.app.add_capture_path(&data("j1939.log"), None);
    h.app.wait_for_loads();
    assert!(
        h.status().contains("Loaded j1939: 112 frames, 11 IDs") && h.status().contains("looks like J1939"),
        "{}",
        h.status()
    );
    assert_eq!(h.app.project.protocol, Protocol::Raw, "only a suggestion");
    h.command("protocol j1939");
    assert_eq!(h.app.project.protocol, Protocol::J1939);
    assert!(h.app.dirty);
    assert!(h.screen().contains("J1939"));
    h.command("protocol can");
    assert!(h.status().contains("usage: :protocol raw|j1939"), "{}", h.status());
}

#[test]
fn columns_inspector_and_filters() {
    let mut h = j1939();
    let s = h.screen();
    assert!(s.contains("PGN   SA DA P"), "{s}");
    // PDU2 (no destination) and PDU1 (destination, PGN without the PS byte).
    let eec1 = row(&s, "0CF00400");
    assert!(eec1.contains("0F004 00 -- 3"), "{eec1}");
    let request = row(&s, "18EAFF21");
    assert!(request.contains("0EA00 21 FF 6") && request.contains("Request"), "{request}");
    // Protocol PGNs are named without any user table.
    assert!(s.lines().any(|l| l.contains("18EEFF00") && l.contains("AddressClaimed")), "{s}");

    h.app.sel_key = Some(CCVS_21);
    let s = h.screen();
    assert!(s.contains("PGN FEF1 (65265) SA 21 DA -- prio 6"), "{s}");
    h.keys("J");
    assert!(!h.screen().contains("PGN   SA DA P"));
    h.keys("J");

    for (expr, expect) in [
        ("pgn:0xFEF1", vec![0x18FEF100u32, 0x18FEF121]),
        ("pgn:65265 sa:0x21", vec![0x18FEF121]),
        ("da:0xFF sa:0x00", vec![0x18EEFF00, 0x1CEBFF00, 0x1CECFF00]),
        ("prio:<4", vec![0x0CF00400]),
    ] {
        h.command(&format!("filter {expr}"));
        let slots = h.app.strips()[0].clone();
        let mut ids: Vec<u32> = h.app.monitor_rows(&slots).iter().map(|r| r.key.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, expect, "{expr}");
    }
}

#[test]
fn grouping_by_pgn_with_folding() {
    let mut h = j1939();
    h.keys("G");
    let s = h.screen();
    assert!(s.contains("by PGN"), "{s}");
    // One parent row per PGN with a child row per source address.
    let parent = s.lines().find(|l| l.contains("PGN FEF1")).expect("group row");
    assert!(parent.contains("2 sources") && parent.contains("▾"), "{parent}");
    let lines: Vec<&str> = s.lines().collect();
    let at = lines.iter().position(|l| l.contains("PGN FEF1")).unwrap();
    assert!(lines[at + 1].contains("· 18FEF100") && lines[at + 2].contains("· 18FEF121"), "{s}");
    // The parent shows the combined count (40 + 20 frames).
    assert!(parent.contains("    60 "), "{parent}");
    assert!(s.lines().any(|l| l.contains("PGN F004") && l.contains("1 source ")), "{s}");
    // Fold from a child: the cursor moves to the parent and the children disappear.
    h.app.sel_key = Some(CCVS_21);
    h.app.playback.on_group = None;
    h.keys("z");
    let s = h.screen();
    assert!(s.contains("▸ PGN FEF1") && !has_row(&s, "18FEF121"), "{s}");
    assert_eq!(h.app.playback.on_group, Some(0xFEF1));
    h.keys("z");
    assert!(has_row(&h.screen(), "18FEF121"));
    // Navigation walks parents and children alike.
    h.keys("pageup down");
    let slots = h.app.strips()[0].clone();
    let rows = h.app.monitor_rows(&slots);
    assert_eq!(h.app.monitor_cursor(&rows), Some(1));
    h.keys("G");
    assert!(!h.screen().contains("PGN FEF1"));
}

#[test]
fn trace_collapses_transport_sessions() {
    let mut h = j1939();
    h.keys("v");
    h.screen();
    let cap = h.app.capture(0).unwrap().clone();
    let analysis = h.app.j1939(0).unwrap();
    assert_eq!(analysis.messages.len(), 2);
    assert_eq!(analysis.claims.len(), 2);
    // 3 BAM frames and 4 RTS/CTS frames hide behind two reassembled entries.
    let hidden = (4 - 1) + (5 - 1);
    assert_eq!(h.app.slots[0].trace.len(&cap), cap.frames.len() - hidden);
    h.command("filter pgn:0xFECA | pgn:0xD300");
    // The Inspector shows the whole reassembled payload of the row under the cursor. Until the cursor
    // is moved the selected message is another one, so it says whose payload that is.
    let s = h.screen();
    assert!(s.contains("Reassembled 0x1CD30021 at 1.030000") && s.contains("000: A1 A2 A3 A4 A5 A6 A7 A8 A9"), "{s}");
    h.keys("up");
    let s = h.screen();
    assert!(s.contains("Reassembled at 0.680000 · 17 bytes") && s.contains("00A: 0B 0C 0D 0E 0F 10 11"), "{s}");
    // A narrow table row cuts long payloads visibly.
    assert!(s.lines().any(|l| l.contains("1CFECA00") && l.contains('…')), "{s}");
    h.keys("i");
    let s = h.screen();
    let rows: Vec<&str> = s.lines().filter(|l| l.contains("can0")).collect();
    assert_eq!(rows.len(), 2, "{s}");
    // BAM: PGN 0xFECA from 0x00 to everyone, 17 bytes, shown in full.
    assert!(rows[0].contains("TP ×4") && rows[0].contains("1CFECA00") && rows[0].contains(" 17 "), "{}", rows[0]);
    assert!(rows[0].contains("01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 0F 10"), "{}", rows[0]);
    // RTS/CTS: PGN 0xD300 from 0x21 to 0x00, 9 bytes.
    assert!(
        rows[1].contains("TP ×5") && rows[1].contains("1CD30021") && rows[1].contains("A1 A2 A3 A4 A5 A6 A7 A8 A9"),
        "{}",
        rows[1]
    );
    // The raw transport frames match neither PGN.
    h.command("filter pgn:0xEC00 | pgn:0xEB00");
    assert_eq!(h.screen().lines().filter(|l| l.contains("can0")).count(), 0);

    // With collapsing off the individual frames are back.
    h.command("tp off");
    let s = h.screen();
    assert_eq!(s.lines().filter(|l| l.contains("can0")).count(), 9, "{s}");
    assert!(s.contains("TP.CM") && s.contains("TP.DT"), "{s}");
    h.command("filter");
    h.screen();
    assert_eq!(h.app.slots[0].trace.len(&cap), cap.frames.len());
    h.command("tp on");
    // Raw mode never collapses.
    h.command("protocol raw");
    h.screen();
    assert_eq!(h.app.slots[0].trace.len(&cap), cap.frames.len());
}

#[test]
fn address_claims_become_nodes() {
    let mut h = j1939();
    h.command("claims");
    let s = h.screen();
    assert!(s.contains("J1939 address claims"), "{s}");
    assert!(s.contains("SA 0x00  NAME 0x8000210004200001") && s.contains("SA 0x21  NAME 0x0001330008600002"), "{s}");
    assert!(s.contains("2 reassembled messages, 0 incomplete"), "{s}");
    h.keys("esc");
    // Annotated messages get their transmitter from the claimed address.
    h.app.sel_key = Some(CCVS_21);
    h.keys("n").text("Speed21").keys("enter");
    h.command("j1939-nodes");
    assert_eq!(h.app.project.nodes.len(), 2);
    let node = h.app.project.node("ECU_21").unwrap();
    assert_eq!(node.address, Some(0x21));
    assert_eq!(node.j1939_name, Some(0x0001_3300_0860_0002));
    assert_eq!(h.app.project.annotation(CCVS_21).unwrap().transmitter.as_deref(), Some("ECU_21"));
    h.command("j1939-nodes");
    assert!(h.status().contains("already match"), "{}", h.status());
    // One undo removes the nodes and the transmitter.
    h.keys("u");
    assert!(h.app.project.nodes.is_empty());
}

#[test]
fn name_table_labels_messages_and_prefills_signals() {
    let mut h = j1939();
    h.command("apply-names");
    assert!(h.status().contains("load a name table first"), "{}", h.status());
    h.command(&format!("names {}", data("j1939_names.csv").display()));
    assert!(h.status().contains("Loaded 3 PGN names and SPNs for 2 PGNs"), "{}", h.status());
    assert!(h.app.project.j1939_names.is_some());
    // Names from the table show as hints before anything is annotated.
    let s = h.screen();
    assert!(row(&s, "0CF00400").contains("Engine Controller 1"), "{s}");
    assert!(h.app.project.messages.is_empty());

    h.app.sel_key = Some(EEC1);
    h.command("apply-names");
    let m = h.app.project.annotation(EEC1).unwrap();
    assert_eq!(m.name.as_deref(), Some("Engine_Controller_1"));
    let speed = m.signal("Engine_Speed").unwrap();
    assert_eq!((speed.start_bit, speed.length, speed.factor, speed.spn), (24, 16, 0.125, Some(190)));
    assert_eq!(speed.unit.as_deref(), Some("rpm"));
    // Decoded live in the Inspector and, given the room, in the monitor.
    let s = h.screen();
    assert!(s.contains("Engine_Speed 24|16@1+") && s.contains("= 839 rpm"), "{s}");
    h.keys("i");
    let s = h.screen();
    assert!(s.contains("Engine_Speed=839 rpm"), "{s}");
    h.keys("i");

    h.command("apply-names all");
    assert_eq!(h.app.project.name(CCVS_00), Some("Cruise_And_Vehicle_Speed"));
    assert_eq!(
        h.app.project.name(CCVS_21),
        Some("Cruise_And_Vehicle_Speed_21"),
        "names stay unique per source address"
    );
    assert!(h.status().contains("Labelled 2 messages"), "{}", h.status());
    h.command("names /no/such.csv");
    assert!(h.status().contains("/no/such.csv"), "{}", h.status());
}

#[test]
fn apply_to_pgn_copies_an_annotation_across_source_addresses() {
    let mut h = j1939();
    h.app.sel_key = Some(CCVS_00);
    h.keys("P");
    assert!(h.status().contains("Annotate this message first"), "{}", h.status());
    h.keys("n").text("VehicleSpeed").keys("enter t").text("drive").keys("enter");
    h.keys("S ctrl-u").text("Speed").keys("down ctrl-u").text("8").keys("down ctrl-u").text("16").keys("enter");
    h.keys("P");
    assert!(h.status().contains("Copied the annotation to 1 other IDs"), "{}", h.status());
    let other = h.app.project.annotation(CCVS_21).unwrap();
    assert_eq!(other.name.as_deref(), Some("VehicleSpeed_21"));
    assert!(other.tags.contains("drive"));
    assert_eq!(other.signals[0].name, "Speed");
    h.keys("P");
    assert!(h.status().contains("No other IDs with this PGN"), "{}", h.status());
    h.keys("u");
    assert!(h.app.project.annotation(CCVS_21).is_none());
}

#[test]
fn j1939_export_carries_protocol_attributes() {
    let mut h = j1939();
    h.command(&format!("names {}", data("j1939_names.csv").display()));
    h.command("apply-names all");
    h.command("j1939-nodes");
    let out = std::env::temp_dir().join(format!("cantilever-j1939-{}.dbc", std::process::id()));
    h.command(&format!("export dbc {}", out.display()));
    h.keys("w"); // accept warnings, if any
    let text = std::fs::read_to_string(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    assert!(text.contains("BA_ \"ProtocolType\" \"J1939\";"), "{text}");
    assert!(text.contains(&format!("BA_ \"VFrameFormat\" BO_ {} 3;", 0x0CF00400u32 | 0x8000_0000)), "{text}");
    assert!(text.contains("BA_ \"SPN\" SG_ 2364539904 Engine_Speed 190;"), "{text}");
    assert!(text.contains("BA_ \"NmStationAddress\" BU_ ECU_21 33;"), "{text}");
    assert!(text.contains("BA_ \"NmJ1939IdentityNumber\" BU_ ECU_21 2;"), "{text}");
    assert!(text.contains("BO_ 2364539904 Engine_Controller_1: 8 ECU_00"), "{text}");
}
