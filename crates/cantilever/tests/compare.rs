//! Compare view: table, presets, sorting, reference, message diff.

mod common;

use cantilever::app::{CompareSort, Focus, View};
use cantilever_core::MessageKey;
use cantilever_core::compare::{CompareBy, RowKey};
use common::Harness;

const BRAKE: MessageKey = MessageKey::standard(0x1A0);
const LAMP: MessageKey = MessageKey::standard(0x2F0);
const IDLE_ONLY: MessageKey = MessageKey::standard(0x4B0);

fn compare() -> Harness {
    let mut h = Harness::with(120, 34, &["idle.log", "brake.log"]);
    h.keys("2");
    h
}

fn row_ids(h: &mut Harness) -> Vec<String> {
    let rows = h.app.compare_rows();
    let table = h.app.compare.table.as_ref().unwrap();
    rows.iter()
        .map(|&i| match table.rows[i].key {
            RowKey::Message(k) => k.id_hex(),
            RowKey::Pgn(p) => format!("PGN{p:X}"),
        })
        .collect()
}

#[test]
fn summary_and_table() {
    let mut h = compare();
    assert_eq!(h.app.view, View::Compare);
    let s = h.screen();
    // Summary header per capture.
    assert!(s.contains("● idle         REF 00:04.997  1125 frames  6 IDs  load ?  errors 0  only here: 1"), "{s}");
    assert!(s.contains("● brake            00:04.998  1202 frames  6 IDs  load ?  errors 0  only here: 1"), "{s}");
    assert!(s.contains("in all: 5 · in some: 0 · showing 7/7 · All · sort: diff score · by ID"), "{s}");
    // Both capture groups fit, so the Inspector steps aside.
    assert!(s.contains("● idle (ref)") && s.contains("● brake") && !s.contains("Inspector"), "{s}");
    assert!(s.contains("Count") && s.contains("ΔHz%") && s.contains("Jitter") && s.contains("Uniq"), "{s}");
    // Default order: most different first. IDs unique to one capture lead.
    let ids = row_ids(&mut h);
    assert_eq!(&ids[..2], &["2F0", "4B0"]);
    assert_eq!(ids[2], "18FEF100", "static in idle, moving in brake");
    assert_eq!(ids.len(), 7);
    let lamp = s.lines().find(|l| l.contains(" 2F0 ")).unwrap();
    assert!(lamp.contains("·●") && lamp.contains("— absent") && lamp.trim_end().ends_with("50 ┃"), "{lamp}");
    let brake = s.lines().find(|l| l.contains(" 1A0 ")).unwrap();
    assert!(brake.contains("●●") && brake.contains("250") && brake.contains("ref"), "{brake}");
    // The first row is selected.
    assert_eq!(h.app.sel_key, Some(LAMP));
}

#[test]
fn bus_load_uses_the_per_capture_bitrate() {
    let mut h = compare();
    h.command("bitrate 1 500k");
    let s = h.screen();
    let idle = s.lines().find(|l| l.contains("● idle ")).unwrap();
    let brake = s.lines().find(|l| l.contains("● brake ")).unwrap();
    assert!(idle.contains("load ") && !idle.contains("load ?"), "{idle}");
    assert!(brake.contains("load ?"), "unset bitrate stays unknown: {brake}");
    let load: f64 = idle.split("load ").nth(1).unwrap().split('%').next().unwrap().parse().unwrap();
    // About 225 frames/s of ~115 bits on a 500 kbit/s bus.
    assert!((4.0..8.0).contains(&load), "{load}");
    h.command("bitrate brake 250kbit");
    assert_eq!(h.app.project.captures[1].bitrate, Some(250_000));
    h.command("bitrate 1 fast");
    assert!(h.status().contains("not a bitrate"), "{}", h.status());
}

#[test]
fn presets_filter_rows() {
    let mut h = compare();
    h.keys("F");
    assert!(h.screen().contains("Only in one capture"));
    assert_eq!(row_ids(&mut h), vec!["2F0", "4B0"]);
    h.keys("F");
    assert_eq!(row_ids(&mut h), vec!["2F0"], "missing from the reference (idle)");
    h.keys("F");
    let ids = row_ids(&mut h);
    assert!(
        ids.contains(&"1A0".to_string()) && ids.contains(&"18FEF100".to_string()) && !ids.contains(&"3E8".to_string()),
        "{ids:?}"
    );
    h.keys("F");
    assert!(h.screen().contains("Rate changed > 10%"));
    assert!(row_ids(&mut h).is_empty(), "rates are the same in both captures");
    h.keys("F");
    assert!(h.screen().contains("Bits differ"));
    let ids = row_ids(&mut h);
    assert!(ids.contains(&"1A0".to_string()) && !ids.contains(&"3E8".to_string()), "{ids:?}");
    h.keys("F");
    assert_eq!(row_ids(&mut h).len(), 7);
    // The text filter applies here too.
    h.keys("/").text("id:0x100-0x4FF").keys("enter");
    assert_eq!(row_ids(&mut h), vec!["2F0", "4B0", "1A0", "3E8"]);
    assert!(h.screen().contains("showing 4/7"));
}

