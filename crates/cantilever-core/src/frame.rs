//! Frame and message identity types.

use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Largest valid 11-bit identifier.
pub const SFF_MASK: u32 = 0x7FF;
/// Largest valid 29-bit identifier.
pub const EFF_MASK: u32 = 0x1FFF_FFFF;
/// SocketCAN error-frame flag as it appears in candump IDs.
pub const ERR_FLAG: u32 = 0x2000_0000;
/// Maximum payload of a classic CAN frame.
pub const CAN_MAX_DLEN: usize = 8;
/// Maximum payload of a CAN FD frame.
pub const CANFD_MAX_DLEN: usize = 64;

/// Identity of a message type across all captures.
///
/// The interface is deliberately not part of the key: one annotation applies
/// on every bus.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct MessageKey {
    /// 11- or 29-bit arbitration ID.
    pub id: u32,
    /// IDE flag (29-bit identifier).
    pub extended: bool,
    /// CAN FD frame (as opposed to classic CAN).
    pub fd: bool,
}

impl MessageKey {
    pub const fn standard(id: u32) -> Self {
        Self { id, extended: false, fd: false }
    }

    pub const fn extended(id: u32) -> Self {
        Self { id, extended: true, fd: false }
    }

    pub const fn with_fd(mut self, fd: bool) -> Self {
        self.fd = fd;
        self
    }

    /// Hex digits of the identifier the way candump prints them: three digits
    /// for standard IDs, eight for extended ones.
    pub fn id_hex(&self) -> String {
        if self.extended { format!("{:08X}", self.id) } else { format!("{:03X}", self.id) }
    }

    /// Whether the identifier fits its addressing mode.
    pub fn is_valid(&self) -> bool {
        self.id <= if self.extended { EFF_MASK } else { SFF_MASK }
    }
}

/// Text form used in project files: `0x1A0`, `0x18FEF100x` (extended),
/// with `+fd` appended for CAN FD messages.
impl fmt::Display for MessageKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.extended {
            write!(f, "0x{:08X}x", self.id)?;
        } else {
            write!(f, "0x{:03X}", self.id)?;
        }
        if self.fd {
            f.write_str("+fd")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid message key `{0}` (expected e.g. 0x1A0, 0x18FEF100x or 0x1A0+fd)")]
pub struct ParseKeyError(pub String);

impl FromStr for MessageKey {
    type Err = ParseKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseKeyError(s.to_string());
        let mut rest = s.trim();
        let mut fd = false;
        if let Some(r) = rest.strip_suffix("+fd").or_else(|| rest.strip_suffix("+FD")) {
            fd = true;
            rest = r;
        }
        rest = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")).unwrap_or(rest);
        let mut extended = false;
        if let Some(r) = rest.strip_suffix('x').or_else(|| rest.strip_suffix('X')) {
            extended = true;
            rest = r;
        }
        let digits = rest;
        if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err());
        }
        let id = u32::from_str_radix(digits, 16).map_err(|_| err())?;
        let key = MessageKey { id, extended, fd };
        if !key.is_valid() {
            return Err(err());
        }
        Ok(key)
    }
}

impl Serialize for MessageKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MessageKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// What kind of frame a log line described.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum FrameKind {
    Data = 0,
    /// Remote transmission request; carries a DLC but no payload.
    Remote = 1,
    /// SocketCAN error frame; shown in the trace but never annotated.
    Error = 2,
}

/// Bit flags stored in [`Frame::flags`].
pub mod flags {
    /// CAN FD bit-rate switch.
    pub const BRS: u8 = 0x01;
    /// CAN FD error state indicator.
    pub const ESI: u8 = 0x02;
    /// The log marked this frame as transmitted by the capturing host.
    pub const TX: u8 = 0x04;
    /// Payload differs from the previous data frame with the same key
    /// (always set on the first frame of a key).
    pub const CHANGED: u8 = 0x08;
}

/// One captured frame. Payload bytes live in the owning capture's arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Microseconds since capture start (timeline time once a source has
    /// applied its alignment shift).
    pub ts_us: u64,
    /// Offset of the payload in the capture's payload arena.
    pub data_off: u32,
    pub key: MessageKey,
    /// Index into the capture's interface list.
    pub iface: u8,
    pub kind: FrameKind,
    /// Payload length in bytes (0..=64); for remote frames the requested DLC.
    pub len: u8,
    /// See [`flags`].
    pub flags: u8,
}

impl Frame {
    /// Number of payload bytes actually stored for this frame.
    #[inline]
    pub fn payload_len(&self) -> usize {
        if self.kind == FrameKind::Remote { 0 } else { self.len as usize }
    }

    #[inline]
    pub fn is_data(&self) -> bool {
        self.kind == FrameKind::Data
    }

    #[inline]
    pub fn changed(&self) -> bool {
        self.flags & flags::CHANGED != 0
    }
}

/// Fast hasher for [`MessageKey`]-keyed maps; keys are small integers so a
/// multiplicative mix is plenty and far cheaper than SipHash on the replay path.
#[derive(Default, Clone, Copy)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
        }
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0.rotate_left(5) ^ v as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.0 = (self.0.rotate_left(5) ^ v as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
    }
}

pub type KeyBuildHasher = BuildHasherDefault<KeyHasher>;
/// `HashMap` keyed by [`MessageKey`] using [`KeyHasher`].
pub type KeyMap<V> = std::collections::HashMap<MessageKey, V, KeyBuildHasher>;
/// `HashSet` of [`MessageKey`] using [`KeyHasher`].
pub type KeySet = std::collections::HashSet<MessageKey, KeyBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_text_round_trip() {
        for key in [
            MessageKey::standard(0x1A0),
            MessageKey::standard(0),
            MessageKey::standard(0x7FF),
            MessageKey::extended(0x18FEF100),
            MessageKey::extended(0x100),
            MessageKey::standard(0x1A0).with_fd(true),
            MessageKey::extended(0x1FFFFFFF).with_fd(true),
        ] {
            let text = key.to_string();
            assert_eq!(text.parse::<MessageKey>().unwrap(), key, "{text}");
        }
        assert_eq!(MessageKey::standard(0x1A0).to_string(), "0x1A0");
        assert_eq!(MessageKey::extended(0x18FEF100).to_string(), "0x18FEF100x");
        assert_eq!(MessageKey::standard(0x1A0).with_fd(true).to_string(), "0x1A0+fd");
    }

    #[test]
    fn key_parse_rejects_bad_input() {
        for bad in ["", "0x", "0xZZ", "0x800", "0x20000000x", "0x123456789", "hello"] {
            assert!(bad.parse::<MessageKey>().is_err(), "{bad}");
        }
        // Lenient forms.
        assert_eq!("1a0".parse::<MessageKey>().unwrap(), MessageKey::standard(0x1A0));
        assert_eq!("0X1A0X".parse::<MessageKey>().unwrap(), MessageKey::extended(0x1A0));
    }

    #[test]
    fn frame_is_compact() {
        assert!(std::mem::size_of::<Frame>() <= 24, "{}", std::mem::size_of::<Frame>());
    }

    #[test]
    fn key_order_is_by_id_first() {
        let mut keys = [MessageKey::extended(0x100), MessageKey::standard(0x200), MessageKey::standard(0x100)];
        keys.sort();
        assert_eq!(keys[0], MessageKey::standard(0x100));
        assert_eq!(keys[1], MessageKey::extended(0x100));
    }
}
