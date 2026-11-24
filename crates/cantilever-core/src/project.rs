//! The project: everything the user adds on top of read-only captures.
//!
//! A project is saved as a human-readable TOML file (`*.cantilever.toml`).
//! Captures are referenced by path and re-parsed on open; frames are never
//! stored here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::frame::MessageKey;

/// Current project file format version.
pub const PROJECT_VERSION: u32 = 1;
/// Conventional project file suffix.
pub const PROJECT_SUFFIX: &str = ".cantilever.toml";

/// Higher-layer protocol the project's traffic follows.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Raw,
    J1939,
}

impl Protocol {
    pub fn is_default(&self) -> bool {
        *self == Protocol::Raw
    }
}

/// How captures are lined up on the shared timeline.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TimeAlign {
    /// Every capture starts at t = 0 (plus its manual offset).
    #[default]
    FirstFrame,
    /// Captures keep their absolute timestamps relative to each other.
    Absolute,
}

impl TimeAlign {
    pub fn is_default(&self) -> bool {
        *self == TimeAlign::FirstFrame
    }
}

/// How sure the user is about an annotation.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    #[default]
    Unknown,
    Guess,
    Likely,
    Confirmed,
}

impl Confidence {
    pub const ALL: [Confidence; 4] =
        [Confidence::Unknown, Confidence::Guess, Confidence::Likely, Confidence::Confirmed];

    pub fn is_default(&self) -> bool {
        *self == Confidence::Unknown
    }

    pub fn name(&self) -> &'static str {
        match self {
            Confidence::Unknown => "Unknown",
            Confidence::Guess => "Guess",
            Confidence::Likely => "Likely",
            Confidence::Confirmed => "Confirmed",
        }
    }

    pub fn index(&self) -> usize {
        *self as usize
    }

    pub fn from_index(i: usize) -> Option<Confidence> {
        Self::ALL.get(i).copied()
    }
}

/// Signal byte order.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ByteOrder {
    /// Little-endian.
    #[default]
    Intel,
    /// Big-endian.
    Motorola,
}

impl ByteOrder {
    pub fn toggled(self) -> ByteOrder {
        match self {
            ByteOrder::Intel => ByteOrder::Motorola,
            ByteOrder::Motorola => ByteOrder::Intel,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ByteOrder::Intel => "Intel",
            ByteOrder::Motorola => "Motorola",
        }
    }
}

/// A display colour: one of a small named palette or an RGB triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Colour {
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    #[default]
    Cyan,
    White,
    Gray,
    Orange,
    Pink,
    Purple,
    Teal,
    Rgb(u8, u8, u8),
}

impl Colour {
    /// Palette used when colours are assigned automatically.
    pub const PALETTE: [Colour; 10] = [
        Colour::Cyan,
        Colour::Yellow,
        Colour::Magenta,
        Colour::Green,
        Colour::Orange,
        Colour::Blue,
        Colour::Pink,
        Colour::Red,
        Colour::Teal,
        Colour::Purple,
    ];

    pub const NAMED: [(&'static str, Colour); 12] = [
        ("red", Colour::Red),
        ("green", Colour::Green),
        ("yellow", Colour::Yellow),
        ("blue", Colour::Blue),
        ("magenta", Colour::Magenta),
        ("cyan", Colour::Cyan),
        ("white", Colour::White),
        ("gray", Colour::Gray),
        ("orange", Colour::Orange),
        ("pink", Colour::Pink),
        ("purple", Colour::Purple),
        ("teal", Colour::Teal),
    ];

    /// The `n`-th automatic colour.
    pub fn auto(n: usize) -> Colour {
        Self::PALETTE[n % Self::PALETTE.len()]
    }

    /// Approximate RGB value.
    pub fn rgb(&self) -> (u8, u8, u8) {
        match *self {
            Colour::Red => (0xE0, 0x4F, 0x4F),
            Colour::Green => (0x5F, 0xC8, 0x6B),
            Colour::Yellow => (0xE5, 0xC0, 0x4A),
            Colour::Blue => (0x5A, 0x8F, 0xEE),
            Colour::Magenta => (0xD0, 0x6A, 0xD8),
            Colour::Cyan => (0x4C, 0xC6, 0xD6),
            Colour::White => (0xE6, 0xE6, 0xE6),
            Colour::Gray => (0x8A, 0x8A, 0x8A),
            Colour::Orange => (0xF0, 0x8C, 0x3C),
            Colour::Pink => (0xF2, 0x8B, 0xB5),
            Colour::Purple => (0x9B, 0x7B, 0xE8),
            Colour::Teal => (0x3F, 0xB5, 0x9A),
            Colour::Rgb(r, g, b) => (r, g, b),
        }
    }
}

impl fmt::Display for Colour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Colour::Rgb(r, g, b) = self {
            return write!(f, "#{r:02x}{g:02x}{b:02x}");
        }
        let name = Self::NAMED.iter().find(|(_, c)| c == self).map_or("cyan", |(n, _)| n);
        f.write_str(name)
    }
}

impl FromStr for Colour {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim().to_ascii_lowercase();
        if let Some(hex) = t.strip_prefix('#') {
            if hex.len() == 6
                && let Ok(v) = u32::from_str_radix(hex, 16)
            {
                return Ok(Colour::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
            }
            return Err(format!("invalid colour `{s}` (expected #rrggbb)"));
        }
        let t = if t == "grey" { "gray" } else { t.as_str() };
        Self::NAMED
            .iter()
            .find(|(n, _)| *n == t)
            .map(|(_, c)| *c)
            .ok_or_else(|| format!("unknown colour `{s}` (try red, green, yellow, blue, magenta, cyan, white, gray, orange, pink, purple, teal or #rrggbb)"))
    }
}

impl Serialize for Colour {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Colour {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Reference to a capture file plus its per-capture settings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CaptureRef {
    pub path: PathBuf,
    pub label: String,
    #[serde(default)]
    pub colour: Colour,
    /// Manual time offset on the shared timeline, in microseconds.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub offset_us: i64,
    /// Only frames from this interface are loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iface: Option<String>,
    /// Bus bitrate in bit/s, for load estimates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    /// SHA-256 of the file when it was last loaded, to detect changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_true(v: &bool) -> bool {
    *v
}

fn yes() -> bool {
    true
}

fn one() -> f64 {
    1.0
}

fn is_one(v: &f64) -> bool {
    *v == 1.0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// A user-defined tag.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TagDef {
    pub name: String,
    #[serde(default)]
    pub colour: Colour,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// An ECU on the bus (DBC `BU_`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct NodeDef {
    pub name: String,
    /// J1939 source address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<u8>,
    /// J1939 64-bit NAME from an address claim.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_hex_u64")]
    pub j1939_name: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

mod opt_hex_u64 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(v) => s.collect_str(&format_args!("0x{v:016X}")),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        let s = String::deserialize(d)?;
        let digits = s.trim().trim_start_matches("0x").trim_start_matches("0X");
        u64::from_str_radix(digits, 16).map(Some).map_err(serde::de::Error::custom)
    }
}

/// A named position in a capture.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Bookmark {
    /// Label of the capture the bookmark belongs to.
    pub capture: String,
    /// Capture-local time in microseconds.
    pub ts_us: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// A filter expression saved under a name.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SavedFilter {
    pub name: String,
    pub expr: String,
}

/// Which messages a DBC export includes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ExportScope {
    /// Every annotated message.
    #[default]
    Annotated,
    /// Only messages carrying this tag.
    Tagged(String),
    /// Only messages matching this filter expression.
    Filter(String),
}

impl fmt::Display for ExportScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportScope::Annotated => f.write_str("annotated"),
            ExportScope::Tagged(t) => write!(f, "tag:{t}"),
            ExportScope::Filter(e) => write!(f, "filter:{e}"),
        }
    }
}

