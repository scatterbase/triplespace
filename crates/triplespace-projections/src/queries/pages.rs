//! Document pages: `view.page`, `view.redirect`, `view.page_link` and `view.page_text`.
//!
//! A lookup that takes the viewer's index returns what the viewer may read, or nothing; a
//! list is filtered in its SQL, so its limit and continuation count visible rows (09 §9.3).
//! A lookup without the index is a write's read of its own target, or reads a row whose
//! chain the caller decides next, and says so.

use scatter_log_postgres::PgClient;
pub use scatter_titles::Title;
use tokio_postgres::Error;

use crate::acl_read::Hidden;
use crate::home_stands;

/// A document page's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Its page ID.
    pub page_id: u64,
    /// Its namespace.
    pub ns: i32,
    /// Its title within the namespace.
    pub title: String,
    /// Its content model.
    pub model: String,
    /// The latest revision.
    pub latest_revid: Option<u64>,
    /// The latest record's offset, the base of an edit.
    pub latest_offset: Option<u64>,
    /// Bytes of the latest text.
    pub len: i32,
    /// When it last changed, µs since the epoch.
    pub latest_at: Option<u64>,
    /// Whether the latest text is a redirect.
    pub is_redirect: bool,
    /// How many revisions it has.
    pub revisions: i32,
}

/// The columns [`page_of`] reads, in its order.
macro_rules! page_columns {
    () => {
        "page_id, ns, title, content_model, latest_revid, latest_offset,
         COALESCE(len, 0), (EXTRACT(EPOCH FROM latest_at) * 1000000)::bigint, is_redirect, revisions"
    };
}

fn page_of(r: &tokio_postgres::Row) -> Page {
    let u = |i: usize| {
        r.get::<_, Option<i64>>(i)
            .and_then(|v| u64::try_from(v).ok())
    };
    Page {
        page_id: u64::try_from(r.get::<_, i64>(0)).unwrap_or(0),
        ns: r.get(1),
        title: r.get(2),
        model: r.get(3),
        latest_revid: u(4),
        latest_offset: u(5),
        len: r.get(6),
        latest_at: u(7),
        is_redirect: r.get(8),
        revisions: r.get(9),
    }
}

fn id_db(id: u64) -> i64 {
    i64::try_from(id).unwrap_or(i64::MAX)
}

fn id_of(r: &tokio_postgres::Row, i: usize) -> u64 {
    u64::try_from(r.get::<_, i64>(i)).unwrap_or(0)
}

/// The page with a title, if it has content, is not deleted, its home stands
/// ([`crate::acl_read::HOME_STANDS`]) and the index does not hide it. A lookup by title
/// takes a [`Title`], so what it compares with the rows is a title's normal form and never
/// text as written (0129 §2; 22 §1.2 rule 14). The rows' own `ns` and `title` are text as
/// the page's records give them, and are read as such.
///
/// # Errors
///
/// The database's.
pub async fn by_title<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    title: &Title,
) -> Result<Option<Page>, Error> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                page_columns!(),
                " FROM view.page
                 WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted
                   AND latest_offset IS NOT NULL AND ",
                home_stands!("view.page")
            ),
            &[&tenant, &title.namespace(), &title.text()],
        )
        .await?;
    Ok(row
        .as_ref()
        .map(page_of)
        .filter(|p| !hidden.page(p.ns, p.page_id)))
}

/// The page with an ID, on the same terms as [`by_title`].
///
/// # Errors
///
/// The database's.
pub async fn by_id<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    page_id: u64,
) -> Result<Option<Page>, Error> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                page_columns!(),
                " FROM view.page
                 WHERE tenant = $1 AND page_id = $2 AND NOT deleted
                   AND latest_offset IS NOT NULL AND ",
                home_stands!("view.page")
            ),
            &[&tenant, &id_db(page_id)],
        )
        .await?;
    Ok(row
        .as_ref()
        .map(page_of)
        .filter(|p| !hidden.page(p.ns, p.page_id)))
}

