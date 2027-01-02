//! `view.file`, `view.file_version` and `view.blob` (step 2; 0039 §20; 03 §4.9) from the
//! `scatter:v0/upload` records of a tenant's `pages` partition (12 §1.3).
//!
//! Each upload record is one row of `view.file_version`; the page's newest is its row of
//! `view.file`; and `view.blob` counts, for each scope and hash, the versions whose content
//! part stands. An upload is a revision of its page, so the record also moves
//! `view.page`'s latest revision on.
//!
//! **The count is recomputed, never stepped** ([`recount`]): a hash's row is the count of
//! the version rows that name it, so applying a record twice leaves what applying it once
//! does. **Nothing here destroys bytes** (0039 §9; 0083 §6): a count that reaches zero is
//! a row with `refs = 0`, which the `ops` job reads.
//!
//! A version is *readable* when its content is not hidden (`visibility`'s content bit,
//! which the moderation projection sets from `record` ACLs, [`set_visibility`]) and its
//! page is not deleted ([`page_changed`]). `unreadable_since` is when a hash's last
//! readable version went, by the time of the record that took it, so that a rebuild
//! computes the same instant.
//!
//! An erasure made while the views stand brings a version's row to what a rebuild derives
//! ([`erased`]; 12 §5.2, §5.3): with its content part gone it names no bytes, so no route
//! serves them, and a hash whose count that brings to zero is queued in `ops.blob_delete`.
//!
//! The job that drains it is `triplespace_files::destroy` (0039 A25).
//!
//! Not built yet: stash entries are not
//! counted, the scope is always the tenant's (`files.separation = tenant`, 12 §2), and
//! metadata is not extracted.

use scatter_files::{PAYLOAD_UPLOAD, Upload};
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};

use crate::backend::PgCx;
use crate::common::{attested, comment, content, partition_info, time_of, to_jsonb};

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// The payload type of an upload record, a file version (12 §1.3).
pub const PAYLOAD: &str = PAYLOAD_UPLOAD;

/// The scope of the instance's own files, which no tenant's slug can name (12 §2).
pub const INSTANCE_SCOPE: &str = "_instance";

/// The blob-store scope a tenant's references count against under `tenant` separation:
/// its slug, and the instance's own scope for the instance's pages.
#[must_use]
pub fn scope_of(tenant: &str) -> &str {
    if tenant.is_empty() {
        INSTANCE_SCOPE
    } else {
        tenant
    }
}

/// `view.file`, `view.file_version` and `view.blob`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileProjection;

