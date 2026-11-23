//! Material for cross-validating the DBC export against another implementation.
//!
//! Builds a randomised project (classic, extended and FD messages; Intel and
//! Motorola, signed, unsigned and float, scaled and multiplexed signals), exports it
//! as DBC, and records how cantilever itself decodes random payloads with those
//! signals. `tools/cantools_check.py` then asks Python cantools to load the
//! DBC and decode the same payloads; both must agree bit for bit.
//!
//! Usage: cargo run -p cantilever-dbc --example crosscheck -- <out-dir> [seed] [messages]
//!
//! Writes `<out-dir>/crosscheck.dbc` and `<out-dir>/crosscheck.jsonl`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use cantilever_core::frame::MessageKey;
use cantilever_core::project::{ByteOrder, MessageAnnotation, Multiplex, NodeDef, Project, SignalAnnotation};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use cantilever_dbc::export::dbc_id;
use cantilever_dbc::{ExportInput, export};

/// Deterministic xorshift generator, so a failing seed can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

const NODES: [&str; 3] = ["ECM", "ABS", "Dash"];
const UNITS: [&str; 6] = ["%", "rpm", "°C", "m/s²", "km/h", "V"];
const FACTORS: [f64; 8] = [1.0, 1.0, 0.5, 0.25, 0.1, 0.01, 2.0, 0.001];
const OFFSETS: [f64; 6] = [0.0, 0.0, -40.0, 100.0, 0.5, -273.15];
const FD_LENGTHS: [usize; 6] = [12, 16, 24, 32, 48, 64];

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_f64(v: Option<f64>) -> String {
    v.map_or("null".to_string(), |v| format!("{v:?}"))
}

/// A number the way Python's `json` reads it, including what float signals can decode to.
fn json_f64(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        format!("{v:?}")
    }
}

