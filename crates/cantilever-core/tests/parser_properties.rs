//! Property tests for the candump parser: whatever we can format we can
//! parse back, and no input makes the parser panic.

use cantilever_core::frame::{Frame, FrameKind, MessageKey, flags};
use cantilever_core::parser::{ParseOptions, format_log_line, parse_bytes, parse_reader, parse_str};
use proptest::prelude::*;

#[derive(Debug, Clone)]
struct Sample {
    gap_us: u64,
    iface: usize,
    key: MessageKey,
    kind: FrameKind,
    fl: u8,
    data: Vec<u8>,
    dlc: u8,
}

const IFACES: [&str; 3] = ["can0", "can1", "vcan12"];

fn sample() -> impl Strategy<Value = Sample> {
    (
        0u64..2_000_000,
        0usize..3,
        any::<bool>(),
        any::<u32>(),
        0u8..10,
        any::<bool>(),
        any::<u8>(),
        proptest::collection::vec(any::<u8>(), 0..=64),
        0u8..=8,
    )
        .prop_map(|(gap_us, iface, extended, id, kind, fd, fl, mut data, dlc)| {
            let id = if extended { id & 0x1FFF_FFFF } else { id & 0x7FF };
            let kind = match kind {
                0 => FrameKind::Remote,
                1 => FrameKind::Error,
                _ => FrameKind::Data,
            };
            let fd = fd && kind == FrameKind::Data;
            let mut fl = fl & flags::TX;
            match kind {
                FrameKind::Remote => data.clear(),
                FrameKind::Error => data.truncate(8),
                FrameKind::Data if fd => fl |= fl_bits(id),
                FrameKind::Data => data.truncate(8),
            }
            // Error frames are always written with a 29-bit class field.
            let extended = extended || kind == FrameKind::Error;
            let id = if kind == FrameKind::Error { id & 0x1FFF_FFFF } else { id };
            Sample { gap_us, iface, key: MessageKey { id, extended, fd }, kind, fl, data, dlc }
        })
}

/// Deterministic BRS/ESI bits for FD samples.
fn fl_bits(id: u32) -> u8 {
    (id as u8) & (flags::BRS | flags::ESI)
}

/// What the parser should make of one rendered sample:
/// absolute time, interface index, key, kind, length, flags and payload.
type Expected = (u64, usize, MessageKey, FrameKind, u8, u8, Vec<u8>);