/// Recomputes a hash's row of `view.blob` from the versions that name it in the tenant,
/// as of `at`, the time of the record that changed them.
pub async fn recount<C: PgClient>(
    cx: &C,
    tenant: &str,
    sha256: &str,
    at: std::time::SystemTime,
) -> Result<u64, String> {
    cx.execute(
        "INSERT INTO view.blob AS b (scope, sha256, size, refs, readable_refs, unreadable_since)
         SELECT $2, $3, coalesce(max(v.size), 0), count(*)::int,
                (count(*) FILTER (WHERE v.visibility & 1 = 0 AND NOT coalesce(p.deleted, false)))::int,
                NULL
           FROM view.file_version v
           LEFT JOIN view.page p ON p.tenant = v.tenant AND p.page_id = v.page_id
          WHERE v.tenant = $1 AND v.sha256 = $3
         ON CONFLICT (scope, sha256) DO UPDATE SET
           refs = EXCLUDED.refs,
           readable_refs = EXCLUDED.readable_refs,
           size = CASE WHEN EXCLUDED.refs > 0 THEN EXCLUDED.size ELSE b.size END",
        &[&tenant, &scope_of(tenant), &sha256],
    )
    .await
    .map_err(|e| sql(&e))?;
    // A hash no version names has no row, which is what a rebuild derives for it once an
    // erasure has taken its last version's content (0039 A25).
    cx.execute(
        "DELETE FROM view.blob WHERE scope = $1 AND sha256 = $2 AND refs = 0",
        &[&scope_of(tenant), &sha256],
    )
    .await
    .map_err(|e| sql(&e))?;
    cx.execute(
        "UPDATE view.blob SET unreadable_since =
           CASE WHEN readable_refs > 0 THEN NULL ELSE coalesce(unreadable_since, $3) END
         WHERE scope = $1 AND sha256 = $2
           AND (readable_refs > 0) IS DISTINCT FROM (unreadable_since IS NULL)",
        &[&scope_of(tenant), &sha256, &at],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Sets a version's visibility bits, from a `record` ACL on its upload record, and
/// recounts its hash. A record that is no file version is left alone.
pub async fn set_visibility<C: PgClient>(
    cx: &C,
    tenant: &str,
    partition: i64,
    offset: i64,
    visibility: i16,
    at: std::time::SystemTime,
) -> Result<u64, String> {
    let row = cx
        .query_opt(
            "UPDATE view.file_version SET visibility = $4
              WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3
             RETURNING sha256",
            &[&tenant, &partition, &offset, &visibility],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(row) = row else {
        return Ok(0);
    };
    if let Some(sha256) = row.get::<_, Option<String>>(0) {
        recount(cx, tenant, &sha256, at).await?;
    }
    Ok(1)
}

/// Recounts every hash a page's versions name: what a deletion or undeletion of the page
/// changes, since a deleted page's versions are unreadable and still count (12 §5.3).
pub async fn page_changed<C: PgClient>(
    cx: &C,
    tenant: &str,
    page_id: i64,
    at: std::time::SystemTime,
) -> Result<(), String> {
    let rows = cx
        .query(
            "SELECT DISTINCT sha256 FROM view.file_version
              WHERE tenant = $1 AND page_id = $2 AND sha256 IS NOT NULL",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?;
    for row in rows {
        recount(cx, tenant, &row.get::<_, String>(0), at).await?;
    }
    Ok(())
}

/// Writes a version's row; whether it is new.
async fn write_version(
    cx: &PgCx,
    tenant: &str,
    page_id: i64,
    (partition, offset): (i64, i64),
    revid: Option<i64>,
    (at, actor, comment): (std::time::SystemTime, Option<&str>, Option<&str>),
    u: Option<&Upload>,
) -> Result<bool, String> {
    let int = |n: Option<u32>| n.and_then(|n| i32::try_from(n).ok());
    let big = |n: Option<u64>| n.and_then(|n| i64::try_from(n).ok());
    cx.query_one(
        "INSERT INTO view.file_version
               (tenant, page_id, partition, \"offset\", revid, action, sha256, sha1, size, mime,
                media_type, width, height, pages, duration, time, actor_key, comment)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                     $16, $17, $18)
             ON CONFLICT (partition, \"offset\") DO UPDATE SET
               tenant = EXCLUDED.tenant, page_id = EXCLUDED.page_id, revid = EXCLUDED.revid,
               action = EXCLUDED.action, sha256 = EXCLUDED.sha256, sha1 = EXCLUDED.sha1,
               size = EXCLUDED.size, mime = EXCLUDED.mime, media_type = EXCLUDED.media_type,
               width = EXCLUDED.width, height = EXCLUDED.height, pages = EXCLUDED.pages,
               duration = EXCLUDED.duration, time = EXCLUDED.time,
               actor_key = EXCLUDED.actor_key, comment = EXCLUDED.comment
             RETURNING (xmax = 0)",
        &[
            &tenant,
            &page_id,
            &partition,
            &offset,
            &revid,
            &u.map(|u| u.action.name()),
            &u.map(|u| u.sha256.as_str()),
            &u.map(|u| u.sha1.as_str()),
            &u.and_then(|u| i64::try_from(u.size).ok()),
            &u.map(|u| u.mime.as_str()),
            &u.and_then(|u| {
                serde_json::to_value(u.media_type)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
            }),
            &u.and_then(|u| int(u.width)),
            &u.and_then(|u| int(u.height)),
            &u.and_then(|u| int(u.pages)),
            &u.and_then(|u| big(u.duration)),
            &at,
            &actor,
            &comment,
        ],
    )
    .await
    .map(|r| r.get(0))
    .map_err(|e| sql(&e))
}

async fn apply_record(cx: &PgCx, record: &Record) -> Result<Applied, String> {
    let h = record.header();
    let info = partition_info(cx, h.partition).await?;
    let tenant = info.tenant.as_str();
    let page_id = h
        .page_id
        .and_then(|p| i64::try_from(p).ok())
        .ok_or("an upload record carries its page ID")?;
    let partition = scatter_log_postgres::ids::partition_to_db(h.partition);
    let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
    let revid = h.revid.and_then(|r| i64::try_from(r).ok());
    let at = time_of(h.appended_at);
    // An erased content part leaves a version with no bytes: its row stays, naming none.
    let upload = match content(record)? {
        Some(v) => Some(Upload::from_json(to_jsonb(&v))?),
        None => None,
    };
    // The hash the row named before, where the record was applied already.
    let before: Option<String> = cx
        .query_opt(
            "SELECT sha256 FROM view.file_version WHERE partition = $1 AND \"offset\" = $2",
            &[&partition, &offset],
        )
        .await
        .map_err(|e| sql(&e))?
        .and_then(|r| r.get(0));
    let (who, said) = (attested(record), comment(record));
    let inserted = write_version(
        cx,
        tenant,
        page_id,
        (partition, offset),
        revid,
        (at, who.actor.as_deref(), said.as_deref()),
        upload.as_ref(),
    )
    .await?;

    // The current version is the page's newest upload record (12 §1.3).
    cx.execute(
        "INSERT INTO view.file
           (tenant, page_id, current_partition, current_offset, sha256, mime, media_type, size, width, height)
         SELECT tenant, page_id, partition, \"offset\", sha256, mime, media_type, size, width, height
           FROM view.file_version
          WHERE tenant = $1 AND page_id = $2
          ORDER BY \"offset\" DESC LIMIT 1
         ON CONFLICT (tenant, page_id) DO UPDATE SET
           current_partition = EXCLUDED.current_partition, current_offset = EXCLUDED.current_offset,
           sha256 = EXCLUDED.sha256, mime = EXCLUDED.mime, media_type = EXCLUDED.media_type,
           size = EXCLUDED.size, width = EXCLUDED.width, height = EXCLUDED.height",
        &[&tenant, &page_id],
    )
    .await
    .map_err(|e| sql(&e))?;

    // An upload is the page's revision: no null text revision is written beside it.
    crate::pages::advance(
        cx,
        tenant,
        page_id,
        (offset, revid, at),
        i32::from(inserted),
    )
    .await?;

    let now = upload.map(|u| u.sha256);
    for sha256 in [&before, &now].into_iter().flatten() {
        recount(cx, tenant, sha256, at).await?;
    }
    Ok(Applied::rows(1))
}

/// Brings an upload record's version row to what a rebuild derives from it, once an
/// erasure has taken some of its parts while the views stand (12 §5.2, §5.3; 0039 A23):
/// with its content part gone the row names no hash, so neither the media route nor
/// `prop=imageinfo` finds the bytes, and the page's current version, if it was this one,
/// names none either; with its attestation or comment gone the row loses its uploader or
/// comment. Where the erasure took the last reference to a hash, the hash is queued in
/// `ops.blob_delete`, keyed by the object so that a repeat is a no-op, for the job that
/// re-checks the count and destroys the bytes. The caller purges the version's tags, the
/// hash's among them, from what the row named before this (`crate::purges`). A rebuild
/// queues nothing, since destroying bytes is never a projection step (0083 §6).
///
/// # Errors
///
/// The database's, or a record that does not decode.
pub async fn erased(cx: &PgCx, record: &Record) -> Result<(), String> {
    let h = record.header();
    let partition = scatter_log_postgres::ids::partition_to_db(h.partition);
    let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
    let before: Option<String> = cx
        .query_opt(
            "SELECT sha256 FROM view.file_version WHERE partition = $1 AND \"offset\" = $2",
            &[&partition, &offset],
        )
        .await
        .map_err(|e| sql(&e))?
        .and_then(|r| r.get(0));
    apply_record(cx, record).await?;
    let Some(sha256) = before else {
        return Ok(());
    };
    if content(record)?.is_some() {
        return Ok(());
    }
    let info = partition_info(cx, h.partition).await?;
    let scope = scope_of(info.tenant.as_str()).to_owned();
    queue_destruction(cx, &scope, &sha256, "erase").await?;
    Ok(())
}

/// The hash an upload record names, where its content part stands: the bytes it
/// references (12 §5.3). `None` for a record of another type and for a version whose
/// content an erasure took, which references nothing.
///
/// # Errors
///
/// A content part that does not decode as an upload.
pub fn names(record: &Record) -> Result<Option<String>, String> {
    if record.header().payload_type != PAYLOAD {
        return Ok(None);
    }
    match content(record)? {
        Some(v) => Ok(Some(Upload::from_json(to_jsonb(&v))?.sha256)),
        None => Ok(None),
    }
}

/// Whether a page holds a file version whose bytes are still named: erasing the page
/// then takes bytes, which only some reason classes may (12 §5.2).
///
/// # Errors
///
/// The database's.
pub async fn holds_bytes<C: PgClient>(cx: &C, tenant: &str, page_id: u64) -> Result<bool, String> {
    let page = i64::try_from(page_id).map_err(|e| e.to_string())?;
    cx.query_opt(
        "SELECT 1 FROM view.file_version
          WHERE tenant = $1 AND page_id = $2 AND sha256 IS NOT NULL LIMIT 1",
        &[&tenant, &page],
    )
    .await
    .map(|r| r.is_some())
    .map_err(|e| sql(&e))
}

/// The name the queue report gives `ops.blob_delete` ([`delete_lag`]).
pub const DELETE_QUEUE: &str = "blob-delete";

/// What waits in `ops.blob_delete`, scope by scope, in the form the queue report gives a
/// consumer's lag (03 §6.1, §9.9; 0126 A39): the objects waiting to be destroyed, those of
/// them the store has refused `max_attempts` times or more, and how long the oldest of
/// the others has waited. A refused object is tried again for as long as its row stands,
/// so `failed` counts what an operator is owed a look at and not what has been given up.
/// The instance's scope is the empty tenant.
///
/// A row has no ceiling and can have none: it is the erasure's own work not yet done,
/// the object it names is in the store for as long as the row stands, and dropping the
/// row would forget the deletion. What the queue owes is that a deletion the store keeps
/// refusing is seen.
///
/// # Errors
///
/// The database's.
pub async fn delete_lag<C: PgClient>(
    cx: &C,
    max_attempts: u32,
) -> Result<Vec<scatter_projection::QueueLag>, String> {
    let max = i32::try_from(max_attempts).unwrap_or(i32::MAX);
    let rows = cx
        .query(
            "SELECT scope,
                    count(*) FILTER (WHERE attempts < $1),
                    count(*) FILTER (WHERE attempts >= $1),
                    coalesce(extract(epoch FROM now() - min(queued) FILTER (WHERE attempts < $1)), 0)::bigint
               FROM ops.blob_delete GROUP BY scope ORDER BY scope",
            &[&max],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let scope: String = r.get(0);
            scatter_projection::QueueLag {
                consumer: DELETE_QUEUE.to_string(),
                tenant: if scope == INSTANCE_SCOPE {
                    String::new()
                } else {
                    scope
                },
                waiting: u64::try_from(r.get::<_, i64>(1)).unwrap_or(0),
                stalled: 0,
                failed: u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
                oldest_seconds: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
            }
        })
        .collect())
}

/// Takes the lock on a hash until the caller's transaction ends (12 §5.3): the job that
/// destroys a hash's bytes holds it while it checks the count and deletes, and an upload
/// holds it from before its record is appended until the record commits, so that the job
/// never deletes bytes a record is about to name.
///
/// # Errors
///
/// The database's.
pub async fn lock<C: PgClient>(cx: &C, scope: &str, sha256: &str) -> Result<(), String> {
    cx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&format!("blob:{scope}:{sha256}")],
    )
    .await
    .map(|_| ())
    .map_err(|e| sql(&e))
}