impl FromStr for ExportScope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "annotated" || s.is_empty() {
            Ok(ExportScope::Annotated)
        } else if let Some(t) = s.strip_prefix("tag:") {
            Ok(ExportScope::Tagged(t.to_string()))
        } else if let Some(e) = s.strip_prefix("filter:") {
            Ok(ExportScope::Filter(e.to_string()))
        } else {
            Err(format!("invalid export scope `{s}` (expected annotated, tag:<name> or filter:<expr>)"))
        }
    }
}

impl Serialize for ExportScope {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ExportScope {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Text encoding of exported DBC files.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DbcEncoding {
    /// Windows-1252 when every character fits, UTF-8 otherwise.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "utf-8")]
    Utf8,
    #[serde(rename = "cp1252")]
    Cp1252,
}

/// Persistent DBC export options.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DbcExportSettings {
    #[serde(default)]
    pub scope: ExportScope,
    /// Include messages and signals marked as guesses.
    #[serde(default)]
    pub include_guesses: bool,
    /// Include observed but unannotated messages as empty stubs.
    #[serde(default)]
    pub include_stubs: bool,
    /// Emit `GenMsgCycleTime` from the observed mean period.
    #[serde(default)]
    pub emit_cycle_time: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<PathBuf>,
    /// Name given to unnamed messages; `{id}` is replaced by the hex ID.
    #[serde(default = "default_name_pattern")]
    pub name_pattern: String,
    #[serde(default)]
    pub encoding: DbcEncoding,
}

fn default_name_pattern() -> String {
    "MSG_{id}".to_string()
}

impl Default for DbcExportSettings {
    fn default() -> Self {
        Self {
            scope: ExportScope::Annotated,
            include_guesses: false,
            include_stubs: false,
            emit_cycle_time: false,
            output: None,
            name_pattern: default_name_pattern(),
            encoding: DbcEncoding::Auto,
        }
    }
}

/// A contiguous run of payload bits a note is attached to.
///
/// Bits are numbered `byte * 8 + bit` with bit 0 the least significant bit
/// of each byte; the span covers `start_bit .. start_bit + length`.
///
/// Text form (used as the key in project files): `3` for byte 3, `3-4` for
/// bytes 3 to 4, `b12` for bit 12 and `b12-15` for bits 12 to 15.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BitSpan {
    pub start_bit: u16,
    pub length: u16,
}

impl BitSpan {
    pub fn byte(byte: u8) -> Self {
        Self { start_bit: byte as u16 * 8, length: 8 }
    }

    pub fn bytes(first: u8, last: u8) -> Self {
        let (a, b) = (first.min(last) as u16, first.max(last) as u16);
        Self { start_bit: a * 8, length: (b - a + 1) * 8 }
    }

    pub fn bits(first: u16, last: u16) -> Self {
        let (a, b) = (first.min(last), first.max(last));
        Self { start_bit: a, length: b - a + 1 }
    }

    pub fn end_bit(&self) -> u16 {
        self.start_bit + self.length
    }

    pub fn is_whole_bytes(&self) -> bool {
        self.start_bit.is_multiple_of(8) && self.length.is_multiple_of(8) && self.length > 0
    }

    pub fn contains(&self, bit: u16) -> bool {
        bit >= self.start_bit && bit < self.end_bit()
    }

    /// Human wording, e.g. `byte 3`, `bytes 3-4`, `bit 12`, `bits 12-15`.
    pub fn describe(&self) -> String {
        if self.is_whole_bytes() {
            let first = self.start_bit / 8;
            let last = (self.end_bit() - 1) / 8;
            if first == last { format!("byte {first}") } else { format!("bytes {first}-{last}") }
        } else if self.length <= 1 {
            format!("bit {}", self.start_bit)
        } else {
            format!("bits {}-{}", self.start_bit, self.end_bit() - 1)
        }
    }

    /// Inverse of [`describe`](Self::describe).
    pub fn parse_description(s: &str) -> Option<BitSpan> {
        let s = s.trim();
        let (kind, rest) = s.split_once(' ')?;
        let range = |r: &str| -> Option<(u16, u16)> {
            match r.split_once('-') {
                Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
                None => {
                    let v = r.trim().parse().ok()?;
                    Some((v, v))
                }
            }
        };
        let (a, b) = range(rest)?;
        if a > b {
            return None;
        }
        match kind {
            "byte" | "bytes" if b < 64 => Some(BitSpan::bytes(a as u8, b as u8)),
            "bit" | "bits" if b < 512 => Some(BitSpan::bits(a, b)),
            _ => None,
        }
    }
}

impl fmt::Display for BitSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_whole_bytes() {
            let first = self.start_bit / 8;
            let last = (self.end_bit() - 1) / 8;
            if first == last { write!(f, "{first}") } else { write!(f, "{first}-{last}") }
        } else if self.length <= 1 {
            write!(f, "b{}", self.start_bit)
        } else {
            write!(f, "b{}-{}", self.start_bit, self.end_bit() - 1)
        }
    }
}

impl FromStr for BitSpan {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || format!("invalid bit span `{s}` (expected e.g. 3, 3-4, b12 or b12-15)");
        let t = s.trim();
        let (bits, body) = match t.strip_prefix('b') {
            Some(r) => (true, r),
            None => (false, t),
        };
        let (a, b) = match body.split_once('-') {
            Some((a, b)) => (a.parse::<u16>().map_err(|_| err())?, b.parse::<u16>().map_err(|_| err())?),
            None => {
                let v = body.parse::<u16>().map_err(|_| err())?;
                (v, v)
            }
        };
        if a > b || (bits && b >= 512) || (!bits && b >= 64) {
            return Err(err());
        }
        Ok(if bits { BitSpan::bits(a, b) } else { BitSpan::bytes(a as u8, b as u8) })
    }
}

impl Serialize for BitSpan {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BitSpan {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Multiplexing role of a signal (DBC `M` / `mN`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Multiplex {
    /// This signal selects which multiplexed signals are present.
    Multiplexor,
    /// Present only when the multiplexor has this value.
    Multiplexed(u32),
}

impl fmt::Display for Multiplex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Multiplex::Multiplexor => f.write_str("M"),
            Multiplex::Multiplexed(v) => write!(f, "m{v}"),
        }
    }
}

impl FromStr for Multiplex {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        if t == "M" {
            return Ok(Multiplex::Multiplexor);
        }
        t.strip_prefix('m')
            .and_then(|v| v.parse().ok())
            .map(Multiplex::Multiplexed)
            .ok_or_else(|| format!("invalid multiplex `{s}` (expected M or m<value>)"))
    }
}

impl Serialize for Multiplex {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Multiplex {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Maps with integer keys, written with string keys so they are valid TOML.
mod int_keys {
    use std::collections::BTreeMap;

    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(map: &BTreeMap<i64, String>, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            m.serialize_entry(&k.to_string(), v)?;
        }
        m.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<i64, String>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(d)?;
        raw.into_iter()
            .map(|(k, v)| {
                k.trim()
                    .parse::<i64>()
                    .map(|k| (k, v))
                    .map_err(|_| serde::de::Error::custom(format!("value table key `{k}` is not an integer")))
            })
            .collect()
    }
}

/// A (possibly partial, possibly hypothetical) signal within a message.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SignalAnnotation {
    pub name: String,
    /// Position of the signal's least significant bit, numbered
    /// `byte * 8 + bit` (bit 0 = LSB of the byte), for both byte orders.
    pub start_bit: u16,
    pub length: u16,
    #[serde(default, skip_serializing_if = "is_default_order")]
    pub byte_order: ByteOrder,
    #[serde(default, skip_serializing_if = "is_false")]
    pub signed: bool,
    /// The bits hold a floating-point number rather than an integer, in the
    /// [`FloatFormat`] that goes with the length. `signed` means nothing for
    /// such a signal and is kept false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub float: bool,
    /// How many bits of a float narrower than 32 bits are its exponent, when
    /// not the 5 that half precision has. Kept `None` for every other signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exponent_bits: Option<u8>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub factor: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub offset: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receivers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplex: Option<Multiplex>,
    /// J1939 suspect parameter number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spn: Option<u32>,
    #[serde(default, skip_serializing_if = "Confidence::is_default")]
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
    /// Whether the signal is written to DBC exports. Of a set of overlapping
    /// alternatives only one may be exported.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub export: bool,
    /// Raw value to label (DBC `VAL_`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", with = "int_keys")]
    pub value_table: BTreeMap<i64, String>,
}

