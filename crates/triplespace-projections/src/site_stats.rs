//! Site statistics (0047 §9; 03 §4.10): a tenant's row of `view.site_stats`, which
//! serves `siprop=statistics`.
//!
//! The row is **view-derived**: [`rebuild_in`] counts from the `view` tables with
//! set-based SQL, never from the log. A read ([`read`]) returns the row, and rebuilds it
//! first where there is none or it is older than the caller's `max_age`; one rebuild
//! runs at a time for a tenant, and a read that finds one running returns the row as it
//! stands.
//!
//! **Public form** (09 §4.9). Nothing an anonymous reader could not see is counted: a
//! deleted page or entity, a page behind a read restriction, or an edit to either.
// not built yet (0047 §9): the deltas the write path would apply between scans, so the
// row is as old as `max_age` allows; `files`, which waits on files (0039); and the other
// readers of the row, `Special:Statistics`, the `NUMBEROF*` variables and `mw.site.stats`.

use std::time::Duration;

use deadpool_postgres::Pool;
use scatter_log_postgres::PgClient;

use crate::reports::Public;

fn sql(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => format!("site statistics: {}", db.message()),
        None => format!("site statistics: {e}"),
    }
}

/// How long an account counts as active after its last action: MediaWiki's
/// `$wgActiveUserDays`.
pub const ACTIVE_DAYS: i32 = 30;

/// A tenant's statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SiteStats {
    /// Pages in every namespace, entities' pages among them.
    pub pages: i64,
    /// Content pages: entities, and main-namespace pages with a link that are not
    /// redirects (MediaWiki's default `$wgArticleCountMethod`).
    pub articles: i64,
    /// Local revisions.
    pub edits: i64,
    /// Files.
    pub files: i64,
    /// Registered accounts.
    pub users: i64,
    /// Registered accounts that acted in the last [`ACTIVE_DAYS`] days.
    pub active_users: i64,
    /// Local entities.
    pub entities: i64,
    /// Members of `sysop` or `owner`, the tenant's and the instance's.
    pub admins: i64,
}

const COLUMNS: &str = "pages, articles, edits, files, users, active_users, entities, admins";

fn of_row(r: &tokio_postgres::Row) -> SiteStats {
    SiteStats {
        pages: r.get(0),
        articles: r.get(1),
        edits: r.get(2),
        files: r.get(3),
        users: r.get(4),
        active_users: r.get(5),
        entities: r.get(6),
        admins: r.get(7),
    }
}