/// How many versions reference a hash now: what the job that destroys bytes asks, under
/// [`lock`], before it deletes anything.
///
/// # Errors
///
/// The database's.
pub async fn references<C: PgClient>(cx: &C, scope: &str, sha256: &str) -> Result<i64, String> {
    cx.query_opt(
        "SELECT refs::bigint FROM view.blob WHERE scope = $1 AND sha256 = $2",
        &[&scope, &sha256],
    )
    .await
    .map(|r| r.map_or(0, |r| r.get(0)))
    .map_err(|e| sql(&e))
}

/// Whether the file views hold every upload record of `tenant` ("" for the instance's
/// own pages): the `file` projection has read the tenant's `pages` partition to its end.
/// While it has not, as during a rebuild, a hash with no row is not a hash with no
/// reference, and nothing may be destroyed on the strength of it (12 §5.3).
///
/// # Errors
///
/// The database's.
pub async fn caught_up<C: PgClient>(cx: &C, tenant: &str) -> Result<bool, String> {
    let partitions = scatter_log_postgres::registry::all(cx)
        .await
        .map_err(|e| sql(&e))?;
    for r in partitions {
        if r.name != "pages" || r.tenant.as_deref().unwrap_or("") != tenant {
            continue;
        }
        let p = scatter_log_postgres::ids::partition_to_db(r.partition);
        let applied: i64 = cx
            .query_opt(
                "SELECT applied_offset FROM ops.projection_state
                  WHERE projection = 'file' AND partition = $1",
                &[&p],
            )
            .await
            .map_err(|e| sql(&e))?
            .map_or(0, |row| row.get(0));
        if i64::try_from(r.next_offset).unwrap_or(i64::MAX) > applied {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Forgets the blob scope of a tenant being erased (08 §6.6; 0039 A26): its rows of
/// `view.blob` and `ops.blob_delete`, which are keyed by scope and have no `tenant`
/// column, so the deletion of every row the tenant has misses them. The bytes are the
/// blob worker's to delete, with the whole scope, once nothing names it
/// ([`scope_in_use`]).
///
/// # Errors
///
/// The database's.
pub async fn forget_scope<C: PgClient>(cx: &C, tenant: &str) -> Result<u64, String> {
    let scope = scope_of(tenant);
    let mut n = 0;
    for statement in [
        "DELETE FROM view.blob WHERE scope = $1",
        "DELETE FROM ops.blob_delete WHERE scope = $1",
    ] {
        n += cx
            .execute(statement, &[&scope])
            .await
            .map_err(|e| sql(&e))?;
    }
    Ok(n)
}

/// Whether anything still names `tenant`'s blob scope: a count in `view.blob`, a file
/// version or a stash entry. An erased tenant's scope is deleted whole only where
/// nothing does (0039 A26).
///
/// # Errors
///
/// The database's.
pub async fn scope_in_use<C: PgClient>(cx: &C, tenant: &str) -> Result<bool, String> {
    cx.query_one(
        "SELECT EXISTS (SELECT 1 FROM view.blob WHERE scope = $2)
             OR EXISTS (SELECT 1 FROM view.file_version WHERE tenant = $1)
             OR EXISTS (SELECT 1 FROM ops.upload_stash WHERE tenant = $1)",
        &[&tenant, &scope_of(tenant)],
    )
    .await
    .map(|r| r.get(0))
    .map_err(|e| sql(&e))
}

/// What stands for the hash in the row of `ops.blob_delete` that queues a whole scope, an
/// erased tenant's (12 §5.3; 0039 A29): no hash is empty.
pub const WHOLE_SCOPE: &str = "";

/// Takes the lock on `tenant`'s whole scope until the caller's transaction ends: what
/// deletes an erased tenant's scope holds it, and so does what gives the slug to a new
/// tenant, so that the new tenant's files are never deleted as the old one's.
///
/// # Errors
///
/// The database's.
pub async fn lock_scope<C: PgClient>(cx: &C, tenant: &str) -> Result<(), String> {
    lock(cx, scope_of(tenant), WHOLE_SCOPE).await
}

/// Whether `tenant` may have left anything in the blob store: a file, a stashed upload, an
/// object still queued for deletion or an export job's file (or that of a job whose record
/// an erasure took), or views that cannot say, since they are behind or a rebuild has them.
/// Asked before its rows are deleted. What an upload stored and no record ever named is not
/// counted: the orphan sweep removes it from a new tenant's scope as from any
/// ([`scope_of`]).
///
/// # Errors
///
/// The database's.
pub async fn may_have_stored<C: PgClient>(cx: &C, tenant: &str) -> Result<bool, String> {
    if scope_in_use(cx, tenant).await? || !caught_up(cx, tenant).await? {
        return Ok(true);
    }
    cx.query_one(
        "SELECT EXISTS (SELECT 1 FROM ops.blob_delete WHERE scope = $2)
             OR EXISTS (SELECT 1 FROM view.job WHERE tenant = $1 AND source IN ('export', ''))
             OR EXISTS (SELECT 1 FROM ops.job_queue WHERE tenant = $1 AND kind = 'export')
             OR EXISTS (SELECT 1 FROM ops.rebuild)",
        &[&tenant, &scope_of(tenant)],
    )
    .await
    .map(|r| r.get(0))
    .map_err(|e| sql(&e))
}

/// Queues the whole scope of an erased tenant for the blob worker (12 §5.3; 0039 A29). Until
/// the worker has found it empty and taken the row away, no new tenant is given the slug
/// ([`scope_waits`]): its scope would be the same.
///
/// # Errors
///
/// The database's.
pub async fn queue_scope<C: PgClient>(cx: &C, tenant: &str) -> Result<(), String> {
    cx.execute(
        "INSERT INTO ops.blob_delete (scope, sha256, reason) VALUES ($1, $2, 'tenant')
         ON CONFLICT (scope, sha256) DO NOTHING",
        &[&scope_of(tenant), &WHOLE_SCOPE],
    )
    .await
    .map(|_| ())
    .map_err(|e| sql(&e))
}

/// Whether the files of an erased tenant that had the slug are still to be deleted.
///
/// # Errors
///
/// The database's.
pub async fn scope_waits<C: PgClient>(cx: &C, tenant: &str) -> Result<bool, String> {
    cx.query_one(
        "SELECT EXISTS (SELECT 1 FROM ops.blob_delete WHERE scope = $1 AND sha256 = $2)",
        &[&scope_of(tenant), &WHOLE_SCOPE],
    )
    .await
    .map(|r| r.get(0))
    .map_err(|e| sql(&e))
}

/// Queues a hash for the job that destroys its bytes, where no version references it:
/// `true` where it is queued, by this call or an earlier one. The job checks the count
/// again before it deletes anything (12 §5.3).
///
/// # Errors
///
/// The database's.
pub async fn queue_destruction<C: PgClient>(
    cx: &C,
    scope: &str,
    sha256: &str,
    reason: &str,
) -> Result<bool, String> {
    let queued = cx
        .execute(
            "INSERT INTO ops.blob_delete (scope, sha256, reason)
             SELECT $1, $2, $3
              WHERE NOT EXISTS (SELECT 1 FROM view.blob WHERE scope = $1 AND sha256 = $2 AND refs > 0)
             ON CONFLICT (scope, sha256) DO NOTHING",
            &[&scope, &sha256, &reason],
        )
        .await
        .map_err(|e| sql(&e))?;
    if queued == 1 {
        return Ok(true);
    }
    cx.query_opt(
        "SELECT 1 FROM ops.blob_delete WHERE scope = $1 AND sha256 = $2",
        &[&scope, &sha256],
    )
    .await
    .map(|r| r.is_some())
    .map_err(|e| sql(&e))
}

impl<B: Backend<Cx = PgCx>> Projection<B> for FileProjection {
    fn name(&self) -> &'static str {
        "file"
    }

    fn step(&self) -> Step {
        Step::Sources
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == PAYLOAD_UPLOAD
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move { apply_record(cx, record).await })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            let p = scatter_log_postgres::ids::partition_to_db(partition);
            let tenant = info.tenant.as_str();
            // The hashes the partition's versions named: their counts are recomputed from
            // what is left, which is nothing unless another partition names them.
            cx.execute(
                "DELETE FROM view.file f USING view.file_version v
                  WHERE v.partition = $1 AND f.tenant = v.tenant AND f.page_id = v.page_id",
                &[&p],
            )
            .await
            .map_err(|e| sql(&e))?;
            cx.execute(
                "WITH gone AS (DELETE FROM view.file_version WHERE partition = $1 RETURNING sha256)
                 DELETE FROM view.blob b USING gone
                  WHERE b.scope = $2 AND b.sha256 = gone.sha256
                    AND NOT EXISTS (SELECT 1 FROM view.file_version v
                                     WHERE v.tenant = $3 AND v.sha256 = b.sha256 AND v.partition <> $1)",
                &[&p, &scope_of(tenant), &tenant],
            )
            .await
            .map(|_| ())
            .map_err(|e| sql(&e))
        })
    }
}

/// Whether the log has lost records of `tenant`'s `pages` partition ("" for the instance's
/// own pages): one may be an upload's, and a hash that no row names is then not one that
/// nothing references (01 §8.3; 0006 A86). It counts the partition, so it is asked only where
/// something would be destroyed.
///
/// # Errors
///
/// The database's.
pub async fn uploads_lost<C: PgClient>(cx: &C, tenant: &str) -> Result<bool, String> {
    let tenant = (!tenant.is_empty()).then_some(tenant);
    let pages = scatter_log_postgres::registry::find(cx, tenant, "pages")
        .await
        .map_err(|e| sql(&e))?;
    let Some(pages) = pages else {
        return Ok(false);
    };
    scatter_log_postgres::reads::lost_since(cx, pages.partition, 0)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0039 §4: a scope name beginning with `_` is the instance's own.
    #[test]
    fn a_tenants_scope_is_its_slug() {
        assert_eq!(scope_of("librarybase"), "librarybase");
        assert_eq!(scope_of(""), INSTANCE_SCOPE);
    }
}