fn is_default_order(o: &ByteOrder) -> bool {
    *o == ByteOrder::Intel
}

/// What the bits of a signal are read as. This is how a signal's type is
/// shown and chosen; it follows from `float`, `signed` and the length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignalKind {
    /// A one-bit flag.
    Bit,
    /// An unsigned integer of 2 to 64 bits.
    Unsigned,
    /// A two's complement integer.
    Signed,
    /// A floating-point number in one of the widths of [`FLOAT_LENGTHS`].
    Float,
}

impl SignalKind {
    /// In the order a user cycles through them.
    pub const ALL: [SignalKind; 4] = [SignalKind::Unsigned, SignalKind::Signed, SignalKind::Float, SignalKind::Bit];

    pub fn name(self) -> &'static str {
        match self {
            SignalKind::Bit => "bit",
            SignalKind::Unsigned => "uint",
            SignalKind::Signed => "int",
            SignalKind::Float => "float",
        }
    }

    /// Whether the kind leaves the width to the user.
    pub fn is_integer(self) -> bool {
        matches!(self, SignalKind::Unsigned | SignalKind::Signed)
    }
}

/// Widths a float signal can have: IEEE 754 half, single and double
/// precision, and four widths below half precision.
pub const FLOAT_LENGTHS: [u16; 7] = [8, 10, 12, 14, 16, 32, 64];

/// [`FLOAT_LENGTHS`] as a message says them.
pub const FLOAT_LENGTHS_TEXT: &str = "8, 10, 12, 14, 16, 32 or 64";

/// How the bits of a float signal are read. From the most significant bit
/// down there are a sign bit, `exponent` bits of biased exponent and
/// `fraction` bits, and they mean what IEEE 754 has them mean: subnormal
/// numbers, infinities and NaN included.
///
/// At 32 and 64 bits this is single and double precision and nothing else.
/// A narrower float has the 5-bit exponent of half precision unless another
/// is chosen: at 16 bits that is half precision itself, and below 16 bits a
/// half float that stops after its leading bits. No standard says how a
/// float that short is split, so the exponent may have any width that leaves
/// a fraction bit and a range a double can hold. With 8 or 11 bits the float
/// is the leading bits of a single or a double.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FloatFormat {
    exponent: u8,
    fraction: u8,
}

impl FloatFormat {
    pub const HALF: FloatFormat = FloatFormat { exponent: 5, fraction: 10 };
    pub const SINGLE: FloatFormat = FloatFormat { exponent: 8, fraction: 23 };
    pub const DOUBLE: FloatFormat = FloatFormat { exponent: 11, fraction: 52 };

    /// The exponent width of a float narrower than 32 bits when none is chosen.
    pub const SHORT_EXPONENT: u8 = Self::HALF.exponent;

    /// The exponent widths a float of `length` bits can have, or `None` when
    /// no float is that wide.
    pub fn exponents(length: u16) -> Option<RangeInclusive<u8>> {
        match length {
            32 => Some(Self::SINGLE.exponent..=Self::SINGLE.exponent),
            64 => Some(Self::DOUBLE.exponent..=Self::DOUBLE.exponent),
            l if FLOAT_LENGTHS.contains(&l) => Some(2..=(l as u8 - 2).min(Self::DOUBLE.exponent)),
            _ => None,
        }
    }

    /// The exponent width a float of `length` bits has when none is chosen.
    pub fn usual_exponent(length: u16) -> Option<u8> {
        Self::exponents(length).map(|range| Self::SHORT_EXPONENT.clamp(*range.start(), *range.end()))
    }

    /// The format of a float of `length` bits: with an exponent of `exponent`
    /// bits (as near to that as the width allows), or of the usual width.
    pub fn new(length: u16, exponent: Option<u8>) -> Option<FloatFormat> {
        let range = Self::exponents(length)?;
        let exponent = exponent.unwrap_or(Self::SHORT_EXPONENT).clamp(*range.start(), *range.end());
        Some(FloatFormat { exponent, fraction: (length - 1) as u8 - exponent })
    }

    /// Bits of the exponent: 2 to 11.
    pub fn exponent(self) -> u8 {
        self.exponent
    }

    /// Bits of the fraction: 1 to 52.
    pub fn fraction(self) -> u8 {
        self.fraction
    }

    /// Bits of the whole float.
    pub fn length(self) -> u16 {
        1 + self.exponent as u16 + self.fraction as u16
    }

    /// Whether the float is shorter than single precision, and so has an
    /// exponent width that is a choice rather than a standard.
    pub fn is_short(self) -> bool {
        self.length() < 32
    }

    /// What IEEE 754 calls the format, when it is one of its own.
    pub fn ieee_name(self) -> Option<&'static str> {
        match self {
            Self::HALF => Some("half"),
            Self::SINGLE => Some("single"),
            Self::DOUBLE => Some("double"),
            _ => None,
        }
    }
}

impl fmt::Display for FloatFormat {
    /// `5-bit exponent, 10-bit fraction (IEEE half precision)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-bit exponent, {}-bit fraction", self.exponent, self.fraction)?;
        match self.ieee_name() {
            Some(name) => write!(f, " (IEEE {name} precision)"),
            None => Ok(()),
        }
    }
}

impl SignalAnnotation {
    pub fn new(name: impl Into<String>, start_bit: u16, length: u16, byte_order: ByteOrder) -> Self {
        Self {
            name: name.into(),
            start_bit,
            length,
            byte_order,
            signed: false,
            float: false,
            exponent_bits: None,
            factor: 1.0,
            offset: 0.0,
            min: None,
            max: None,
            unit: None,
            description: None,
            receivers: Vec::new(),
            multiplex: None,
            spn: None,
            confidence: Confidence::Unknown,
            tags: BTreeSet::new(),
            export: true,
            value_table: BTreeMap::new(),
        }
    }

    pub fn kind(&self) -> SignalKind {
        if self.float {
            SignalKind::Float
        } else if self.signed {
            SignalKind::Signed
        } else if self.length == 1 {
            SignalKind::Bit
        } else {
            SignalKind::Unsigned
        }
    }

    /// Whether the signal is a one-bit flag.
    pub fn is_flag(&self) -> bool {
        self.kind() == SignalKind::Bit
    }

    /// Whether the type and the width go together: a float has one of the
    /// widths of [`FLOAT_LENGTHS`].
    pub fn has_valid_width(&self) -> bool {
        (1..=64).contains(&self.length) && (!self.float || FLOAT_LENGTHS.contains(&self.length))
    }

    /// How the bits of a float signal are read; `None` for an integer, and
    /// for a float of a width no format has.
    pub fn float_format(&self) -> Option<FloatFormat> {
        if self.float { FloatFormat::new(self.length, self.exponent_bits) } else { None }
    }

    /// Clear the settings that mean nothing for the type and width the
    /// signal has now: the sign of a float, and an exponent width that is the
    /// usual one or belongs to no float narrower than 32 bits. An exponent
    /// wider or narrower than the float has room for is brought into range.
    pub fn tidy(&mut self) {
        self.signed &= !self.float;
        let usual = FloatFormat::usual_exponent(self.length);
        self.exponent_bits = match (self.exponent_bits, self.float_format()) {
            (Some(_), Some(format)) if Some(format.exponent) != usual => Some(format.exponent),
            _ => None,
        };
    }
}

