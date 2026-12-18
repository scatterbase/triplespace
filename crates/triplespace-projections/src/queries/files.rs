//! Files as projected: `view.file`, `view.file_version` and `view.blob` (03 §4.9).
//!
//! None of these takes the viewer's index. Each reads a row's own columns for a caller
//! that decides next whether the viewer may read the version: the decision needs the
//! version's `visibility` and its page's chain (12 §4.1), which the rows carry or name.

use scatter_log_postgres::PgClient;
use tokio_postgres::{Error, Row};

/// One file version, as `view.file_version` holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The file page.
    pub page_id: i64,
    /// The upload record's partition.
    pub partition: i64,
    /// Its offset.
    pub offset: i64,
    /// Its revision ID.
    pub revid: Option<i64>,
    /// `upload`, `overwrite`, `revert` or `import`; `None` with the rest of the record's
    /// content when that part is erased.
    pub action: Option<String>,
    /// The SHA-256 of the bytes, in hexadecimal.
    pub sha256: Option<String>,
    /// The SHA-1.
    pub sha1: Option<String>,
    /// The size in bytes.
    pub size: Option<i64>,
    /// The MIME type.
    pub mime: Option<String>,
    /// MediaWiki's media type.
    pub media_type: Option<String>,
    /// The width in pixels.
    pub width: Option<i32>,
    /// The height in pixels.
    pub height: Option<i32>,
    /// The page count, for a paged type.
    pub pages: Option<i32>,
    /// The duration in milliseconds, for a timed type.
    pub duration: Option<i64>,
    /// MediaWiki's visibility bits.
    pub visibility: i16,
    /// When the record was appended, µs since the epoch.
    pub time: Option<i64>,
    /// The uploader's actor key; `None` when the attestation is erased.
    pub actor_key: Option<String>,
    /// The upload's comment; `None` when there is none or it is erased.
    pub comment: Option<String>,
}

const COLUMNS: &str = "page_id, partition, \"offset\", revid, action, sha256, sha1, size, mime, \
                       media_type, width, height, visibility, \
                       (EXTRACT(EPOCH FROM time) * 1000000)::bigint, actor_key, comment, pages, duration";

fn version(r: &Row) -> Version {
    Version {
        page_id: r.get(0),
        partition: r.get(1),
        offset: r.get(2),
        revid: r.get(3),
        action: r.get(4),
        sha256: r.get(5),
        sha1: r.get(6),
        size: r.get(7),
        mime: r.get(8),
        media_type: r.get(9),
        width: r.get(10),
        height: r.get(11),
        visibility: r.get(12),
        time: r.get(13),
        actor_key: r.get(14),
        comment: r.get(15),
        pages: r.get(16),
        duration: r.get(17),
    }
}

/// A file page's current version: its newest upload record.
///
/// # Errors
///
/// The database's.
pub async fn current<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<Version>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM view.file_version v
                  WHERE (v.partition, v.\"offset\") =
                        (SELECT current_partition, current_offset FROM view.file
                          WHERE tenant = $1 AND page_id = $2)"
            ),
            &[&tenant, &page_id],
        )
        .await?
        .as_ref()
        .map(version))
}

/// A file page's versions, newest first.
///
/// # Errors
///
/// The database's.
pub async fn versions<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Vec<Version>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM view.file_version
                  WHERE tenant = $1 AND page_id = $2 ORDER BY \"offset\" DESC"
            ),
            &[&tenant, &page_id],
        )
        .await?
        .iter()
        .map(version)
        .collect())
}

/// The tenant's versions with these bytes, newest first: what the `duplicate` warnings
/// and `prop=duplicatefiles` read, which name only the tenant's own files (12 §2).
///
/// # Errors
///
/// The database's.
pub async fn by_sha256<C: PgClient>(
    client: &C,
    tenant: &str,
    sha256: &str,
) -> Result<Vec<Version>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM view.file_version
                  WHERE tenant = $1 AND sha256 = $2 ORDER BY \"offset\" DESC"
            ),
            &[&tenant, &sha256],
        )
        .await?
        .iter()
        .map(version)
        .collect())
}

