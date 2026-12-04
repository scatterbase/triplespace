//! Batches (0104 §1, §2; 16 §2.2; 05 §3.3): a job the submitter keys. Any write may
//! carry a batch value, any string that identifies a batch of work to its submitter, as
//! Wikidata's edit groups do. The value never reaches the log: what the log holds is
//! [`hash`], the first 20 bytes of SHA-256 over `batch`, the tenant slug, the operator's
//! actor key and the value, each followed by a zero byte, in z-base-32. The operator is
//! the submitter's own account, or a subsidiary's operator ([`operator_of`]), so the same
//! string under two operators is two batches, and nobody can join or pass for another's.
//!
//! [`attach`] is what a write calls inside its own unit of work: the first write naming
//! a hash the tenant has not seen, or whose last batch under it was closed, opens a job
//! (mode `batch`, the hash and the operator in its parameters) in that same transaction;
//! a later one joins the open job; one naming a rejected batch is refused. The write
//! then carries the job's ID in its attestation, as a job's records do.
//!
//! [`close_idle`] closes a batch that has taken no write for `batches.idle_close`
//! (0104 A14, A16), which the server runs every minute.
//!
//! implements 0104 §1 (A16)
//! implements 0104 §2

use std::time::Duration;

use scatter_ingest::IngestError;
use scatter_ingest::job::Job;
use scatter_ingest::write::Attestation;
use scatter_projection::{Backend as _, Pipeline};
use scatter_wikibase_changeset::{JobHeader, Mode};
use sha2::Digest as _;
use tokio_postgres::GenericClient;
use triplespace_projections::PgCx;

use crate::PgIngest;

/// The hash a batch is known by in the log.
#[must_use]
pub fn hash(tenant: &str, operator: &str, value: &str) -> String {
    let mut h = sha2::Sha256::new();
    for part in ["batch", tenant, operator, value] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    let digest = h.finalize();
    scatter_log::registry::zbase32(&digest[..20])
}

/// The operator a batch is keyed by: a subsidiary's operator, else the actor itself.
///
/// # Errors
///
/// The store's.
pub async fn operator_of<C: GenericClient>(
    client: &C,
    tenant: &str,
    actor: &str,
) -> Result<String, tokio_postgres::Error> {
    let row = client
        .query_opt(
            "SELECT operator FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &actor],
        )
        .await?;
    Ok(row
        .and_then(|r| r.get::<_, Option<String>>(0))
        .unwrap_or_else(|| actor.to_string()))
}

/// Why a write could not join its batch.
#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    /// The batch was rejected (0104 §2): writes naming it are refused.
    #[error("batch rejected as job {job}")]
    Rejected {
        /// The rejected job.
        job: u64,
    },
    /// The store refused.
    #[error(transparent)]
    Ingest(#[from] IngestError),
}

/// The batch a write joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attached {
    /// The job.
    pub job: u64,
    /// Whether this write opened it.
    pub opened: bool,
}

