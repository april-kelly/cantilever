//! Fuzz the candump parser and everything built from its output.
//!
//! Run with `cargo +nightly fuzz run parse_log fuzz/corpus/parse_log tests/data`
//! from the repository root (new inputs go to the first directory).
#![no_main]

use cantilever_core::capture::{Capture, CaptureId};
use cantilever_core::j1939::J1939Analysis;
use cantilever_core::parser::{ParseOptions, parse_bytes};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let parsed = parse_bytes(data, &ParseOptions::default());
    for f in &parsed.frames {
        assert!(f.data_off as usize + f.payload_len() <= parsed.payload.len());
    }
    // Index, statistics, checkpoints and protocol analysis must cope with any accepted log.
    let capture = Capture::from_parsed(CaptureId(0), "fuzz", parsed);
    let mut cursors = Vec::new();
    capture.cursors_at(capture.frames.len(), &mut cursors);
    let _ = J1939Analysis::analyze(&capture);
});