/// A random signal that fits `len` bytes and avoids the bits in `used`.
fn random_signal(rng: &mut Rng, name: String, len: usize, used: &BitMask) -> Option<(SignalAnnotation, BitMask)> {
    let bits = (len * 8) as u64;
    for _ in 0..40 {
        // Now and then an IEEE 754 single or double, where the message has room for one.
        let float = bits >= 32 && rng.below(8) == 0;
        // Mostly short signals, sometimes up to the full 64 bits.
        let length = match rng.below(10) {
            _ if float && bits >= 64 && rng.below(2) == 0 => 64,
            _ if float => 32,
            0 => 1,
            1..=5 => 1 + rng.below(16),
            6..=8 => 1 + rng.below(32),
            _ => 1 + rng.below(64),
        }
        .min(bits) as u16;
        let order = if rng.below(2) == 0 { ByteOrder::Intel } else { ByteOrder::Motorola };
        let start = rng.below(bits) as u16;
        if !signal::fits(start, length, order, len) {
            continue;
        }
        let Some(mask) = signal::signal_mask(start, length, order) else { continue };
        if mask.intersects(used) {
            continue;
        }
        let mut sig = SignalAnnotation::new(&name, start, length, order);
        sig.float = float;
        sig.signed = !float && length > 1 && rng.below(3) == 0;
        sig.factor = rng.pick(&FACTORS);
        sig.offset = rng.pick(&OFFSETS);
        if rng.below(2) == 0 {
            sig.unit = Some(rng.pick(&UNITS).to_string());
        }
        if rng.below(3) == 0 {
            sig.min = Some(-1000.0);
            sig.max = Some(250_000.5);
        }
        if rng.below(3) == 0 {
            sig.receivers = vec![rng.pick(&NODES).to_string()];
        }
        if !float && rng.below(4) == 0 {
            sig.value_table.insert(0, "Off".to_string());
            sig.value_table.insert(1, "On \"quoted\"".to_string());
            if sig.signed {
                sig.value_table.insert(-1, "Error".to_string());
            }
        }
        return Some((sig, mask));
    }
    None
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next().map(PathBuf::from) else {
        eprintln!("usage: crosscheck <out-dir> [seed] [messages]");
        return ExitCode::from(2);
    };
    let seed: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let messages: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(60);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);

    let mut project = Project::new();
    project.nodes = NODES.iter().map(|n| NodeDef { name: n.to_string(), ..Default::default() }).collect();
    let mut lengths: BTreeMap<MessageKey, usize> = BTreeMap::new();
    for m in 0..messages {
        let fd = m % 4 == 3;
        let key = match m % 3 {
            0 => MessageKey::standard(0x100 + m),
            _ => MessageKey::extended(0x0CF0_0000 + (m << 8) + rng.below(256) as u32),
        }
        .with_fd(fd);
        let len = if fd { rng.pick(&FD_LENGTHS) } else { 1 + rng.below(8) as usize };
        let mut ann = MessageAnnotation {
            name: Some(format!("Msg_{m}")),
            dlc: Some(len as u8),
            transmitter: (rng.below(2) == 0).then(|| rng.pick(&NODES).to_string()),
            ..Default::default()
        };
        let mut used = BitMask::default();
        let multiplexed = m % 5 == 4 && len >= 2;
        if multiplexed {
            // A small unsigned selector in the first byte.
            let mut mux = SignalAnnotation::new(format!("Mux_{m}"), 0, 2, ByteOrder::Intel);
            mux.multiplex = Some(Multiplex::Multiplexor);
            used = used.union(&signal::signal_mask(0, 2, ByteOrder::Intel).expect("valid layout"));
            ann.signals.push(mux);
        }
        for i in 0..1 + rng.below(6) {
            let Some((mut sig, mask)) = random_signal(&mut rng, format!("Sig_{m}_{i}"), len, &used) else { break };
            if multiplexed && rng.below(3) != 0 {
                sig.multiplex = Some(Multiplex::Multiplexed(rng.below(4) as u32));
            }
            used = used.union(&mask);
            ann.signals.push(sig);
        }
        lengths.insert(key, len);
        project.messages.insert(key, ann);
    }

    let exported = match export(&ExportInput { project: &project, observed: &BTreeMap::new(), filter_matches: None }) {
        Ok(e) => e,
        Err(report) => {
            for issue in &report.issues {
                eprintln!("export: {issue}");
            }
            return ExitCode::FAILURE;
        }
    };
    for issue in &exported.report.issues {
        eprintln!("export: {issue}");
    }
    if !exported.report.renames.is_empty() {
        eprintln!("export renamed identifiers; the generator should only produce valid ones");
        return ExitCode::FAILURE;
    }

    let mut out = String::new();
    let mut values = 0usize;
    for (key, ann) in &project.messages {
        let len = lengths[key];
        let name = ann.name.as_deref().unwrap_or_default();
        // How the message should look to the other implementation.
        let signals: Vec<String> = ann
            .signals
            .iter()
            .map(|s| {
                let start = signal::dbc_start_bit(s.start_bit, s.length, s.byte_order).expect("generated signals are valid");
                let choices: Vec<String> = s.value_table.iter().map(|(k, v)| format!("{}:{}", json_str(&k.to_string()), json_str(v))).collect();
                let mux = match s.multiplex {
                    Some(Multiplex::Multiplexor) => "\"M\"".to_string(),
                    Some(Multiplex::Multiplexed(v)) => v.to_string(),
                    None => "null".to_string(),
                };
                format!(
                    "{{\"name\":{},\"start\":{start},\"length\":{},\"byte_order\":\"{}\",\"signed\":{},\"float\":{},\"scale\":{:?},\"offset\":{:?},\"min\":{},\"max\":{},\"unit\":{},\"receivers\":[{}],\"choices\":{{{}}},\"mux\":{mux}}}",
                    json_str(&s.name),
                    s.length,
                    if s.byte_order == ByteOrder::Intel { "little_endian" } else { "big_endian" },
                    s.signed,
                    s.float,
                    s.factor,
                    s.offset,
                    json_opt_f64(s.min),
                    json_opt_f64(s.max),
                    s.unit.as_deref().map_or("null".to_string(), json_str),
                    s.receivers.iter().map(|r| json_str(r)).collect::<Vec<_>>().join(","),
                    choices.join(","),
                )
            })
            .collect();
        let _ = writeln!(
            out,
            "{{\"kind\":\"message\",\"id\":{},\"name\":{},\"length\":{len},\"extended\":{},\"fd\":{},\"sender\":{},\"signals\":[{}]}}",
            dbc_id(*key),
            json_str(name),
            key.extended,
            key.fd,
            ann.transmitter.as_deref().map_or("null".to_string(), json_str),
            signals.join(","),
        );
        // How cantilever decodes random payloads of that message.
        for case in 0..25 {
            let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            // Edge patterns find sign and boundary mistakes faster than noise does.
            match case {
                0 => data.fill(0x00),
                1 => data.fill(0xFF),
                2 => data.fill(0x80),
                3 => data.fill(0x7F),
                _ => {}
            }
            let decoded: Vec<String> = ann
                .signals
                .iter()
                .filter(|s| signal::is_active(ann, s, &data))
                .filter_map(|s| {
                    let d = signal::decode(&data, s)?;
                    values += 1;
                    // `raw` is the integer, or the bit pattern of a float.
                    Some(format!("{}:{{\"raw\":\"{}\",\"value\":{}}}", json_str(&s.name), d.raw, json_f64(d.value)))
                })
                .collect();
            let hex: String = data.iter().map(|b| format!("{b:02X}")).collect();
            let _ = writeln!(
                out,
                "{{\"kind\":\"case\",\"id\":{},\"data\":\"{hex}\",\"signals\":{{{}}}}}",
                dbc_id(*key),
                decoded.join(",")
            );
        }
    }

    if let Err(e) = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("crosscheck.dbc"), &exported.bytes))
        .and_then(|()| std::fs::write(dir.join("crosscheck.jsonl"), out))
    {
        eprintln!("{}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    println!(
        "seed {seed}: {} messages, {} signals, {values} decoded values, {} encoding → {}",
        exported.report.messages,
        exported.report.signals,
        exported.report.encoding,
        dir.display()
    );
    ExitCode::SUCCESS
}
