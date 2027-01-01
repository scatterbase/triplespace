//! Jobs as recorded: `view.job` and `view.job_reject`.
//!
//! A job is its owner's and the job managers' to read; which of them the caller is, the
//! handler decides with the row. A row read for a response ([`list`], [`get`]) holds the
//! account the job runs as the way its reader may see it and whether the job is the
//! reader's own, and no key (09 §9.9); [`held`] is the read with the key, for a write and
//! for a route that tells a job to its own account alone.

use scatter_log_postgres::PgClient;
use serde_json::Value;
use tokio_postgres::Error;

use crate::acl_read::Viewer;
use crate::common::Partitions;
use crate::shown::ShownActor;

/// A job's record as a reader is shown it.
#[derive(Debug, Clone)]
pub struct Job {
    /// Its ID.
    pub job_id: i64,
    /// The account it runs as, as the reader may see it (09 §9.9): the row holds no key,
    /// so a serializer has none to write for a hidden account.
    pub actor: ShownActor,
    /// Whether the job is the reader's own. The key decides it where the row is read, so
    /// that an account whose name is hidden from itself still reads its own job whole.
    pub own: bool,
    /// The operator a batch is keyed by (0104 §1), as the reader may see them; `None` for
    /// a job that is no batch.
    pub operator: Option<ShownActor>,
    /// The account it was run on behalf of (07 §4.6), as the reader may see them.
    pub requested_by: Option<ShownActor>,
    /// Its source: a provider, or a kind of job.
    pub source: String,
    /// The source's version.
    pub source_version: Option<String>,
    /// The adapter's version.
    pub adapter_version: Option<String>,
    /// Its mode.
    pub mode: Option<String>,
    /// The graph it writes.
    pub graph: String,
    /// Its parameters.
    pub params: Value,
    /// `running`, `finished`, `failed`, ….
    pub status: String,
    /// When it started.
    pub started: std::time::SystemTime,
    /// When it finished.
    pub finished: Option<std::time::SystemTime>,
    /// What it counted, or its error.
    pub counts: Option<Value>,
    /// The size of its checkpoint.
    pub checkpoint_size: Option<i64>,
    /// How many entities its sweep would remove.
    pub sweep_count: Option<i32>,
    /// The most a sweep may remove unasked.
    pub sweep_threshold: Option<i32>,
}

/// The columns [`job_of`] reads, in its order.
macro_rules! job_columns {
    () => {
        "j.job_id, j.actor_key, j.requested_by, j.source, j.source_version,
         j.adapter_version, j.mode, j.graph, j.params, j.status, j.started, j.finished, j.counts,
         j.checkpoint_size, j.sweep_count, j.sweep_threshold"
    };
}

/// The key of the account a row's job runs as.
fn key_of(r: &tokio_postgres::Row) -> String {
    r.get(1)
}

