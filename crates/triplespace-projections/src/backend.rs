//! `scatter-projection`'s [`Backend`] over Postgres: a unit of work is a pooled
//! connection with an open transaction (inside a request, the request's own connection,
//! [`triplespace_db::lease`]), positions are `ops.projection_state`, and the
//! work queue is `ops.projection_work`, leased with `FOR UPDATE SKIP LOCKED`, a tenant's
//! work for a consumer held by a transaction-scoped advisory lock, attempts counted on
//! the row (migration `0024_work_attempts`).
//!
//! The transaction is opened with `BEGIN` on the connection itself rather than through
//! `tokio_postgres::Transaction`, which borrows its client and so cannot be an owned
//! unit of work. Everything that runs inside it — the projections' SQL, and the log
//! append when the write path uses [`PgCx`] for both (0013 §7) — takes the connection
//! as a [`PgClient`], which prepares each statement once per pooled connection.
//!
//! A unit of work carries three things besides the connection, all scoped to the
//! transaction and dropped with it:
//!
//! - **positions**: `set_applied` records a projection's position in memory, and
//!   `commit` writes every position in one statement before `COMMIT`. The write path
//!   sets a position per projection per record, which on a bulk load is the single
//!   largest source of statements; the positions still land in the same transaction as
//!   the projections' rows, which is what 0013 §7 requires.
//! - **partition metadata**: `log.partition`'s `(tenant, name)` for a partition and the
//!   partition for a `(tenant, name)` are fixed at creation, and every projection asks
//!   for them on every record. The first answer in a unit of work serves the rest.
//! - **frontiers**: the Merkle frontier of each partition appended to
//!   ([`scatter_log_postgres::Frontiers`]), so an append writes the nodes it completes
//!   without reading siblings or the root back.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use deadpool_postgres::{ClientWrapper, Pool};
use scatter_log_postgres::ids::{partition_to_db, to_db};
use scatter_log_postgres::{Frontiers, PgClient};
use scatter_projection::{Backend, ProjectionError, QueueLag, Queued, Stored, Work};
use triplespace_db::lease::{self, Conn};
use triplespace_db::projection_state;

use crate::common::{PartitionInfo, Partitions};

/// A unit of work's connection: the request's lease of it, inside a request
/// ([`triplespace_db::lease`]), or one of its own. One whose unit of work was neither
/// committed nor rolled back, because an error returned past it or its future was
/// dropped, is still inside `BEGIN`: handed back to the pool, the next unit of work would
/// run inside the abandoned one, and commit its writes with its own. Such a connection is
/// closed instead, which rolls the transaction back: at once if it is the unit's own,
/// when the request lets go of it if it is a lease.
#[derive(Debug)]
struct Held(Option<Conn>);

impl Held {
    /// The unit of work has ended: the connection goes back to the pool, or stays the
    /// request's.
    fn release(mut self) {
        if let Some(conn) = self.0.take() {
            conn.end_unit();
        }
    }
}

impl std::ops::Deref for Held {
    type Target = ClientWrapper;

    fn deref(&self) -> &ClientWrapper {
        self.0.as_ref().expect("held until released")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(conn) = self.0.take() {
            conn.abandon();
        }
    }
}

/// How an open instance act attests a draft appended in a unit of work (08 §8.3): the
/// ingest store applies it to every draft it appends ([`PgCx::act_as`]).
pub type Attester = std::sync::Arc<
    dyn Fn(scatter_log::store::Draft) -> Result<scatter_log::store::Draft, String> + Send + Sync,
>;

/// A unit of work: a connection inside `BEGIN … COMMIT`, with the state the transaction
/// accumulates (see the module docs).
#[derive(Debug)]
pub struct PgCx {
    conn: Held,
    /// `(projection, partition)` → applied offset, written at commit.
    positions: BTreeMap<(String, u64), u64>,
    /// `log.partition` rows seen in this unit of work. Behind a mutex because the
    /// projections hold `&PgCx` across awaits; it is never contended.
    partitions: Mutex<PartitionCache>,
    /// The Merkle frontiers of the partitions appended to.
    frontiers: Frontiers,
    /// The partitions with records whose composition waits for this unit of work to
    /// commit (03 §6.2), where the store composes after commit.
    deferred: Vec<u64>,
    /// The instance act this unit of work writes as part of, where one is open.
    attester: Option<AttesterSlot>,
}

/// [`Attester`], shown by its presence alone.
#[derive(Clone)]
struct AttesterSlot(Attester);

impl std::fmt::Debug for AttesterSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Attester")
    }
}

