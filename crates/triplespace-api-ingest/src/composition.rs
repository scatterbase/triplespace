//! Partitions whose composition has stopped at a record (03 §6.2; 0083 A11).
//!
//! A write's records are composed after it commits, in log order, and a projection that
//! cannot apply a record stops its partition there until the cause is fixed: the record
//! is never skipped, so the views stay what a rebuild would make of the log. What stopped
//! is kept in `ops.composition_failure`, one row per partition, so that it is reported
//! (`GET /version`, `triplespace worker status`) rather than only printed, printed once
//! rather than on every attempt, and tried again with backoff rather than every second.
//! The server's sweep deletes a row once composition has passed its record.

use scatter_projection::ProjectionError;

/// The longest the sweep waits before trying a stopped partition again, in seconds.
pub const MAX_BACKOFF_SECONDS: i32 = 300;

/// A partition whose composition has stopped at a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stalled {
    /// The partition.
    pub partition: u64,
    /// Its tenant, `""` for the instance's.
    pub tenant: String,
    /// Its name (`local`, `mirror/wikidata`, …).
    pub name: String,
    /// The projection that failed.
    pub projection: String,
    /// The record it failed on; composition of the partition waits there.
    pub offset: u64,
    /// What the projection said, at the latest attempt.
    pub error: String,
    /// Attempts that have failed on this record in this projection.
    pub attempts: i32,
    /// Seconds since the first of them.
    pub since_seconds: u64,
    /// Records of the partition behind it, the failed one included.
    pub behind: u64,
}

/// Notes that composing `partition` failed with `error`, and returns the number of
/// attempts that have now failed on the same record in the same projection: 1 when the
/// failure is new, which is when the caller prints it. The error kept is the latest: it
/// is not part of what makes a failure the same, since a projection that sends its
/// statements pipelined can report the first refusal on one attempt and the aborted
/// transaction after it on the next. Only a projection's failure on a
/// record is noted ([`ProjectionError::Failed`]); for any other error, which is the
/// store's and says nothing of a record, this notes nothing and returns `None`.
///
/// # Errors
///
/// The database's.
pub async fn note(
    client: &tokio_postgres::Client,
    partition: u64,
    error: &ProjectionError,
) -> Result<Option<i32>, tokio_postgres::Error> {
    let ProjectionError::Failed {
        projection,
        offset,
        message,
        ..
    } = error
    else {
        return Ok(None);
    };
    let row = client
        .query_one(
            "INSERT INTO ops.composition_failure AS f (partition, projection, \"offset\", error)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (partition) DO UPDATE SET
               attempts = CASE WHEN (f.projection, f.\"offset\") = (EXCLUDED.projection, EXCLUDED.\"offset\")
                               THEN f.attempts + 1 ELSE 1 END,
               first_failed = CASE WHEN (f.projection, f.\"offset\") = (EXCLUDED.projection, EXCLUDED.\"offset\")
                                   THEN f.first_failed ELSE now() END,
               projection = EXCLUDED.projection, \"offset\" = EXCLUDED.\"offset\",
               error = EXCLUDED.error, last_failed = now()
             RETURNING attempts",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                projection,
                &i64::try_from(*offset).unwrap_or(i64::MAX),
                message,
            ],
        )
        .await?;
    let attempts: i32 = row.get(0);
    // 1 s after the first attempt, doubling, at most MAX_BACKOFF_SECONDS.
    client
        .execute(
            "UPDATE ops.composition_failure
                SET next_attempt = now() + make_interval(secs => least($2::int, power(2, least(attempts - 1, 16))::int))
              WHERE partition = $1",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &MAX_BACKOFF_SECONDS,
            ],
        )
        .await?;
    Ok(Some(attempts))
}

/// The server's sweep (03 §6.2; 0083 A9, A11): composes every partition whose composed
/// projections are behind its head, with the store `store_for` gives for the partition's
/// name, then deletes the rows of partitions that have passed their record. A partition
/// stopped at a record is tried once its backoff has passed, and one that fails again
/// stops none of the others: the store notes it, and the partitions are taken in order.
/// Returns the records composed.
///
/// # Errors
///
/// The database's, reading what is behind or clearing what has passed; a partition's
/// failure is noted, not returned.
pub async fn compose_behind<'a>(
    client: &tokio_postgres::Client,
    store_for: impl Fn(&str) -> &'a crate::PgIngest,
) -> Result<usize, tokio_postgres::Error> {
    let behind: Vec<(i64, String)> = client
        .query(
            "SELECT p.partition, p.name FROM log.partition p
             LEFT JOIN ops.projection_state s
               ON s.projection = 'entity' AND s.partition = p.partition
             LEFT JOIN ops.composition_failure f ON f.partition = p.partition
             WHERE p.next_offset > coalesce(s.applied_offset, 0)
               AND (f.next_attempt IS NULL OR f.next_attempt <= now())
             ORDER BY p.partition",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut composed = 0;
    for (partition, name) in behind {
        let partition = scatter_log_postgres::ids::partition_from_db(partition);
        if let Ok(n) = store_for(&name).compose(partition).await {
            composed += n;
        }
    }
    clear_passed(client).await?;
    Ok(composed)
}

/// Deletes the rows of partitions whose composition has passed the record they stopped
/// at, and returns how many.
///
/// # Errors
///
/// The database's.
pub async fn clear_passed(client: &tokio_postgres::Client) -> Result<u64, tokio_postgres::Error> {
    client
        .execute(
            "DELETE FROM ops.composition_failure f
              WHERE EXISTS (SELECT 1 FROM ops.projection_state s
                             WHERE s.projection = f.projection AND s.partition = f.partition
                               AND s.applied_offset > f.\"offset\")",
            &[],
        )
        .await
}

/// Every partition whose composition has stopped, oldest first.
///
/// # Errors
///
/// The database's.
pub async fn stalled(
    client: &tokio_postgres::Client,
) -> Result<Vec<Stalled>, tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT f.partition, coalesce(p.tenant, ''), coalesce(p.name, ''), f.projection,
                    f.\"offset\", f.error, f.attempts,
                    extract(epoch FROM now() - f.first_failed)::bigint,
                    greatest(coalesce(p.next_offset, 0) - f.\"offset\", 0)
               FROM ops.composition_failure f
               LEFT JOIN log.partition p USING (partition)
              ORDER BY f.first_failed, f.partition",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Stalled {
            partition: scatter_log_postgres::ids::partition_from_db(r.get(0)),
            tenant: r.get(1),
            name: r.get(2),
            projection: r.get(3),
            offset: u64::try_from(r.get::<_, i64>(4)).unwrap_or(0),
            error: r.get(5),
            attempts: r.get(6),
            since_seconds: u64::try_from(r.get::<_, i64>(7)).unwrap_or(0),
            behind: u64::try_from(r.get::<_, i64>(8)).unwrap_or(0),
        })
        .collect())
}