#[test]
fn sorting_and_reference() {
    let mut h = compare();
    h.keys("s");
    assert_eq!(h.app.compare.sort, CompareSort::Id);
    assert_eq!(row_ids(&mut h), vec!["0C9", "1A0", "2F0", "3E8", "4B0", "0CF00400", "18FEF100"]);
    h.keys("r");
    assert_eq!(row_ids(&mut h)[0], "18FEF100");
    h.keys("s s"); // name, then count of the cursor capture
    assert_eq!(h.app.compare.sort, CompareSort::Count);
    assert_eq!(row_ids(&mut h)[0], "0C9", "most frames in idle");
    // Per-capture sorts follow the column cursor.
    h.keys("l");
    assert_eq!(h.app.compare.col, 1);
    h.keys("s"); // rate
    assert_eq!(row_ids(&mut h)[0], "0C9");
    for _ in 0..4 {
        h.keys("s");
    }
    assert_eq!(h.app.compare.sort, CompareSort::Score);

    // R makes the capture under the column cursor the reference.
    h.keys("R");
    assert!(h.status().contains("Reference capture: brake"), "{}", h.status());
    let s = h.screen();
    assert!(s.contains("● brake (ref)") && s.contains("● brake        REF"), "{s}");
    // Presets follow the reference: now 4B0 is the one missing from it.
    h.keys("F F");
    assert_eq!(row_ids(&mut h), vec!["4B0"]);
    h.keys("h");
    assert_eq!(h.app.compare.col, 0);
}

#[test]
fn csv_export_and_clipboard() {
    let mut h = compare();
    h.keys("F y");
    let csv = h.app.clipboard.clone().expect("copied");
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "header + the two rows of the preset");
    assert!(lines[0].starts_with("id,name,tags,idle present,idle count"));
    assert!(lines[1].starts_with("0x2F0,,,0,"));
    assert!(h.status().contains("Copied 2 rows"), "{}", h.status());
    let path = std::env::temp_dir().join(format!("cantilever-compare-{}.csv", std::process::id()));
    h.command(&format!("export compare {}", path.display()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), csv);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn jump_to_playback_selects_and_filters() {
    let mut h = compare();
    h.keys("down down down");
    assert_eq!(h.app.sel_key, Some(BRAKE));
    h.keys("p");
    assert_eq!(h.app.view, View::Playback);
    assert_eq!(h.app.filter.source(), "id:0x1A0");
    assert_eq!(h.app.sel_key, Some(BRAKE));
    let s = h.screen();
    assert!(s.contains("· 1/6") && s.contains(" 1A0 "), "{s}");
    // An ID that only exists in the other capture switches to it.
    h.command("filter");
    h.keys("2 home p");
    assert_eq!(h.app.sel_key, Some(LAMP));
    assert_eq!(h.app.label(h.app.current), "brake");
}

#[test]
fn message_diff_detail() {
    let mut h = compare();
    h.keys("down down down enter");
    let s = h.screen();
    assert!(
        s.contains("Message diff · 0x1A0") && s.contains("score 9 (presence 0 · rate 0.00 · dlc 0.00 · bits 0.36)"),
        "{s}"
    );
    // One panel per capture with heat map, byte ranges, period histogram, sparkline, top payloads.
    assert!(s.contains("● idle") && s.contains("● brake"), "{s}");
    assert!(s.contains("7 6 5 4 3 2 1 0") && s.contains("periods") && s.contains("top payloads"), "{s}");
    assert!(s.contains("00–B4 ×"), "pedal byte range in brake\n{s}");
    assert!(s.contains("00–FF ×250"), "counter byte\n{s}");
    assert!(s.contains("byte 0"), "sparkline of the cursor byte\n{s}");
    // The Inspector gives way to the detail.
    assert!(!s.contains("Inspector"));

    // Select the pedal byte (differs between captures) and create a signal from it.
    h.keys("down V");
    assert!(h.screen().contains("selected 8 bits as Intel 8|8"), "{}", h.screen());
    h.keys("S");
    assert!(h.screen().contains("New signal · 0x1A0"));
    h.keys("ctrl-u").text("Pedal").keys("enter");
    let m = h.app.project.annotation(BRAKE).unwrap();
    assert_eq!((m.signals[0].name.as_str(), m.signals[0].start_bit, m.signals[0].length), ("Pedal", 8, 8));
    // The sparkline now follows the signal under the cursor.
    assert!(h.screen().contains("Pedal   "), "{}", h.screen());
    // A note from the diff view.
    h.keys("down down d").text("counter").keys("enter");
    assert!(h.app.project.annotation(BRAKE).unwrap().byte_notes.values().any(|n| n == "counter"));
    // Table keys do not leak through; Esc returns to the table.
    h.keys("F s R");
    assert_eq!(h.app.compare.preset, 0);
    assert_eq!(h.app.compare.sort, CompareSort::Score);
    h.keys("esc");
    assert!(h.app.compare.detail.is_none());
    assert!(h.screen().contains("┏ Compare"));
}

