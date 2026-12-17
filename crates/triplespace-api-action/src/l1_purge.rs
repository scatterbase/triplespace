//! L1's consumer of the purge queue (03 §9.6 step 2; 0119 §4): what deletes the keys an
//! erasure, a hiding or a `read` restriction left behind, so that their bytes leave
//! Valkey rather than wait for their TTL. The generation bump has already made every one
//! unreachable; this only frees them.
//!
//! - A pass reads the rows queued since L1's position, maps each tag to the patterns of
//!   its keys under the current cache epoch and every tenant segment
//!   ([`triplespace_cache::key::purge_patterns`]), scans the keyspace once for the whole
//!   batch, and moves the position only once the scan has finished, so a Valkey that does
//!   not answer delays a deletion and loses none (03 §9.8).
//! - The position is the row [`POSITION`] of `ops.purge_hook`, locked for the pass, so
//!   that server processes take turns; seen for the first time it starts at the queue's
//!   end, since a key written before it was made unreachable by its generation in any
//!   case.

use std::time::Duration;

use deadpool_postgres::Pool;
use triplespace_cache::L1;

/// The row of `ops.purge_hook` that holds L1's position. A hook's row is named by its
/// URL, which is `http` or `https`, so this one names no hook.
pub const POSITION: &str = "valkey:l1";

/// The rows of the queue one pass reads.
pub const BATCH: i64 = 500;

/// How long the consumer waits before looking at the queue again when the last pass
/// found nothing or failed.
pub const IDLE: Duration = Duration::from_secs(2);

/// One pass: the keys of the rows queued since L1's position deleted, and the position
/// moved past them: implements 0119 §4 (A11). Returns how many rows were read; 0 where another process holds the
/// position.
///
/// # Errors
///
/// The database's, or Valkey not answering, as text; the position is then left where it
/// was.
pub async fn pass(pool: &Pool, l1: &L1) -> Result<usize, String> {
    let sql = |e: tokio_postgres::Error| format!("L1 purge: {e}");
    let mut client = pool.get().await.map_err(|e| format!("L1 purge: {e}"))?;
    let tx = client.transaction().await.map_err(sql)?;
    tx.execute(
        "INSERT INTO ops.purge_hook (url, position)
         SELECT $1, coalesce(max(id), 0) FROM ops.purge
         ON CONFLICT (url) DO NOTHING",
        &[&POSITION],
    )
    .await
    .map_err(sql)?;
    let Some(row) = tx
        .query_opt(
            "SELECT position FROM ops.purge_hook WHERE url = $1 FOR UPDATE SKIP LOCKED",
            &[&POSITION],
        )
        .await
        .map_err(sql)?
    else {
        return Ok(0);
    };
    let position: i64 = row.get(0);
    let rows = tx
        .query(
            "SELECT id, tag FROM ops.purge WHERE id > $1 ORDER BY id LIMIT $2",
            &[&position, &BATCH],
        )
        .await
        .map_err(sql)?;
    let Some(last) = rows.last().map(|r| r.get::<_, i64>(0)) else {
        tx.commit().await.map_err(sql)?;
        return Ok(0);
    };
    let epoch = l1.epoch();
    let mut patterns: Vec<String> = rows
        .iter()
        .flat_map(|r| triplespace_cache::key::purge_patterns(epoch, r.get(1)))
        .collect();
    patterns.sort();
    patterns.dedup();
    l1.unlink_matching(&patterns)
        .await
        .map_err(|_| "L1 purge: Valkey does not answer".to_string())?;
    tx.execute(
        "UPDATE ops.purge_hook SET position = $2, updated = now() WHERE url = $1",
        &[&POSITION, &last],
    )
    .await
    .map_err(sql)?;
    tx.commit().await.map_err(sql)?;
    Ok(rows.len())
}

/// Runs passes for as long as the server does, at once while a pass was full and every
/// [`IDLE`] otherwise. A failure is reported on standard error, once until a pass
/// succeeds again, and tried again.
pub async fn run_forever(pool: Pool, l1: L1) {
    let mut failing = false;
    loop {
        match pass(&pool, &l1).await {
            Ok(n) => {
                if failing {
                    eprintln!("L1 purge: working again");
                    failing = false;
                }
                if i64::try_from(n).is_ok_and(|n| n >= BATCH) {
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
