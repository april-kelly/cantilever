//! Text encodings of DBC files.
//!
//! DBC files are traditionally Windows-1252; modern tools also accept UTF-8.
//! Import detects which one a file uses; export picks Windows-1252 when
//! every character fits and UTF-8 otherwise (unless told explicitly).

use cantilever_core::project::DbcEncoding;

/// Unicode code points of Windows-1252 bytes 0x80..=0x9F.
const HIGH: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D,
    0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
    0x0153, 0x009D, 0x017E, 0x0178,
];

fn decode_byte(b: u8) -> char {
    match b {
        0x80..=0x9F => char::from_u32(HIGH[(b - 0x80) as usize] as u32).unwrap(),
        _ => b as char,
    }
}

fn encode_char(c: char) -> Option<u8> {
    let cp = c as u32;
    if cp < 0x80 || (0xA0..=0xFF).contains(&cp) {
        return Some(cp as u8);
    }
    HIGH.iter().position(|&h| h as u32 == cp).map(|i| 0x80 + i as u8)
}

/// Decode Windows-1252 bytes.
pub fn decode_cp1252(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| decode_byte(b)).collect()
}

/// Encode as Windows-1252, or `None` when a character has no representation.
pub fn encode_cp1252(text: &str) -> Option<Vec<u8>> {
    text.chars().map(encode_char).collect()
}

/// Encode as Windows-1252, replacing unrepresentable characters with `?`.
/// Returns the bytes and how many characters were replaced.
pub fn encode_cp1252_lossy(text: &str) -> (Vec<u8>, usize) {
    let mut lost = 0;
    let bytes = text
        .chars()
        .map(|c| {
            encode_char(c).unwrap_or_else(|| {
                lost += 1;
                b'?'
            })
        })
        .collect();
    (bytes, lost)
}

/// Decode a DBC file: UTF-8 when valid (with or without BOM), otherwise Windows-1252.
/// Returns the text and the name of the encoding that was used.
pub fn decode_auto(bytes: &[u8]) -> (String, &'static str) {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(body) {
        Ok(s) => (s.to_string(), "utf-8"),
        Err(_) => (decode_cp1252(body), "cp1252"),
    }
}

/// Encode export text. Returns the bytes, the encoding used and the number
/// of characters lost (only possible when Windows-1252 is forced).
pub fn encode(text: &str, encoding: DbcEncoding) -> (Vec<u8>, &'static str, usize) {
    match encoding {
        DbcEncoding::Utf8 => (text.as_bytes().to_vec(), "utf-8", 0),
        DbcEncoding::Cp1252 => {
            let (bytes, lost) = encode_cp1252_lossy(text);
            (bytes, "cp1252", lost)
        }
        // Windows-1252 only when a reader's auto-detection will get the same text back
        // (bytes that happen to be valid UTF-8 would be misread).
        DbcEncoding::Auto => match encode_cp1252(text) {
            Some(bytes) if text.is_ascii() || std::str::from_utf8(&bytes).is_err() => (bytes, "cp1252", 0),
            _ => (text.as_bytes().to_vec(), "utf-8", 0),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp1252_round_trips_every_byte() {
        let all: Vec<u8> = (0..=255).collect();
        let text = decode_cp1252(&all);
        assert_eq!(text.chars().count(), 256);
        assert_eq!(encode_cp1252(&text).unwrap(), all);
    }

    #[test]
    fn typical_symbols() {
        assert_eq!(encode_cp1252("°C µ ± €").unwrap(), vec![0xB0, b'C', b' ', 0xB5, b' ', 0xB1, b' ', 0x80]);
        assert_eq!(decode_cp1252(&[0xB0, b'C']), "°C");
        assert_eq!(encode_cp1252("Ω"), None);
        assert_eq!(encode_cp1252_lossy("5 Ω"), (b"5 ?".to_vec(), 1));
    }

    #[test]
    fn auto_detection() {
        assert_eq!(decode_auto(b"plain ascii"), ("plain ascii".to_string(), "utf-8"));
        assert_eq!(decode_auto("°C".as_bytes()), ("°C".to_string(), "utf-8"));
        assert_eq!(decode_auto(&[0xB0, b'C']), ("°C".to_string(), "cp1252"));
        assert_eq!(decode_auto(&[0xEF, 0xBB, 0xBF, b'x']), ("x".to_string(), "utf-8"));
    }

    #[test]
    fn export_encoding_choice() {
        assert_eq!(encode("°C", DbcEncoding::Auto), (vec![0xB0, b'C'], "cp1252", 0));
        assert_eq!(encode("5 Ω", DbcEncoding::Auto), ("5 Ω".as_bytes().to_vec(), "utf-8", 0));
        assert_eq!(encode("°C", DbcEncoding::Utf8), ("°C".as_bytes().to_vec(), "utf-8", 0));
        assert_eq!(encode("5 Ω", DbcEncoding::Cp1252), (b"5 ?".to_vec(), "cp1252", 1));
        // Whatever Auto produces decodes back to the same text.
        for text in ["ascii", "°C µ", "5 Ω", "日本語", "Ã©", "Â°"] {
            let (bytes, _, _) = encode(text, DbcEncoding::Auto);
            assert_eq!(decode_auto(&bytes).0, text);
        }
    }
}
