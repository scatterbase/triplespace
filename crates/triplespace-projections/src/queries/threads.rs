//! Threads and talk pages: `view.thread`, `view.thread_attachment`, `view.talk_page` and
//! `view.post`.
//!
//! A listing here is every attached thread, whoever asks: a thread is read by its own
//! chain ([`crate::acl_read::thread_chain`]), which also says whether it is deleted for
//! its deletion group (0023 §4), so the caller decides each thread before it tells it.

use scatter_log_postgres::PgClient;
use tokio_postgres::Error;

fn db(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn un(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// The threads attached to a talk page that are not deleted, in the page's order: pinned
/// first, then by attachment.
///
/// # Errors
///
/// The database's.
pub async fn attached<C: PgClient>(
    client: &C,
    tenant: &str,
    talk_page: u64,
) -> Result<Vec<u64>, Error> {
    Ok(client
        .query(
            "SELECT a.thread_id FROM view.thread_attachment a
             JOIN view.page p ON p.tenant = a.tenant AND p.page_id = a.thread_id AND NOT p.deleted
             WHERE a.tenant = $1 AND a.talk_page_id = $2
             ORDER BY a.pinned IS NULL, a.pinned, a.attached, a.thread_id",
            &[&tenant, &db(talk_page)],
        )
        .await?
        .iter()
        .map(|r| un(r.get(0)))
        .collect())
}

/// A thread as a talk page lists it.
#[derive(Debug, Clone)]
pub struct Listed {
    /// The thread's page ID.
    pub thread: u64,
    /// Its title.
    pub title: String,
    /// Its subject.
    pub subject: String,
    /// Its status.
    pub status: String,
    /// Whether this talk page is its home.
    pub home: bool,
    /// When it was pinned here, ISO 8601.
    pub pinned: Option<String>,
    /// When it was last posted to, ISO 8601.
    pub last_post: Option<String>,
    /// How many posts it has.
    pub posts: i32,
}

/// The threads attached to a talk page that are not deleted, pinned first, then the last
/// posted to.
///
/// # Errors
///
/// The database's.
pub async fn listed<C: PgClient>(
    client: &C,
    tenant: &str,
    talk_page: u64,
) -> Result<Vec<Listed>, Error> {
    Ok(client
        .query(
            "SELECT t.page_id, p.title, t.subject, t.status, a.home,
               to_char(a.pinned AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
               to_char(t.last_post AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
               t.post_count
             FROM view.thread_attachment a
             JOIN view.thread t ON t.tenant = a.tenant AND t.page_id = a.thread_id
             JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.page_id AND NOT p.deleted
             WHERE a.tenant = $1 AND a.talk_page_id = $2
             ORDER BY a.pinned IS NULL, a.pinned, t.last_post DESC, t.page_id DESC",
            &[&tenant, &db(talk_page)],
        )
        .await?
        .iter()
        .map(|r| Listed {
            thread: u64::try_from(r.get::<_, i64>(0)).unwrap_or_default(),
            title: r.get(1),
            subject: r.get(2),
            status: r.get(3),
            home: r.get(4),
            pinned: r.get(5),
            last_post: r.get(6),
            posts: r.get(7),
        })
        .collect())
}

/// What a talk page is about: the kind (`1` a page, otherwise an actor) and the page ID
/// or actor key. `None` when the page is not a talk page.
///
/// # Errors
///
/// The database's.
pub async fn talk_target<C: PgClient>(
    client: &C,
    tenant: &str,
    talk_page: u64,
) -> Result<Option<(i16, String)>, Error> {
    let row = client
        .query_opt(
            "SELECT target_kind, target_id FROM view.talk_page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &db(talk_page)],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// Who wrote the post that a revision of a thread is: `None` when the revision is no post
/// of the thread, `Some(None)` when the post names no author.
///
/// # Errors
///
/// The database's.
pub async fn post_author<C: PgClient>(
    client: &C,
    tenant: &str,
    thread: u64,
    revid: u64,
) -> Result<Option<Option<String>>, Error> {
    let row = client
        .query_opt(
            "SELECT actor FROM view.post WHERE tenant = $1 AND revid = $2 AND thread_id = $3",
            &[&tenant, &db(revid), &db(thread)],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// A page with the talk page a thread on it is homed on.
#[derive(Debug, Clone)]
pub struct Homed {
    /// The page.
    pub page_id: i64,
    /// Its namespace.
    pub ns: i32,
    /// Its title within the namespace.
    pub title: String,
    /// Whether it is deleted.
    pub deleted: bool,
    /// The subject, when the page is a thread.
    pub subject: Option<String>,
    /// The talk page a thread is homed on: namespace, page ID and title.
    pub home: Option<(i32, i64, String)>,
}

/// Some pages by ID, each with its thread's subject and home when it is a thread. Every
/// one, whoever asks: for pages the caller holds already (an inbox's), which it tests
/// against the viewer's index with what is returned.
///
/// # Errors
///
/// The database's.
pub async fn homed<C: PgClient>(
    client: &C,
    tenant: &str,
    page_ids: &[i64],
) -> Result<Vec<Homed>, Error> {
    Ok(client
        .query(
            "SELECT p.page_id, p.ns, p.title, p.deleted, t.subject, tp.ns, tp.page_id, tp.title
             FROM view.page p
             LEFT JOIN view.thread t ON t.tenant = p.tenant AND t.page_id = p.page_id
             LEFT JOIN view.page tp ON tp.tenant = t.tenant AND tp.page_id = t.talk_page_id
             WHERE p.tenant = $1 AND p.page_id = ANY($2)",
            &[&tenant, &page_ids],
        )
        .await?
        .iter()
        .map(|r| Homed {
            page_id: r.get(0),
            ns: r.get(1),
            title: r.get(2),
            deleted: r.get(3),
            subject: r.get(4),
            home: match (
                r.get::<_, Option<i32>>(5),
                r.get::<_, Option<i64>>(6),
                r.get::<_, Option<String>>(7),
            ) {
                (Some(ns), Some(id), Some(title)) => Some((ns, id, title)),
                _ => None,
            },
        })
        .collect())
}

/// What a thread's `th:` key names (03 §12.1): its page's generation and latest revision
/// ID. `None` for a page ID with no thread written.
///
/// # Errors
///
/// The database's.
pub async fn thread_version<C: PgClient>(
    client: &C,
    tenant: &str,
    thread: u64,
) -> Result<Option<(i32, u64)>, Error> {
    Ok(client
        .query_opt(
            "SELECT generation, latest_revid FROM view.page
             WHERE tenant = $1 AND page_id = $2 AND latest_revid IS NOT NULL",
            &[&tenant, &db(thread)],
        )
        .await?
        .map(|r| (r.get(0), un(r.get(1)))))
}

/// What a talk page's `tp:` key names (03 §12.1): its page's generation and its **listing
/// version**, a short digest of every thread attached to it, local and foreign, with the
/// latest record of each, whether it is home and when it was pinned, so that a thread
/// written, attached, detached, moved, deleted or pinned moves it. `None` for a page ID
/// with no page.
///
/// # Errors
///
/// The database's.
pub async fn listing_version<C: PgClient>(
    client: &C,
    tenant: &str,
    talk_page: u64,
) -> Result<Option<(i32, String)>, Error> {
    Ok(client
        .query_opt(
            "SELECT p.generation,
               (SELECT left(md5(COALESCE(string_agg(
                  a.thread_id || ':' || COALESCE(t.latest_offset, -1) || ':' || t.generation
                    || ':' || t.deleted || ':' || a.home || ':' || COALESCE(a.pinned::text, ''),
                  ',' ORDER BY a.thread_id), '')), 16)
                FROM view.thread_attachment a
                JOIN view.page t ON t.tenant = a.tenant AND t.page_id = a.thread_id
                WHERE a.tenant = p.tenant AND a.talk_page_id = p.page_id)
             FROM view.page p WHERE p.tenant = $1 AND p.page_id = $2",
            &[&tenant, &db(talk_page)],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}
