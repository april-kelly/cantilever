//! Property tests for J1939 trouble codes: tables that are written read
//! back, no text makes the reader panic, and a scan that is continued as a
//! capture grows finds what a scan of the whole capture finds.

use cantilever_core::capture::{Capture, CaptureBuilder, CaptureId, FrameBatch};
use cantilever_core::dtc::{Dm, Dtc, DtcAnalysis, DtcTable, Seen, TableRow, parse_report, read_table, write_table};
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::{J1939Analysis, J1939Id, PGN_TP_CM, PGN_TP_DT};
use cantilever_core::project::{DtcDef, DtcId, MAX_SPN};
use proptest::prelude::*;

/// Text as a person might put it in a cell: letters, what CSV has to quote,
/// and characters outside ASCII.
fn words() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            "[a-zA-Z0-9]{1,8}".prop_map(String::from),
            Just(",".to_string()),
            Just(";".to_string()),
            Just("\"".to_string()),
            Just("\"\"".to_string()),
            Just("°C".to_string()),
            Just("'".to_string()),
            Just("#".to_string()),
        ],
        1..6,
    )
    .prop_map(|parts| parts.join(" "))
}

/// A description: one or more lines of words.
fn description() -> impl Strategy<Value = String> {
    proptest::collection::vec(words(), 1..4).prop_map(|lines| lines.join("\n"))
}

fn table() -> impl Strategy<Value = DtcTable> {
    let names = proptest::collection::btree_map(1u32..=MAX_SPN, words(), 0..6);
    let code = (1u32..=MAX_SPN, 0u8..=31, proptest::option::of(words()), proptest::option::of(description()));
    let codes = proptest::collection::vec(code, 0..8);
    (names, codes).prop_map(|(spn_names, codes)| {
        let codes = codes
            .into_iter()
            .filter(|(_, _, name, description)| name.is_some() || description.is_some())
            .map(|(spn, fmi, name, description)| (DtcId::new(spn, fmi), DtcDef { name, description }))
            .collect();
        DtcTable { spn_names, codes }
    })
}

/// The rows a table is written as: its codes, each with the name of its
/// SPN, and the SPNs that have a name and no code.
fn rows_of(table: &DtcTable, seen: bool) -> Vec<TableRow> {
    let mut rows = Vec::new();
    for (spn, name) in &table.spn_names {
        if !table.codes.keys().any(|id| id.spn == *spn) {
            rows.push(TableRow { spn: *spn, spn_name: name.clone(), ..Default::default() });
        }
    }
    for (id, def) in &table.codes {
        rows.push(TableRow {
            spn: id.spn,
            fmi: Some(id.fmi),
            spn_name: table.spn_names.get(&id.spn).cloned().unwrap_or_default(),
            name: def.name.clone().unwrap_or_default(),
            description: def.description.clone().unwrap_or_default(),
            // What a capture had of the code is written too, and passed over when the table is read.
            seen: seen.then(|| Seen {
                capture: "drive, \"day\" 2".into(),
                sa: id.fmi,
                ecu_name: "Engine; main".into(),
                listed_as: "active + previously active".into(),
                count: Some(id.fmi),
                first_ts_us: id.spn as u64,
                last_ts_us: id.spn as u64 * 3,
                reports: 7,
                lamps: "red stop on, amber warning on".into(),
            }),
        });
    }
    rows
}

proptest! {
    #[test]
    fn a_table_that_is_written_reads_back(table in table(), seen in any::<bool>()) {
        let text = write_table(&rows_of(&table, seen));
        let read = read_table(&text);
        if table.is_empty() {
            // Nothing but a heading: there is nothing to read, and that is said.
            prop_assert!(read.is_err());
        } else {
            let read = read.unwrap();
            prop_assert!(read.skipped.is_empty(), "{:?}\n{text}", read.skipped);
            prop_assert_eq!(&read.table, &table, "{}", text);
        }
        // The same with the line ends another program may write it with, inside the cells too.
        if let Ok(read) = read_table(&text.replace('\n', "\r\n")) {
            prop_assert_eq!(&read.table, &table);
        }
    }

    #[test]
    fn no_text_makes_the_reader_panic(text in "\\PC*", lines in proptest::collection::vec("[0-9a-zx,;\"\t .-]{0,24}", 0..8)) {
        let _ = read_table(&text);
        let _ = read_table(&lines.join("\n"));
        let _ = read_table(&format!("spn,fmi,name,description\n{}", lines.join("\n")));
        let _ = read_table(&format!("spn;fmi;spn_name\r\n{}", lines.join("\r\n")));
    }

    #[test]
    fn codes_and_reports_survive_any_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..40), spn in 0u32..=MAX_SPN, fmi in 0u8..=31, count in proptest::option::of(0u8..=126), cm in any::<bool>()) {
        let dtc = Dtc { spn, fmi, count, cm };
        prop_assert_eq!(Dtc::from_bytes(dtc.to_bytes()), dtc);
        // Whatever a message holds, it is read as lamps and whole codes, or as nothing.
        match parse_report(&bytes) {
            Some((_, codes)) => prop_assert!(codes.len() <= bytes.len().saturating_sub(2) / 4),
            None => prop_assert!(bytes.len() < 2),
        }
    }
}