/// Everything known about one message ID. Any subset of fields may be set.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct MessageAnnotation {
    /// DBC message name, e.g. `EngineStatus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free text; may be partial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
    /// Transmitting node name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transmitter: Option<String>,
    #[serde(default, skip_serializing_if = "Confidence::is_default")]
    pub confidence: Confidence,
    /// Payload length to export when the message is not present in any loaded capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dlc: Option<u8>,
    /// Cycle time carried over from an imported DBC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_time_ms: Option<u32>,
    /// Notes on raw bytes or bit ranges that are not (yet) signals.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub byte_notes: BTreeMap<BitSpan, String>,
    #[serde(default, rename = "signal", skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalAnnotation>,
}

impl MessageAnnotation {
    /// True when nothing has been recorded (the entry can be dropped).
    pub fn is_empty(&self) -> bool {
        *self == MessageAnnotation::default()
    }

    pub fn signal(&self, name: &str) -> Option<&SignalAnnotation> {
        self.signals.iter().find(|s| s.name == name)
    }

    /// A signal name not yet used in this message, derived from `base`.
    pub fn unique_signal_name(&self, base: &str) -> String {
        unique_name(base, |n| self.signals.iter().any(|s| s.name == n))
    }
}

/// `base`, or `base_2`, `base_3`… — the first that `taken` rejects.
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base}_{i}")).find(|n| !taken(n)).unwrap()
}

/// Whether `s` is a valid DBC identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Recommended maximum identifier length for DBC tools.
pub const MAX_IDENTIFIER_LEN: usize = 32;

/// Turn arbitrary text into a valid DBC identifier.
pub fn sanitize_identifier(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_underscore = false;
    for c in s.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_underscore = false;
        } else if !last_underscore {
            out.push('_');
            last_underscore = true;
        }
    }
    let trimmed = out.trim_end_matches('_');
    let mut out = if trimmed.is_empty() { "_".to_string() } else { trimmed.to_string() };
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// Largest suspect parameter number a J1939 trouble code can carry (19 bits).
pub const MAX_SPN: u32 = 0x7_FFFF;
/// Largest failure mode identifier (5 bits).
pub const MAX_FMI: u8 = 31;

/// A J1939 trouble code as it is known whoever reports it: the suspect
/// parameter number, which says what is in trouble, and the failure mode
/// identifier, which says in what way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DtcId {
    pub spn: u32,
    pub fmi: u8,
}

impl DtcId {
    pub fn new(spn: u32, fmi: u8) -> DtcId {
        DtcId { spn, fmi }
    }

    /// Whether both numbers are ones a trouble code can carry.
    pub fn is_valid(&self) -> bool {
        (1..=MAX_SPN).contains(&self.spn) && self.fmi <= MAX_FMI
    }
}

impl fmt::Display for DtcId {
    /// `SPN 100 FMI 1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SPN {} FMI {}", self.spn, self.fmi)
    }
}

/// What the user knows about one trouble code. Any subset may be set.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DtcDef {
    /// The code in a line, e.g. `Oil pressure critically low`. Without one
    /// the code goes by the name of its SPN and its failure mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free text; may be partial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl DtcDef {
    /// True when nothing has been recorded (the entry can be dropped).
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.description.is_none()
    }
}

/// SPN names, written with string keys so they are valid TOML:
/// `[spn]` followed by `100 = "Engine oil pressure"`.
mod spn_names {
    use std::collections::BTreeMap;

    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serializer};

    use super::MAX_SPN;

    pub fn serialize<S: Serializer>(map: &BTreeMap<u32, String>, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(map.len()))?;
        for (spn, name) in map {
            m.serialize_entry(&spn.to_string(), name)?;
        }
        m.end()
    }

    pub fn parse<E: serde::de::Error>(key: &str) -> Result<u32, E> {
        key.trim()
            .parse::<u32>()
            .ok()
            .filter(|spn| (1..=MAX_SPN).contains(spn))
            .ok_or_else(|| E::custom(format!("`{key}` is not an SPN (1 to {MAX_SPN})")))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<u32, String>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(d)?;
        raw.into_iter().map(|(key, name)| parse(&key).map(|spn| (spn, name))).collect()
    }
}

/// Trouble codes, written as one table per code under its SPN and FMI:
/// `[dtc.100.1]`.
mod dtc_table {
    use std::collections::BTreeMap;

    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{DtcDef, DtcId, MAX_FMI};

    /// The codes of one SPN, by failure mode.
    struct OfSpn<'a>(Vec<(u8, &'a DtcDef)>);

    impl Serialize for OfSpn<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut m = s.serialize_map(Some(self.0.len()))?;
            for (fmi, def) in &self.0 {
                m.serialize_entry(&fmi.to_string(), def)?;
            }
            m.end()
        }
    }

    pub fn serialize<S: Serializer>(map: &BTreeMap<DtcId, DtcDef>, s: S) -> Result<S::Ok, S::Error> {
        // The map is in order of SPN, so the codes of an SPN are neighbours.
        let mut by_spn: Vec<(u32, OfSpn)> = Vec::new();
        for (id, def) in map {
            match by_spn.last_mut() {
                Some((spn, codes)) if *spn == id.spn => codes.0.push((id.fmi, def)),
                _ => by_spn.push((id.spn, OfSpn(vec![(id.fmi, def)]))),
            }
        }
        let mut m = s.serialize_map(Some(by_spn.len()))?;
        for (spn, codes) in &by_spn {
            m.serialize_entry(&spn.to_string(), codes)?;
        }
        m.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<DtcId, DtcDef>, D::Error> {
        use serde::de::Error;
        let raw = BTreeMap::<String, BTreeMap<String, DtcDef>>::deserialize(d)?;
        let mut out = BTreeMap::new();
        for (spn_key, codes) in raw {
            let spn = super::spn_names::parse(&spn_key)?;
            for (fmi_key, def) in codes {
                let fmi = fmi_key
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|fmi| *fmi <= MAX_FMI)
                    .ok_or_else(|| D::Error::custom(format!("`{fmi_key}` is not an FMI (0 to {MAX_FMI})")))?;
                out.insert(DtcId { spn, fmi }, def);
            }
        }
        Ok(out)
    }
}

/// The complete annotation project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Project {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Protocol::is_default")]
    pub protocol: Protocol,
    #[serde(default, skip_serializing_if = "TimeAlign::is_default")]
    pub time_align: TimeAlign,
    /// User-supplied CSV of J1939 PGN/SPN names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub j1939_names: Option<PathBuf>,
    #[serde(default, rename = "export", skip_serializing_if = "is_default_export")]
    pub dbc_settings: DbcExportSettings,
    #[serde(default, rename = "capture", skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<CaptureRef>,
    #[serde(default, rename = "tag", skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<TagDef>,
    #[serde(default, rename = "node", skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<NodeDef>,
    #[serde(default, rename = "bookmark", skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<Bookmark>,
    #[serde(default, rename = "filter", skip_serializing_if = "Vec::is_empty")]
    pub saved_filters: Vec<SavedFilter>,
    /// What J1939 SPNs stand for, as far as trouble codes name them.
    #[serde(default, rename = "spn", skip_serializing_if = "BTreeMap::is_empty", with = "spn_names")]
    pub spn_names: BTreeMap<u32, String>,
    /// What is known about particular J1939 trouble codes.
    #[serde(default, rename = "dtc", skip_serializing_if = "BTreeMap::is_empty", with = "dtc_table")]
    pub dtcs: BTreeMap<DtcId, DtcDef>,
    #[serde(default, rename = "message", skip_serializing_if = "BTreeMap::is_empty")]
    pub messages: BTreeMap<MessageKey, MessageAnnotation>,
}

