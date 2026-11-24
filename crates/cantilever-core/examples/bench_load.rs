//! Time the core operations against the performance targets of the specification.
//!
//! Usage: cargo run --release -p cantilever-core --example bench_load -- [<file>...]
//!
//! Per file: parse, full load, random seeks, J1939 analysis, interface split,
//! log export, and the same frames taken in as a live capture would take them.
//! Without files, only the synthetic comparison benchmark runs (5 captures ×
//! 2000 IDs).

use std::sync::Arc;
use std::time::{Duration, Instant};

use cantilever_core::capture::{CaptureBuilder, CaptureId, FrameBatch, LoadOptions, parse_file};
use cantilever_core::compare::{CompareBy, DiffWeights, compare};
use cantilever_core::frame::MessageKey;
use cantilever_core::j1939::J1939Analysis;
use cantilever_core::playback::{CaptureSource, Engine, FrameSource};
use cantilever_core::{Capture, load_capture};

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Deterministic xorshift generator; no dependency needed for a benchmark.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A figure of `/proc/self/status`, in MB.
fn status_mb(field: &str) -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(field))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

fn peak_rss_mb() -> Option<f64> {
    status_mb("VmHWM:")
}

fn bench_file(i: usize, path: &std::path::Path) {
    let t = Instant::now();
    let (parsed, size, _) = parse_file(path, &LoadOptions::default(), None).expect("parse");
    let t_parse = t.elapsed();
    let frames = parsed.frames.len();
    drop(parsed);
    let mb = size as f64 / 1e6;

    let t = Instant::now();
    let cap: Capture = load_capture(path, CaptureId(i as u32), &LoadOptions::default(), None).expect("load");
    let t_load = t.elapsed();
    println!("{}", path.display());
    println!(
        "  {mb:.1} MB, {frames} frames, {} IDs, {} interfaces, {} malformed lines",
        cap.key_count(),
        cap.interfaces.len(),
        cap.parse_error_count
    );
    println!("  parse + hash        {:>9.1} ms  ({:.0} MB/s)", ms(t_parse), mb / t_parse.as_secs_f64());
    println!("  full load           {:>9.1} ms  ({:.0} MB/s)", ms(t_load), mb / t_load.as_secs_f64());
    if let Some(rss) = peak_rss_mb() {
        println!(
            "  peak memory         {rss:>9.1} MB  ({:.1} bytes/frame)",
            rss * 1024.0 * 1024.0 / frames.max(1) as f64
        );
    }

    let cap = Arc::new(cap);
    let mut engine = Engine::new(vec![Box::new(CaptureSource::new(cap.clone(), 0)) as Box<dyn FrameSource>]);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut total, mut worst) = (Duration::ZERO, Duration::ZERO);
    let n = 2000;
    for _ in 0..n {
        let target = rng.next() % cap.duration_us.max(1);
        let t = Instant::now();
        engine.seek(target);
        let dt = t.elapsed();
        total += dt;
        worst = worst.max(dt);
    }
    println!("  seek (random)       {:>9.3} ms mean, {:.3} ms worst (×{n})", ms(total) / n as f64, ms(worst));

    let t = Instant::now();
    let analysis = J1939Analysis::analyze(&cap);
    println!(
        "  J1939 analysis      {:>9.1} ms  ({} claims, {} transport messages)",
        ms(t.elapsed()),
        analysis.claims.len(),
        analysis.messages.len()
    );

    if cap.interfaces.len() > 1 {
        let mut next = 100;
        let t = Instant::now();
        let parts = cap.split_by_interface(|| {
            next += 1;
            CaptureId(next)
        });
        println!("  split by interface  {:>9.1} ms  ({} parts)", ms(t.elapsed()), parts.len());
    }

    let t = Instant::now();
    let mut sink = CountingSink(0);
    cap.write_log(&mut sink).expect("write");
    println!("  write as log        {:>9.1} ms  ({:.1} MB, to memory)", ms(t.elapsed()), sink.0 as f64 / 1e6);

    bench_live(&cap);
}

