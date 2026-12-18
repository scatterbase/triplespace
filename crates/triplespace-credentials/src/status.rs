//! Bitstring Status Lists (25 §5.1; 0122 §10): where an award's revocation bit is, the
//! list as a credential an issuer signs, and reading one back.
//!
//! A list is 131,072 bits, the first being the highest bit of the first byte, compressed
//! with GZIP and written in multibase base64url without padding, as the W3C's Bitstring
//! Status List 1.0 asks.

use std::io::{Read, Write};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use serde_json::{Value, json};

use crate::badge::Registry;
use crate::contexts::CREDENTIALS_V2;

/// The bits in one list: the specification's default, and its least.
pub const LIST_SIZE: u32 = 131_072;

/// The purpose of every list a registry publishes: there is no suspension (25 §5.1).
pub const PURPOSE: &str = "revocation";

/// The most a list read back may hold once decompressed, 1 MiB: sixty-four times what a
/// registry writes, and a bound on what a hostile document can make a reader allocate.
const MAX_BYTES: u64 = 1 << 20;

/// Where an award's bit is (25 §5.1): for the award `Q{n}`, list `n ÷ 131072` and index
/// `n mod 131072`, so nothing is allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// The list's number.
    pub list: u64,
    /// The bit's index in it, from zero.
    pub index: u32,
}

impl Position {
    /// The position of award number `n`.
    #[must_use]
    pub fn of(n: u64) -> Self {
        let size = u64::from(LIST_SIZE);
        Self {
            list: n / size,
            // The remainder is below 2^17.
            index: u32::try_from(n % size).unwrap_or(0),
        }
    }

    /// The position of the award with this ID, or `None` where it is not a local
    /// item's: `Q` and a decimal number, with no leading zero.
    #[must_use]
    pub fn of_award(id: &str) -> Option<Self> {
        let digits = id.strip_prefix('Q')?;
        let plain = !digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| digits.parse().ok()).flatten().map(Self::of)
    }

    /// The `credentialStatus` of the award's credential: a `BitstringStatusListEntry`
    /// naming the list and the index in it.
    #[must_use]
    pub fn entry(&self, registry: &Registry<'_>) -> Value {
        let list = registry.status_list(self.list);
        json!({
            "id": format!("{list}#{}", self.index),
            "type": "BitstringStatusListEntry",
            "statusPurpose": PURPOSE,
            "statusListIndex": self.index.to_string(),
            "statusListCredential": list,
        })
    }
}

/// Why a status list could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StatusError {
    /// Not a status list credential.
    #[error("the document has no `credentialSubject.encodedList`")]
    NoList,
    /// No `u`, or not base64url without padding.
    #[error("the list is not multibase base64url")]
    Multibase,
    /// Not GZIP, or larger than a reader accepts.
    #[error("the list is not GZIP, or holds more than a list may")]
    Compression,
    /// Shorter than the specification allows.
    #[error("the list holds fewer than {LIST_SIZE} bits")]
    Short,
}

/// One list's bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusList {
    bytes: Vec<u8>,
}

impl Default for StatusList {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusList {
    /// A list with no bit set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: vec![0; (LIST_SIZE / 8) as usize],
        }
    }

    /// List `list` with a bit set for each of the award numbers given that falls in
    /// it: the revoked awards, as the log has them. The order they come in changes
    /// nothing, so any issuer builds the same list.
    #[must_use]
    pub fn of_revoked(list: u64, awards: impl IntoIterator<Item = u64>) -> Self {
        let mut bits = Self::new();
        for position in awards.into_iter().map(Position::of) {
            if position.list == list {
                bits.set(position.index);
            }
        }
        bits
    }

    /// Sets the bit at `index`; one past the list's end is left alone.
    pub fn set(&mut self, index: u32) {
        if let Some(byte) = self.bytes.get_mut((index / 8) as usize) {
            *byte |= 0x80 >> (index % 8);
        }
    }

    /// The bit at `index`, or `None` past the list's end.
    #[must_use]
    pub fn get(&self, index: u32) -> Option<bool> {
        let byte = self.bytes.get((index / 8) as usize)?;
        Some(byte & (0x80 >> (index % 8)) != 0)
    }

    /// The list as `encodedList` holds it. The GZIP header carries no time and no
    /// system, so the same bits give the same text wherever it is made.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut gz = GzBuilder::new()
            .mtime(0)
            .operating_system(255)
            .write(Vec::new(), Compression::best());
        // Writing to a `Vec` does not fail.
        let packed = gz
            .write_all(&self.bytes)
            .and_then(|()| gz.finish())
            .unwrap_or_default();
        format!("u{}", URL_SAFE_NO_PAD.encode(packed))
    }

    /// Reads an `encodedList`.
    pub fn decode(encoded: &str) -> Result<Self, StatusError> {
        let packed = encoded
            .strip_prefix('u')
            .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
            .ok_or(StatusError::Multibase)?;
        let mut bytes = Vec::new();
        GzDecoder::new(packed.as_slice())
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| StatusError::Compression)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(StatusError::Compression);
        }
        if bytes.len() < (LIST_SIZE / 8) as usize {
            return Err(StatusError::Short);
        }
        Ok(Self { bytes })
    }

    /// The bits of a status list credential, signed or not.
    pub fn of_credential(credential: &Value) -> Result<Self, StatusError> {
        credential["credentialSubject"]["encodedList"]
            .as_str()
            .ok_or(StatusError::NoList)
            .and_then(Self::decode)
    }

    /// List `list` as a `BitstringStatusListCredential`, before its proof (25 §5.1).
    /// `valid_from` is when it is signed and `valid_until` is
    /// `credentials.status_validity` later, both as `xsd:dateTime` in UTC.
    #[must_use]
    pub fn credential(
        &self,
        registry: &Registry<'_>,
        list: u64,
        valid_from: &str,
        valid_until: &str,
    ) -> Value {
        let id = registry.status_list(list);
        json!({
            "@context": [CREDENTIALS_V2],
            "id": id,
            "type": ["VerifiableCredential", "BitstringStatusListCredential"],
            "issuer": registry.issuer(),
            "validFrom": valid_from,
            "validUntil": valid_until,
            "credentialSubject": {
                "id": format!("{id}#list"),
                "type": "BitstringStatusList",
                "statusPurpose": PURPOSE,
                "encodedList": self.encode(),
            },
        })
    }
}
