//! The blob worker (12 §5.3; 0039 §9, §14): what destroys bytes in a running server.
//!
//! It drains `ops.blob_delete`, which an erasure fills when it leaves a hash with no
//! reference (`triplespace_files::destroy`), and hourly removes the stash entries that
//! have lapsed and, tenant by tenant, the objects nothing references that are older than
//! the tenant's `files.orphan_grace`, and the whole scope of each erased tenant.

use std::time::{Duration, Instant, SystemTime};

pub use triplespace_files::destroy::{Pass, Swept};

use crate::App;

/// How long the worker waits after a pass that found nothing.
const IDLE: Duration = Duration::from_secs(5);

/// How often the stash and orphan sweeps run.
const SWEEP_EVERY: Duration = Duration::from_hours(1);

/// `files.orphan_grace` where nothing sets it: the registry's 24 hours.
const ORPHAN_GRACE: Duration = Duration::from_hours(24);

/// One pass over `ops.blob_delete`: each queued hash that still has no reference loses its
/// bytes. Nothing is done where the instance has no blob store.
///
/// # Errors
///
/// The database's failure, as text.
pub async fn drain(app: &App) -> Result<Pass, String> {
    let Some(blobs) = app.blobs() else {
        return Ok(Pass::default());
    };
    let mut client = app.pool().get().await.map_err(|e| e.to_string())?;
    triplespace_files::destroy::pass(blobs, &mut client)
        .await
        .map_err(|e| e.to_string())
}

/// The sweeps, as at `now`: the stash entries that have lapsed, then each tenant's
/// objects that nothing references and that are older than its `files.orphan_grace`.
/// Returns what was done per tenant, the instance's own scope under the empty name.
///
/// # Errors
///
/// The store's or the database's failure, as text.
pub async fn sweep(app: &App, now: SystemTime) -> Result<Vec<(String, Swept)>, String> {
    let Some(blobs) = app.blobs() else {
        return Ok(Vec::new());
    };
    let mut client = app.pool().get().await.map_err(|e| e.to_string())?;
    triplespace_files::Files::new(blobs.clone())
        .sweep(&**client, now)
        .await
        .map_err(|e| e.to_string())?;
    let mut tenants: Vec<String> = scatter_log_postgres::registry::all(&**client)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|r| r.name == "pages")
        .map(|r| r.tenant.unwrap_or_default())
        .collect();
    tenants.sort();
    tenants.dedup();
    let mut out = Vec::with_capacity(tenants.len());
    for tenant in tenants {
        let slug = (!tenant.is_empty()).then_some(tenant.as_str());
        let (settings, _) = triplespace_accounts::settings::load(&**client, slug)
            .await
            .map_err(|e| e.to_string())?;
        let grace = settings
            .value("files.orphan_grace")
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .and_then(triplespace_accounts::settings::value::duration_seconds)
            .filter(|s| *s > 0.0)
            .map_or(ORPHAN_GRACE, Duration::from_secs_f64);
        let done = triplespace_files::destroy::sweep(blobs, &mut client, &tenant, grace, now)
            .await
            .map_err(|e| e.to_string())?;
        out.push((tenant, done));
    }
    // An erased tenant has no partitions left to list it by: its scope goes whole
    // (08 §6.6; 0039 A26).
    let erased = triplespace_projections::tenants::erased(&**client)
        .await
        .map_err(|e| e.to_string())?;
    for tenant in erased {
        let done = triplespace_files::destroy::erase_scope(blobs, &client, &tenant)
            .await
            .map_err(|e| e.to_string())?;
        if done.erased > 0 {
            out.push((tenant, done));
        }
    }
    Ok(out)
}

/// Runs until the process ends: drains the queue, going again at once while there is
/// work, and sweeps hourly. A failure is reported once, and once more when it clears.
pub async fn run_forever(app: App) {
    if app.blobs().is_none() {
        return;
    }
    let mut failing = false;
    let mut swept: Option<Instant> = None;
    loop {
        let worked = match turn(&app, &mut swept).await {
            Ok(worked) => {
                if failing {
                    eprintln!("blob worker: working again");
                    failing = false;
                }
                worked
            }
            Err(e) => {
                if !failing {
                    eprintln!("blob worker: {e}");
                    failing = true;
                }
                false
            }
        };
        if !worked {
            tokio::time::sleep(IDLE).await;
        }
    }
}

/// One turn of [`run_forever`]: whether it destroyed anything.
async fn turn(app: &App, swept: &mut Option<Instant>) -> Result<bool, String> {
    let pass = drain(app).await?;
    if swept.is_none_or(|at| at.elapsed() >= SWEEP_EVERY) {
        *swept = Some(Instant::now());
        for (tenant, done) in sweep(app, SystemTime::now()).await? {
            if done.orphans + done.stash > 0 || !done.strays.is_empty() {
                eprintln!(
                    "blob worker: {}: {} unreferenced object(s) and {} stash object(s) deleted; {} stray path(s) left",
                    if tenant.is_empty() {
                        "the instance"
                    } else {
                        &tenant
                    },
                    done.orphans,
                    done.stash,
                    done.strays.len()
                );
            }
        }
    }
    if pass.failed > 0 {
        return Err(format!(
            "{} queued object(s) could not be deleted and stay queued",
            pass.failed
        ));
    }
    Ok(pass.destroyed > 0)
}