/// The frames of `cap` once more, as a live capture takes them in: a few at
/// a time, with everything a view may ask for kept up to date after each
/// batch. Reported are the rate at which frames can arrive and the longest
/// the capture was busy with one batch, which is time the screen waits.
fn bench_live(cap: &Capture) {
    const BATCH: usize = 64;
    let before = status_mb("VmRSS:");
    let mut live = Capture::live(CaptureId(1000), "live", "live.log".into(), "can0");
    let mut batch = FrameBatch::new();
    let (mut total, mut worst) = (Duration::ZERO, Duration::ZERO);
    for frames in cap.frames.chunks(BATCH) {
        batch.clear();
        for f in frames {
            batch.push(cap.start_abs_us + f.ts_us, f.key, f.kind, f.flags, f.len, cap.data(f));
        }
        let t = Instant::now();
        live.append(&batch);
        let dt = t.elapsed();
        total += dt;
        worst = worst.max(dt);
    }
    assert_eq!(live.frames.len(), cap.frames.len());
    println!(
        "  as a live capture   {:>9.1} ms  ({:.1} M frames/s in batches of {BATCH}, {:.2} ms for the slowest)",
        ms(total),
        live.frames.len() as f64 / total.as_secs_f64() / 1e6,
        ms(worst)
    );
    // Room to grow into is kept while it grows, and given back when it is stopped.
    let frames = live.frames.len().max(1) as f64;
    let per_frame = |from: Option<f64>| {
        let used = status_mb("VmRSS:")? - from?;
        Some(format!("{:.0}", used * 1024.0 * 1024.0 / frames))
    };
    let growing = per_frame(before);
    live.seal();
    if let (Some(growing), Some(stopped)) = (growing, per_frame(before)) {
        println!("  its memory          {growing:>9} bytes/frame while it grows, {stopped} once stopped");
    }
}

struct CountingSink(u64);

impl std::io::Write for CountingSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Comparison table for 5 captures × 2000 IDs, where captures differ in
/// presence, rate and payload behaviour.
fn bench_compare() {
    let mut rng = Rng(42);
    let t = Instant::now();
    let captures: Vec<Capture> = (0..5u32)
        .map(|c| {
            let mut frames: Vec<(u64, MessageKey, [u8; 8])> = Vec::new();
            for k in 0..2100u32 {
                // Each capture misses a different 100 of the 2100 IDs.
                if k % 21 == c {
                    continue;
                }
                let key = if k % 3 == 0 {
                    MessageKey::extended(0x18F0_0000 + k * 7)
                } else {
                    MessageKey::standard(k % 0x800)
                };
                let period = 10_000 + (k as u64 % 7) * 15_000 + c as u64 * (k as u64 % 5) * 500;
                for n in 0..20u64 {
                    let mut data = (k as u64 * 0x0101_0101).to_le_bytes();
                    data[0] = n as u8;
                    data[(k % 7 + 1) as usize] ^= ((rng.next() >> 8) as u8) & (c as u8 * 3);
                    frames.push((n * period + (k as u64 % 97), key, data));
                }
            }
            frames.sort_by_key(|f| f.0);
            let mut b = CaptureBuilder::new();
            for (ts, key, data) in &frames {
                b.data(*ts, *key, data);
            }
            b.build(CaptureId(c), &format!("cap{c}"))
        })
        .collect();
    let t_build = t.elapsed();
    let refs: Vec<&Capture> = captures.iter().collect();
    let mut best = Duration::MAX;
    let mut rows = 0;
    for _ in 0..5 {
        let t = Instant::now();
        let table = compare(&refs, 0, CompareBy::Id, &DiffWeights::default());
        best = best.min(t.elapsed());
        rows = table.rows.len();
    }
    let t = Instant::now();
    let by_pgn = compare(&refs, 0, CompareBy::Pgn, &DiffWeights::default());
    let t_pgn = t.elapsed();
    println!(
        "comparison, 5 captures × 2000 IDs ({} frames each, built in {:.0} ms)",
        captures[0].frames.len(),
        ms(t_build)
    );
    println!("  by ID               {:>9.2} ms  ({rows} rows)", ms(best));
    println!("  by PGN              {:>9.2} ms  ({} rows)", ms(t_pgn), by_pgn.rows.len());
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    for (i, path) in files.iter().enumerate() {
        bench_file(i, std::path::Path::new(path));
    }
    bench_compare();
}
