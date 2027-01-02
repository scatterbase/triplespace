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

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deadpool_postgres::{ClientWrapper, Pool};
use scatter_log_postgres::ids::{partition_to_db, to_db};
use scatter_log_postgres::{Frontiers, PgClient};
use scatter_projection::{Backend, ProjectionError, QueueLag, Queued, Stored, Work};
use triplespace_db::lease::{self, Conn};
use triplespace_db::rebuild::{Found, Patience};
use triplespace_db::{projection_state, rebuild};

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
    /// The entities a restriction took out of each tenant's public form in this unit of
    /// work, which leave its update stream before it commits. Behind a mutex as
    /// `partitions` is.
    leaving: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// The instance act this unit of work writes as part of, where one is open.
    attester: Option<AttesterSlot>,
    /// The mark of the rebuild this unit of work empties the views for.
    rebuild: Option<rebuild::Set>,
    /// Whether the savepoint of [`Backend::save`] is set.
    saved: bool,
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
    /// A unit of work on a connection whose transaction is open.
    fn on(conn: Held) -> Self {
        Self {
            conn,
            positions: BTreeMap::new(),
            partitions: Mutex::new(PartitionCache::default()),
            frontiers: Frontiers::new(),
            deferred: Vec::new(),
            leaving: Mutex::default(),
            attester: None,
            rebuild: None,
            saved: false,
        }
    }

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

    /// Notes that `ids`, or something they showed, are hidden from now on, and so leave the
    /// update stream of `tenant` in this unit of work (02 §6.3; 0126 A51). A crate above
    /// this one holds the stream, and takes them from it ([`Self::take_leaving`]).
    pub fn leaves_stream(&self, tenant: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        self.leaving
            .lock()
            .expect("the note")
            .entry(tenant.to_string())
            .or_default()
            .extend(ids.iter().cloned());
    }

    /// What [`Self::leaves_stream`] noted, by tenant, which is then forgotten.
    pub fn take_leaving(&mut self) -> BTreeMap<String, BTreeSet<String>> {
        std::mem::take(self.leaving.get_mut().expect("the note"))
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
    /// The tenant and name of a partition, from the cache or the registry.
    async fn partition_info(&self, partition: u64) -> Result<PartitionInfo, String> {
        if let Some(info) = self.partitions.lock().expect("cache").info.get(&partition) {
            return Ok(info.clone());
        }
        let row = scatter_log_postgres::registry::describe(self, partition)
            .await
            .map_err(|e| crate::common::describe(&e))?
            .ok_or_else(|| format!("partition {partition} is not registered"))?;
        let info = PartitionInfo {
            tenant: row.tenant.unwrap_or_default(),
            name: row.name,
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
        let row = scatter_log_postgres::registry::find(self, owner, name)
            .await
            .map_err(|e| crate::common::describe(&e))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let partition = row.partition;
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
///
/// While the mark of a rebuild that has not finished stands (`ops.rebuild`; 03 §6.1; 0013
/// A133), it opens no unit of work but that rebuild's own: whatever would be composed,
/// written or judged in one would go by views that may lack what hides a thing they show.
/// Each unit of work it does open shares a lock that a rebuild takes alone before it empties
/// the views, so that a rebuild waits for what is open and what comes meanwhile is refused
/// as under the mark (0013 A134).
#[derive(Debug, Clone)]
pub struct PgBackend {
    pool: Pool,
    /// The rebuild this backend and its clones are running, by its name in the mark.
    rebuild: Arc<Mutex<Option<String>>>,
    /// Whether it opens units of work whatever the mark says.
    any_state: bool,
    /// How long its rebuild waits for the units of work of others.
    patience: Patience,
    /// How long its rebuild waits for what is being read.
    reads: Duration,
}

fn backend(e: impl std::fmt::Display) -> ProjectionError {
    ProjectionError::Backend(e.to_string())
}

/// A row of `ops.projection_work` as a worker leases it: its ID, consumer, tenant,
/// partition, offset, key and attempts.
fn queued(r: &tokio_postgres::Row) -> Result<Queued, ProjectionError> {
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
}

/// A Postgres error, with the server's message rather than the driver's "db error".
#[allow(clippy::needless_pass_by_value)]
fn pg(e: tokio_postgres::Error) -> ProjectionError {
    ProjectionError::Backend(crate::common::describe(&e))
}

/// Whether `message`, an error as [`crate::common::describe`] gives it, is the database's
/// refusal of a row for what it holds: SQLSTATE class 22, a value that does not fit, or 23,
/// one that breaks a constraint.
fn refuses_the_row(message: &str) -> bool {
    message.split('[').skip(1).any(|rest| {
        rest.split_once(']').is_some_and(|(code, _)| {
            code.len() == 5
                && (code.starts_with("22") || code.starts_with("23"))
                && code.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    })
}

/// When the worker tries a stalled row of `ops.projection_work` again, in SQL, with `$1` the
/// attempts after which a row is leased with the others no longer: a second after the
/// attempt that made it one, twice as long after each that follows, and five minutes at
/// most, as a partition's composition is tried again (0083 A11). A stalled row is one that
/// `restricts` (03 §6.1; 0126 A75): while it waits the reports are read live, so it is
/// never given up. `NULL` for a row that has not failed.
pub const NEXT_ATTEMPT: &str =
    "failed_at + least(300, power(2, least(attempts - $1, 16))) * interval '1 second'";

/// What a failed row of the queue holds in place of its error once an erasure has taken
/// the error's text (`forget_errors`). Trying the row again says the error again.
pub const ERROR_ERASED: &str = "the text of this error went with an erasure";

/// Takes the text of the errors the queue keeps, for an erasure (03 §9.9; 0126 A57): an
/// error can quote the value it met. The rows of `tenant`, or every row for a mirror's
/// takedown (`""`), whose content every tenant's composition reads. That a row failed, how
/// often and when stand, so an operator still finds it and can have it tried again.
///
/// A row a worker holds at that moment is not waited for: it may be the composition of
/// what this erasure has locked. It is no row a worker has given up on, so it is tried
/// until it is done or its error is written anew.
///
/// # Errors
///
/// The database's.
pub(crate) async fn forget_errors(cx: &PgCx, tenant: &str) -> Result<(), String> {
    cx.execute(
        "UPDATE ops.projection_work SET last_error = $2
         WHERE id IN (SELECT id FROM ops.projection_work
                      WHERE last_error IS NOT NULL AND ($1 = '' OR tenant = $1)
                      ORDER BY id FOR UPDATE SKIP LOCKED)",
        &[&tenant, &ERROR_ERASED],
    )
    .await
    .map(|_| ())
    .map_err(|e| crate::common::describe(&e))
}

impl PgBackend {
    /// Over a pool.
    #[must_use]
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            rebuild: Arc::default(),
            any_state: false,
            patience: Patience::default(),
            reads: Duration::from_secs(rebuild::READS),
        }
    }

    /// The same backend, whose rebuild waits for the units of work of others as `patience`
    /// says.
    #[must_use]
    pub fn with_patience(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    /// The same backend, whose rebuild waits this long for what is being read
    /// ([`rebuild::READS`]): not at all where nothing is served from the database as it
    /// begins.
    #[must_use]
    pub fn waits_for_reads(mut self, reads: Duration) -> Self {
        self.reads = reads;
        self
    }

    /// The same pool behind a backend that opens units of work whatever state the views
    /// are in, and does not ask: for what reads how far each stands, and nothing they hold.
    #[must_use]
    pub fn in_any_state(&self) -> Self {
        Self {
            any_state: true,
            ..Self::new(self.pool.clone())
        }
    }

    /// Goes on under the mark `run`, which a restore set before it wrote the log
    /// ([`rebuild::set_for_restore`]): this backend's rebuild is the restore's.
    pub fn restoring(&self, run: &str) {
        *self.rebuild.lock().expect("the rebuild") = Some(run.to_owned());
    }

    /// Takes away the mark of the rebuild this backend ran ([`Backend::begin_rebuild`]): the
    /// views are whole, and are read again from here. Not while one of `projections`, which
    /// are the rebuild's, has records of a partition left to apply: the mark then stays, and
    /// what is behind is returned, each partition with the projection and how many it lacks.
    ///
    /// Asked, and the mark taken away, under the lock that every unit of work shares, taken
    /// alone, so that nothing is appended between the two (0013 A134).
    ///
    /// # Errors
    ///
    /// The database's; or another rebuild has emptied the views since, whose mark stays.
    pub async fn rebuilt(
        &self,
        projections: &[&str],
    ) -> Result<Vec<(u64, String, u64)>, ProjectionError> {
        let Some(run) = self.rebuild.lock().expect("the rebuild").clone() else {
            return Ok(Vec::new());
        };
        let conn = self.connection().await?;
        conn.batch_execute("BEGIN").await.map_err(pg)?;
        self.alone(&conn).await?;
        let cx = PgCx::on(conn);
        if !rebuild::clear(cx.conn(), &run).await.map_err(pg)? {
            self.rollback(cx).await?;
            return Err(backend(rebuild::SUPERSEDED));
        }
        let behind = projection_state::behind(&cx, projections)
            .await
            .map_err(pg)?;
        if !behind.is_empty() {
            self.rollback(cx).await?;
            return Ok(behind);
        }
        self.commit(cx).await?;
        *self.rebuild.lock().expect("the rebuild") = None;
        Ok(behind)
    }

    /// Sets this rebuild's mark and commits it, once every unit of work that was open has
    /// ended.
    async fn mark(&self) -> Result<rebuild::Set, ProjectionError> {
        let conn = self.connection().await?;
        conn.batch_execute("BEGIN").await.map_err(pg)?;
        // First, holding nothing that a unit of work it waits for could want.
        self.alone(&conn).await?;
        let set = rebuild::set(&**conn).await.map_err(pg)?;
        conn.batch_execute("COMMIT").await.map_err(pg)?;
        conn.release();
        set.ok_or_else(|| backend(rebuild::RESTORING))
    }

    /// The unit of work the views are emptied in, under `mark`. It has the lock again, so that
    /// no other rebuild takes the mark over between here and its commit.
    async fn to_empty(&self, mark: &rebuild::Set) -> Result<PgCx, ProjectionError> {
        let conn = self.connection().await?;
        conn.batch_execute("BEGIN").await.map_err(pg)?;
        self.alone(&conn).await?;
        if !rebuild::stands(&**conn, &mark.run).await.map_err(pg)? {
            conn.batch_execute("ROLLBACK").await.map_err(pg)?;
            conn.release();
            return Err(backend(rebuild::SUPERSEDED));
        }
        let mut cx = PgCx::on(conn);
        cx.rebuild = Some(mark.clone());
        Ok(cx)
    }

    /// Takes `mark` away from views that were not emptied under it, where no earlier rebuild
    /// had marked them.
    async fn withdraw(&self, mark: &rebuild::Set) -> Result<(), ProjectionError> {
        if mark.first {
            let conn = self.connection().await?;
            rebuild::clear(&**conn, &mark.run).await.map_err(pg)?;
            conn.release();
        }
        Ok(())
    }

    /// Takes the lock every unit of work shares alone, saying what it waits for.
    async fn alone(&self, conn: &Held) -> Result<(), ProjectionError> {
        rebuild::alone(&***conn, self.patience, |holders| {
            eprintln!(
                "rebuild: waits for what was open before it, and meanwhile nothing else that \
                 writes is begun: {holders}"
            );
        })
        .await
        .map_err(|e| match e {
            rebuild::AloneError::Database(e) => pg(e),
            held @ rebuild::AloneError::Held { .. } => backend(held),
        })
    }

    /// A connection for a unit of work, not yet in a transaction: the request's, unless a
    /// unit of work is open on it already, since one opened inside another takes a
    /// connection of its own.
    async fn connection(&self) -> Result<Held, ProjectionError> {
        let mut conn = lease::get(&self.pool).await.map_err(backend)?;
        if !conn.begin_unit() {
            conn = Conn::from(self.pool.get().await.map_err(backend)?);
        }
        Ok(Held(Some(conn)))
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
        let conn = self.connection().await?;
        if self.any_state {
            conn.batch_execute("BEGIN").await.map_err(pg)?;
            return Ok(PgCx::on(conn));
        }
        let ours = self.rebuild.lock().expect("the rebuild").clone();
        // The lock shared and the mark read in the round trip that opens the transaction
        // (0013 A133, A134).
        let why = match (
            rebuild::begin(&conn, ours.is_some()).await.map_err(pg)?,
            ours,
        ) {
            (Found::Whole, None) => return Ok(PgCx::on(conn)),
            (Found::Marked { run, .. }, Some(ours)) if run == ours => return Ok(PgCx::on(conn)),
            (_, Some(_)) => rebuild::SUPERSEDED,
            (Found::Marked { why, .. }, None) => why,
            (Found::Beginning, None) => rebuild::BEGINNING,
        };
        conn.batch_execute("ROLLBACK").await.map_err(pg)?;
        conn.release();
        if rebuild::refused(why) {
            lease::note_refused();
        }
        Err(backend(why))
    }

    /// Waits for the units of work that are open, and lets none open from then on; sets the
    /// mark, in place of one an earlier rebuild left, but not of a restore's; and waits
    /// again, for the requests that were being answered when it was set, which read the views
    /// on and the mark no more (0013 A133, A134, A144). The mark is committed before anything
    /// is emptied. [`PgBackend::rebuilt`] takes it away, and so does a [`Backend::rollback`]
    /// of this unit of work, unless an earlier rebuild had left the views marked.
    ///
    /// The rebuild of a restore finds its own mark, under which nothing has been answered.
    async fn begin_rebuild(&self) -> Result<PgCx, ProjectionError> {
        let ours = self.rebuild.lock().expect("the rebuild").clone();
        let mark = if let Some(run) = ours {
            rebuild::Set { run, first: false }
        } else {
            let mark = self.mark().await?;
            let reads = self.reads;
            if !reads.is_zero() {
                eprintln!(
                    "rebuild: nothing is served from here until it has ended; the views are \
                     emptied in {} s, once what was being answered has ended",
                    reads.as_secs_f32()
                );
                tokio::time::sleep(reads).await;
            }
            mark
        };
        match self.to_empty(&mark).await {
            Ok(cx) => Ok(cx),
            Err(e) => {
                // What went wrong first is what is said; a mark that is left says the rest.
                let _ = self.withdraw(&mark).await;
                Err(e)
            }
        }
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
        scatter_log_postgres::client::commit(&cx)
            .await
            .map_err(pg)?;
        lease::note_committed();
        // The views are emptied, and this backend's to fill, from the commit on.
        if let Some(mark) = cx.rebuild {
            *self.rebuild.lock().expect("the rebuild") = Some(mark.run);
        }
        cx.conn.release();
        Ok(())
    }

    async fn rollback(&self, cx: PgCx) -> Result<(), ProjectionError> {
        let back = cx.conn.batch_execute("ROLLBACK").await.map_err(pg);
        if back.is_ok() {
            cx.conn.release();
        }
        // The views are as they were.
        if let Some(mark) = &cx.rebuild {
            self.withdraw(mark).await?;
        }
        back
    }

    async fn save(&self, cx: &mut PgCx) -> Result<(), ProjectionError> {
        let sql = if cx.saved {
            "RELEASE SAVEPOINT apply; SAVEPOINT apply"
        } else {
            "SAVEPOINT apply"
        };
        cx.conn.batch_execute(sql).await.map_err(pg)?;
        cx.saved = true;
        Ok(())
    }

    /// The failure is about the record where the projection itself refused it, which leaves
    /// the transaction as it was, or where the database refused a row for what it holds
    /// (`refuses_the_row`).
    async fn undo(&self, cx: &mut PgCx, message: &str) -> Result<bool, ProjectionError> {
        use tokio_postgres::error::SqlState;
        if !cx.saved {
            return Ok(false);
        }
        if !refuses_the_row(message)
            && let Err(e) = cx.conn.batch_execute("SELECT 1").await
        {
            return match e.code() {
                Some(code) if *code == SqlState::IN_FAILED_SQL_TRANSACTION => Ok(false),
                _ => Err(pg(e)),
            };
        }
        cx.conn
            .batch_execute("ROLLBACK TO SAVEPOINT apply")
            .await
            .map_err(pg)?;
        Ok(true)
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
                &format!(
                    "SELECT tenant FROM ops.projection_work
                     WHERE projection = $2
                       AND (attempts < $1
                            OR restricts AND coalesce({NEXT_ATTEMPT} <= now(), true))
                     GROUP BY tenant ORDER BY min(id)"
                ),
                &[&i32::try_from(max_attempts).unwrap_or(i32::MAX), &consumer],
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
        rows.iter().map(queued).collect()
    }

    /// The stalled rows are those that `restrict`; the key whose last attempt is longest
    /// ago comes first, so that one that keeps failing holds up no other.
    async fn claim_stalled(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        tenant: &str,
        max_attempts: u32,
    ) -> Result<Vec<Queued>, ProjectionError> {
        let rows = cx
            .query(
                &format!(
                    "SELECT id, projection, tenant, partition, \"offset\", key, attempts
                     FROM ops.projection_work
                     WHERE projection = $2 AND tenant = $3 AND restricts AND attempts >= $1
                       AND key = (SELECT key FROM ops.projection_work
                                  WHERE projection = $2 AND tenant = $3 AND restricts
                                    AND attempts >= $1
                                    AND coalesce({NEXT_ATTEMPT} <= now(), true)
                                  ORDER BY failed_at NULLS FIRST, id LIMIT 1)
                     ORDER BY id FOR UPDATE SKIP LOCKED"
                ),
                &[
                    &i32::try_from(max_attempts).unwrap_or(i32::MAX),
                    &consumer,
                    &tenant,
                ],
            )
            .await
            .map_err(pg)?;
        rows.iter().map(queued).collect()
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
                        count(*) FILTER (WHERE attempts < $1 OR restricts),
                        count(*) FILTER (WHERE attempts >= $1 AND NOT restricts),
                        coalesce(extract(epoch FROM now() - min(queued_at)
                                         FILTER (WHERE attempts < $1 OR restricts)), 0)::bigint,
                        count(*) FILTER (WHERE attempts >= $1 AND restricts)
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
                stalled: u64::try_from(r.get::<_, i64>(5)).unwrap_or(0),
                failed: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
                oldest_seconds: u64::try_from(r.get::<_, i64>(4)).unwrap_or(0),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::refuses_the_row;

    /// 03 §6.1 (0006 A83): what the database refuses for the row is told by its SQLSTATE.
    #[test]
    fn a_refusal_of_the_row_is_told_by_its_code() {
        for (message, row) in [
            ("jobs: db error: duplicate key [23505]: Key (id)=(1)", true),
            ("db error: value too long [22001]", true),
            ("db error: could not extend file [53100]", false),
            ("db error: canceling statement [57014]: [23] rows", false),
            ("no job [2350x", false),
            ("no job starts at offset 3", false),
        ] {
            assert_eq!(refuses_the_row(message), row, "{message}");
        }
    }
}