/// The deleted pages that had a title, newest first. Every one, whoever asks: a deleted
/// page is read by its deletion group, which each page's chain decides (09 §6.2), so the
/// caller decides it for each before it tells any.
///
/// # Errors
///
/// The database's.
pub async fn deleted_by_title<C: PgClient>(
    client: &C,
    tenant: &str,
    title: &Title,
) -> Result<Vec<Page>, Error> {
    Ok(client
        .query(
            concat!(
                "SELECT ",
                page_columns!(),
                " FROM view.page
                 WHERE tenant = $1 AND ns = $2 AND title = $3 AND deleted
                 ORDER BY page_id DESC"
            ),
            &[&tenant, &title.namespace(), &title.text()],
        )
        .await?
        .iter()
        .map(page_of)
        .collect())
}

/// What a page ID names: the row's namespace and title, deleted or not, with content or
/// reserved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// Its namespace.
    pub ns: i32,
    /// Its title within the namespace.
    pub title: String,
    /// Whether it is deleted.
    pub deleted: bool,
    /// Whether it has a record: a reservation has none.
    pub written: bool,
}

/// The row of a page ID, whatever its state and whoever asks: for a caller that decides
/// the page's chain itself, or tests the index with what it returns.
///
/// # Errors
///
/// The database's.
pub async fn named<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Option<Named>, Error> {
    let row = client
        .query_opt(
            "SELECT ns, title, deleted, latest_offset IS NOT NULL FROM view.page
             WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id_db(page_id)],
        )
        .await?;
    Ok(row.map(|r| Named {
        ns: r.get(0),
        title: r.get(1),
        deleted: r.get(2),
        written: r.get(3),
    }))
}

/// The ID of the page or reservation that holds a title now.
///
/// # Errors
///
/// The database's.
pub async fn live_id<C: PgClient>(
    client: &C,
    tenant: &str,
    title: &Title,
) -> Result<Option<u64>, Error> {
    let row = client
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted",
            &[&tenant, &title.namespace(), &title.text()],
        )
        .await?;
    Ok(row.map(|r| id_of(&r, 0)))
}

/// [`live_id`] by a title as a record or a dump gives it, compared with the rows exactly
/// as they hold it: an import's read, whose title is text as recorded and is not
/// normalized again, since a row may hold a title the tenant's normalizer would change
/// (an adopted wiki's, as that wiki wrote it; 0129 A9). So are [`unreserved_id`],
/// [`live_with_model`], [`title_held_by_other`] and [`held_among`].
///
/// # Errors
///
/// The database's.
pub async fn live_id_recorded<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Option<u64>, Error> {
    let row = client
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted",
            &[&tenant, &ns, &title],
        )
        .await?;
    Ok(row.map(|r| id_of(&r, 0)))
}

/// The IDs of the deleted pages that had a title, newest first. Every one, as
/// [`deleted_by_title`] returns them.
///
/// # Errors
///
/// The database's.
pub async fn deleted_ids<C: PgClient>(
    client: &C,
    tenant: &str,
    title: &Title,
) -> Result<Vec<u64>, Error> {
    Ok(client
        .query(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND deleted
             ORDER BY page_id DESC",
            &[&tenant, &title.namespace(), &title.text()],
        )
        .await?
        .iter()
        .filter_map(|r| u64::try_from(r.get::<_, i64>(0)).ok())
        .collect())
}

/// The IDs of the pages of a namespace whose title matches a `LIKE` pattern, by title:
/// those with content that are not deleted. A write's read of what a move takes with it;
/// each is then read on the caller's terms.
///
/// # Errors
///
/// The database's.
pub async fn ids_like<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    pattern: &str,
) -> Result<Vec<u64>, Error> {
    Ok(client
        .query(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title LIKE $3 AND NOT deleted
               AND latest_offset IS NOT NULL
             ORDER BY title",
            &[&tenant, &ns, &pattern],
        )
        .await?
        .iter()
        .map(|r| id_of(r, 0))
        .collect())
}

/// Where a redirect goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    /// The target's page ID, where the target exists.
    pub page_id: Option<u64>,
    /// The target's namespace.
    pub ns: Option<i32>,
    /// The target's title within the namespace.
    pub title: String,
}

/// The target of a page that is a redirect, whoever asks: a write's read of its target
/// (a move over a redirect). A read follows it with [`follow`].
///
/// # Errors
///
/// The database's.
pub async fn redirect<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Option<Redirect>, Error> {
    let row = client
        .query_opt(
            "SELECT target_page_id, target_ns, target_title FROM view.redirect
             WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id_db(page_id)],
        )
        .await?;
    Ok(row.map(|r| Redirect {
        page_id: r
            .get::<_, Option<i64>>(0)
            .and_then(|t| u64::try_from(t).ok()),
        ns: r.get(1),
        title: r.get(2),
    }))
}

