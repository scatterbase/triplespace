//! The upload pipeline and stash (0039 §5; 12 §3.1–3.2; 03 §8): bytes into the blob store,
//! the checks and warnings, and the content part of the upload record.
//!
//! An upload goes through four calls on [`Files`]:
//!
//! 1. [`Files::receive`] streams the bytes into the store's `stash/` while they are hashed
//!    and the size limit is enforced, runs checks 1 to 3 on them (`scatter-files`), and
//!    writes the entry's row in `ops.upload_stash`. A file that fails a check leaves
//!    nothing behind.
//! 2. [`warnings`] says what should stop the upload until the uploader confirms.
//! 3. [`Files::publish`] copies the bytes to their content address unless an object is
//!    already there, and answers with the [`Upload`] content part of the record.
//! 4. The caller appends the record, with the page's `create` on a first upload, in its own
//!    unit of work, as it appends a page edit, and then calls [`finish`].
//!
//! **Bytes first, then the record** (03 §8): a crash between steps 3 and 4 leaves an
//! object no record names, which the orphan sweep removes, and never a record naming bytes
//! that were not stored. Step 3 may be repeated: committing bytes that are already at
//! their address succeeds.
//!
//! The appending is the caller's because it is the caller that holds the write path, the
//! permission checks, the batch and the edit-conflict answer; this crate names no route.
//!
//! Not built yet: chunked uploads, the `exists-normalized` warning, checks 4 and 5 (the
//! block list and the edit filters), upload by URL, the media routes, thumbnails,
//! reclamation and the file repositories (0039 §6–11, §14). A stash entry is not counted
//! in `view.blob`: its bytes are under `stash/`, not at a content address.
//!
//! [`destroy`] is what deletes bytes (12 §5.3): the job that drains `ops.blob_delete`,
//! which an erasure fills, and the sweeps that clear lapsed stash entries and objects
//! nothing references.

#![forbid(unsafe_code)]

pub mod destroy;
pub mod serve;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures::Stream;
use scatter_blob::{BlobError, BlobStore, Digest, Key, Scope, Sha1, Sha256, Staged};
use scatter_files::{
    Action, FileName, FileTypes, HEAD_LEN, Inspection, Refusal, RevertTo, Upload, inspect,
};
use scatter_log_postgres::PgClient;
use triplespace_projections::queries::files as q;

/// The limits an upload is held to: the tenant's `site` settings, resolved by the caller.
#[derive(Debug, Clone)]
pub struct Limits<'a> {
    /// `files.max_size`, in bytes.
    pub max_size: u64,
    /// `files.stash_ttl`.
    pub stash_ttl: Duration,
    /// The names of the file types the tenant allows: `files.types` as the tenant narrowed
    /// it, with `json` where the tenant is a credential registry (0039 A18).
    pub allowed: &'a [&'a str],
}

/// Why an upload stops, with MediaWiki's error code where it has one.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// A check refused the file.
    #[error("{0}")]
    Refused(#[from] Refusal),
    /// The file has no bytes.
    #[error("the file is empty")]
    Empty,
    /// No stash entry of this actor's has the key, or it has expired.
    #[error("no stashed upload has the key `{0}`")]
    NoSuchEntry(String),
    /// The blob store failed.
    #[error(transparent)]
    Blob(BlobError),
    /// The database failed.
    #[error("{0}")]
    Db(String),
    /// The bytes an upload was about to name were destroyed meanwhile, their last
    /// reference having been erased (12 §5.3): the upload is sent again.
    #[error("the file's bytes were destroyed while it was being published; upload it again")]
    Gone,
}

impl UploadError {
    /// The error code: MediaWiki's, or `ts-` for a failure of the instance's own.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            UploadError::Refused(r) => r.code(),
            UploadError::Empty => "empty-file",
            UploadError::NoSuchEntry(_) => "stashfailed",
            UploadError::Blob(_) | UploadError::Db(_) => "ts-upload-storage",
            UploadError::Gone => "ts-upload-raced",
        }
    }
}

