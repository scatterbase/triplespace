//! The export epoch (03 §9.9; 0126 A20, A25): what makes an erasure take a tenant's kept
//! export files with it. An export job writes a file its submitter fetches later
//! (`export.keep_days`), which no re-derivation reaches. Each erasure moves its tenant's
//! epoch in its own unit of work; a job reads the epoch before it reads anything else and
//! its finish record keeps it; and the file is served only while the two are equal. A file
//! written from what stood before an erasure is therefore refused from the moment the
//! erasure commits, whether the job finished before it or was still reading, and its
//! bytes are deleted when it is next asked for or swept.

use scatter_log_postgres::PgClient;

/// Moves the export epoch of `tenant`, for an erasure in its unit of work. The empty
/// tenant is every tenant's: a takedown in a mirror's partition, whose content any
/// tenant's export may hold, or a restore.
///
/// # Errors
///
/// The database's.
pub async fn void<C: PgClient>(client: &C, tenant: &str) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO ops.export_epoch (tenant, epoch) VALUES ($1, 1)
             ON CONFLICT (tenant) DO UPDATE SET epoch = ops.export_epoch.epoch + 1",
            &[&tenant],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    Ok(())
}

/// The export epoch of `tenant`: its own and every tenant's, added, so that either moving
/// moves it. 0 where no erasure has moved one.
///
/// # Errors
///
/// The database's.
pub async fn current<C: PgClient>(client: &C, tenant: &str) -> Result<u64, String> {
    let row = client
        .query_one(
            "SELECT coalesce(sum(epoch), 0)::bigint FROM ops.export_epoch
              WHERE tenant = $1 OR tenant = ''",
            &[&tenant],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    Ok(u64::try_from(row.get::<_, i64>(0)).unwrap_or(0))
}

/// Every tenant's export epoch, added: what the blob worker watches, since the epochs
/// only grow.
///
/// # Errors
///
/// The database's.
pub async fn sum<C: PgClient>(client: &C) -> Result<i64, String> {
    let row = client
        .query_one(
            "SELECT coalesce(sum(epoch), 0)::bigint FROM ops.export_epoch",
            &[],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    Ok(row.get(0))
}
