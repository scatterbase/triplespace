//! How far the addressing projection has read (0013 §4, A99): `ops.projection_state`
//! against the partition registry.

use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

/// The partitions the addressing projection is behind on: each with its name.
///
/// # Errors
///
/// The database's.
pub async fn behind<C: PgClient>(client: &C) -> Result<Vec<(i64, String)>, Error> {
    Ok(client
        .query(
            "SELECT p.partition, p.name FROM log.partition p
             LEFT JOIN ops.projection_state s
               ON s.projection = 'addressing' AND s.partition = p.partition
             WHERE p.next_offset > coalesce(s.applied_offset, 0)",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Marks the addressing projection as having read some partitions to their end: those it
/// does not address.
///
/// # Errors
///
/// The database's.
pub async fn skip<C: PgClient>(client: &C, partitions: &[i64]) -> Result<(), Error> {
    client
        .execute(
            "INSERT INTO ops.projection_state (projection, partition, applied_offset)
             SELECT 'addressing', p.partition, p.next_offset FROM log.partition p
             WHERE p.partition = ANY($1)
             ON CONFLICT (projection, partition)
             DO UPDATE SET applied_offset = EXCLUDED.applied_offset, updated_at = now()",
            &[&partitions],
        )
        .await?;
    Ok(())
}