/// Counts a tenant's statistics from `view` and writes its row, inside the caller's
/// unit of work.
///
/// # Errors
///
/// The database's.
pub async fn rebuild_in<C: crate::common::Partitions>(
    c: &C,
    tenant: &str,
) -> Result<SiteStats, String> {
    let public = Public::of(c, tenant).await?;
    let row = c
        .query_one(
            &format!(
                "WITH
                 vis AS (SELECT p.page_id, p.ns, p.is_redirect FROM view.page p
                         WHERE p.tenant = $1 AND {visible}),
                 ent AS (SELECT e.page_id, e.id FROM view.entity e
                         WHERE e.tenant = $1 AND NOT e.deleted AND e.local_offset IS NOT NULL
                           AND NOT (e.id = ANY($4)) AND NOT {typed} AND NOT $7),
                 counted AS (SELECT
                   (SELECT count(*) FROM vis)
                     + (SELECT count(*) FROM ent x
                        WHERE NOT EXISTS (SELECT 1 FROM vis v WHERE v.page_id = x.page_id)) AS pages,
                   (SELECT count(*) FROM vis v
                     WHERE v.ns = 0 AND NOT v.is_redirect
                       AND NOT EXISTS (SELECT 1 FROM ent x WHERE x.page_id = v.page_id)
                       AND EXISTS (SELECT 1 FROM view.page_link l
                                   WHERE l.tenant = $1 AND l.from_page = v.page_id))
                     + (SELECT count(*) FROM ent) AS articles,
                   (SELECT count(*) FROM view.activity a
                     WHERE a.tenant = $1 AND a.kind = 'edit'
                       AND ((a.target_kind = 2 AND EXISTS
                              (SELECT 1 FROM vis v WHERE v.page_id::text = a.target_id))
                         OR (a.target_kind = 1 AND EXISTS
                              (SELECT 1 FROM ent x WHERE x.id = a.target_id)))) AS edits,
                   (SELECT count(*) FROM view.actor u
                     WHERE u.tenant = $1 AND u.kind = 'registered' AND u.status <> 'pending') AS users,
                   (SELECT count(DISTINCT a.actor_key) FROM view.activity a
                      JOIN view.actor u ON u.tenant = a.tenant AND u.actor_key = a.actor_key
                     WHERE a.tenant = $1 AND a.kind IN ('edit', 'log') AND u.kind = 'registered'
                       AND a.time > now() - make_interval(days => $5)) AS active_users,
                   (SELECT count(*) FROM ent) AS entities,
                   (SELECT count(DISTINCT m.actor_key) FROM view.membership m
                     WHERE m.tenant IN ($1, '') AND m.\"group\" IN ('sysop', 'owner')
                       AND (m.expires IS NULL
                            OR m.expires > (extract(epoch FROM now()) * 1000000)::bigint)) AS admins)
                 INSERT INTO view.site_stats AS s
                   (tenant, pages, articles, edits, files, users, active_users, entities, admins, computed_at)
                 SELECT $1, pages, articles, edits, 0, users, active_users, entities, admins, now()
                 FROM counted
                 ON CONFLICT (tenant) DO UPDATE SET
                   pages = EXCLUDED.pages, articles = EXCLUDED.articles, edits = EXCLUDED.edits,
                   files = EXCLUDED.files, users = EXCLUDED.users,
                   active_users = EXCLUDED.active_users, entities = EXCLUDED.entities,
                   admins = EXCLUDED.admins, computed_at = EXCLUDED.computed_at
                 RETURNING {COLUMNS}",
                visible = crate::page_visible!("p", "$2", "$3"),
                typed = crate::acl_read::row_of_type("e", "$6"),
            ),
            &[
                &tenant,
                &public.namespaces,
                &public.pages,
                &public.entities,
                &ACTIVE_DAYS,
                &public.entity_types,
                &public.local_graph,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(of_row(&row))
}

/// A tenant's statistics, counted again first where the row is missing or older than
/// `max_age`. One count runs at a time for a tenant: a read that finds another running
/// returns the row as it stands, or zeros where there is none yet.
///
/// # Errors
///
/// The database's.
pub async fn read(pool: &Pool, tenant: &str, max_age: Duration) -> Result<SiteStats, String> {
    // The request's connection ([`triplespace_db::lease`]), and the count a transaction
    // on it rather than on a second connection from the pool.
    let conn = triplespace_db::lease::get(pool)
        .await
        .map_err(|e| e.to_string())?;
    let fresh = conn
        .query_opt(
            &format!(
                "SELECT {COLUMNS}, computed_at > now() - make_interval(secs => $2)
                 FROM view.site_stats WHERE tenant = $1"
            ),
            &[&tenant, &max_age.as_secs_f64()],
        )
        .await
        .map_err(|e| sql(&e))?;
    let held = fresh.as_ref().map(of_row);
    if let (Some(stats), Some(true)) = (held, fresh.as_ref().map(|r| r.get::<_, bool>(8))) {
        return Ok(stats);
    }
    // A unit of work open on the connection already: the row as it stands, as when
    // another count is running.
    if !conn.begin().await.map_err(|e| sql(&e))? {
        return Ok(held.unwrap_or_default());
    }
    let counted = async {
        let mine: bool = conn
            .query_one(
                "SELECT pg_try_advisory_xact_lock(hashtextextended('site_stats:' || $1, 0))",
                &[&tenant],
            )
            .await
            .map_err(|e| sql(&e))?
            .get(0);
        if !mine {
            return Ok(None);
        }
        rebuild_in(&**conn, tenant).await.map(Some)
    }
    .await;
    // Rolled back where nothing was counted: the lock was all it took.
    let commit = matches!(counted, Ok(Some(_)));
    let ended = conn.finish(commit).await.map_err(|e| sql(&e));
    let counted = counted?;
    ended?;
    Ok(counted.unwrap_or_else(|| held.unwrap_or_default()))
}
