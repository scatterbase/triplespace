//! How an L1 value is stored (0119 §6; 03 §9.4): a one-byte format, then the body,
//! compressed with zstd where it is over [`COMPRESS_OVER`]. A value whose format the
//! reading process does not know is a miss, so a release that changes a format needs no
//! flush. A body over [`MAX_STORED`] after compression is not kept. With [`crate::key`]'s
//! layout and [`crate::L1::set`], which writes no key without its TTL:
//!
//! implements 0119 §6 (A5)

/// Bodies longer than this are compressed.
pub const COMPRESS_OVER: usize = 1024;

/// The largest stored value, format byte included; a larger one is not kept.
pub const MAX_STORED: usize = 4 * 1024 * 1024;

/// The format byte of a body stored as it is.
const RAW: u8 = 1;
/// The format byte of a body compressed with zstd.
const ZSTD: u8 = 2;

/// The compression level: zstd's default, fast to write and to read.
const LEVEL: i32 = 3;

/// The largest body a stored value may decompress to, so a corrupt or hostile value cannot
/// exhaust memory: far above any composed entity.
const MAX_BODY: usize = 256 * 1024 * 1024;

/// The stored form of `body`, or `None` where it is too large to keep.
#[must_use]
pub fn encode(body: &[u8]) -> Option<Vec<u8>> {
    let stored = if body.len() > COMPRESS_OVER {
        let compressed = zstd::bulk::compress(body, LEVEL).ok()?;
        let mut v = Vec::with_capacity(compressed.len() + 1);
        v.push(ZSTD);
        v.extend_from_slice(&compressed);
        v
    } else {
        let mut v = Vec::with_capacity(body.len() + 1);
        v.push(RAW);
        v.extend_from_slice(body);
        v
    };
    (stored.len() <= MAX_STORED).then_some(stored)
}

/// The body a stored value holds, or `None` where its format is unknown or it does not
/// decode: either way a miss.
#[must_use]
pub fn decode(stored: &[u8]) -> Option<Vec<u8>> {
    match stored.split_first()? {
        (&RAW, body) => Some(body.to_vec()),
        (&ZSTD, compressed) => {
            let size = zstd::zstd_safe::get_frame_content_size(compressed)
                .ok()
                .flatten()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= MAX_BODY)?;
            zstd::bulk::decompress(compressed, size).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_STORED, decode, encode};

    // 0119 §6: a short body is stored as it is, a long one compressed, and both read back.
    #[test]
    fn short_and_long_bodies_round_trip() {
        let short = b"{\"id\":\"Q42\"}".to_vec();
        let stored = encode(&short).unwrap();
        assert_eq!(stored[0], 1);
        assert_eq!(decode(&stored).unwrap(), short);

        let long = "{\"labels\":{}}".repeat(1000).into_bytes();
        let stored = encode(&long).unwrap();
        assert_eq!(stored[0], 2);
        assert!(stored.len() < long.len() / 4);
        assert_eq!(decode(&stored).unwrap(), long);
    }

    // 0119 §6: an unknown format, an empty value or a corrupt body is a miss.
    #[test]
    fn what_cannot_be_read_is_a_miss() {
        assert!(decode(&[]).is_none());
        assert!(decode(&[9, 1, 2, 3]).is_none());
        assert!(decode(&[2, 1, 2, 3]).is_none());
    }

    // 0119 §6: a body over 4 MiB after compression is not kept.
    #[test]
    fn an_incompressible_large_body_is_not_kept() {
        // A xorshift stream does not compress.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let body: Vec<u8> = (0..MAX_STORED + 1024)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect();
        assert!(encode(&body).is_none());
    }
}
