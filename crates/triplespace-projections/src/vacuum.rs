//! The erasure worker (01 §5.2; 0013 §3, A121, A122): the `VACUUM` that follows an erasure,
//! so that the old row versions holding the erased bytes are reclaimed without waiting
//! for the table's autovacuum.
//!
//! - **Queued by the erasure itself** (`queue`). The unit of work that erases asks
//!   Postgres which tables of `log` and `view` it has updated or deleted rows of
//!   (`pg_stat_xact_user_tables`) and writes one row of `ops.erase_vacuum` for each, with
//!   its own transaction ID. The partition's record table is always among them. The rows
//!   commit with the erasure or not at all, and no list of tables is kept in code. An
//!   erased entity's later composition, which runs in a unit of work of its own, queues
//!   the tables it rewrote the same way.
//! - **Run by a task of the server** ([`run_forever`]). A [`pass`] takes each queued
//!   table whose oldest row is older than every transaction still running, vacuums it
//!   (a plain `VACUUM`, whatever the erasure's reason class), and deletes the rows that
//!   old. A row a running transaction is older than waits for the next pass: its old row
//!   versions could not be removed yet. The measure is the cluster's, so a transaction in
//!   another database of the same server delays a table too, which costs time and never
//!   a row. Several erasures of one table share one vacuum, and server processes take
//!   turns under an advisory lock.
//!
//! What a pass cannot see is a snapshot another session has held since before the
//! erasure without a transaction ID of its own (a long read, a dump), a replication
//! slot's, or a prepared transaction's: a vacuum under one of those leaves the old row
//! versions, the row is deleted all the same, and autovacuum reclaims them later.
//!
//! implements 0013 §3 (A122)

use std::time::Duration;

use deadpool_postgres::Pool;
use scatter_log_postgres::client::PgClient;
use tokio_postgres::Client;

use crate::backend::PgCx;
use crate::common::describe;

/// How long the worker waits before looking at the queue again when the last pass found
/// nothing it could vacuum, or failed.
pub const IDLE: Duration = Duration::from_secs(5);

/// The advisory lock a pass holds, so that two server processes do not vacuum one table
/// at once.
const LOCK: &str = "ops.erase_vacuum";

/// Queues, for the erasure worker, every table of `log` and `view` the current
/// transaction has updated or deleted rows of, and the record table of `partition`
/// where one is given. Called once the erasure's writes are made, in their unit of work.
///
/// # Errors
///
/// The database's, as text.
pub(crate) async fn queue(cx: &PgCx, partition: Option<u64>) -> Result<(), String> {
    let record = partition.map(scatter_log_postgres::ids::record_table);
    cx.execute(
        "INSERT INTO ops.erase_vacuum (relation, xid)
         SELECT format('%I.%I', t.schemaname, t.relname), pg_current_xact_id()
           FROM pg_stat_xact_user_tables t
          WHERE t.schemaname IN ('log', 'view') AND t.n_tup_upd + t.n_tup_del > 0
         UNION
         SELECT format('%I.%I', n.nspname, c.relname), pg_current_xact_id()
           FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE c.oid = to_regclass($1)
         ON CONFLICT DO NOTHING",
        &[&record],
    )
    .await
    .map_err(|e| describe(&e))?;
    Ok(())
}

/// One pass over the queue: each table whose oldest row every running transaction is
/// younger than is vacuumed, and its rows that old deleted. Returns how many tables were
/// vacuumed; 0 where another process holds the lock.
///
/// # Errors
///
/// The database's, as text, or a table this role may not vacuum; the rows not yet deleted
/// stay queued.
pub async fn pass(pool: &Pool) -> Result<usize, String> {
    let client = pool.get().await.map_err(|e| e.to_string())?;
    let locked: bool = client
        .query_one("SELECT pg_try_advisory_lock(hashtext($1))", &[&LOCK])
        .await
        .map_err(|e| describe(&e))?
        .get(0);
    if !locked {
        return Ok(0);
    }
    let done = drain(&client).await;
    // The lock is the session's, and the connection goes back to the pool.
    let unlocked = client
        .execute("SELECT pg_advisory_unlock(hashtext($1))", &[&LOCK])
        .await
        .map_err(|e| describe(&e));
    let done = done?;
    unlocked?;
    Ok(done)
}

/// The pass, under the lock.
async fn drain(client: &Client) -> Result<usize, String> {
    let queued = client
        .query(
            "SELECT relation FROM ops.erase_vacuum GROUP BY relation ORDER BY min(queued)",
            &[],
        )
        .await
        .map_err(|e| describe(&e))?;
    let mut done = 0;
    for row in &queued {
        let relation: String = row.get(0);
        // The table as Postgres names it now, whether this role may vacuum it, and
        // whether its oldest row is older than every transaction still running: only
        // then can the vacuum remove what that row's transaction left. Each statement
        // here is its own transaction, since `VACUUM` runs in none.
        let found = client
            .query_opt(
                "SELECT format('%I.%I', n.nspname, c.relname),
                        has_table_privilege(c.oid, 'MAINTAIN'),
                        pg_snapshot_xmin(pg_current_snapshot())::text,
                        (SELECT min(v.xid) FROM ops.erase_vacuum v WHERE v.relation = $1)
                          < pg_snapshot_xmin(pg_current_snapshot())
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                  WHERE c.oid = to_regclass($1) AND n.nspname IN ('log', 'view')
                    AND c.relkind = 'r'",
                &[&relation],
            )
            .await
            .map_err(|e| describe(&e))?;
        let Some(found) = found else {
            // Dropped since, with its tenant: nothing is left to vacuum.
            client
                .execute(
                    "DELETE FROM ops.erase_vacuum WHERE relation = $1",
                    &[&relation],
                )
                .await
                .map_err(|e| describe(&e))?;
            continue;
        };
        let (table, may, horizon, ready): (String, bool, String, Option<bool>) =
            (found.get(0), found.get(1), found.get(2), found.get(3));
        if ready != Some(true) {
            continue;
        }
        if !may {
            // Postgres would skip the table with a warning and report success.
            return Err(format!(
                "erasure worker: this role may not vacuum {table} (it lacks MAINTAIN)"
            ));
        }
        client
            .batch_execute(&format!("VACUUM {table}"))
            .await
            .map_err(|e| describe(&e))?;
        client
            .execute(
                "DELETE FROM ops.erase_vacuum WHERE relation = $1 AND xid < $2::text::xid8",
                &[&relation, &horizon],
            )
            .await
            .map_err(|e| describe(&e))?;
        done += 1;
    }
    Ok(done)
}

/// Runs passes until the process ends, waiting [`IDLE`] after a pass that vacuumed
/// nothing or failed. A failure is reported once, and once more when it clears.
pub async fn run_forever(pool: Pool) {
    let mut failing = false;
    loop {
        match pass(&pool).await {
            Ok(n) => {
                if failing {
                    eprintln!("erasure worker: working again");
                    failing = false;
                }
                if n > 0 {
                    continue;
                }
            }
            Err(e) => {
                if !failing {
                    eprintln!("{e}");
                    failing = true;
                }
            }
        }
        tokio::time::sleep(IDLE).await;
    }
}