/// One diagnostic message of a made-up bus: who sends which list, and with which codes.
#[derive(Debug, Clone)]
struct Report {
    sa: u8,
    dm: Dm,
    codes: Vec<(u32, u8)>,
    /// Other traffic before it.
    noise: u8,
}

fn report() -> impl Strategy<Value = Report> {
    let dm = prop_oneof![Just(Dm::Dm1), Just(Dm::Dm1), Just(Dm::Dm2), Just(Dm::Dm27)];
    // Few ECUs and few codes, so that lists repeat, grow and shrink.
    let codes = proptest::collection::vec((1u32..5, 0u8..3), 0..4);
    (0u8..3, dm, codes, 0u8..3).prop_map(|(sa, dm, codes, noise)| Report { sa, dm, codes, noise })
}

/// Put the reports on a bus a millisecond apart: a list of at most one code
/// in a frame, a longer one announced and sent in packets.
fn bus(reports: &[Report]) -> Capture {
    let key = |pgn: u32, sa: u8| MessageKey::extended(J1939Id::build(6, pgn, 0xFF, sa));
    let mut b = CaptureBuilder::new();
    let mut ts = 0u64;
    let mut next = || {
        ts += 1000;
        ts
    };
    for r in reports {
        for _ in 0..r.noise {
            b.data(next(), MessageKey::extended(0x18FE_F100), &[r.sa; 8]);
        }
        let mut data = vec![0x04, 0xFF];
        for &(spn, fmi) in &r.codes {
            data.extend(Dtc { spn, fmi, count: Some(1), cm: false }.to_bytes());
        }
        if data.len() <= 8 {
            data.resize(8, if r.codes.is_empty() { 0x00 } else { 0xFF });
            b.data(next(), key(r.dm.pgn(), r.sa), &data);
            continue;
        }
        let packets = data.len().div_ceil(7);
        let pgn = r.dm.pgn().to_le_bytes();
        let announce = [32, data.len() as u8, 0, packets as u8, 0xFF, pgn[0], pgn[1], pgn[2]];
        b.data(next(), key(PGN_TP_CM, r.sa), &announce);
        for (n, chunk) in data.chunks(7).enumerate() {
            let mut packet = vec![n as u8 + 1];
            packet.extend(chunk);
            packet.resize(8, 0xFF);
            b.data(next(), key(PGN_TP_DT, r.sa), &packet);
        }
    }
    b.build(CaptureId(1), "bus")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_scan_that_is_continued_finds_what_a_scan_of_everything_finds(
        reports in proptest::collection::vec(report(), 0..40),
        chunk in 1usize..20,
    ) {
        let full = bus(&reports);
        let whole = DtcAnalysis::analyze(&full, &J1939Analysis::analyze(&full));
        // Every code that was listed is in an episode of its ECU and list, and no other is.
        for r in &reports {
            for &(spn, fmi) in &r.codes {
                let found = whole.episodes.iter().any(|e| (e.sa, e.dm, e.spn, e.fmi) == (r.sa, r.dm, spn, fmi));
                prop_assert!(found, "SPN {spn} FMI {fmi} of {:02X} in {:?}", r.sa, r.dm);
            }
        }
        for e in &whole.episodes {
            prop_assert!(e.first_ts_us <= e.last_ts_us && e.reports >= 1);
            prop_assert!(e.ended.is_none_or(|(end, _)| end > e.last_ts_us));
        }
        // An ECU is known as a sender for every kind of list it sent, however short.
        for r in &reports {
            prop_assert!(whole.senders.contains_key(&(r.sa, r.dm)));
        }

        let mut live = Capture::live(full.id, &full.label, full.path.clone(), "can0");
        let (mut transport, mut scan) = (J1939Analysis::default(), DtcAnalysis::default());
        let mut batch = FrameBatch::new();
        for frames in full.frames.chunks(chunk) {
            batch.clear();
            for f in frames {
                batch.push(full.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, full.data(f));
            }
            live.append(&batch);
            transport.extend(&live);
            scan.extend(&live, &transport);
        }
        prop_assert_eq!(scan, whole);
    }
}
