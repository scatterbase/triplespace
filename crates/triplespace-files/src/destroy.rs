//! Destroying bytes (12 §5.3; 0039 §9, A19): the job that drains `ops.blob_delete`.
//!
//! An erasure that leaves a hash with no reference queues it (`triplespace_projections::
//! files::erased`). For each queued hash the job takes the hash's lock, **checks the count
//! again**, and only then deletes the object and its thumbnails. It leaves a hash queued
//! while the file views are behind their partition, when the count is no evidence.
//! A hash that has gained a reference since is taken off the queue with its bytes kept.
//! The queue is keyed by scope and hash and a delete of a missing object succeeds, so a
//! repeat is a no-op and a store outage delays a deletion without forgetting it.
//!
//! An upload takes the same lock before its record is appended ([`hold`]), so the job
//! never deletes bytes that a record about to commit names.
//!
//! [`sweep`] is the orphan sweep (0039 §3, §14): the objects of a tenant's scope that no
//! version references and no stash entry names, once they are older than
//! `files.orphan_grace`, which is what an upload that stored its bytes and never wrote its
//! record leaves. It deletes nothing while the file views are behind their partition, as
//! they are during a rebuild, since a missing count is then no evidence of anything.

use std::time::{Duration, SystemTime};

use futures::TryStreamExt as _;
use scatter_blob::{BlobStore, Key, Prefix, Scope, Sha256};
use scatter_log_postgres::PgClient;
use triplespace_projections::files as views;

use crate::UploadError;

/// The most hashes one pass takes.
const BATCH: i64 = 100;

fn db<E: std::fmt::Display>(e: E) -> UploadError {
    UploadError::Db(e.to_string())
}

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pass {
    /// Hashes whose bytes were deleted.
    pub destroyed: usize,
    /// Hashes taken off the queue with their bytes kept, since something references them.
    pub kept: usize,
    /// Hashes left queued because the store or the database failed.
    pub failed: usize,
    /// Hashes left queued because the file views are behind their partition: the count
    /// is then no evidence, and the hash is tried again.
    pub deferred: usize,
}

/// What became of one queued hash.
enum Outcome {
    Destroyed,
    Kept,
    Deferred,
}

/// Holds a hash for an upload about to append a record that names it: takes the hash's
/// lock for the caller's transaction and confirms the bytes are at their address, which
/// the job may have deleted between the upload's copy and this lock.
///
/// # Errors
///
/// [`UploadError::Gone`] where the bytes are not there; the store's or database's failure.
pub async fn hold<C: PgClient>(
    blobs: &BlobStore,
    cx: &C,
    tenant: &str,
    sha256: &str,
) -> Result<(), UploadError> {
    let scope = views::scope_of(tenant);
    views::lock(cx, scope, sha256).await.map_err(db)?;
    let key = Key::sha256(
        Scope::parse(scope).map_err(db)?,
        Sha256::parse_hex(sha256).map_err(db)?,
    );
    if blobs.exists(&key).await? {
        Ok(())
    } else {
        Err(UploadError::Gone)
    }
}

/// One pass over the queue, oldest first.
///
/// # Errors
///
/// The database's failure to read the queue; a failure on one hash is counted and the
/// hash stays queued.
pub async fn pass(
    blobs: &BlobStore,
    client: &mut tokio_postgres::Client,
) -> Result<Pass, UploadError> {
    let queued = client
        .query(
            "SELECT scope, sha256 FROM ops.blob_delete ORDER BY attempts, queued LIMIT $1",
            &[&BATCH],
        )
        .await?;
    let mut out = Pass::default();
    for row in queued {
        let (scope, sha256): (String, String) = (row.get(0), row.get(1));
        match one(blobs, client, &scope, &sha256).await {
            Ok(Outcome::Destroyed) => out.destroyed += 1,
            Ok(Outcome::Kept) => out.kept += 1,
            Ok(Outcome::Deferred) => out.deferred += 1,
            Err(_) => {
                out.failed += 1;
                client
                    .execute(
                        "UPDATE ops.blob_delete SET attempts = attempts + 1
                          WHERE scope = $1 AND sha256 = $2",
                        &[&scope, &sha256],
                    )
                    .await?;
            }
        }
    }
    Ok(out)
}