/// Follows a redirect one step, for this viewer: where the page redirects, and the target
/// as [`by_id`] reads it. `None` when the page is no redirect; a target that does not
/// exist, or that the viewer may not read, is `None` beside the redirect, which a caller
/// answers as it answers a missing page (09 §5.3).
///
/// # Errors
///
/// The database's.
pub async fn follow<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    page_id: u64,
) -> Result<Option<(Redirect, Option<Page>)>, Error> {
    let Some(to) = redirect(client, tenant, page_id).await? else {
        return Ok(None);
    };
    let target = match to.page_id {
        Some(id) => by_id(client, tenant, hidden, id).await?,
        None => None,
    };
    Ok(Some((to, target)))
}

/// A page a text links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    /// Its page ID.
    pub page_id: u64,
    /// Its namespace.
    pub ns: i32,
    /// Its title within the namespace.
    pub title: String,
    /// Whether it is a redirect.
    pub is_redirect: bool,
    /// Where it redirects: namespace and title.
    pub target: Option<(i32, String)>,
}

/// The pages among titles that a list may name to this viewer, with their
/// redirects: not a deleted one, a thread under a deleted home, nor one the index hides.
///
/// # Errors
///
/// The database's.
pub async fn linked<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    titles: &[Title],
) -> Result<Vec<Linked>, Error> {
    if titles.is_empty() || hidden.every_page() {
        return Ok(Vec::new());
    }
    let nss: Vec<i32> = titles.iter().map(Title::namespace).collect();
    let titles: Vec<&str> = titles.iter().map(Title::text).collect();
    Ok(client
        .query(
            concat!(
                "SELECT p.ns, p.title, p.is_redirect, p.page_id, r.target_ns, r.target_title
                 FROM view.page p
                 JOIN unnest($2::int[], $3::text[]) AS w(ns, title)
                   ON p.ns = w.ns AND p.title = w.title
                 LEFT JOIN view.redirect r ON r.tenant = p.tenant AND r.page_id = p.page_id
                 WHERE p.tenant = $1 AND NOT p.deleted AND p.latest_offset IS NOT NULL
                   AND ",
                home_stands!("p")
            ),
            &[&tenant, &nss, &titles],
        )
        .await?
        .iter()
        .map(|r| Linked {
            ns: r.get(0),
            title: r.get(1),
            is_redirect: r.get(2),
            page_id: id_of(r, 3),
            target: match (r.get::<_, Option<i32>>(4), r.get::<_, Option<String>>(5)) {
                (Some(ns), Some(title)) => Some((ns, title)),
                _ => None,
            },
        })
        .filter(|l| !hidden.page(l.ns, l.page_id))
        .collect())
}

/// What a list of a namespace's pages asks for.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// The namespace.
    pub ns: i32,
    /// Start at this title.
    pub from: Option<String>,
    /// Stop at this title.
    pub to: Option<String>,
    /// A `LIKE` pattern every title matches.
    pub like: String,
    /// Redirects only, or none.
    pub redirects: Option<bool>,
    /// The least length, in bytes.
    pub min: Option<i32>,
    /// The greatest length.
    pub max: Option<i32>,
    /// From the last title to the first.
    pub descending: bool,
    /// At most this many.
    pub limit: i64,
}