#[test]
fn diff_of_a_message_missing_from_one_capture() {
    let mut h = compare();
    h.keys("enter");
    let s = h.screen();
    assert!(s.contains("Message diff · 0x2F0") && s.contains("not present"), "{s}");
    assert!(s.contains("score 50 (presence 1"), "{s}");
    h.keys("esc down enter");
    assert!(h.screen().contains("Message diff · 0x4B0"));
    assert_eq!(h.app.sel_key, Some(IDLE_ONLY));
}

#[test]
fn annotation_keys_work_in_compare() {
    let mut h = compare();
    h.keys("t").text("lamp").keys("enter n").text("BrakeLamp").keys("enter");
    assert_eq!(h.app.project.name(LAMP), Some("BrakeLamp"));
    assert!(h.app.project.annotation(LAMP).unwrap().tags.contains("lamp"));
    let s = h.screen();
    assert!(s.lines().any(|l| l.contains(" 2F0 ") && l.contains("BrakeLamp")), "{s}");
    // Sort by name: named rows first.
    h.keys("s s");
    assert_eq!(h.app.compare.sort, CompareSort::Name);
    assert_eq!(row_ids(&mut h)[0], "2F0");
    // Filter on the tag.
    h.command("filter tag:lamp");
    assert_eq!(row_ids(&mut h), vec!["2F0"]);
    // The Inspector is hidden until asked for: Tab has only the table to go to.
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(!h.screen().contains("Inspector"));
    // Opened (i), it has the keys and shows the selection; Tab goes to the table and back.
    h.keys("i");
    assert_eq!(h.app.focus, Focus::Inspector);
    assert!(h.screen().contains("0x2F0 BrakeLamp"));
    // Beside two captures a screen of 120 columns has no room to keep it: it is there while it has the keys.
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(!h.screen().contains("Inspector"));
    h.keys("tab");
    assert_eq!(h.app.focus, Focus::Inspector);
    assert!(h.screen().contains("Inspector"));
    // i closes it and gives the keys back; i again opens it with the keys.
    h.keys("i");
    assert_eq!(h.app.focus, Focus::Main(0));
    assert!(!h.screen().contains("Inspector"));
    h.keys("i");
    assert_eq!(h.app.focus, Focus::Inspector);
    assert!(h.screen().contains("0x2F0 BrakeLamp"));
}

#[test]
fn three_captures_scroll_horizontally() {
    let mut h = Harness::with(100, 30, &["idle.log", "brake.log", "mixed.log"]);
    h.keys("2");
    let s = h.screen();
    let groups = s.lines().find(|l| l.contains("● idle (ref)")).unwrap();
    assert!(groups.contains("● brake") && !groups.contains("mixed"), "{s}");
    assert!(groups.contains('▸'), "more columns to the right\n{s}");
    h.keys("l l");
    let s = h.screen();
    let groups = s.lines().find(|l| l.contains('◂')).expect("scrolled marker");
    assert!(groups.contains("● brake") && groups.contains("● mixed") && !groups.contains("idle"), "{s}");
    assert_eq!(h.app.compare.col, 2);
    // Presence column still shows all three.
    assert!(s.lines().any(|l| l.contains(" 123 ") && l.contains("··●")), "{s}");
}

#[test]
fn compare_by_pgn() {
    let mut h = Harness::with(140, 34, &["j1939.log", "brake.log"]);
    h.keys("2");
    assert_eq!(h.app.compare.by, CompareBy::Id);
    let by_id = row_ids(&mut h).len();
    h.command("compare-by pgn");
    assert_eq!(h.app.compare.by, CompareBy::Pgn);
    let ids = row_ids(&mut h);
    assert!(ids.len() < by_id, "{ids:?}");
    // 0x18FEF100 and 0x18FEF121 (j1939.log) and 0x18FEF100 (brake.log) are one row now.
    assert_eq!(ids.iter().filter(|i| *i == "PGNFEF1").count(), 1, "{ids:?}");
    let s = h.screen();
    assert!(s.contains("by PGN") && s.contains("PGN FEF1"), "{s}");
    // 11-bit IDs keep their own rows.
    assert!(ids.contains(&"1A0".to_string()));
    // G toggles back.
    h.keys("G");
    assert_eq!(h.app.compare.by, CompareBy::Id);
}
