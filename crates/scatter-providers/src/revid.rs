//! Provider-ranged revision IDs (ADR 0015 §2).
//!
//! Every ID a client sees is below 2^53 (01 §2.5), so the space is 53 bits, partitioned by
//! provider number:
//! `revid = provider_number << 40 | n`. Provider number 0 is the instance itself, so local
//! revision IDs are the plain per-tenant sequence. For a provider that publishes revision
//! IDs, `n` is the upstream revision ID; for one that does not, `n` is the mirror record's
//! offset. The split is the same on every instance, so the ID is computed by the writer,
//! needs no allocation, and never changes on rebuild. The writer forms it with
//! `scatter_log::record::global_id`, whose provider bound is [`MAX_PROVIDER_NUMBER`] (0015 A76).

use crate::REVID_N_BITS;

/// The largest `n` a provider-ranged revision ID can carry: 2^40 − 1.
pub const MAX_N: u64 = (1 << REVID_N_BITS) - 1;

/// The largest provider number whose range stays below 2^53: 2^13 − 1, the instance's page
/// range (0015 §2, A73).
pub const MAX_PROVIDER_NUMBER: u32 = (1 << (53 - REVID_N_BITS)) - 1;

/// Splits a revision ID into `(provider_number, n)`. Provider number 0 is the instance.
///
/// ```
/// use scatter_providers::split_revid;
/// assert_eq!(split_revid((1 << 40) | 2148573921), (1, 2148573921));
/// assert_eq!(split_revid(41877), (0, 41877));
/// ```
#[must_use]
pub fn split_revid(revid: u64) -> (u32, u64) {
    let number = revid >> REVID_N_BITS;
    // Any u64 shifted down 40 bits fits in 24.
    let number = u32::try_from(number).unwrap_or(u32::MAX);
    (number, revid & MAX_N)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split() {
        for (p, n) in [
            (0, 0),
            (0, 1),
            (1, MAX_N),
            (8, 12_345),
            (MAX_PROVIDER_NUMBER, 7),
        ] {
            let r = (u64::from(p) << REVID_N_BITS) | n;
            assert_eq!(split_revid(r), (p, n));
            assert!(r < (1 << 53), "below 2^53 (01 §2.5)");
        }
    }

    /// Every ranged ID is below 2^53, so that a JavaScript `Number` holds it (0015 §2, A73).
    #[test]
    fn limits() {
        assert_eq!(MAX_PROVIDER_NUMBER, crate::INSTANCE_PAGE_RANGE);
        assert_eq!(
            (u64::from(MAX_PROVIDER_NUMBER) << REVID_N_BITS) | MAX_N,
            (1 << 53) - 1
        );
    }
}