/// The pages of a namespace this viewer may read, by title: page ID and title.
///
/// # Errors
///
/// The database's.
pub async fn list<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    ask: &Listing,
) -> Result<Vec<(i64, String)>, Error> {
    if hidden.every_page() || hidden.namespaces.contains(&ask.ns) {
        return Ok(Vec::new());
    }
    let (cmp_from, cmp_to, order) = if ask.descending {
        ("<=", ">=", "DESC")
    } else {
        (">=", "<=", "ASC")
    };
    let sql = format!(
        "SELECT page_id, title FROM view.page
         WHERE tenant = $1 AND ns = $2 AND {visible}
           AND ($3::text IS NULL OR title {cmp_from} $3)
           AND ($4::text IS NULL OR title {cmp_to} $4)
           AND title LIKE $5
           AND ($6::bool IS NULL OR is_redirect = $6)
           AND ($7::int IS NULL OR len >= $7)
           AND ($8::int IS NULL OR len <= $8)
         ORDER BY title COLLATE \"C\" {order} LIMIT $9",
        visible = crate::page_visible!("view.page", "$11", "$10"),
    );
    Ok(client
        .query(
            &sql,
            &[
                &tenant,
                &ask.ns,
                &ask.from,
                &ask.to,
                &ask.like,
                &ask.redirects,
                &ask.min,
                &ask.max,
                &ask.limit,
                &hidden.page_ids(),
                &hidden.namespace_list(),
            ],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// A page that links to a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linking {
    /// Its page ID.
    pub page_id: i64,
    /// Its namespace.
    pub ns: i32,
    /// Its title within the namespace.
    pub title: String,
    /// Whether it is a redirect.
    pub is_redirect: bool,
}

/// The pages this viewer may read that link to a target (`kind`, `id` of
/// `view.page_link`), by page ID after `after`: in `namespaces` when given, redirects only
/// or none when `redirects` says. At most `limit`.
///
/// # Errors
///
/// The database's.
#[allow(clippy::too_many_arguments)]
pub async fn linking_to<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    kind: i16,
    id: &str,
    after: i64,
    namespaces: Option<&[i32]>,
    redirects: Option<bool>,
    limit: i64,
) -> Result<Vec<Linking>, Error> {
    if hidden.every_page() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            concat!(
                "SELECT DISTINCT p.page_id, p.ns, p.title, p.is_redirect
                   FROM view.page_link l
                   JOIN view.page p ON p.tenant = l.tenant AND p.page_id = l.from_page
                  WHERE l.tenant = $1 AND l.target_kind = $2 AND l.target_id = $3
                    AND p.page_id > $4
                    AND ($5::int[] IS NULL OR p.ns = ANY($5))
                    AND ($6::bool IS NULL OR p.is_redirect = $6)
                    AND ",
                crate::page_visible!("p", "$7", "$8"),
                " ORDER BY p.page_id LIMIT $9"
            ),
            &[
                &tenant,
                &kind,
                &id,
                &after,
                &namespaces,
                &redirects,
                &hidden.namespace_list(),
                &hidden.page_ids(),
                &limit,
            ],
        )
        .await?
        .iter()
        .map(|r| Linking {
            page_id: r.get(0),
            ns: r.get(1),
            title: r.get(2),
            is_redirect: r.get(3),
        })
        .collect())
}

/// A document page a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageHit {
    /// The page ID.
    pub page_id: i64,
    /// The namespace.
    pub ns: i32,
    /// The title within the namespace.
    pub title: String,
}

/// The `LIKE` pattern of a prefix search, its wildcards escaped.
#[must_use]
pub fn prefix_pattern(search: &str) -> String {
    format!(
        "{}%",
        search
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

/// The pages of `namespaces` this viewer may read whose title begins with `prefix`, a
/// case-insensitive prefix on `view.page` (03 §11.2), from `offset`, at most `limit`; and
/// whether there are more. An exact title comes first, then shorter titles before longer.
/// The namespaces are the caller's to narrow by the index: this leaves out the pages it
/// hides one by one.
///
/// # Errors
///
/// The database's.
pub async fn title_hits<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    namespaces: &[i32],
    prefix: &str,
    limit: u32,
    offset: u32,
) -> Result<(Vec<PageHit>, bool), Error> {
    if hidden.every_page() || namespaces.is_empty() {
        return Ok((Vec::new(), false));
    }
    let rows = client
        .query(
            concat!(
                "SELECT page_id, ns, title FROM view.page
             WHERE tenant = $1 AND ns = ANY($2)
               AND lower(title) LIKE $3
               AND ",
                crate::page_visible!("view.page", "$8", "$4"),
                " ORDER BY (lower(title) = $5) DESC, length(title), ns, title COLLATE \"C\"
             LIMIT $6 OFFSET $7"
            ),
            &[
                &tenant,
                &namespaces,
                &prefix_pattern(prefix),
                &hidden.page_ids(),
                &prefix.to_lowercase(),
                &i64::from(limit + 1),
                &i64::from(offset),
                &hidden.namespace_list(),
            ],
        )
        .await?;
    let more = rows.len() > limit as usize;
    let hits = rows
        .iter()
        .take(limit as usize)
        .map(|r| PageHit {
            page_id: r.get(0),
            ns: r.get(1),
            title: r.get(2),
        })
        .collect();
    Ok((hits, more))
}

/// A page a full-text search found.
#[derive(Debug, Clone)]
pub struct TextHit {
    /// The page ID.
    pub page_id: i64,
    /// The namespace.
    pub ns: i32,
    /// The title within the namespace.
    pub title: String,
    /// Bytes of the latest text.
    pub len: Option<i32>,
    /// When it last changed.
    pub latest_at: Option<std::time::SystemTime>,
    /// How many pages matched in all.
    pub total: i64,
    /// The latest text, unless it is hidden (0023 §5) or not stored.
    pub text: Option<Vec<u8>>,
}

/// What a search of pages asks for.
#[derive(Debug, Clone)]
pub struct TextSearch<'a> {
    /// The namespaces to search, already narrowed by the index.
    pub namespaces: &'a [i32],
    /// The words, as `websearch_to_tsquery` reads them.
    pub words: &'a str,
    /// The text a title is matched against, as a prefix and exactly.
    pub title: &'a str,
    /// Match the words of the text.
    pub in_text: bool,
    /// Match the title.
    pub in_title: bool,
    /// At most this many.
    pub limit: i64,
}