/// Render samples as a log; returns the text and what the parser should produce.
fn render(samples: &[Sample]) -> (String, Vec<Expected>) {
    let mut text = String::new();
    let mut expect = Vec::new();
    let mut ts = 1_700_000_000_000_000u64;
    for s in samples {
        ts += s.gap_us;
        let len = if s.kind == FrameKind::Remote { s.dlc } else { s.data.len() as u8 };
        let frame = Frame { ts_us: 0, data_off: 0, key: s.key, iface: 0, kind: s.kind, len, flags: s.fl };
        format_log_line(ts, IFACES[s.iface], &frame, &s.data, &mut text);
        expect.push((ts, s.iface, s.key, s.kind, len, s.fl, s.data.clone()));
    }
    (text, expect)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn formatted_frames_parse_back(samples in proptest::collection::vec(sample(), 1..60)) {
        let (text, expect) = render(&samples);
        let log = parse_str(&text, &ParseOptions::default());
        prop_assert_eq!(log.error_count, 0, "{:?}\n{}", log.errors, text);
        prop_assert_eq!(log.frames.len(), expect.len());
        prop_assert_eq!(log.line_count as usize, expect.len());
        let start = expect[0].0;
        prop_assert_eq!(log.start_abs_us, start);
        for (f, (ts, iface, key, kind, len, fl, data)) in log.frames.iter().zip(&expect) {
            prop_assert_eq!(f.ts_us, ts - start);
            prop_assert_eq!(&log.interfaces[f.iface as usize], IFACES[*iface]);
            prop_assert_eq!(f.key, *key);
            prop_assert_eq!(f.kind, *kind);
            prop_assert_eq!(f.len, *len);
            prop_assert_eq!(f.flags, *fl);
            let got = &log.payload[f.data_off as usize..f.data_off as usize + f.payload_len()];
            prop_assert_eq!(got, data.as_slice());
        }
        // Formatting what was parsed reproduces the text exactly.
        let mut again = String::new();
        for f in &log.frames {
            let data = &log.payload[f.data_off as usize..f.data_off as usize + f.payload_len()];
            format_log_line(log.start_abs_us + f.ts_us, &log.interfaces[f.iface as usize], f, data, &mut again);
        }
        prop_assert_eq!(again, text);
    }

    #[test]
    fn streaming_and_in_memory_parsers_agree(samples in proptest::collection::vec(sample(), 1..40), chunk in 1usize..97) {
        let (text, _) = render(&samples);
        let whole = parse_str(&text, &ParseOptions::default());
        struct Chunks<'a>(&'a [u8], usize);
        impl std::io::Read for Chunks<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.1.min(buf.len()).min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let streamed = parse_reader(Chunks(text.as_bytes(), chunk), &ParseOptions::default(), |_| {}).unwrap();
        prop_assert_eq!(whole.frames, streamed.frames);
        prop_assert_eq!(whole.payload, streamed.payload);
        prop_assert_eq!(whole.interfaces, streamed.interfaces);
    }

    #[test]
    fn arbitrary_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..2000)) {
        let log = parse_bytes(&data, &ParseOptions::default());
        let lines = data.split(|&b| b == b'\n').count() as u64;
        prop_assert!(log.frames.len() as u64 + log.error_count <= lines);
        prop_assert!(log.frames.windows(2).all(|w| w[0].ts_us <= w[1].ts_us));
        for f in &log.frames {
            prop_assert!(f.data_off as usize + f.payload_len() <= log.payload.len());
            prop_assert!(f.key.is_valid());
            prop_assert!(f.len <= 64);
        }
    }

    /// Text that looks almost like candump output is the interesting garbage.
    #[test]
    fn near_miss_lines_never_panic(
        lines in proptest::collection::vec(
            "[ (]{0,2}[0-9.:\\- ]{0,22}[) ]{0,2}[ a-z0-9]{0,8} {0,3}[0-9A-Fa-f#R_.\\[\\] TXEB'-]{0,90}",
            0..40,
        )
    ) {
        let text = lines.join("\n");
        let log = parse_str(&text, &ParseOptions::default());
        for f in &log.frames {
            prop_assert!(f.data_off as usize + f.payload_len() <= log.payload.len());
            prop_assert!(f.key.is_valid());
            let max_len = if f.key.fd { 64 } else { 8 };
            prop_assert!(f.len as usize <= max_len);
        }
        // Every non-blank line is either a frame or a counted error.
        let non_blank = text.lines().filter(|l| !l.trim_matches([' ', '\t', '\r']).is_empty()).count() as u64;
        prop_assert_eq!(log.frames.len() as u64 + log.error_count, non_blank);
    }

    /// Flipping characters in valid lines must not break the parser's invariants.
    #[test]
    fn corrupted_valid_lines_never_panic(
        samples in proptest::collection::vec(sample(), 1..20),
        edits in proptest::collection::vec((any::<proptest::sample::Index>(), any::<u8>()), 0..12),
    ) {
        let (text, _) = render(&samples);
        let mut bytes = text.into_bytes();
        for (at, byte) in edits {
            let i = at.index(bytes.len());
            bytes[i] = byte;
        }
        let log = parse_bytes(&bytes, &ParseOptions::default());
        for f in &log.frames {
            prop_assert!(f.data_off as usize + f.payload_len() <= log.payload.len());
            prop_assert!(f.key.is_valid());
        }
    }
}