impl From<BlobError> for UploadError {
    fn from(e: BlobError) -> Self {
        match e {
            BlobError::TooLarge { limit, .. } => UploadError::Refused(Refusal::TooLarge(limit)),
            e => UploadError::Blob(e),
        }
    }
}

impl From<tokio_postgres::Error> for UploadError {
    fn from(e: tokio_postgres::Error) -> Self {
        UploadError::Db(e.to_string())
    }
}

/// An upload that has no record yet: one row of `ops.upload_stash` and its bytes under
/// `stash/` (12 §3.1). It belongs to one actor and is readable by no one else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stashed {
    /// The stash key: MediaWiki's `filekey`.
    pub key: String,
    /// The tenant.
    pub tenant: String,
    /// The uploader's actor key.
    pub actor_key: String,
    /// The SHA-256 of the bytes, in hexadecimal.
    pub sha256: String,
    /// The SHA-1.
    pub sha1: String,
    /// The size in bytes.
    pub size: u64,
    /// The MIME type, as detected when the bytes arrived.
    pub mime: String,
    /// The warnings recorded for the uploader to confirm, as their codes.
    pub warnings: Vec<String>,
    /// When the entry lapses.
    pub expires: SystemTime,
}

/// What stops an upload in the stash until the uploader confirms with `ignorewarnings`
/// (12 §3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// The name was changed by normalization; the canonical name.
    BadFilename(String),
    /// The title already has a file.
    Exists,
    /// The title's current version is these same bytes.
    NoChange,
    /// The title was deleted.
    WasDeleted,
    /// The bytes are the current version of other files of the tenant; their titles.
    Duplicate(Vec<String>),
    /// The bytes were a version now deleted or hidden; the first such title.
    DuplicateArchive(String),
}

impl Warning {
    /// MediaWiki's name for the warning.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Warning::BadFilename(_) => "badfilename",
            Warning::Exists => "exists",
            Warning::NoChange => "nochange",
            Warning::WasDeleted => "was-deleted",
            Warning::Duplicate(_) => "duplicate",
            Warning::DuplicateArchive(_) => "duplicate-archive",
        }
    }
}

/// The title an upload is aimed at, as the caller found it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Target {
    /// The page that holds the title, if one does.
    pub page_id: Option<i64>,
    /// Whether a page with the title was deleted.
    pub was_deleted: bool,
}

/// The warnings an upload of these bytes to this title raises. `written` is the name as
/// the uploader gave it. `duplicate` names only the tenant's own files, whatever the
/// storage scope is (12 §2).
///
/// # Errors
///
/// The database's.
pub async fn warnings<C: PgClient>(
    db: &C,
    tenant: &str,
    written: &str,
    name: &FileName,
    target: Target,
    sha256: &str,
) -> Result<Vec<Warning>, UploadError> {
    let mut out = Vec::new();
    if !name.is_as_written(written) {
        out.push(Warning::BadFilename(name.as_str().to_owned()));
    }
    let current = match target.page_id {
        Some(page_id) => q::current(db, tenant, page_id).await?,
        None => None,
    };
    if let Some(current) = &current {
        if current.sha256.as_deref() == Some(sha256) {
            out.push(Warning::NoChange);
        } else {
            out.push(Warning::Exists);
        }
    } else if target.was_deleted {
        out.push(Warning::WasDeleted);
    }
    let same = q::duplicates(db, tenant, sha256).await?;
    let mut titles: Vec<String> = same
        .iter()
        .filter(|d| d.current && !d.archived && Some(d.page_id) != target.page_id)
        .map(|d| d.title.clone())
        .collect();
    titles.dedup();
    if !titles.is_empty() {
        out.push(Warning::Duplicate(titles));
    }
    if let Some(d) = same.iter().find(|d| d.archived) {
        out.push(Warning::DuplicateArchive(d.title.clone()));
    }
    Ok(out)
}

