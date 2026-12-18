//! Multibase base58btc, and an Ed25519 public key as a `Multikey` (25 §5.2).
//!
//! A proof's value and a key's public half are both written as `z` and base58btc
//! (the Bitcoin alphabet). The encoding is thirty lines, so it is written here rather
//! than taken from a crate (0122 A10).

use ed25519_dalek::VerifyingKey;
use serde_json::{Value, json};

const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
/// The multicodec prefix of an Ed25519 public key, `0xed` as a varint.
const ED25519_PUB: [u8; 2] = [0xed, 0x01];

/// Why a multibase value was not read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MultibaseError {
    /// The value does not begin with `z`, the base58btc prefix.
    #[error("the value is not multibase base58btc")]
    NotBase58,
    /// A character outside the base58 alphabet.
    #[error("the value has a character that is not base58")]
    BadCharacter,
    /// The bytes are not an Ed25519 public key with its multicodec prefix.
    #[error("the value is not an Ed25519 public key")]
    NotEd25519,
}

/// `bytes` as multibase base58btc: `z` and the base58 digits.
pub fn encode(bytes: &[u8]) -> String {
    let zeros = bytes.iter().take_while(|b| **b == 0).count();
    // Base-58 digits, least significant first.
    let mut digits: Vec<u8> = Vec::with_capacity(bytes.len() * 138 / 100 + 1);
    for byte in &bytes[zeros..] {
        let mut carry = u32::from(*byte);
        for digit in &mut digits {
            carry += u32::from(*digit) << 8;
            *digit = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut out = String::with_capacity(1 + zeros + digits.len());
    out.push('z');
    out.extend(std::iter::repeat_n('1', zeros));
    out.extend(
        digits
            .iter()
            .rev()
            .map(|d| char::from(ALPHABET[usize::from(*d)])),
    );
    out
}

/// The bytes of a multibase base58btc value.
pub fn decode(value: &str) -> Result<Vec<u8>, MultibaseError> {
    let digits = value.strip_prefix('z').ok_or(MultibaseError::NotBase58)?;
    let zeros = digits.bytes().take_while(|b| *b == b'1').count();
    // Bytes, least significant first.
    let mut bytes: Vec<u8> = Vec::with_capacity(digits.len());
    for c in digits.bytes().skip(zeros) {
        let value = ALPHABET
            .iter()
            .position(|a| *a == c)
            .ok_or(MultibaseError::BadCharacter)?;
        let mut carry = u32::try_from(value).map_err(|_| MultibaseError::BadCharacter)?;
        for byte in &mut bytes {
            carry += u32::from(*byte) * 58;
            *byte = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    bytes.extend(std::iter::repeat_n(0, zeros));
    bytes.reverse();
    Ok(bytes)
}

/// An Ed25519 public key as `publicKeyMultibase`: its multicodec prefix and 32 bytes.
pub fn public_key_multibase(key: &VerifyingKey) -> String {
    let mut bytes = ED25519_PUB.to_vec();
    bytes.extend_from_slice(key.as_bytes());
    encode(&bytes)
}

/// The Ed25519 public key a `publicKeyMultibase` holds.
pub fn public_key(value: &str) -> Result<VerifyingKey, MultibaseError> {
    let bytes = decode(value)?;
    let raw: &[u8; 32] = bytes
        .strip_prefix(&ED25519_PUB)
        .and_then(|rest| rest.try_into().ok())
        .ok_or(MultibaseError::NotEd25519)?;
    VerifyingKey::from_bytes(raw).map_err(|_| MultibaseError::NotEd25519)
}

/// A verification method as a `Multikey` document (25 §5.2): what a proof's
/// `verificationMethod` resolves to. `revoked` is when the key was revoked, as an
/// `xsd:dateTime`; a revoked key keeps its document, so that what it signed before then
/// still verifies.
pub fn multikey(id: &str, controller: &str, key: &VerifyingKey, revoked: Option<&str>) -> Value {
    let mut doc = json!({
        "@context": "https://w3id.org/security/multikey/v1",
        "id": id,
        "type": "Multikey",
        "controller": controller,
        "publicKeyMultibase": public_key_multibase(key),
    });
    if let Some(when) = revoked {
        doc["revoked"] = when.into();
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    // 25 §5.2: base58btc as Bitcoin writes it, leading zero bytes as `1`.
    #[test]
    fn base58_round_trips() {
        for (bytes, text) in [
            (&b""[..], "z"),
            (&b"\0\0"[..], "z11"),
            (&b"Hello World!"[..], "z2NEpo7TZRRrLZSi2U"),
            (&[0, 0, 0x28, 0x7f, 0xb4, 0xcd][..], "z11233QC4"),
        ] {
            assert_eq!(encode(bytes), text);
            assert_eq!(decode(text).unwrap(), bytes);
        }
        assert_eq!(decode("abc"), Err(MultibaseError::NotBase58));
        assert_eq!(decode("z0"), Err(MultibaseError::BadCharacter));
    }
}