#[derive(Debug, Default)]
struct PartitionCache {
    info: HashMap<u64, PartitionInfo>,
    by_name: HashMap<(String, String), u64>,
}

impl PgCx {
    /// Notes that `partition` has records to compose once this unit of work commits.
    pub fn defer(&mut self, partition: u64) {
        if !self.deferred.contains(&partition) {
            self.deferred.push(partition);
        }
    }

    /// The partitions noted with [`Self::defer`], which are then forgotten.
    pub fn take_deferred(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.deferred)
    }

    /// The driver's own client, for SQL outside the store's functions. Statements sent
    /// through it are not prepared; the write path sends its SQL through `PgCx` itself
    /// as a [`PgClient`], which caches them.
    #[must_use]
    pub fn conn(&self) -> &tokio_postgres::Client {
        &self.conn
    }

    /// The connection and the frontiers, for an append (the two borrows are disjoint).
    pub fn for_append(&mut self) -> (&ClientWrapper, &mut Frontiers) {
        (&self.conn, &mut self.frontiers)
    }

    /// Makes every draft appended in this unit of work after this pass through
    /// `attester`, or stops that with `None`: an instance act's records are attested by
    /// the instance (08 §8.3; 0040 A10, A11). It ends with the unit of work.
    pub fn act_as(&mut self, attester: Option<Attester>) {
        self.attester = attester.map(AttesterSlot);
    }

    /// `draft` as the open act attests it, or as it is with none open ([`Self::act_as`]).
    ///
    /// # Errors
    ///
    /// The attester's.
    pub fn attested(
        &self,
        draft: scatter_log::store::Draft,
    ) -> Result<scatter_log::store::Draft, String> {
        match &self.attester {
            Some(AttesterSlot(f)) => f(draft),
            None => Ok(draft),
        }
    }

    /// Whether an instance act is open ([`Self::act_as`]).
    #[must_use]
    pub fn acting(&self) -> bool {
        self.attester.is_some()
    }
}

impl PgClient for PgCx {
    fn raw(&self) -> &tokio_postgres::Client {
        &self.conn
    }

    fn statement(
        &self,
        sql: &str,
    ) -> impl std::future::Future<Output = Result<tokio_postgres::Statement, tokio_postgres::Error>> + Send
    {
        self.conn.prepare_cached(sql)
    }
}

impl Partitions for PgCx {
    /// The tenant and name of a partition, from the cache or `log.partition`.
    async fn partition_info(&self, partition: u64) -> Result<PartitionInfo, String> {
        if let Some(info) = self.partitions.lock().expect("cache").info.get(&partition) {
            return Ok(info.clone());
        }
        let row = self
            .conn
            .query_opt(
                "SELECT tenant, name FROM log.partition WHERE partition = $1",
                &[&partition_to_db(partition)],
            )
            .await
            .map_err(|e| crate::common::describe(&e))?
            .ok_or_else(|| format!("partition {partition} is not registered"))?;
        let info = PartitionInfo {
            tenant: row.get::<_, Option<String>>(0).unwrap_or_default(),
            name: row.get(1),
        };
        let mut cache = self.partitions.lock().expect("cache");
        cache
            .by_name
            .insert((info.tenant.clone(), info.name.clone()), partition);
        cache.info.insert(partition, info.clone());
        Ok(info)
    }

    /// The partition of a graph. Only found partitions are cached, so one created later
    /// in the same unit of work is still seen.
    async fn partition_of(&self, tenant: &str, name: &str) -> Result<Option<u64>, String> {
        let key = (tenant.to_string(), name.to_string());
        if let Some(p) = self.partitions.lock().expect("cache").by_name.get(&key) {
            return Ok(Some(*p));
        }
        let owner = (!tenant.is_empty()).then_some(tenant);
        let row = self
            .conn
            .query_opt(
                "SELECT partition FROM log.partition WHERE tenant IS NOT DISTINCT FROM $1 AND name = $2",
                &[&owner, &name],
            )
            .await
            .map_err(|e| crate::common::describe(&e))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let partition = scatter_log_postgres::ids::partition_from_db(row.get(0));
        let mut cache = self.partitions.lock().expect("cache");
        cache.info.insert(
            partition,
            PartitionInfo {
                tenant: tenant.to_string(),
                name: name.to_string(),
            },
        );
        cache.by_name.insert(key, partition);
        Ok(Some(partition))
    }
}

/// The backend.
#[derive(Debug, Clone)]
pub struct PgBackend {
    pool: Pool,
}