fn is_default_export(s: &DbcExportSettings) -> bool {
    *s == DbcExportSettings::default()
}

impl Default for Project {
    fn default() -> Self {
        Self {
            version: PROJECT_VERSION,
            protocol: Protocol::Raw,
            time_align: TimeAlign::FirstFrame,
            j1939_names: None,
            dbc_settings: DbcExportSettings::default(),
            captures: Vec::new(),
            tags: Vec::new(),
            nodes: Vec::new(),
            bookmarks: Vec::new(),
            saved_filters: Vec::new(),
            spn_names: BTreeMap::new(),
            dtcs: BTreeMap::new(),
            messages: BTreeMap::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("{path}: project format version {found} is newer than this cantilever understands ({supported})")]
    TooNew { path: PathBuf, found: u32, supported: u32 },
    #[error("cannot serialise project: {0}")]
    Serialize(String),
}

/// One step that upgrades a parsed project table from `from` to `from + 1`.
type Migration = fn(&mut toml::Table);

/// `MIGRATIONS[i]` upgrades format version `i + 1` to `i + 2`.
/// (Version 1 is the first format, so there is nothing to migrate yet.)
const MIGRATIONS: &[Migration] = &[];

impl Project {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a project from TOML text, upgrading older format versions.
    pub fn from_toml_str(text: &str) -> Result<Project, String> {
        let mut table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let version = match table.get("version") {
            None => 1,
            Some(toml::Value::Integer(v)) if *v >= 1 => *v as u32,
            Some(other) => return Err(format!("invalid version `{other}`")),
        };
        if version > PROJECT_VERSION {
            return Err(format!("version-too-new:{version}"));
        }
        for migrate in &MIGRATIONS[(version as usize - 1).min(MIGRATIONS.len())..] {
            migrate(&mut table);
        }
        table.insert("version".into(), toml::Value::Integer(PROJECT_VERSION as i64));
        let mut project: Project = table.try_into().map_err(|e: toml::de::Error| e.to_string())?;
        project.normalise();
        Ok(project)
    }

    pub fn to_toml_string(&self) -> Result<String, ProjectError> {
        toml::to_string_pretty(self).map_err(|e| ProjectError::Serialize(e.to_string()))
    }

    /// Drop empty annotations and definitions, make sure every used tag is
    /// defined, and clear settings that mean nothing (see
    /// [`SignalAnnotation::tidy`]).
    pub fn normalise(&mut self) {
        self.messages.retain(|_, m| !m.is_empty());
        self.spn_names.retain(|_, name| !name.trim().is_empty());
        self.dtcs.retain(|_, def| !def.is_empty());
        for s in self.messages.values_mut().flat_map(|m| &mut m.signals) {
            s.tidy();
        }
        let used: BTreeSet<String> = self
            .messages
            .values()
            .flat_map(|m| m.tags.iter().chain(m.signals.iter().flat_map(|s| s.tags.iter())))
            .cloned()
            .collect();
        for name in used {
            self.ensure_tag(&name);
        }
    }

    /// Load a project file. Relative capture paths are resolved against the
    /// project file's directory.
    pub fn load(path: &Path) -> Result<Project, ProjectError> {
        let text =
            std::fs::read_to_string(path).map_err(|source| ProjectError::Io { path: path.to_path_buf(), source })?;
        let mut project = Self::from_toml_str(&text).map_err(|message| {
            match message.strip_prefix("version-too-new:").and_then(|v| v.parse().ok()) {
                Some(found) => ProjectError::TooNew { path: path.to_path_buf(), found, supported: PROJECT_VERSION },
                None => ProjectError::Parse { path: path.to_path_buf(), message },
            }
        })?;
        let base = project_dir(path);
        for c in &mut project.captures {
            if c.path.is_relative() {
                c.path = base.join(&c.path);
            }
        }
        if let Some(p) = &mut project.j1939_names
            && p.is_relative()
        {
            *p = base.join(&*p);
        }
        if let Some(p) = &mut project.dbc_settings.output
            && p.is_relative()
        {
            *p = base.join(&*p);
        }
        Ok(project)
    }

    /// Save atomically (temp file + rename). Paths are written relative to
    /// the project file where possible.
    pub fn save(&self, path: &Path) -> Result<(), ProjectError> {
        let base = project_dir(path);
        let mut out = self.clone();
        out.version = PROJECT_VERSION;
        for c in &mut out.captures {
            c.path = relative_to(&c.path, &base);
        }
        if let Some(p) = &mut out.j1939_names {
            *p = relative_to(p, &base);
        }
        if let Some(p) = &mut out.dbc_settings.output {
            *p = relative_to(p, &base);
        }
        let text = out.to_toml_string()?;
        write_atomic(path, text.as_bytes()).map_err(|source| ProjectError::Io { path: path.to_path_buf(), source })
    }

    pub fn annotation(&self, key: MessageKey) -> Option<&MessageAnnotation> {
        self.messages.get(&key)
    }

    /// Display name of a message, if it has one.
    pub fn name(&self, key: MessageKey) -> Option<&str> {
        self.messages.get(&key).and_then(|m| m.name.as_deref())
    }

    pub fn tag(&self, name: &str) -> Option<&TagDef> {
        self.tags.iter().find(|t| t.name == name)
    }

    /// Define `name` as a tag if it is not one yet; returns true when added.
    pub fn ensure_tag(&mut self, name: &str) -> bool {
        if self.tag(name).is_some() {
            return false;
        }
        let colour = Colour::auto(self.tags.len());
        self.tags.push(TagDef { name: name.to_string(), colour, description: None });
        true
    }

    /// How many messages and signals carry `tag`.
    pub fn tag_usage(&self, tag: &str) -> usize {
        self.messages
            .values()
            .map(|m| m.tags.contains(tag) as usize + m.signals.iter().filter(|s| s.tags.contains(tag)).count())
            .sum()
    }

    /// Rename a tag everywhere. Renaming onto an existing tag merges the two.
    pub fn rename_tag(&mut self, from: &str, to: &str) {
        if from == to || self.tag(from).is_none() {
            return;
        }
        if self.tag(to).is_some() {
            self.tags.retain(|t| t.name != from);
        } else if let Some(t) = self.tags.iter_mut().find(|t| t.name == from) {
            t.name = to.to_string();
        }
        let swap = |set: &mut BTreeSet<String>| {
            if set.remove(from) {
                set.insert(to.to_string());
            }
        };
        for m in self.messages.values_mut() {
            swap(&mut m.tags);
            m.signals.iter_mut().for_each(|s| swap(&mut s.tags));
        }
        for f in &mut self.saved_filters {
            f.expr = rename_tag_in_filter(&f.expr, from, to);
        }
    }

    /// Remove a tag definition and every use of it.
    pub fn delete_tag(&mut self, name: &str) {
        self.tags.retain(|t| t.name != name);
        for m in self.messages.values_mut() {
            m.tags.remove(name);
            m.signals.iter_mut().for_each(|s| {
                s.tags.remove(name);
            });
        }
        self.messages.retain(|_, m| !m.is_empty());
    }

    pub fn node(&self, name: &str) -> Option<&NodeDef> {
        self.nodes.iter().find(|n| n.name == name)
    }

    /// Define a node if it does not exist yet; returns true when added.
    pub fn ensure_node(&mut self, name: &str) -> bool {
        if self.node(name).is_some() {
            return false;
        }
        self.nodes.push(NodeDef { name: name.to_string(), ..Default::default() });
        true
    }

    /// What the project calls SPN `spn`.
    pub fn spn_name(&self, spn: u32) -> Option<&str> {
        self.spn_names.get(&spn).map(String::as_str)
    }

    /// What the project knows about one trouble code.
    pub fn dtc(&self, id: DtcId) -> Option<&DtcDef> {
        self.dtcs.get(&id)
    }

