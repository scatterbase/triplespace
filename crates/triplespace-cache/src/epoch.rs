//! The cache epoch (03 §9.4): an instance-wide counter in `ops.cache_epoch` that every
//! projection rebuild bumps, written at the front of every L1 key ([`crate::key`]), so a
//! key written before a rebuild never matches a body after it, whatever its version says.
//!
//! A rebuild bumps it and says so on the L0 channel ([`NOTICE`]); a server reads it when
//! it starts and whenever its L0 listener connects, and takes the new value from the
//! notice.

use tokio_postgres::GenericClient;

/// The prefix of the L0 channel's payload that carries a new cache epoch:
/// `cache-epoch:{n}`.
pub const NOTICE: &str = "cache-epoch:";

/// The current cache epoch; 0 where the table has no row yet.
///
/// # Errors
/// The database's.
pub async fn read<C: GenericClient>(client: &C) -> Result<i64, tokio_postgres::Error> {
    let row = client
        .query_opt("SELECT epoch FROM ops.cache_epoch WHERE id", &[])
        .await?;
    Ok(row.map_or(0, |r| r.get(0)))
}

/// Bumps the cache epoch and tells every server on `channel` (the L0 channel) when the
/// transaction commits. Returns the new epoch.
///
/// # Errors
/// The database's.
pub async fn bump<C: GenericClient>(
    client: &C,
    channel: &str,
) -> Result<i64, tokio_postgres::Error> {
    let row = client
        .query_one(
            "INSERT INTO ops.cache_epoch (id, epoch) VALUES (true, 1)
             ON CONFLICT (id) DO UPDATE SET epoch = ops.cache_epoch.epoch + 1
             RETURNING epoch",
            &[],
        )
        .await?;
    let epoch: i64 = row.get(0);
    client
        .execute(
            "SELECT pg_notify($1, $2)",
            &[&channel, &format!("{NOTICE}{epoch}")],
        )
        .await?;
    Ok(epoch)
}

/// The epoch a notice on the L0 channel carries, if it is one.
#[must_use]
pub fn from_notice(payload: &str) -> Option<i64> {
    payload.strip_prefix(NOTICE)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::from_notice;

    #[test]
    fn notices() {
        assert_eq!(from_notice("cache-epoch:7"), Some(7));
        assert_eq!(from_notice("cluster:lb"), None);
        assert_eq!(from_notice("cache-epoch:x"), None);
    }
}
