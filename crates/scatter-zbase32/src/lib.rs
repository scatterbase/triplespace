//! z-base-32, the text form of identifiers (01 §3.3; 0006 §2), and the key ID of a public key
//! (0015 §1), in one place (0121 §1). `scatter-log`'s instance keys and `scatter-actors`'
//! actor keys both take them from here, so a key ID has one encoding (22 §1.2 rule 4).

use sha2::Digest as _;

/// z-base-32 as Scatterbase writes it: the alphabet `ybndrfg8ejkmcpqxot1uwisza345h769`, no
/// padding (implements 0121 §1).
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u64 = 0;
    let mut bits = 0u32;
    for &b in bytes {
        buffer = (buffer << 8) | u64::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The key ID of a public key: z-base-32 of its SHA-256 (0015 §1; 0006 §6).
#[must_use]
pub fn key_id(public_key: &[u8]) -> String {
    encode(&sha2::Sha256::digest(public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0121 §1: one z-base-32 and one key ID, pinned by the vectors both earlier copies used.
    #[test]
    fn vectors_and_key_ids() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(&[0x00]), "yy");
        assert_eq!(encode(&[0xff]), "9h");
        assert_eq!(encode(b"hello"), "pb1sa5dx");
        assert_eq!(encode(&[0x10, 0x11, 0x10]), "nyety");
        let id = key_id(&[7; 32]);
        assert_eq!(id.len(), 52, "256 bits in z-base-32");
        assert_eq!(id, encode(&sha2::Sha256::digest([7; 32])));
    }
}