/// Removes a stash entry's row once its record is appended and committed.
///
/// # Errors
///
/// The database's.
pub async fn finish<C: PgClient>(db: &C, key: &str) -> Result<(), UploadError> {
    db.execute("DELETE FROM ops.upload_stash WHERE key = $1", &[&key])
        .await?;
    Ok(())
}

/// Records the warnings an entry waits on, for `checkstatus` and the uploader's next
/// request.
///
/// # Errors
///
/// The database's.
pub async fn note_warnings<C: PgClient>(
    db: &C,
    key: &str,
    warnings: &[Warning],
) -> Result<(), UploadError> {
    let codes: Vec<&str> = warnings.iter().map(Warning::code).collect();
    db.execute(
        "UPDATE ops.upload_stash SET warnings = $2 WHERE key = $1",
        &[&key, &serde_json::json!(codes)],
    )
    .await?;
    Ok(())
}

/// The upload pipeline over one blob store.
#[derive(Debug, Clone)]
pub struct Files {
    blobs: BlobStore,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A stash key no other entry has: the time, the process and a counter, with the file's
/// extension as MediaWiki's file keys carry it. It is a name, not a secret: an entry is
/// read only by its own actor.
fn new_key(now: SystemTime, extension: &str) -> String {
    let micros = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros());
    format!(
        "{micros:x}.{:x}.{:x}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        extension.to_lowercase()
    )
}

fn digest_of(entry: &Stashed) -> Result<Digest, UploadError> {
    let bad = |_| {
        UploadError::Db(format!(
            "stash entry `{}` holds a malformed hash",
            entry.key
        ))
    };
    Ok(Digest {
        sha256: Sha256::parse_hex(&entry.sha256).map_err(bad)?,
        sha1: Sha1::parse_hex(&entry.sha1).map_err(bad)?,
        size: entry.size,
    })
}

impl Files {
    /// The pipeline over a store.
    #[must_use]
    pub fn new(blobs: BlobStore) -> Self {
        Self { blobs }
    }

    /// The blob store.
    #[must_use]
    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    /// The scope a tenant's bytes are stored in: its own (`files.separation = tenant`,
    /// 12 §2).
    fn scope(tenant: &str) -> Result<Scope, UploadError> {
        Ok(Scope::tenant(tenant).map_err(BlobError::Key)?)
    }

