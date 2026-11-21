//! Fuzz DBC import: arbitrary bytes must be rejected or imported, never crash.
//!
//! Run with `cargo +nightly fuzz run import_dbc fuzz/corpus/import_dbc crates/cantilever-dbc/tests/data`
//! from the repository root (new inputs go to the first directory).
#![no_main]

use cantilever_dbc::{ImportOptions, import_bytes};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = import_bytes(data, &ImportOptions::default());
});