/// The pages this viewer may read that match a search, by their words and by their title
/// (03 §11.2): an exact title first, then a title that begins with the text, then by
/// rank. A page whose latest text is hidden (0023 §5) is found by the words of its title
/// alone, the only ones its row has (0126 A69), and no text is read for it. That text is
/// the one its indexed words are of: a move's or an upload's page keeps an earlier record's
/// (0006 A78).
///
/// # Errors
///
/// The database's.
pub async fn text_hits<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    ask: &TextSearch<'_>,
) -> Result<Vec<TextHit>, Error> {
    if hidden.every_page() || ask.namespaces.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            concat!(
                "SELECT p.page_id, p.ns, p.title, p.len, p.latest_at, count(*) OVER (),
                        CASE WHEN h.text_hidden THEN NULL ELSE h.state END
                 FROM view.page p
                 LEFT JOIN view.page_text x ON x.tenant = p.tenant AND x.page_id = p.page_id
                 CROSS JOIN websearch_to_tsquery('simple', $3) q
                 LEFT JOIN LATERAL (
                     SELECT ",
                crate::stored_state!("r"),
                " AS state, ",
                crate::stored_text_hidden!("r"),
                " AS text_hidden
                     FROM view.entity_revision r
                     WHERE r.tenant = p.tenant AND r.entity_id = p.page_id::text
                     ORDER BY r.\"offset\" DESC LIMIT 1) h ON true
                 WHERE p.tenant = $1 AND p.ns = ANY($2) AND NOT p.is_redirect
                   AND ",
                crate::page_visible!("p", "$10", "$4"),
                "
                   AND (($8 AND x.tsv @@ q) OR ($9 AND lower(p.title) LIKE $5))
                 ORDER BY (lower(p.title) = $6) DESC, (lower(p.title) LIKE $5) DESC,
                          ts_rank('{0.1, 0.1, 0.1, 1.0}', x.tsv, q) DESC NULLS LAST,
                          p.ns, p.title COLLATE \"C\"
                 LIMIT $7"
            ),
            &[
                &tenant,
                &ask.namespaces,
                &ask.words,
                &hidden.page_ids(),
                &prefix_pattern(ask.title),
                &ask.title.to_lowercase(),
                &ask.limit,
                &ask.in_text,
                &ask.in_title,
                &hidden.namespace_list(),
            ],
        )
        .await?
        .iter()
        .map(|r| TextHit {
            page_id: r.get(0),
            ns: r.get(1),
            title: r.get(2),
            len: r.get(3),
            latest_at: r.get(4),
            total: r.get(5),
            text: r.get(6),
        })
        .collect())
}