/// The key of the operator a row's batch is keyed by, which its parameters hold.
fn operator_of(r: &tokio_postgres::Row) -> Option<String> {
    let params: Value = r.get(8);
    params
        .get("batch")
        .and(params.get("operator"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn job_of(
    r: &tokio_postgres::Row,
    actor: ShownActor,
    own: bool,
    operator: Option<ShownActor>,
    requested_by: Option<ShownActor>,
) -> Job {
    Job {
        job_id: r.get(0),
        actor,
        own,
        operator,
        requested_by,
        source: r.get(3),
        source_version: r.get(4),
        adapter_version: r.get(5),
        mode: r.get(6),
        graph: r.get(7),
        params: r.get(8),
        status: r.get(9),
        started: r.get(10),
        finished: r.get(11),
        counts: r.get(12),
        checkpoint_size: r.get(13),
        sweep_count: r.get(14),
        sweep_threshold: r.get(15),
    }
}

/// Those of the tenant's jobs `ids` whose start has its comment hidden: a moderator hid it,
/// or it is erased. It says why the job is run, and the job's row, and its row of the queue
/// while it waits or runs, hold it among the parameters, so a reader of either is given it
/// ([`withhold_reason`]) no more than a reader of the log is given another event's hidden
/// comment (09 §6.2). A job that has not started has no such event.
///
/// 0126 §2 (A60, A73).
///
/// # Errors
///
/// The database's.
pub async fn unexplained<C: Partitions>(
    client: &C,
    tenant: &str,
    ids: &[i64],
) -> Result<std::collections::BTreeSet<i64>, String> {
    let Some(log) = crate::common::partition_of(client, tenant, "log").await? else {
        return Ok(std::collections::BTreeSet::new());
    };
    Ok(client
        .query(
            "SELECT j.job_id FROM view.job j
             JOIN view.activity a ON a.tenant = j.tenant AND a.partition = $2
              AND a.\"offset\" = j.start_offset
             WHERE j.tenant = $1 AND j.job_id = ANY($3) AND a.visibility & $4 <> 0",
            &[
                &tenant,
                &scatter_log_postgres::ids::partition_to_db(log),
                &ids,
                &crate::activity::visibility::COMMENT,
            ],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Takes why a job of `mode` is run out of its parameters ([`unexplained`]).
pub fn withhold_reason(params: &mut serde_json::Value, mode: Option<&str>) {
    if let Some(params) = params.as_object_mut() {
        params.remove(crate::jobs::why(mode));
    }
}

/// The rows as `viewer` is shown them: each with its account as the viewer may see it, as
/// the reader's own where its key is `own`, and without why it was run where that is
/// hidden ([`unexplained`]).
async fn shown<C: Partitions>(
    client: &C,
    viewer: &Viewer,
    own: Option<&str>,
    rows: &[tokio_postgres::Row],
) -> Result<Vec<Job>, String> {
    let mut keys: Vec<String> = rows
        .iter()
        .flat_map(|r| {
            std::iter::once(key_of(r))
                .chain(operator_of(r))
                .chain(r.get::<_, Option<String>>(2))
        })
        .collect();
    keys.sort();
    keys.dedup();
    let actors = viewer.actors(client, &keys).await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    let unexplained = unexplained(client, &viewer.tenant, &ids).await?;
    let shown = |key: &str| actors.get(key).cloned().unwrap_or_else(ShownActor::hidden);
    Ok(rows
        .iter()
        .map(|r| {
            let key = key_of(r);
            let operator = operator_of(r).map(|o| shown(&o));
            let requested_by = r.get::<_, Option<String>>(2).map(|k| shown(&k));
            let mut job = job_of(
                r,
                shown(&key),
                own == Some(key.as_str()),
                operator,
                requested_by,
            );
            if unexplained.contains(&job.job_id) {
                withhold_reason(&mut job.params, job.mode.as_deref());
            }
            job
        })
        .collect())
}

/// The viewer's tenant's jobs, the newest first, of one status when given, as the viewer
/// is shown them; `own` is the key of the account the reader acts as. At most `limit`.
///
/// # Errors
///
/// The database's.
pub async fn list<C: Partitions>(
    client: &C,
    viewer: &Viewer,
    own: Option<&str>,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<Job>, String> {
    let rows = client
        .query(
            concat!(
                "SELECT ",
                job_columns!(),
                " FROM view.job j
                 WHERE j.tenant = $1 AND ($2::text IS NULL OR j.status = $2)
                 ORDER BY j.job_id DESC LIMIT $3"
            ),
            &[&viewer.tenant, &status, &limit],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    shown(client, viewer, own, &rows).await
}

/// One job of the viewer's tenant, as the viewer is shown it ([`list`]).
///
/// # Errors
///
/// The database's.
pub async fn get<C: Partitions>(
    client: &C,
    viewer: &Viewer,
    own: Option<&str>,
    job_id: i64,
) -> Result<Option<Job>, String> {
    let rows = client
        .query(
            concat!(
                "SELECT ",
                job_columns!(),
                " FROM view.job j
                 WHERE j.tenant = $1 AND j.job_id = $2"
            ),
            &[&viewer.tenant, &job_id],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    Ok(shown(client, viewer, own, &rows).await?.pop())
}

/// What a write on a job, or a route that tells a job to its own account alone, reads of
/// it: the key of the account it runs as, with which the caller decides whose the job is
/// before anything of it is told. A write's read of its own target (09 §9.3); a response
/// that lists a job reads [`get`].
#[derive(Debug, Clone)]
pub struct Held {
    /// The key of the account it runs as.
    pub actor_key: String,
    /// Its source: a provider, or a kind of job.
    pub source: String,
    /// Its mode.
    pub mode: Option<String>,
    /// Its parameters.
    pub params: Value,
    /// `running`, `finished`, `failed`, ….
    pub status: String,
    /// What it counted, or its error.
    pub counts: Option<Value>,
}

/// One job of the tenant as [`Held`].
///
/// # Errors
///
/// The database's.
pub async fn held<C: PgClient>(
    client: &C,
    tenant: &str,
    job_id: i64,
) -> Result<Option<Held>, Error> {
    let row = client
        .query_opt(
            "SELECT j.actor_key, j.source, j.mode, j.params, j.status, j.counts
             FROM view.job j WHERE j.tenant = $1 AND j.job_id = $2",
            &[&tenant, &job_id],
        )
        .await?;
    Ok(row.map(|r| Held {
        actor_key: r.get(0),
        source: r.get(1),
        mode: r.get(2),
        params: r.get(3),
        status: r.get(4),
        counts: r.get(5),
    }))
}

/// The lines a job rejected, in order: the line, the key it matched on and the reason.
///
/// # Errors
///
/// The database's.
pub async fn rejects<C: PgClient>(
    client: &C,
    tenant: &str,
    job_id: i64,
) -> Result<Vec<(i64, Option<String>, String)>, Error> {
    Ok(client
        .query(
            "SELECT line, match_key, reason FROM view.job_reject
             WHERE tenant = $1 AND job_id = $2 ORDER BY line",
            &[&tenant, &job_id],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// Upstream hashes kept because the recomputation differed, by value type, summed over
/// every job of the instance and its tenants that recorded counts, a failed one's
/// included, since what it wrote stands (0006 §2, A60): `siprop=triplespace`'s
/// and `GET /version`'s `hash_mismatches`. A nonzero count means the emulation of
/// Wikibase's hashing has drifted, or upstream's has changed.
///
/// # Errors
///
/// The database's.
pub async fn hash_mismatches<C: PgClient>(
    client: &C,
) -> Result<std::collections::BTreeMap<String, u64>, Error> {
    let rows = client
        .query(
            "SELECT e.key, sum((e.value)::bigint)::bigint FROM view.job j,
                    jsonb_each_text(j.counts->'hash_mismatches') AS e
             WHERE jsonb_typeof(j.counts->'hash_mismatches') = 'object'
             GROUP BY e.key",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let n: i64 = r.get(1);
            (r.get::<_, String>(0), u64::try_from(n).unwrap_or(0))
        })
        .collect())
}

/// Where each job of a tenant that may have converted a talk page, an adoption or an
/// import, began and ended: the offsets in the tenant's `log` partition of its start record
/// and of the event that closed it, if one did. Every thread record it wrote is dated
/// between the two (0035 A18). An import may name the wiki an adoption names by its address
/// in another way, so its source is not asked. `except` is left out. An ingest's read; it
/// answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn conversions<C: PgClient>(
    client: &C,
    tenant: &str,
    except: Option<u64>,
) -> Result<Vec<(u64, Option<u64>)>, Error> {
    let except = except.and_then(|id| i64::try_from(id).ok());
    let offset = |n: i64| u64::try_from(n).unwrap_or(0);
    Ok(client
        .query(
            "SELECT start_offset, finish_offset FROM view.job
              WHERE tenant = $1 AND job_id IS DISTINCT FROM $2
                AND mode IN ('adopt', 'import')",
            &[&tenant, &except],
        )
        .await?
        .iter()
        .map(|r| (offset(r.get(0)), r.get::<_, Option<i64>>(1).map(offset)))
        .collect())
}

/// An adoption job of a tenant: its ID, the source it read, the floors it set, as its start
/// record has them (05 §7.4), and where in the tenant's `log` that record is.
pub type AdoptionJob = (i64, String, Option<Value>, i64);

/// A tenant's adoption jobs, oldest first. An ingest's read; it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn adoptions<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<AdoptionJob>, Error> {
    Ok(client
        .query(
            "SELECT job_id, source, params->'floors', start_offset FROM view.job
             WHERE tenant = $1 AND mode = 'adopt' ORDER BY job_id",
            &[&tenant],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// The highest floor a tenant's adoption jobs set for a type of entity (05 §7.4), 0 where
/// none did. Every create of an entity asks it, so it reads the rows of adoptions alone
/// (`job_adoption`).
///
/// # Errors
///
/// The database's.
pub async fn entity_floor<C: PgClient>(
    client: &C,
    tenant: &str,
    entity_type: &str,
) -> Result<i64, Error> {
    Ok(client
        .query_one(
            "SELECT coalesce(max((params->'floors'->'entity'->>$2)::bigint), 0) FROM view.job
             WHERE tenant = $1 AND mode = 'adopt'",
            &[&tenant, &entity_type],
        )
        .await?
        .get(0))
}

/// The running jobs of a source into a graph, oldest first; those that follow a feed only
/// when `followers`. A job's read of the jobs it would run beside.
///
/// # Errors
///
/// The database's.
pub async fn running<C: PgClient>(
    client: &C,
    tenant: &str,
    source: &str,
    graph: &str,
    followers: bool,
) -> Result<Vec<i64>, Error> {
    Ok(client
        .query(
            "SELECT job_id FROM view.job
              WHERE tenant = $1 AND source = $2 AND graph = $3 AND status = 'running'
                AND ($4 OR params->>'follow' IS DISTINCT FROM 'true')
              ORDER BY job_id",
            &[&tenant, &source, &graph, &followers],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// A job's status; `None` where the tenant has no such job (it has no start record).
///
/// # Errors
///
/// The database's.
pub async fn status<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    job_id: i64,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT status FROM view.job WHERE tenant = $1 AND job_id = $2",
            &[&tenant, &job_id],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The newest job of a batch, by the batch's hash, with its status (0104 §1).
///
/// # Errors
///
/// The database's.
pub async fn newest_of_batch<C: PgClient>(
    client: &C,
    tenant: &str,
    batch: &str,
) -> Result<Option<(i64, String)>, Error> {
    Ok(client
        .query_opt(
            "SELECT job_id, status FROM view.job WHERE tenant = $1 AND batch = $2
             ORDER BY job_id DESC LIMIT 1",
            &[&tenant, &batch],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// Every running batch of every tenant: its tenant, job, account, and when it last wrote
/// (its newest activity row, or its start), in seconds since the epoch. The sweep that
/// closes idle batches reads it; it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn running_batches<C: tokio_postgres::GenericClient>(
    client: &C,
) -> Result<Vec<(String, i64, String, f64)>, Error> {
    Ok(client
        .query(
            "SELECT j.tenant, j.job_id, j.actor_key,
                    extract(epoch FROM greatest(j.started, coalesce(
                      (SELECT max(a.time) FROM view.activity a
                        WHERE a.tenant = j.tenant AND a.job_id = j.job_id), j.started)))::float8
               FROM view.job j
              WHERE j.mode = 'batch' AND j.status = 'running' AND j.batch IS NOT NULL
              ORDER BY j.tenant, j.job_id",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// Whether a job is still running, taking its row's lock for the caller's transaction,
/// so that two sweeps do not close one job.
///
/// # Errors
///
/// The database's.
pub async fn lock_running<C: PgClient>(
    client: &C,
    tenant: &str,
    job_id: i64,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.job WHERE tenant = $1 AND job_id = $2
                AND status = 'running' FOR UPDATE",
            &[&tenant, &job_id],
        )
        .await?
        .is_some())
}

/// The actor of a job, from its row: the start record's. The notification consumer's
/// read of whom a job's end is told to.
///
/// # Errors
///
/// The database's.
pub async fn actor_of<C: PgClient>(
    client: &C,
    tenant: &str,
    job: i64,
) -> Result<Option<String>, Error> {
    Ok(client
        .query_opt(
            "SELECT actor_key FROM view.job WHERE tenant = $1 AND job_id = $2",
            &[&tenant, &job],
        )
        .await?
        .and_then(|r| r.get(0)))
}

/// A job as the operator's list shows it.
#[derive(Debug, Clone)]
pub struct Recent {
    /// The job.
    pub job_id: i64,
    /// Its status.
    pub status: String,
    /// Its mode; empty when it has none.
    pub mode: String,
    /// Its source.
    pub source: String,
    /// Who started it.
    pub actor: String,
    /// When it started, as text.
    pub started: String,
    /// When it finished, as text; empty while it has not.
    pub finished: String,
}

/// The tenant's newest jobs, newest first. The operator's command reads every job.
///
/// # Errors
///
/// The database's.
pub async fn recent<C: PgClient>(
    client: &C,
    tenant: &str,
    limit: i64,
) -> Result<Vec<Recent>, Error> {
    Ok(client
        .query(
            "SELECT job_id, status, coalesce(mode, ''), source, actor_key, started::text, coalesce(finished::text, '')
             FROM view.job WHERE tenant = $1 ORDER BY job_id DESC LIMIT $2",
            &[&tenant, &limit],
        )
        .await?
        .iter()
        .map(|r| Recent {
            job_id: r.get(0),
            status: r.get(1),
            mode: r.get(2),
            source: r.get(3),
            actor: r.get(4),
            started: r.get(5),
            finished: r.get(6),
        })
        .collect())
}