    /// Runs checks 1 to 3 on a stashed object: its head, and the whole of a type that is
    /// detected by a parse, read from the store.
    async fn inspect_stashed<'t>(
        &self,
        types: &'t FileTypes,
        key: &Key,
        name: &FileName,
        size: u64,
        limits: &Limits<'_>,
    ) -> Result<Inspection<'t>, UploadError> {
        if size == 0 {
            return Err(UploadError::Empty);
        }
        let whole = types
            .by_extension(name.extension())
            .is_some_and(|t| t.magic.needs_whole_file());
        let bytes = if whole && size <= limits.max_size {
            self.blobs.get(key).await?
        } else {
            let end = size.min(HEAD_LEN as u64);
            self.blobs.get_range(key, 0..end).await?
        };
        Ok(inspect(
            types,
            limits.allowed,
            name,
            &bytes,
            size,
            limits.max_size,
        )?)
    }

    /// Takes an upload's bytes into the stash: streams them under `stash/` while hashing
    /// them and enforcing `files.max_size`, runs checks 1 to 3 against the name, and
    /// writes the entry's row. A file that is refused leaves no object and no row.
    ///
    /// # Errors
    ///
    /// The refusal, or the store's or the database's failure.
    #[allow(clippy::too_many_arguments)]
    pub async fn receive<C, S, E>(
        &self,
        db: &C,
        tenant: &str,
        actor_key: &str,
        name: &FileName,
        stream: S,
        limits: &Limits<'_>,
        now: SystemTime,
    ) -> Result<Stashed, UploadError>
    where
        C: PgClient,
        S: Stream<Item = Result<Bytes, E>> + Send,
        E: std::error::Error + Send + Sync + 'static,
    {
        let scope = Self::scope(tenant)?;
        let key = new_key(now, name.extension());
        let staged = self
            .blobs
            .stash(&scope, &key, stream, Some(limits.max_size))
            .await?;
        let types = FileTypes::embedded();
        let inspection = self
            .inspect_stashed(types, &staged.key, name, staged.digest.size, limits)
            .await;
        let inspection = match inspection {
            Ok(i) => i,
            Err(e) => {
                // Nothing of a refused file is kept; a failure to remove it is the orphan
                // sweep's to clear, and the refusal is what the uploader is told.
                let _ = self.blobs.delete(&staged.key).await;
                return Err(e);
            }
        };
        let entry = Stashed {
            key,
            tenant: tenant.to_owned(),
            actor_key: actor_key.to_owned(),
            sha256: staged.digest.sha256.hex(),
            sha1: staged.digest.sha1.hex(),
            size: staged.digest.size,
            mime: inspection.file_type.mime.clone(),
            warnings: Vec::new(),
            expires: to_micros(now + limits.stash_ttl),
        };
        let size = i64::try_from(entry.size).map_err(|e| UploadError::Db(e.to_string()))?;
        let written = db
            .execute(
                "INSERT INTO ops.upload_stash
                   (key, tenant, actor_key, sha256, sha1, size, mime, created, expires)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                &[
                    &entry.key,
                    &entry.tenant,
                    &entry.actor_key,
                    &entry.sha256,
                    &entry.sha1,
                    &size,
                    &entry.mime,
                    &now,
                    &entry.expires,
                ],
            )
            .await;
        if let Err(e) = written {
            let _ = self.blobs.delete(&staged.key).await;
            return Err(e.into());
        }
        Ok(entry)
    }

    /// One of an actor's stash entries that has not lapsed. Another actor's entry is
    /// answered as no entry at all.
    ///
    /// # Errors
    ///
    /// [`UploadError::NoSuchEntry`], or the database's failure.
    pub async fn entry<C: PgClient>(
        &self,
        db: &C,
        tenant: &str,
        actor_key: &str,
        key: &str,
        now: SystemTime,
    ) -> Result<Stashed, UploadError> {
        let row = db
            .query_opt(
                "SELECT sha256, sha1, size, mime, warnings, expires FROM ops.upload_stash
                  WHERE key = $1 AND tenant = $2 AND actor_key = $3 AND expires > $4",
                &[&key, &tenant, &actor_key, &now],
            )
            .await?
            .ok_or_else(|| UploadError::NoSuchEntry(key.to_owned()))?;
        let warnings: serde_json::Value = row.get(4);
        Ok(Stashed {
            key: key.to_owned(),
            tenant: tenant.to_owned(),
            actor_key: actor_key.to_owned(),
            sha256: row.get(0),
            sha1: row.get(1),
            size: u64::try_from(row.get::<_, i64>(2)).unwrap_or(0),
            mime: row.get(3),
            warnings: warnings
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|w| w.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            expires: row.get(5),
        })
    }

    /// Publishes a stashed upload's bytes and answers with the record's content part:
    /// runs the checks again against the name the file is published under, which may not
    /// be the one it was stashed under, and copies the bytes to their content address
    /// unless an object is already there. The caller then appends the record and calls
    /// [`finish`]. `revert_to` is given for [`Action::Revert`] only.
    ///
    /// # Errors
    ///
    /// The refusal, or the store's failure.
    pub async fn publish(
        &self,
        entry: &Stashed,
        name: &FileName,
        action: Action,
        limits: &Limits<'_>,
    ) -> Result<Upload, UploadError> {
        let scope = Self::scope(&entry.tenant)?;
        let digest = digest_of(entry)?;
        let stash = Key::stash(scope.clone(), &entry.key).map_err(BlobError::Key)?;
        let address = Key::sha256(scope, digest.sha256);
        // A repeat after the stash object is gone reads the bytes at their address.
        let at = if self.blobs.exists(&stash).await? {
            &stash
        } else {
            &address
        };
        let types = FileTypes::embedded();
        let inspection = self
            .inspect_stashed(types, at, name, entry.size, limits)
            .await?;
        self.blobs
            .commit(&Staged {
                key: stash.clone(),
                digest,
            })
            .await?;
        Ok(Upload {
            action,
            sha256: entry.sha256.clone(),
            sha1: entry.sha1.clone(),
            size: entry.size,
            mime: inspection.file_type.mime.clone(),
            media_type: inspection.file_type.media_type,
            width: inspection.width,
            height: inspection.height,
            pages: None,
            duration: None,
            revert_to: None,
            source_time: None,
            source_actor: None,
        })
    }

    /// The content part of a `revert` to an earlier version: that version's values under
    /// a new record. Since bytes are content-addressed, a revert stores nothing (12 §1.3).
    #[must_use]
    pub fn revert(version: &Upload, partition: &str, offset: u64) -> Upload {
        Upload {
            action: Action::Revert,
            revert_to: Some(RevertTo {
                partition: partition.to_owned(),
                offset,
            }),
            source_time: None,
            source_actor: None,
            ..version.clone()
        }
    }

    /// Drops one of an actor's stash entries: its bytes and its row.
    ///
    /// # Errors
    ///
    /// [`UploadError::NoSuchEntry`], or the store's or the database's failure.
    pub async fn discard<C: PgClient>(
        &self,
        db: &C,
        tenant: &str,
        actor_key: &str,
        key: &str,
        now: SystemTime,
    ) -> Result<(), UploadError> {
        let entry = self.entry(db, tenant, actor_key, key, now).await?;
        let stash = Key::stash(Self::scope(&entry.tenant)?, &entry.key).map_err(BlobError::Key)?;
        self.blobs.delete(&stash).await?;
        finish(db, key).await
    }

    /// Removes the entries that have lapsed (`files.stash_ttl`), bytes first; how many.
    /// An entry whose bytes cannot be removed keeps its row, and is tried again.
    ///
    /// # Errors
    ///
    /// The database's failure.
    pub async fn sweep<C: PgClient>(&self, db: &C, now: SystemTime) -> Result<u64, UploadError> {
        let rows = db
            .query(
                "SELECT key, tenant FROM ops.upload_stash WHERE expires <= $1 ORDER BY expires",
                &[&now],
            )
            .await?;
        let mut swept = 0;
        for row in rows {
            let (key, tenant): (String, String) = (row.get(0), row.get(1));
            let Ok(scope) = Self::scope(&tenant) else {
                continue;
            };
            let Ok(stash) = Key::stash(scope, &key) else {
                continue;
            };
            if self.blobs.delete(&stash).await.is_ok() {
                finish(db, &key).await?;
                swept += 1;
            }
        }
        Ok(swept)
    }
}

/// A time as the database keeps it, to the microsecond: what is stored reads back equal.
fn to_micros(t: SystemTime) -> SystemTime {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(t, |d| {
        let micros = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        SystemTime::UNIX_EPOCH + std::time::Duration::from_micros(micros)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stash_keys_differ_and_carry_the_extension() {
        let now = SystemTime::now();
        let a = new_key(now, "PNG");
        let b = new_key(now, "PNG");
        assert_ne!(a, b);
        assert_eq!(a.rsplit('.').next(), Some("png"));
    }

    // 0039 §5: MediaWiki's error codes where it has them.
    #[test]
    fn errors_carry_their_codes() {
        assert_eq!(UploadError::Empty.code(), "empty-file");
        assert_eq!(
            UploadError::Refused(Refusal::Scripted).code(),
            "verification-error"
        );
        let too_large: UploadError = BlobError::TooLarge { limit: 10 }.into();
        assert_eq!(too_large.code(), "file-too-large");
        assert_eq!(
            Warning::DuplicateArchive("A.png".into()).code(),
            "duplicate-archive"
        );
    }
}
