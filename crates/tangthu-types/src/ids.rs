//! Universal object, symbol, and transaction identifiers for Tàng thư.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IdError {
    #[error("invalid ObjectId hex '{0}': expected 32 hex chars or UUID")]
    InvalidHex(String),
}

/// Universal 128-bit object identifier (UUIDv7 in production, `0x01..0xFF` for bootstrap Meta-IDs).
///
/// Both `Node`s and reified `Claim`s share this exact identifier space so any `Claim` can act
/// as the `subject` or `object` of another `Claim` (statements about statements / RDF-star).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ObjectId(pub u128);

impl ObjectId {
    pub const fn new(raw: u128) -> Self {
        Self(raw)
    }

    /// Generates a monotonic, time-ordered UUIDv7 `ObjectId`.
    pub fn new_v7() -> Self {
        Self(Uuid::now_v7().as_u128())
    }

    /// Big-endian 16-byte representation (preserves UUIDv7 & Meta-ID sort order in SQLite BLOBs).
    pub const fn to_be_bytes(self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    pub const fn from_be_bytes(bytes: [u8; 16]) -> Self {
        Self(u128::from_be_bytes(bytes))
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, IdError> {
        let arr: [u8; 16] = bytes
            .try_into()
            .map_err(|_| IdError::InvalidHex(format!("byte length {}", bytes.len())))?;
        Ok(Self::from_be_bytes(arr))
    }

    pub fn to_hex(self) -> String {
        format!("{:032x}", self.0)
    }

    /// Parses either a 32-char hex string or a standard hyphenated UUID string.
    pub fn from_hex(s: &str) -> Result<Self, IdError> {
        let trimmed = s.trim();
        if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            let raw = u128::from_str_radix(trimmed, 16)
                .map_err(|_| IdError::InvalidHex(trimmed.to_string()))?;
            return Ok(Self(raw));
        }
        let parsed =
            Uuid::parse_str(trimmed).map_err(|_| IdError::InvalidHex(trimmed.to_string()))?;
        Ok(Self(parsed.as_u128()))
    }

    /// Returns the cross-app deep-link URI `tangthu://object/<hex>`.
    pub fn to_tangthu_uri(self) -> String {
        format!("tangthu://object/{self}")
    }

    /// Parses `tangthu://object/<hex-or-uuid>` back into an `ObjectId`.
    pub fn from_tangthu_uri(uri: &str) -> Option<Self> {
        let rest = uri.trim().strip_prefix("tangthu://object/")?;
        Self::from_hex(rest).ok()
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({:032x})", self.0)
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Serialize for ObjectId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for ObjectId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        ObjectId::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Compact dense 32-bit interned identifier used inside hot in-RAM CSR arrays, `ascent`,
/// and `datafrog` relations (~16 bytes/claim in L1/L2 cache).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct SymbolId(pub u32);

/// Monotonic append-only transaction identifier in `ontology/ledger.sqlite`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct TxId(pub u64);
