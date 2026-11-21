//! Generate a synthetic candump log for benchmarks and demos.
//!
//! Usage: cargo run --release -p cantilever-core --example gen_log -- <out.log> [megabytes] [seed] [ids]

use std::fs::File;
use std::io::{BufWriter, Write};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

struct Msg {
    id: u32,
    extended: bool,
    period_us: u64,
    next_us: u64,
    len: usize,
    counter: u8,
    kind: u8,
    value: u64,
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: gen_log <out.log> [megabytes] [seed] [ids]");
    let megabytes: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(10);
    let seed: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(42);
    let ids: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(180).clamp(1, 4000);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

    let periods = [10_000u64, 20_000, 50_000, 100_000, 200_000, 500_000, 1_000_000];
    let mut msgs: Vec<Msg> = (0..ids)
        .map(|i| {
            let extended = i % 3 == 0;
            // Distinct IDs: the index is spread over SA and part of the PGN, or over the 11-bit range.
            let id = if extended {
                0x18F0_0000 | ((rng.next() as u32 & 0xF0) << 8) | (i & 0xFFF)
            } else {
                (0x080 + i * 7) % 0x800
            };
            Msg {
                id,
                extended,
                period_us: periods[(rng.next() % periods.len() as u64) as usize],
                next_us: rng.next() % 10_000,
                len: if i % 11 == 0 { 4 } else { 8 },
                counter: 0,
                // With seed-dependent behaviour, captures made with different seeds differ per ID.
                kind: ((i as u64 + seed / 1000) % 4) as u8,
                value: rng.next(),
            }
        })
        .collect();

    let mut out = BufWriter::with_capacity(1 << 20, File::create(&path)?);
    let target = megabytes * 1_000_000;
    let mut written = 0u64;
    let base = 1_700_000_000_000_000u64;
    let mut frames = 0u64;
    let mut line = String::new();
    while written < target {
        // Next due message.
        let (mi, _) = msgs.iter().enumerate().min_by_key(|(_, m)| m.next_us).unwrap();
        let m = &mut msgs[mi];
        let ts = base + m.next_us;
        let jitter = rng.next() % (m.period_us / 50 + 1);
        m.next_us += m.period_us + jitter;
        m.counter = m.counter.wrapping_add(1);
        let mut data = [0u8; 8];
        match m.kind {
            0 => data = m.value.to_le_bytes(), // static
            1 => {
                // counter + slowly changing value
                data[0] = m.counter;
                if m.counter.is_multiple_of(16) {
                    m.value = m.value.wrapping_add(rng.next() % 5);
                }
                data[1..5].copy_from_slice(&(m.value as u32).to_le_bytes());
            }
            2 => {
                // noisy sensor
                let v = (m.value as u16).wrapping_add((rng.next() % 9) as u16).wrapping_sub(4);
                m.value = v as u64;
                data[2..4].copy_from_slice(&v.to_be_bytes());
                data[7] = m.counter & 0x0F;
            }
            _ => {
                // occasional flag flips
                if rng.next().is_multiple_of(200) {
                    m.value ^= 1 << (rng.next() % 16);
                }
                data[0..2].copy_from_slice(&(m.value as u16).to_le_bytes());
            }
        }
        use std::fmt::Write as _;
        line.clear();
        let _ = write!(line, "({}.{:06}) can{} ", ts / 1_000_000, ts % 1_000_000, mi % 2);
        if m.extended {
            let _ = write!(line, "{:08X}#", m.id);
        } else {
            let _ = write!(line, "{:03X}#", m.id);
        }
        for b in &data[..m.len] {
            let _ = write!(line, "{b:02X}");
        }
        line.push('\n');
        out.write_all(line.as_bytes())?;
        written += line.len() as u64;
        frames += 1;
    }
    out.flush()?;
    eprintln!("wrote {frames} frames, {written} bytes to {path}");
    Ok(())
}