/// The live titles of a namespace that are `base` or match the `LIKE` pattern `pattern`:
/// what a minted title must avoid. A write's read; it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn titles_taken<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    base: &str,
    pattern: &str,
) -> Result<Vec<String>, Error> {
    Ok(client
        .query(
            "SELECT title FROM view.page WHERE tenant = $1 AND ns = $2 AND NOT deleted
               AND (title = $3 OR title LIKE $4)",
            &[&tenant, &ns, &base, &pattern],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The page IDs of the tenant's talk pages that are above `above` and at most `to`. No record
/// has one of them in its header. An adoption's read of what was given out here (05 §7.4);
/// it answers no principal.
///
/// # Errors
///
/// The database's.
pub async fn talk_pages<C: PgClient>(
    client: &C,
    tenant: &str,
    above: i64,
    to: i64,
) -> Result<Vec<i64>, Error> {
    Ok(client
        .query(
            "SELECT page_id FROM view.page
              WHERE tenant = $1 AND page_id > $2 AND page_id <= $3
                AND content_model = 'triplespace-talk'
              ORDER BY page_id",
            &[&tenant, &above, &to],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// A page's namespace by its ID, a deleted page's included. A write's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn ns_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<i32>, Error> {
    Ok(client
        .query_opt(
            "SELECT ns FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The namespace, title and deleted flag of those of `ids` that are pages, each with its
/// ID. A Nuke's read of the pages its target wrote; the caller decides what its reader
/// may see of them.
///
/// # Errors
///
/// The database's.
pub async fn rows_of<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    ids: &[i64],
) -> Result<Vec<(i64, i32, String, bool)>, Error> {
    Ok(client
        .query(
            "SELECT page_id, ns, title, deleted FROM view.page
             WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// Those of the titles, given as parallel arrays of namespace and title, that a live page
/// with a revision holds, in order. An import's census of what it would overwrite.
///
/// # Errors
///
/// The database's.
pub async fn held_among<C: PgClient>(
    client: &C,
    tenant: &str,
    namespaces: &[i32],
    titles: &[String],
) -> Result<Vec<(i32, String)>, Error> {
    Ok(client
        .query(
            "SELECT t.ns, t.title FROM unnest($2::int[], $3::text[]) AS t(ns, title)
             JOIN view.page p ON p.tenant = $1 AND p.ns = t.ns AND p.title = t.title
             WHERE NOT p.deleted AND p.latest_offset IS NOT NULL
             ORDER BY t.ns, t.title",
            &[&tenant, &namespaces, &titles],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// The ID of the page under a title, a deleted one's included and a reservation's not: the
/// live page where there is one, else the last deleted. A write's read of its target, whose
/// chain the caller decides next.
///
/// # Errors
///
/// The database's.
pub async fn unreserved_id<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Option<i64>, Error> {
    Ok(client
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title COLLATE \"C\" = $3 AND NOT reserved
             ORDER BY deleted, page_id DESC LIMIT 1",
            &[&tenant, &ns, &title],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The live page with a revision under a title: its ID and content model. An import's
/// read of the page it would write over.
///
/// # Errors
///
/// The database's.
pub async fn live_with_model<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Option<(i64, Option<String>)>, Error> {
    Ok(client
        .query_opt(
            "SELECT page_id, content_model FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted AND latest_offset IS NOT NULL",
            &[&tenant, &ns, &title],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// The pages deleted under a title, newest first. An import's read of what it is not to
/// bring back, beside [`live_with_model`].
///
/// # Errors
///
/// The database's.
pub async fn deleted_under<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Vec<i64>, Error> {
    Ok(client
        .query(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title COLLATE \"C\" = $3 AND deleted
             ORDER BY page_id DESC",
            &[&tenant, &ns, &title],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// The page a redirect points at: `None` when the page is no redirect, `Some(None)` when
/// its target is no page here. A revert's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn redirect_target<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<Option<i64>>, Error> {
    Ok(client
        .query_opt(
            "SELECT target_page_id FROM view.redirect WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await?
        .map(|r| r.get(0)))
}

/// Whether a title is held by a live page or a reservation other than `page_id`.
///
/// # Errors
///
/// The database's.
pub async fn title_held_by_other<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
    page_id: i64,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted AND page_id <> $4",
            &[&tenant, &ns, &title, &page_id],
        )
        .await?
        .is_some())
}

/// A page's namespace and title by its ID, a deleted page's included. A revert's read of
/// its target.
///
/// # Errors
///
/// The database's.
pub async fn name_of<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    page_id: i64,
) -> Result<Option<(i32, String)>, Error> {
    Ok(client
        .query_opt(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

#[cfg(test)]
mod tests {
    use super::prefix_pattern;

    #[test]
    fn a_prefix_pattern_escapes_its_wildcards() {
        assert_eq!(prefix_pattern("50%_A\\"), "50\\%\\_a\\\\%");
    }
}
