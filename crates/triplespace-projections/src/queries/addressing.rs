//! How far the addressing projection has read (0013 §4, A99): `ops.projection_state`
//! against the partition registry.

use std::collections::BTreeMap;

use scatter_log_postgres::PgClient;
use scatter_log_postgres::ids::partition_to_db;
use tokio_postgres::Error;

/// The partitions the addressing projection is behind on: each with its name.
///
/// # Errors
///
/// The database's.
pub async fn behind<C: PgClient>(client: &C) -> Result<Vec<(i64, String)>, Error> {
    let applied = applied(client).await?;
    Ok(scatter_log_postgres::registry::all(client)
        .await?
        .into_iter()
        .map(|r| (partition_to_db(r.partition), r))
        .filter(|(id, r)| {
            i64::try_from(r.next_offset).unwrap_or(i64::MAX) > applied.get(id).copied().unwrap_or(0)
        })
        .map(|(id, r)| (id, r.name))
        .collect())
}

/// How far the addressing projection has read each partition it has read.
async fn applied<C: PgClient>(client: &C) -> Result<BTreeMap<i64, i64>, Error> {
    Ok(client
        .query(
            "SELECT partition, applied_offset FROM ops.projection_state
             WHERE projection = 'addressing'",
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
    let mut ids = Vec::new();
    let mut ends = Vec::new();
    for r in scatter_log_postgres::registry::all(client).await? {
        let id = partition_to_db(r.partition);
        if partitions.contains(&id) {
            ids.push(id);
            ends.push(i64::try_from(r.next_offset).unwrap_or(i64::MAX));
        }
    }
    client
        .execute(
            "INSERT INTO ops.projection_state (projection, partition, applied_offset)
             SELECT 'addressing', p, o FROM unnest($1::bigint[], $2::bigint[]) AS t(p, o)
             ON CONFLICT (projection, partition)
             DO UPDATE SET applied_offset = EXCLUDED.applied_offset, updated_at = now()",
            &[&ids, &ends],
        )
        .await?;
    Ok(())
}
