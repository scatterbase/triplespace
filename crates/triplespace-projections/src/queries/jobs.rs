//! Jobs as recorded: `view.job` and `view.job_reject`.
//!
//! A job is its owner's and the job managers' to read; which of them the caller is, the
//! handler decides with the row.

use scatter_log_postgres::PgClient;
use serde_json::Value;
use tokio_postgres::Error;

/// A job's record.
#[derive(Debug, Clone)]
pub struct Job {
    /// Its ID.
    pub job_id: i64,
    /// The account it runs as.
    pub actor_key: String,
    /// That account's name on the tenant.
    pub actor_name: Option<String>,
    /// Who asked for it.
    pub requested_by: Option<String>,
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
        "j.job_id, j.actor_key, a.name, j.requested_by, j.source, j.source_version,
         j.adapter_version, j.mode, j.graph, j.params, j.status, j.started, j.finished, j.counts,
         j.checkpoint_size, j.sweep_count, j.sweep_threshold"
    };
}

fn job_of(r: &tokio_postgres::Row) -> Job {
    Job {
        job_id: r.get(0),
        actor_key: r.get(1),
        actor_name: r.get(2),
        requested_by: r.get(3),
        source: r.get(4),
        source_version: r.get(5),
        adapter_version: r.get(6),
        mode: r.get(7),
        graph: r.get(8),
        params: r.get(9),
        status: r.get(10),
        started: r.get(11),
        finished: r.get(12),
        counts: r.get(13),
        checkpoint_size: r.get(14),
        sweep_count: r.get(15),
        sweep_threshold: r.get(16),
    }
}

/// The tenant's jobs, the newest first, of one status when given. At most `limit`.
///
/// # Errors
///
/// The database's.
pub async fn list<C: PgClient>(
    client: &C,
    tenant: &str,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<Job>, Error> {
    Ok(client
        .query(
            concat!(
                "SELECT ",
                job_columns!(),
                " FROM view.job j
                 LEFT JOIN view.actor a ON a.tenant = j.tenant AND a.actor_key = j.actor_key
                 WHERE j.tenant = $1 AND ($2::text IS NULL OR j.status = $2)
                 ORDER BY j.job_id DESC LIMIT $3"
            ),
            &[&tenant, &status, &limit],
        )
        .await?
        .iter()
        .map(job_of)
        .collect())
}

/// One job of the tenant.
///
/// # Errors
///
/// The database's.
pub async fn get<C: PgClient>(client: &C, tenant: &str, job_id: i64) -> Result<Option<Job>, Error> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                job_columns!(),
                " FROM view.job j
                 LEFT JOIN view.actor a ON a.tenant = j.tenant AND a.actor_key = j.actor_key
                 WHERE j.tenant = $1 AND j.job_id = $2"
            ),
            &[&tenant, &job_id],
        )
        .await?;
    Ok(row.as_ref().map(job_of))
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