fn backend(e: impl std::fmt::Display) -> ProjectionError {
    ProjectionError::Backend(e.to_string())
}

/// A Postgres error, with the server's message rather than the driver's "db error".
#[allow(clippy::needless_pass_by_value)]
fn pg(e: tokio_postgres::Error) -> ProjectionError {
    ProjectionError::Backend(crate::common::describe(&e))
}

impl PgBackend {
    /// Over a pool.
    #[must_use]
    pub fn new(pool: Pool) -> Self {
        Self { pool }
    }

    /// The pool.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.pool
    }
}

impl Backend for PgBackend {
    type Cx = PgCx;

    async fn begin(&self) -> Result<PgCx, ProjectionError> {
        // The request's connection, unless a unit of work is open on it already: one
        // opened inside another takes a connection of its own.
        let mut conn = lease::get(&self.pool).await.map_err(backend)?;
        if !conn.begin_unit() {
            conn = Conn::from(self.pool.get().await.map_err(backend)?);
        }
        let conn = Held(Some(conn));
        conn.batch_execute("BEGIN").await.map_err(pg)?;
        Ok(PgCx {
            conn,
            positions: BTreeMap::new(),
            partitions: Mutex::new(PartitionCache::default()),
            frontiers: Frontiers::new(),
            deferred: Vec::new(),
            attester: None,
        })
    }

    async fn commit(&self, cx: PgCx) -> Result<(), ProjectionError> {
        if !cx.positions.is_empty() {
            let rows: Vec<(&str, u64, u64)> = cx
                .positions
                .iter()
                .map(|((projection, partition), applied)| {
                    (projection.as_str(), *partition, *applied)
                })
                .collect();
            projection_state::set_applied_many(&cx, &rows)
                .await
                .map_err(pg)?;
        }
        cx.conn.batch_execute("COMMIT").await.map_err(pg)?;
        cx.conn.release();
        Ok(())
    }

    async fn rollback(&self, cx: PgCx) -> Result<(), ProjectionError> {
        cx.conn.batch_execute("ROLLBACK").await.map_err(pg)?;
        cx.conn.release();
        Ok(())
    }

    async fn applied(
        &self,
        cx: &mut PgCx,
        projection: &str,
        partition: u64,
    ) -> Result<u64, ProjectionError> {
        if let Some(applied) = cx
            .positions
            .get(&(projection.to_string(), partition))
            .copied()
        {
            return Ok(applied);
        }
        projection_state::applied(&*cx, projection, partition)
            .await
            .map_err(pg)
    }

    async fn set_applied(
        &self,
        cx: &mut PgCx,
        projection: &str,
        partition: u64,
        applied: u64,
    ) -> Result<(), ProjectionError> {
        cx.positions
            .insert((projection.to_string(), partition), applied);
        Ok(())
    }

    async fn queue(&self, cx: &mut PgCx, work: &[Work]) -> Result<(), ProjectionError> {
        for w in work {
            cx.execute(
                "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
                     VALUES ($1, $2, $3, $4, $5)",
                &[
                    &w.projection,
                    &w.tenant,
                    &partition_to_db(w.partition),
                    &to_db(w.offset).map_err(backend)?,
                    &w.key,
                ],
            )
            .await
            .map_err(pg)?;
        }
        Ok(())
    }