    /// Name SPN `spn`, or with an empty name forget what it was called.
    pub fn set_spn_name(&mut self, spn: u32, name: &str) {
        match name.trim() {
            "" => self.spn_names.remove(&spn),
            name => self.spn_names.insert(spn, name.to_string()),
        };
    }

    /// Change what is known about a trouble code. A definition that says
    /// nothing afterwards is dropped.
    pub fn edit_dtc(&mut self, id: DtcId, change: impl FnOnce(&mut DtcDef)) {
        let def = self.dtcs.entry(id).or_default();
        change(def);
        if def.is_empty() {
            self.dtcs.remove(&id);
        }
    }

    /// A capture label not yet used in the project, derived from `base`.
    pub fn unique_label(&self, base: &str) -> String {
        if !self.captures.iter().any(|c| c.label == base) {
            return base.to_string();
        }
        (2..).map(|i| format!("{base}-{i}")).find(|l| !self.captures.iter().any(|c| &c.label == l)).unwrap()
    }

    /// Message keys that carry any annotation, in ID order.
    pub fn annotated_keys(&self) -> impl Iterator<Item = MessageKey> + '_ {
        self.messages.keys().copied()
    }
}

/// Replace `tag:from` terms in a filter expression.
pub fn rename_tag_in_filter(expr: &str, from: &str, to: &str) -> String {
    expr.split(' ')
        .map(|term| {
            let (neg, body) = match term.strip_prefix('-') {
                Some(b) => ("-", b),
                None => ("", term),
            };
            match body.strip_prefix("tag:") {
                Some(t) if t == from => format!("{neg}tag:{to}"),
                _ => term.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Directory that relative paths in a project file are resolved against.
pub fn project_dir(project_path: &Path) -> PathBuf {
    let dir = project_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// Path of the autosave file that shadows a project file.
pub fn autosave_path(project_path: &Path) -> PathBuf {
    let mut name = project_path.as_os_str().to_os_string();
    name.push(".autosave");
    PathBuf::from(name)
}

/// Write a file atomically: write a sibling temp file, then rename over the target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Remove `.` components and fold `..` into the component before it, without
/// touching the file system (so a `..` that follows a symbolic link is folded
/// like any other). `..` at the root is dropped; leading `..` of a relative
/// path are kept.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    if out.is_empty() { PathBuf::from(".") } else { out.iter().map(|c| c.as_os_str()).collect() }
}

/// Express `path` relative to `base` when both are absolute and share a root;
/// otherwise return it unchanged.
pub fn relative_to(path: &Path, base: &Path) -> PathBuf {
    if !path.is_absolute() || !base.is_absolute() {
        return path.to_path_buf();
    }
    // Compare component by component only once `..` is out of the way:
    // `/a/proj/..` is `/a`, not a directory two levels below it.
    let (path, base) = (&clean_path(path), &clean_path(base));
    let p: Vec<Component> = path.components().collect();
    let b: Vec<Component> = base.components().collect();
    // Different roots or drive prefixes: keep the absolute path.
    if p.first() != b.first() {
        return path.to_path_buf();
    }
    let common = p.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if matches!(b.get(common - 1), Some(Component::Prefix(_))) {
        return path.to_path_buf();
    }
    let mut out = PathBuf::new();
    for _ in common..b.len() {
        out.push("..");
    }
    for c in &p[common..] {
        out.push(c.as_os_str());
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Project {
        let mut p = Project::new();
        p.captures.push(CaptureRef {
            path: PathBuf::from("logs/idle.log"),
            label: "idle".into(),
            colour: Colour::Cyan,
            offset_us: 0,
            iface: None,
            bitrate: Some(500_000),
            sha256: Some("ab".repeat(32)),
        });
        p.captures.push(CaptureRef {
            path: PathBuf::from("logs/brake.log.gz"),
            label: "brake".into(),
            colour: Colour::Rgb(0xFF, 0x88, 0x00),
            offset_us: -1_250_000,
            iface: Some("can1".into()),
            bitrate: None,
            sha256: None,
        });
        p.tags.push(TagDef { name: "brake".into(), colour: Colour::Red, description: Some("Brake system".into()) });
        p.nodes.push(NodeDef {
            name: "ABS".into(),
            address: Some(0x0B),
            j1939_name: Some(0x8000_0000_0000_0001),
            description: None,
        });
        p.bookmarks.push(Bookmark { capture: "idle".into(), ts_us: 1_500_000, note: "pedal pressed".into() });
        p.saved_filters.push(SavedFilter { name: "brakes".into(), expr: "tag:brake changing".into() });
        let mut msg = MessageAnnotation {
            name: Some("BrakeStatus".into()),
            description: Some("Changes when the pedal is pressed.\nByte 3 unknown.".into()),
            transmitter: Some("ABS".into()),
            confidence: Confidence::Likely,
            ..Default::default()
        };
        msg.tags.insert("brake".into());
        msg.byte_notes.insert(BitSpan::byte(3), "looks like a rolling counter".into());
        msg.byte_notes.insert(BitSpan::bits(44, 47), "status nibble?".into());
        let mut sig = SignalAnnotation::new("PedalPos", 8, 8, ByteOrder::Intel);
        sig.factor = 0.4;
        sig.unit = Some("%".into());
        sig.confidence = Confidence::Guess;
        sig.min = Some(0.0);
        sig.max = Some(100.0);
        msg.signals.push(sig);
        let mut state = SignalAnnotation::new("BrakeState", 23, 3, ByteOrder::Motorola);
        state.value_table.insert(0, "Off".into());
        state.value_table.insert(1, "On".into());
        state.value_table.insert(-1, "Error".into());
        state.signed = true;
        state.multiplex = Some(Multiplex::Multiplexed(3));
        state.export = false;
        state.spn = Some(597);
        msg.signals.push(state);
        p.messages.insert(MessageKey::standard(0x1A0), msg);
        p.messages.insert(
            MessageKey::extended(0x18FEF100),
            MessageAnnotation { tags: ["brake".to_string()].into(), ..Default::default() },
        );
        p.messages.insert(
            MessageKey::standard(0x123).with_fd(true),
            MessageAnnotation { name: Some("FdThing".into()), dlc: Some(64), ..Default::default() },
        );
        p.protocol = Protocol::J1939;
        p.dbc_settings.scope = ExportScope::Tagged("brake".into());
        p.dbc_settings.include_guesses = true;
        p
    }

    #[test]
    fn toml_round_trip() {
        let p = sample();
        let text = p.to_toml_string().unwrap();
        let back = Project::from_toml_str(&text).unwrap();
        assert_eq!(back, p, "{text}");
        // And the text is stable.
        assert_eq!(back.to_toml_string().unwrap(), text);
    }

    #[test]
    fn toml_shape_matches_documented_layout() {
        let text = sample().to_toml_string().unwrap();
        for needle in [
            "version = 1",
            "protocol = \"j1939\"",
            "[[capture]]",
            "label = \"idle\"",
            "bitrate = 500000",
            "offset_us = -1250000",
            "colour = \"#ff8800\"",
            "[[tag]]",
            "[message.0x1A0]",
            "name = \"BrakeStatus\"",
            "confidence = \"likely\"",
            "[[message.0x1A0.signal]]",
            "start_bit = 8",
            "factor = 0.4",
            "byte_order = \"motorola\"",
            "multiplex = \"m3\"",
            "[message.0x18FEF100x]",
            "[message.\"0x123+fd\"]",
            "j1939_name = \"0x8000000000000001\"",
            "scope = \"tag:brake\"",
        ] {
            assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
        }
        // Defaults are not written.
        assert!(!text.contains("signed = false"));
        assert!(!text.contains("float"));
        assert!(!text.contains("export = true"));
    }

    #[test]
    fn float_signals_in_toml() {
        let mut p = Project::new();
        let mut volts = SignalAnnotation::new("Volts", 0, 32, ByteOrder::Intel);
        volts.float = true;
        let key = MessageKey::standard(0x200);
        p.messages.insert(key, MessageAnnotation { signals: vec![volts], ..Default::default() });
        let text = p.to_toml_string().unwrap();
        assert!(text.contains("float = true") && !text.contains("signed"), "{text}");
        assert_eq!(Project::from_toml_str(&text).unwrap(), p);
        // The sign of a float means nothing; a file that sets both is tidied on load.
        let both = text.replace("float = true", "float = true\nsigned = true");
        let loaded = Project::from_toml_str(&both).unwrap();
        let sig = &loaded.messages[&key].signals[0];
        assert!(sig.float && !sig.signed);
        assert_eq!(sig.kind(), SignalKind::Float);
        // Files written before floats existed read as before.
        let old = "version = 1\n[message.0x200]\n[[message.0x200.signal]]\nname = \"S\"\nstart_bit = 0\nlength = 8\nsigned = true\n";
        let sig = &Project::from_toml_str(old).unwrap().messages[&key].signals[0];
        assert!(sig.signed && !sig.float);

        // A float below 32 bits says how wide its exponent is only when that is not the usual 5 bits.
        let mut p = Project::new();
        let mut short = SignalAnnotation::new("Short", 0, 12, ByteOrder::Intel);
        short.float = true;
        let mut odd = SignalAnnotation::new("Odd", 16, 12, ByteOrder::Intel);
        odd.float = true;
        odd.exponent_bits = Some(4);
        p.messages.insert(key, MessageAnnotation { signals: vec![short, odd], ..Default::default() });
        let text = p.to_toml_string().unwrap();
        assert_eq!(text.matches("float = true").count(), 2, "{text}");
        assert_eq!(text.matches("exponent_bits").count(), 1, "{text}");
        assert!(text.contains("length = 12\nfloat = true\nexponent_bits = 4\n"), "{text}");
        let loaded = Project::from_toml_str(&text).unwrap();
        assert_eq!(loaded, p);
        let formats: Vec<_> = loaded.messages[&key].signals.iter().map(|s| s.float_format().unwrap()).collect();
        assert_eq!(formats.iter().map(|f| (f.exponent(), f.fraction())).collect::<Vec<_>>(), [(5, 6), (4, 7)]);
        // What a file says about the exponent is tidied on load like the sign: the usual
        // width is dropped, one the float has no room for is brought into range, and
        // on anything that is not a short float it means nothing.
        for (written, kept) in
            [("exponent_bits = 5", None), ("exponent_bits = 30", Some(10)), ("exponent_bits = 0", Some(2))]
        {
            let loaded = Project::from_toml_str(&text.replace("exponent_bits = 4", written)).unwrap();
            assert_eq!(loaded.messages[&key].signals[1].exponent_bits, kept, "{written}");
        }
        let integer = text.replace("float = true\nexponent_bits = 4", "exponent_bits = 4");
        let sig = &Project::from_toml_str(&integer).unwrap().messages[&key].signals[1];
        assert_eq!((sig.float, sig.exponent_bits), (false, None));
        let single = text
            .replace("length = 12\nfloat = true\nexponent_bits = 4", "length = 32\nfloat = true\nexponent_bits = 4");
        let sig = &Project::from_toml_str(&single).unwrap().messages[&key].signals[1];
        assert_eq!((sig.float_format(), sig.exponent_bits), (Some(FloatFormat::SINGLE), None));
        assert!(Project::from_toml_str(&text.replace("exponent_bits = 4", "exponent_bits = -1")).is_err());
    }

    #[test]
    fn trouble_codes_in_toml() {
        let mut p = Project::new();
        p.set_spn_name(100, "Engine oil pressure");
        p.set_spn_name(520_200, " Left door switch ");
        p.edit_dtc(DtcId::new(100, 1), |d| {
            d.name = Some("Oil pressure critically low".into());
            d.description = Some("Seen with the sender unplugged.\nRed lamp.".into());
        });
        p.edit_dtc(DtcId::new(100, 18), |d| d.name = Some("Oil pressure low".into()));
        p.edit_dtc(DtcId::new(84, 2), |d| d.description = Some("?".into()));
        assert_eq!(p.spn_name(520_200), Some("Left door switch"));
        let text = p.to_toml_string().unwrap();
        // SPNs and failure modes in the order of their numbers, not of their digits.
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("missing `{needle}` in:\n{text}"));
        assert!(at("[spn]") < at("100 = \"Engine oil pressure\""));
        assert!(at("100 = \"Engine oil pressure\"") < at("520200 = \"Left door switch\""));
        assert!(at("[dtc.84.2]") < at("[dtc.100.1]") && at("[dtc.100.1]") < at("[dtc.100.18]"));
        assert!(text.contains("name = \"Oil pressure critically low\""), "{text}");
        let back = Project::from_toml_str(&text).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.to_toml_string().unwrap(), text);
        assert_eq!(back.dtc(DtcId::new(100, 1)).unwrap().description.as_deref().map(|d| d.lines().count()), Some(2));

        // What is taken back leaves no entry behind, and neither does one a file leaves empty.
        p.set_spn_name(100, "");
        p.edit_dtc(DtcId::new(84, 2), |d| d.description = None);
        assert!(p.spn_name(100).is_none() && p.dtc(DtcId::new(84, 2)).is_none());
        let loaded = Project::from_toml_str("[spn]\n7 = \" \"\n[dtc.7.3]\n[dtc.8.4]\nname = \"x\"\n").unwrap();
        assert_eq!((loaded.spn_names.len(), loaded.dtcs.len()), (0, 1));
        let empty = Project::new().to_toml_string().unwrap();
        assert!(!empty.contains("dtc") && !empty.contains("spn"), "{empty}");
        // Numbers a trouble code cannot carry are refused, by name.
        for (bad, needle) in [
            ("[spn]\n0 = \"x\"", "`0` is not an SPN"),
            ("[spn]\n600000 = \"x\"", "`600000` is not an SPN"),
            ("[spn]\nabc = \"x\"", "`abc` is not an SPN"),
            ("[dtc.100.32]\nname = \"x\"", "`32` is not an FMI"),
            ("[dtc.x.1]\nname = \"x\"", "`x` is not an SPN"),
        ] {
            let err = Project::from_toml_str(bad).unwrap_err();
            assert!(err.contains(needle), "{bad}: {err}");
        }
        assert!(DtcId::new(100, 31).is_valid() && !DtcId::new(0, 1).is_valid() && !DtcId::new(1, 32).is_valid());
    }

    #[test]
    fn parses_the_example_from_the_spec() {
        let text = r##"
version = 1

[[capture]]
path = "logs/idle.log"
label = "idle"
bitrate = 500000
sha256 = "…"

[[tag]]
name = "brake"
colour = "red"

[message."0x1A0"]
name = "BrakeStatus"
description = "Changes when the pedal is pressed. Byte 3 unknown."
tags = ["brake"]
confidence = "likely"
byte_notes = { 3 = "looks like a rolling counter" }

[[message."0x1A0".signal]]
name = "PedalPos"
start_bit = 8
length = 8
byte_order = "intel"
factor = 0.4
unit = "%"
confidence = "guess"
"##;
        let p = Project::from_toml_str(text).unwrap();
        assert_eq!(p.captures[0].bitrate, Some(500_000));
        assert_eq!(p.tags[0].colour, Colour::Red);
        let m = p.annotation(MessageKey::standard(0x1A0)).unwrap();
        assert_eq!(m.confidence, Confidence::Likely);
        assert_eq!(m.byte_notes[&BitSpan::byte(3)], "looks like a rolling counter");
        assert_eq!(m.signals[0].factor, 0.4);
        assert_eq!(m.signals[0].confidence, Confidence::Guess);
        assert!(m.signals[0].export);
    }

    #[test]
    fn version_handling() {
        assert_eq!(Project::from_toml_str("").unwrap().version, PROJECT_VERSION);
        let err = Project::from_toml_str("version = 99").unwrap_err();
        assert!(err.starts_with("version-too-new"), "{err}");
        assert!(Project::from_toml_str("version = \"x\"").is_err());
        assert!(Project::from_toml_str("version = 0").is_err());
    }

    #[test]
    fn unknown_tags_are_defined_on_load_and_empty_annotations_dropped() {
        let p = Project::from_toml_str("[message.\"0x100\"]\ntags = [\"mystery\"]\n[message.\"0x101\"]\n").unwrap();
        assert!(p.tag("mystery").is_some());
        assert_eq!(p.messages.len(), 1);
    }

    #[test]
    fn bad_keys_are_reported() {
        let err = Project::from_toml_str("[message.\"nope\"]\nname = \"X\"\n").unwrap_err();
        assert!(err.contains("invalid message key"), "{err}");
        let err = Project::from_toml_str("[message.\"0x1\"]\nbyte_notes = { zz = \"a\" }\n").unwrap_err();
        assert!(err.contains("invalid bit span"), "{err}");
    }

    #[test]
    fn tag_rename_merge_delete() {
        let mut p = sample();
        p.ensure_tag("engine");
        p.messages.get_mut(&MessageKey::standard(0x1A0)).unwrap().signals[0].tags.insert("engine".into());
        assert_eq!(p.tag_usage("brake"), 2);
        p.rename_tag("brake", "braking");
        assert!(p.tag("brake").is_none());
        assert_eq!(p.tag("braking").unwrap().colour, Colour::Red);
        assert_eq!(p.tag_usage("braking"), 2);
        assert_eq!(p.saved_filters[0].expr, "tag:braking changing");
        // Merge "engine" into "braking".
        p.rename_tag("engine", "braking");
        assert!(p.tag("engine").is_none());
        assert_eq!(p.tag_usage("braking"), 3);
        p.delete_tag("braking");
        assert_eq!(p.tag_usage("braking"), 0);
        // The message that only had the tag is gone entirely.
        assert!(p.annotation(MessageKey::extended(0x18FEF100)).is_none());
    }

    #[test]
    fn bit_span_text_forms() {
        for (span, text, words) in [
            (BitSpan::byte(3), "3", "byte 3"),
            (BitSpan::bytes(3, 4), "3-4", "bytes 3-4"),
            (BitSpan::bits(12, 12), "b12", "bit 12"),
            (BitSpan::bits(12, 15), "b12-15", "bits 12-15"),
            (BitSpan::bits(8, 15), "1", "byte 1"),
        ] {
            assert_eq!(span.to_string(), text);
            assert_eq!(text.parse::<BitSpan>().unwrap(), span);
            assert_eq!(span.describe(), words);
            assert_eq!(BitSpan::parse_description(words), Some(span));
        }
        for bad in ["", "x", "4-3", "64", "b512", "b", "1-"] {
            assert!(bad.parse::<BitSpan>().is_err(), "{bad}");
        }
        assert_eq!(BitSpan::parse_description("nibble 3"), None);
    }

    #[test]
    fn identifiers() {
        assert!(is_valid_identifier("EngineSpeed_2"));
        assert!(is_valid_identifier("_x"));
        assert!(!is_valid_identifier("2fast"));
        assert!(!is_valid_identifier("has space"));
        assert!(!is_valid_identifier(""));
        assert_eq!(sanitize_identifier("Engine speed (rpm)"), "Engine_speed_rpm");
        assert_eq!(sanitize_identifier("2fast"), "_2fast");
        assert_eq!(sanitize_identifier("  "), "_");
        assert_eq!(sanitize_identifier("ok_name"), "ok_name");
        assert_eq!(sanitize_identifier("°C temp"), "_C_temp");
        assert!(is_valid_identifier(&sanitize_identifier("°C temp")));
    }

    #[test]
    fn unique_names_and_labels() {
        let mut p = sample();
        assert_eq!(p.unique_label("new"), "new");
        assert_eq!(p.unique_label("idle"), "idle-2");
        p.captures[1].label = "idle-2".into();
        assert_eq!(p.unique_label("idle"), "idle-3");
        let m = p.annotation(MessageKey::standard(0x1A0)).unwrap();
        assert_eq!(m.unique_signal_name("PedalPos"), "PedalPos_2");
        assert_eq!(m.unique_signal_name("Fresh"), "Fresh");
    }

    #[test]
    fn colours() {
        assert_eq!("grey".parse::<Colour>().unwrap(), Colour::Gray);
        assert_eq!("#FF8800".parse::<Colour>().unwrap(), Colour::Rgb(255, 136, 0));
        assert!("#12".parse::<Colour>().is_err());
        assert!("chartreuse".parse::<Colour>().is_err());
        for (name, c) in Colour::NAMED {
            assert_eq!(c.to_string(), name);
            assert_eq!(name.parse::<Colour>().unwrap(), c);
        }
    }

    #[test]
    fn relative_paths() {
        if cfg!(windows) {
            return;
        }
        let rel = |p: &str, b: &str| relative_to(Path::new(p), Path::new(b)).to_string_lossy().into_owned();
        assert_eq!(rel("/a/b/logs/x.log", "/a/b"), "logs/x.log");
        assert_eq!(rel("/a/x.log", "/a/b/c"), "../../x.log");
        assert_eq!(rel("/a/b", "/a/b"), ".");
        assert_eq!(rel("rel/x.log", "/a/b"), "rel/x.log");
        assert_eq!(rel("/x.log", "/a"), "../x.log");
        // `..` and `.` in either argument are resolved before comparing.
        assert_eq!(rel("/a/logs/x.log", "/a/proj/.."), "logs/x.log");
        assert_eq!(rel("/a/proj/../logs/./x.log", "/a/proj"), "../logs/x.log");
        assert_eq!(rel("/a/b/../../c/x.log", "/d"), "../c/x.log");
    }

    #[test]
    fn cleaned_paths() {
        if cfg!(windows) {
            return;
        }
        let clean = |p: &str| clean_path(Path::new(p)).to_string_lossy().into_owned();
        assert_eq!(clean("/a/./b/../c/x.log"), "/a/c/x.log");
        assert_eq!(clean("/a/b/"), "/a/b");
        assert_eq!(clean("/../x.log"), "/x.log");
        assert_eq!(clean("../logs/../x.log"), "../x.log");
        assert_eq!(clean("../../x.log"), "../../x.log");
        assert_eq!(clean("./x.log"), "x.log");
        assert_eq!(clean("a/.."), ".");
    }

    #[test]
    fn save_and_load_resolve_paths() {
        let dir = std::env::temp_dir().join(format!("cantilever-project-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let mut p = sample();
        p.captures[0].path = dir.join("logs/idle.log");
        p.captures[1].path = dir.join("logs/brake.log.gz");
        p.dbc_settings.output = Some(dir.join("out/car.dbc"));
        let file = dir.join("analysis.cantilever.toml");
        p.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("path = \"logs/idle.log\""), "{text}");
        assert!(text.contains("output = \"out/car.dbc\""), "{text}");
        let back = Project::load(&file).unwrap();
        assert_eq!(back, p);
        // No temp files left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        assert_eq!(autosave_path(&file).file_name().unwrap(), "analysis.cantilever.toml.autosave");

        std::fs::write(&file, "version = 7\n").unwrap();
        assert!(matches!(Project::load(&file), Err(ProjectError::TooNew { found: 7, .. })));
        std::fs::write(&file, "this is not toml = = =").unwrap();
        assert!(matches!(Project::load(&file), Err(ProjectError::Parse { .. })));
        assert!(matches!(Project::load(&dir.join("missing.toml")), Err(ProjectError::Io { .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