/// One hash, in one transaction.
async fn one(
    blobs: &BlobStore,
    client: &mut tokio_postgres::Client,
    scope: &str,
    sha256: &str,
) -> Result<Outcome, UploadError> {
    let tx = client.transaction().await?;
    views::lock(&tx, scope, sha256).await.map_err(db)?;
    // A record that committed while the lock was awaited may not be counted yet.
    let tenant = if scope == views::INSTANCE_SCOPE {
        ""
    } else {
        scope
    };
    if !views::caught_up(&tx, tenant).await.map_err(db)? {
        return Ok(Outcome::Deferred);
    }
    let referenced = views::references(&tx, scope, sha256).await.map_err(db)? > 0;
    if !referenced {
        let at = Scope::parse(scope).map_err(db)?;
        let hash = Sha256::parse_hex(sha256).map_err(db)?;
        blobs.delete_prefix(&Prefix::thumbs(&at, hash)).await?;
        blobs.delete(&Key::sha256(at, hash)).await?;
    }
    tx.execute(
        "DELETE FROM ops.blob_delete WHERE scope = $1 AND sha256 = $2",
        &[&scope, &sha256],
    )
    .await?;
    tx.commit().await?;
    Ok(if referenced {
        Outcome::Kept
    } else {
        Outcome::Destroyed
    })
}

/// What an orphan sweep of one scope did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Swept {
    /// Objects at a content address that nothing referenced, deleted.
    pub orphans: usize,
    /// Stash objects with no stash entry, deleted.
    pub stash: usize,
    /// Paths the layout does not describe: reported, never deleted.
    pub strays: Vec<String>,
    /// The sweep did nothing, because the file views are behind their partition.
    pub behind: bool,
    /// Objects deleted with the whole scope of an erased tenant ([`erase_scope`]).
    pub erased: u64,
}

/// Deletes the whole blob scope of an erased tenant (08 §6.6; 12 §5.3; 0039 A26): every
/// object under it, its thumbnails, stash objects and job outputs included, since no
/// record of the tenant is left to name any of them. Nothing is deleted unless the
/// tenant is still erased and nothing names its scope ([`views::scope_in_use`]), which a
/// tenant given the slug again would.
///
/// # Errors
///
/// The store's or the database's failure.
pub async fn erase_scope(
    blobs: &BlobStore,
    client: &tokio_postgres::Client,
    tenant: &str,
) -> Result<Swept, UploadError> {
    let mut out = Swept::default();
    if tenant.is_empty() {
        return Ok(out);
    }
    let erased = triplespace_projections::tenants::tenant(client, tenant)
        .await?
        .is_some_and(|t| t.status == "erased");
    if !erased || views::scope_in_use(client, tenant).await.map_err(db)? {
        return Ok(out);
    }
    let scope = Scope::parse(views::scope_of(tenant)).map_err(db)?;
    out.erased = blobs.delete_prefix(&Prefix::scope(&scope)).await?;
    Ok(out)
}

/// The orphan sweep of `tenant`'s scope ("" for the instance's own): each object older
/// than `grace` at a content address that no version references, checked again under the
/// hash's lock, and each stash object that old with no stash entry, is deleted. A job's
/// output is left alone (0039 A16), and so is a path the layout does not describe.
///
/// # Errors
///
/// The store's or the database's failure.
pub async fn sweep(
    blobs: &BlobStore,
    client: &mut tokio_postgres::Client,
    tenant: &str,
    grace: Duration,
    now: SystemTime,
) -> Result<Swept, UploadError> {
    let mut out = Swept::default();
    if !views::caught_up(client, tenant).await.map_err(db)? {
        out.behind = true;
        return Ok(out);
    }
    let name = views::scope_of(tenant);
    let scope = Scope::parse(name).map_err(db)?;
    let old = |modified: SystemTime| now.duration_since(modified).is_ok_and(|age| age >= grace);
    let entries: Vec<_> = blobs.list(&Prefix::scope(&scope)).try_collect().await?;
    for entry in entries {
        match &entry.key {
            None => out.strays.push(entry.location),
            Some(Key::Sha256 { hash, .. }) if old(entry.meta.last_modified) => {
                let sha256 = hash.hex();
                let tx = client.transaction().await?;
                views::lock(&tx, name, &sha256).await.map_err(db)?;
                // Under the lock: still no reference, and the views still whole.
                let orphan = views::references(&tx, name, &sha256).await.map_err(db)? == 0
                    && views::caught_up(&tx, tenant).await.map_err(db)?;
                if orphan {
                    blobs.delete_prefix(&Prefix::thumbs(&scope, *hash)).await?;
                    blobs.delete(&Key::sha256(scope.clone(), *hash)).await?;
                    tx.execute(
                        "DELETE FROM ops.blob_delete WHERE scope = $1 AND sha256 = $2",
                        &[&name, &sha256],
                    )
                    .await?;
                    out.orphans += 1;
                }
                tx.commit().await?;
            }
            Some(key @ Key::Stash { key: stash, .. }) if old(entry.meta.last_modified) => {
                let held = client
                    .query_opt(
                        "SELECT 1 FROM ops.upload_stash WHERE key = $1 AND tenant = $2",
                        &[stash, &tenant],
                    )
                    .await?
                    .is_some();
                if !held {
                    blobs.delete(key).await?;
                    out.stash += 1;
                }
            }
            Some(_) => {}
        }
    }
    Ok(out)
}