/// Joins, or opens, the batch `hash` names, inside the write's unit of work `cx`; the
/// job's actor is the write's.
///
/// # Errors
///
/// [`BatchError::Rejected`] for a rejected batch; the store's.
#[allow(clippy::too_many_arguments)]
pub async fn attach(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor: &str,
    operator: &str,
    hash: &str,
    now: u64,
) -> Result<Attached, BatchError> {
    let row = cx
        .conn()
        .query_opt(
            "SELECT job_id, status FROM view.job WHERE tenant = $1 AND batch = $2
             ORDER BY job_id DESC LIMIT 1",
            &[&tenant, &hash],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    if let Some(r) = row {
        let job = u64::try_from(r.get::<_, i64>(0)).unwrap_or(0);
        match r.get::<_, String>(1).as_str() {
            "running" => return Ok(Attached { job, opened: false }),
            "rejected" => return Err(BatchError::Rejected { job }),
            _ => {}
        }
    }
    let mut header = JobHeader::local("batch");
    header.mode = Some(Mode::Batch);
    header.params.insert("batch".into(), hash.into());
    header.params.insert("operator".into(), operator.into());
    let job = Job::start(
        store,
        pipeline,
        cx,
        tenant,
        header,
        Attestation::by(actor),
        now,
    )
    .await?;
    Ok(Attached {
        job: job.id,
        opened: true,
    })
}

/// The registry default of `batches.idle_close`.
pub const IDLE_CLOSE: Duration = Duration::from_hours(24);

/// `batches.idle_close` for `tenant`, else the instance's, else 24 hours; `None` where
/// the period is zero, which waives the close.
async fn idle_period<C: GenericClient>(client: &C, tenant: &str) -> Option<Duration> {
    let period = crate::shallow::site_value(client, tenant, "batches.idle_close")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
        .and_then(|s| triplespace_accounts::settings::value::duration_seconds(&s))
        .map_or(IDLE_CLOSE, Duration::from_secs_f64);
    (!period.is_zero()).then_some(period)
}

/// Closes every keyed batch that has taken no write for its tenant's
/// `batches.idle_close` (0104 §1, A14, A16; 16 §2.2): a `job/close` record marked
/// `idle`, attributed to the batch's own actor, each in its own unit of work. A batch's
/// last write is its newest record, the one that opened it where it has no other.
/// Returns the batches closed.
///
/// # Errors
///
/// The store's.
// 0104 §1 (A14, A16): a keyed batch idle for the period closes itself.
pub async fn close_idle<C: GenericClient>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    now: u64,
) -> Result<u64, IngestError> {
    let store_err = |e: tokio_postgres::Error| IngestError::Store(e.to_string());
    let rows = client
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
        .await
        .map_err(store_err)?;
    #[allow(clippy::cast_precision_loss)]
    let now_secs = now as f64 / 1e6;
    let mut periods: std::collections::BTreeMap<String, Option<Duration>> =
        std::collections::BTreeMap::new();
    let mut closed = 0;
    for r in &rows {
        let (tenant, job, actor, last): (String, i64, String, f64) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        let period = if let Some(p) = periods.get(&tenant) {
            *p
        } else {
            let p = idle_period(client, &tenant).await;
            periods.insert(tenant.clone(), p);
            p
        };
        let Some(period) = period else { continue };
        if now_secs - last < period.as_secs_f64() {
            continue;
        }
        let mut cx = store.begin().await?;
        // Another process's sweep, or the submitter, may have closed it meanwhile.
        let still = cx
            .conn()
            .query_opt(
                "SELECT 1 FROM view.job WHERE tenant = $1 AND job_id = $2
                    AND status = 'running' FOR UPDATE",
                &[&tenant as &(dyn tokio_postgres::types::ToSql + Sync), &job],
            )
            .await
            .map_err(store_err);
        let written = match still {
            Ok(Some(_)) => {
                let id = u64::try_from(job).unwrap_or(0);
                match Job::handle(store, &mut cx, &tenant, id, Attestation::by(&actor)).await {
                    Ok(handle) => handle
                        .close_idle(store, pipeline, &mut cx, now)
                        .await
                        .map(Some),
                    Err(e) => Err(e),
                }
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        match written {
            Ok(Some(_)) => {
                store.commit(cx).await?;
                closed += 1;
            }
            Ok(None) => {
                let _ = store.rollback(cx).await;
            }
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(e);
            }
        }
    }
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::hash;

    /// The hash binds the value to the tenant and the operator (0104 §1): the same
    /// string under two operators, or on two wikis, is two batches.
    #[test]
    fn the_hash_is_keyed_by_tenant_and_operator() {
        let a = hash("wiki", "local:1", "run-2026-11-08");
        assert_eq!(a.len(), 32, "{a}");
        assert_eq!(a, hash("wiki", "local:1", "run-2026-11-08"));
        assert_ne!(a, hash("wiki", "local:2", "run-2026-11-08"));
        assert_ne!(a, hash("other", "local:1", "run-2026-11-08"));
        assert_ne!(a, hash("wiki", "local:1", "run-2026-11-09"));
        assert!(
            a.chars()
                .all(|c| "ybndrfg8ejkmcpqxot1uwisza345h769".contains(c))
        );
    }
}