/// A blob's reference count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    /// The size in bytes.
    pub size: i64,
    /// The upload records naming it whose content part stands.
    pub refs: i32,
    /// Those of them a reader may reach: not hidden, on a page not deleted.
    pub readable_refs: i32,
    /// Whether the last readable reference has gone.
    pub unreadable: bool,
    /// `present` or `gone`.
    pub state: String,
}

/// A blob's count in a scope. Not on a principal's behalf: the count says nothing a
/// viewer is shown, and the job that destroys bytes reads it.
///
/// # Errors
///
/// The database's.
pub async fn blob<C: PgClient>(
    client: &C,
    scope: &str,
    sha256: &str,
) -> Result<Option<Blob>, Error> {
    Ok(client
        .query_opt(
            "SELECT size, refs, readable_refs, unreadable_since IS NOT NULL, state
               FROM view.blob WHERE scope = $1 AND sha256 = $2",
            &[&scope, &sha256],
        )
        .await?
        .map(|r| Blob {
            size: r.get(0),
            refs: r.get(1),
            readable_refs: r.get(2),
            unreadable: r.get(3),
            state: r.get(4),
        }))
}

/// One version in the tenant with the same bytes as an upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    /// The file page.
    pub page_id: i64,
    /// Its title, without the namespace prefix.
    pub title: String,
    /// Whether the version is its page's current one.
    pub current: bool,
    /// Whether the version is archived: its page is deleted, or its content is hidden.
    pub archived: bool,
}

/// The tenant's versions with these bytes, each with its page's title: what the
/// `duplicate` and `duplicate-archive` warnings name (12 §3.2). Every one, whoever asks:
/// MediaWiki tells an uploader that the bytes were a deleted file's, and so does this.
///
/// # Errors
///
/// The database's.
pub async fn duplicates<C: PgClient>(
    client: &C,
    tenant: &str,
    sha256: &str,
) -> Result<Vec<Duplicate>, Error> {
    Ok(client
        .query(
            "SELECT v.page_id, p.title,
                    coalesce(f.current_partition = v.partition AND f.current_offset = v.\"offset\", false),
                    p.deleted OR v.visibility & 1 <> 0
               FROM view.file_version v
               JOIN view.page p ON p.tenant = v.tenant AND p.page_id = v.page_id
               LEFT JOIN view.file f ON f.tenant = v.tenant AND f.page_id = v.page_id
              WHERE v.tenant = $1 AND v.sha256 = $2
              ORDER BY v.\"offset\" DESC",
            &[&tenant, &sha256],
        )
        .await?
        .iter()
        .map(|r| Duplicate {
            page_id: r.get(0),
            title: r.get(1),
            current: r.get(2),
            archived: r.get(3),
        })
        .collect())
}

/// The newest version of the file titled `title` (without its prefix) whose bytes have
/// this SHA-1, where the page stands and the version's bytes are not hidden: what a
/// site-asset setting names (12 §4.5).
///
/// # Errors
///
/// The database's.
pub async fn named<C: PgClient>(
    client: &C,
    tenant: &str,
    title: &str,
    sha1: &str,
) -> Result<Option<Version>, Error> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM view.file_version
                  WHERE tenant = $1 AND sha1 = $3 AND sha256 IS NOT NULL AND visibility & 1 = 0
                    AND page_id IN (SELECT page_id FROM view.page
                                     WHERE tenant = $1 AND ns = 6 AND title = $2 AND NOT deleted)
                  ORDER BY \"offset\" DESC LIMIT 1"
            ),
            &[&tenant, &title, &sha1],
        )
        .await?
        .as_ref()
        .map(version))
}

/// The versions with these bytes that a media route may serve, newest first: the page
/// stands and the version's bytes are not hidden. The caller checks the viewer's `read`
/// on each page (12 §4.1).
///
/// # Errors
///
/// The database's.
pub async fn servable<C: PgClient>(
    client: &C,
    tenant: &str,
    sha256: &str,
) -> Result<Vec<Version>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM view.file_version
                  WHERE tenant = $1 AND sha256 = $2 AND visibility & 1 = 0
                    AND page_id IN (SELECT page_id FROM view.page
                                     WHERE tenant = $1 AND ns = 6 AND NOT deleted)
                  ORDER BY \"offset\" DESC"
            ),
            &[&tenant, &sha256],
        )
        .await?
        .iter()
        .map(version)
        .collect())
}