    async fn tenants_waiting(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        max_attempts: u32,
    ) -> Result<Vec<String>, ProjectionError> {
        let rows = cx
            .query(
                "SELECT tenant FROM ops.projection_work
                 WHERE projection = $1 AND attempts < $2
                 GROUP BY tenant ORDER BY min(id)",
                &[&consumer, &i32::try_from(max_attempts).unwrap_or(i32::MAX)],
            )
            .await
            .map_err(pg)?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    /// A transaction-scoped advisory lock keyed by the partition, waited for.
    async fn lock_composition(&self, cx: &mut PgCx, partition: u64) -> Result<(), ProjectionError> {
        cx.execute(
            "SELECT pg_advisory_xact_lock(hashtext('composition'), hashtext($1))",
            &[&partition.to_string()],
        )
        .await
        .map_err(pg)?;
        Ok(())
    }

    async fn read_record(
        &self,
        cx: &mut PgCx,
        partition: u64,
        offset: u64,
    ) -> Result<Stored, ProjectionError> {
        use scatter_log::store::{Slot, StoreError};
        match scatter_log_postgres::log::read(&*cx, partition, offset).await {
            Ok(Slot::Record(record)) => Ok(Stored::Record(Box::new(record))),
            Ok(Slot::Compacted { .. }) => Ok(Stored::Compacted),
            Err(StoreError::NoOffset { .. }) => Ok(Stored::End),
            Err(e) => Err(e.into()),
        }
    }

    async fn lock_tenant(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        tenant: &str,
    ) -> Result<bool, ProjectionError> {
        let row = cx
            .query_one(
                "SELECT pg_try_advisory_xact_lock(hashtext($1), hashtext($2))",
                &[&consumer, &tenant],
            )
            .await
            .map_err(pg)?;
        Ok(row.get(0))
    }

    async fn claim(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        tenant: &str,
        limit: usize,
        max_attempts: u32,
    ) -> Result<Vec<Queued>, ProjectionError> {
        let rows = cx
            .query(
                // The oldest `limit` items, and with them every later item for a key
                // among them: a key queued many times is applied once (03 §6.2). The
                // extra items are found through `projection_work_key`.
                "WITH first AS (
                     SELECT id, key FROM ops.projection_work
                     WHERE projection = $1 AND tenant = $2 AND attempts < $3
                     ORDER BY id LIMIT $4
                     FOR UPDATE SKIP LOCKED
                 ),
                 same AS (
                     SELECT w.id FROM ops.projection_work w
                     WHERE w.projection = $1 AND w.tenant = $2 AND w.attempts < $3
                       AND w.key IN (SELECT key FROM first)
                       AND w.id NOT IN (SELECT id FROM first)
                     FOR UPDATE SKIP LOCKED
                 )
                 SELECT id, projection, tenant, partition, \"offset\", key, attempts
                 FROM ops.projection_work
                 WHERE id IN (SELECT id FROM first UNION ALL SELECT id FROM same)
                 ORDER BY id",
                &[
                    &consumer,
                    &tenant,
                    &i32::try_from(max_attempts).unwrap_or(i32::MAX),
                    &i64::try_from(limit).unwrap_or(i64::MAX),
                ],
            )
            .await
            .map_err(pg)?;
        rows.iter()
            .map(|r| {
                Ok(Queued {
                    id: u64::try_from(r.get::<_, i64>(0)).map_err(backend)?,
                    work: Work {
                        projection: r.get(1),
                        tenant: r.get(2),
                        partition: scatter_log_postgres::ids::partition_from_db(r.get(3)),
                        offset: u64::try_from(r.get::<_, i64>(4)).map_err(backend)?,
                        key: r.get(5),
                    },
                    attempts: u32::try_from(r.get::<_, i32>(6)).unwrap_or(u32::MAX),
                })
            })
            .collect()
    }

    async fn finish(&self, cx: &mut PgCx, ids: &[u64]) -> Result<(), ProjectionError> {
        let ids: Vec<i64> = ids.iter().filter_map(|i| i64::try_from(*i).ok()).collect();
        cx.execute(
            "DELETE FROM ops.projection_work WHERE id = ANY($1)",
            &[&ids],
        )
        .await
        .map_err(pg)?;
        Ok(())
    }

    async fn fail(&self, cx: &mut PgCx, ids: &[u64], error: &str) -> Result<(), ProjectionError> {
        let ids: Vec<i64> = ids.iter().filter_map(|i| i64::try_from(*i).ok()).collect();
        let error: String = error.chars().take(2000).collect();
        cx.execute(
            "UPDATE ops.projection_work
             SET attempts = attempts + 1, last_error = $2, failed_at = now()
             WHERE id = ANY($1)",
            &[&ids, &error],
        )
        .await
        .map_err(pg)?;
        Ok(())
    }

    async fn queue_lag(
        &self,
        cx: &mut PgCx,
        max_attempts: u32,
    ) -> Result<Vec<QueueLag>, ProjectionError> {
        let rows = cx
            .query(
                "SELECT projection, tenant,
                        count(*) FILTER (WHERE attempts < $1),
                        count(*) FILTER (WHERE attempts >= $1),
                        coalesce(extract(epoch FROM now() - min(queued_at) FILTER (WHERE attempts < $1)), 0)::bigint
                 FROM ops.projection_work
                 GROUP BY projection, tenant ORDER BY projection, tenant",
                &[&i32::try_from(max_attempts).unwrap_or(i32::MAX)],
            )
            .await
            .map_err(pg)?;
        Ok(rows
            .iter()
            .map(|r| QueueLag {
                consumer: r.get(0),
                tenant: r.get(1),
                waiting: u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
                failed: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
                oldest_seconds: u64::try_from(r.get::<_, i64>(4)).unwrap_or(0),
            })
            .collect())
    }
}
