//! Reports (0047 §4; 21 §2; 03 §4.10, §6.1): the catalogue of the reports this build
//! serves, the `report` projection that keeps the projection-backed ones, and the reads
//! that serve every one of them.
//!
//! **Two backings.** An `index` report has no rows of its own: it is a paged query over a
//! `view` table, read live. A `projection` report's rows are `view.report_entry`, kept by
//! the `report` projection, a **view-derived** projection (03 §6.1):
//!
//! - **A build** ([`rebuild`]) scans the `view` tables each report reads, with set-based
//!   SQL, and replaces the tenant's entries. It is never a replay of the log.
//! - **Incremental upkeep** follows "the page projection's row changes" (0047 §4.3) through
//!   `ops.projection_work`: the page projection queues a key for every title and category
//!   a page write touches (its own title, old and new on a move; every link target it
//!   dropped or added; every category it left or joined), and the ACL projection queues a
//!   page's key, or the whole tenant's for a wider restriction ([`queue`]). The generic
//!   worker ([`scatter_projection::Worker`]) drives [`ReportConsumer`], which recomputes
//!   only those keys ([`recompute_title`], [`recompute_category`]), in no write's
//!   transaction; a `tenant` key is a rebuild. A read never applies queued work: the
//!   report's state says how much is waiting.
//! - **While a restriction's work waits, a report is read as a build would make it**
//!   ([`restriction_waits`]; 0047 §4.5; 0126 A51): the stored entries may name or count what
//!   the restriction hides, so [`read`] runs the report's one query over `view` under the
//!   restrictions as they stand, and [`state`] gives no count of the entries. That work is
//!   marked as it is queued ([`queue_restricting`]), and the worker never gives it up: it
//!   goes on trying it, at growing intervals (03 §6.1; 0126 A75).
//! - **A stored entry is given only while something public names it** ([`read`]; 0126 A80).
//!   What waits, was given up on or was thrown away does not say what the entries still
//!   name, so each entry read is held against `view` as it stands.
//! - **An erasure recomputes its keys itself** (`recompute`; 03 §9.6; 0126 A7), in the
//!   unit of work that takes the rows, so no report lists a title or a category that only
//!   an erased text named once the erasure answers. What still waits in the queue by title
//!   or category goes with it (`unname_queued`; 0126 A57), and no pass of the worker and
//!   no build runs beside it (0126 A80).
//! - **Off until built.** A tenant's reports are on once `view.report_state` has rows for
//!   it. Until then no edit queues anything, so an adoption or a bulk load costs the write
//!   path one guarded statement per page record and no rows; the first read builds
//!   ([`ensure_built`]). A hiding queues its one row, or the keys of the text it hides, all
//!   the same, for the build that may be under way (0126 A80).
//!
//! The rebuild and the per-key recompute are two implementations of each report's
//! condition; the tests hold them to the same answer.
//!
//! **Keys.** An entry's key is a title as `view.page_link` writes one, `{ns}:{title}`, so a
//! category's is `14:{name}`. Work keys are `title:{ns}:{title}`, `category:{name}`,
//! `page:{id}` (a page whose visibility changed: its title, subpages, the threads homed
//! on them, and the link targets and categories of each) and `tenant` (rebuild).
//!
//! **Public form** (0047 §4.5). Entries never list what an anonymous reader could not
//! see: a deleted page, a page behind a read restriction (its namespace's, a set's, its
//! own), and links and memberships from such pages are not counted. A private tenant's or
//! a restricted `pages` graph's reports are built as for a member, since the report page
//! itself is then behind that restriction ([`Public`]).
//!
//! **Not yet:** batch mode and the instance `reports` configuration (0047 §4.3), widening
//! to mirror graphs (§4.2), and the reports that need transclusions, files, sitelinks or
//! entity composition events. `LonelyPages` counts links only until transclusions are
//! projected.

use std::collections::BTreeSet;

use deadpool_postgres::Pool;
use scatter_log_postgres::PgClient;
use scatter_projection::{Backend, BoxFuture, Consumer};
use serde_json::{Value, json};

use crate::backend::PgCx;

fn sql(e: &tokio_postgres::Error) -> String {
    format!("reports: {}", crate::common::describe(e))
}

/// The projection's name in `ops.projection_work` and lag reports.
pub const PROJECTION: &str = "report";

/// The only graph scope this build computes (0047 §4.2).
pub const LOCAL: &str = "local";

/// How a report is served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backing {
    /// A live query over a `view` table.
    Index,
    /// Rows in `view.report_entry`.
    Projection,
}

impl Measure {
    /// As the API reports it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Count => "count",
            Self::Bytes => "bytes",
            Self::Time => "time",
            Self::Url => "url",
        }
    }
}

impl Backing {
    /// As the registry writes it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Projection => "projection",
        }
    }
}

/// What a report's value is, for its readers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    /// No value: an alphabetical list.
    None,
    /// A count: links, members, categories, revisions.
    Count,
    /// A size in bytes.
    Bytes,
    /// A time.
    Time,
    /// A page's normalized URL.
    Url,
}

/// A report this build serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// The registry's `name`.
    pub name: &'static str,
    /// The registry's `mediawiki_name`, which `list=querypage` also accepts.
    pub mediawiki_name: Option<&'static str>,
    /// Its backing.
    pub backing: Backing,
    /// What its value measures.
    pub value: Measure,
}

const fn report(
    name: &'static str,
    mediawiki_name: Option<&'static str>,
    backing: Backing,
    value: Measure,
) -> Report {
    Report {
        name,
        mediawiki_name,
        backing,
        value,
    }
}

/// The reports this build serves, in the registry's spelling.
pub const REPORTS: &[Report] = &[
    // Projection-backed: links and categories.
    report(
        "WantedPages",
        Some("Wantedpages"),
        Backing::Projection,
        Measure::Count,
    ),
    report(
        "WantedCategories",
        Some("Wantedcategories"),
        Backing::Projection,
        Measure::Count,
    ),
    report(
        "MostLinkedPages",
        Some("Mostlinked"),
        Backing::Projection,
        Measure::Count,
    ),
    report(
        "MostLinkedCategories",
        Some("Mostlinkedcategories"),
        Backing::Projection,
        Measure::Count,
    ),
    report(
        "MostCategories",
        Some("Mostcategories"),
        Backing::Projection,
        Measure::Count,
    ),
    report(
        "DeadendPages",
        Some("Deadendpages"),
        Backing::Projection,
        Measure::None,
    ),
    report(
        "LonelyPages",
        Some("Lonelypages"),
        Backing::Projection,
        Measure::None,
    ),
    report(
        "UncategorizedPages",
        Some("Uncategorizedpages"),
        Backing::Projection,
        Measure::None,
    ),
    report(
        "UncategorizedCategories",
        Some("Uncategorizedcategories"),
        Backing::Projection,
        Measure::None,
    ),
    report(
        "UncategorizedTemplates",
        Some("Uncategorizedtemplates"),
        Backing::Projection,
        Measure::None,
    ),
    report(
        "UnusedCategories",
        Some("Unusedcategories"),
        Backing::Projection,
        Measure::None,
    ),
    // Index-backed: redirects, page columns, properties.
    report(
        "ListRedirects",
        Some("Listredirects"),
        Backing::Index,
        Measure::None,
    ),
    report("BrokenRedirects", None, Backing::Index, Measure::None),
    report("DoubleRedirects", None, Backing::Index, Measure::None),
    report(
        "ShortPages",
        Some("Shortpages"),
        Backing::Index,
        Measure::Bytes,
    ),
    report(
        "LongPages",
        Some("Longpages"),
        Backing::Index,
        Measure::Bytes,
    ),
    report(
        "AncientPages",
        Some("Ancientpages"),
        Backing::Index,
        Measure::Time,
    ),
    report(
        "FewestRevisions",
        Some("Fewestrevisions"),
        Backing::Index,
        Measure::Count,
    ),
    report(
        "MostRevisions",
        Some("Mostrevisions"),
        Backing::Index,
        Measure::Count,
    ),
    report("ListProperties", None, Backing::Index, Measure::None),
    report("SitelinkConflicts", None, Backing::Index, Measure::Url),
    report("DeniedSitelinks", None, Backing::Index, Measure::Url),
];

/// The report a name names: the registry name or MediaWiki's, either case.
#[must_use]
pub fn by_name(name: &str) -> Option<&'static Report> {
    REPORTS.iter().find(|r| {
        r.name.eq_ignore_ascii_case(name)
            || r.mediawiki_name
                .is_some_and(|m| m.eq_ignore_ascii_case(name))
    })
}

/// The projection-backed reports.
fn projection_reports() -> impl Iterator<Item = &'static Report> {
    REPORTS.iter().filter(|r| r.backing == Backing::Projection)
}

/// What an anonymous reader cannot see, for the public form of entries (0047 §4.5): the
/// hidden namespaces, pages and entities, the entity types whose namespace is hidden, and
/// whether the `local` graph is, which holds every entity these readers count or list. A
/// tenant-wide or `pages`-graph restriction is not applied here; the report page is behind
/// it instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Public {
    /// Hidden namespaces.
    pub namespaces: Vec<i32>,
    /// Hidden pages.
    pub pages: Vec<i64>,
    /// Hidden entities.
    pub entities: Vec<String>,
    /// The entity types whose namespace is hidden (`view.entity.type`).
    pub entity_types: Vec<String>,
    /// Whether the `local` graph is restricted: no local entity is public then.
    pub local_graph: bool,
}

impl Public {
    /// The anonymous reader's hidden set in a tenant, now.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn of<C: crate::common::Partitions>(
        client: &C,
        tenant: &str,
    ) -> Result<Self, String> {
        let now = scatter_actors::Timestamp(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
        );
        let h = crate::acl_read::hidden(client, tenant, &crate::acl_read::public(), now).await?;
        Ok(Self {
            namespaces: h.namespaces.iter().copied().collect(),
            pages: h.page_ids(),
            entities: h.entities.iter().cloned().collect(),
            entity_types: h.entity_types(),
            local_graph: h.graphs.contains("local"),
        })
    }
}

// --- Queueing -----------------------------------------------------------------------

/// Queues report work for a record's keys, if the tenant's reports are on. One statement;
/// nothing is written for a tenant whose reports have never been built. A write that
/// crosses the first build may find them off and commit once the build has read `view`: an
/// entry it changes is then as the build made it until its key is queued again, and names
/// nothing for that ([`read`]).
///
/// # Errors
///
/// The database's.
pub async fn queue(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
    keys: &BTreeSet<String>,
) -> Result<(), String> {
    put_work(cx, tenant, partition, offset, keys, false).await
}

/// [`queue`] for the keys of something hidden or shown again: until each of them is
/// applied the stored entries may count what is hidden, so the reports are read live
/// ([`restriction_waits`]) and the worker does not give the keys up (0126 A51, A75). They
/// are queued whether or not the reports are on: the first build may be reading `view`
/// while this unit of work is open, and store what it hides. Where they are off the worker
/// has nothing to compute and takes the row away (0126 A80).
///
/// # Errors
///
/// The database's.
pub async fn queue_restricting(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
    keys: &BTreeSet<String>,
) -> Result<(), String> {
    put_work(cx, tenant, partition, offset, keys, true).await
}

async fn put_work(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
    keys: &BTreeSet<String>,
    restricts: bool,
) -> Result<(), String> {
    if keys.is_empty() {
        return Ok(());
    }
    let keys: Vec<&String> = keys.iter().collect();
    cx.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key, restricts)
         SELECT $1, $2, $3, $4, k, $6 FROM unnest($5::text[]) k
         WHERE $6 OR EXISTS (SELECT 1 FROM view.report_state WHERE tenant = $2)",
        &[
            &PROJECTION,
            &tenant,
            &scatter_log_postgres::ids::partition_to_db(partition),
            &i64::try_from(offset).map_err(|e| e.to_string())?,
            &keys,
            &restricts,
        ],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// Whether work that a restriction or a hiding queued for a tenant's reports waits for the
/// worker ([`queue_restricting`]): a page's key or the tenant's, and the titles and
/// categories a hidden text named. The tenant's is queued by an erasure too, in place of
/// the work that named titles and categories (`unname_queued`; 0126 A57), and the reports
/// are read the same way while it waits. The stored entries may name what a restriction
/// hides, a wanted title or a category of a page made confidential among it. The
/// worker takes the keys off the queue as it commits the entries, so a reader who finds
/// none reads entries that work has reached (0126 A51). Work that keeps failing goes on
/// waiting, and the reports are read live until it is applied (0126 A75). An entry left for
/// another reason names nothing hidden either, since each is read with whether something
/// public names it ([`read`]; 0126 A80).
///
/// # Errors
///
/// The database's.
pub async fn restriction_waits<C: PgClient>(c: &C, tenant: &str) -> Result<bool, String> {
    Ok(c.query_opt(
        "SELECT 1 FROM ops.projection_work
          WHERE projection = $1 AND tenant = $2 AND restricts
          LIMIT 1",
        &[&PROJECTION, &tenant],
    )
    .await
    .map_err(|e| sql(&e))?
    .is_some())
}

/// The work keys a page reaches, for an erasure that is about to take its rows
/// ([`recompute`]): its title, its link targets and its categories. None for a tenant
/// whose reports have never been built.
///
/// # Errors
///
/// The database's.
pub(crate) async fn keys_of_page(
    cx: &PgCx,
    tenant: &str,
    page_id: i64,
) -> Result<BTreeSet<String>, String> {
    if !is_on(cx, tenant).await? {
        return Ok(BTreeSet::new());
    }
    expand_page(cx, tenant, page_id).await
}

/// Recomputes work keys in the caller's unit of work, if the tenant's reports are on
/// (03 §9.6; 0126 A7). An erasure's keys are not queued for the worker as a page write's
/// are ([`queue`]): until the worker ran, a report would still list a title that only the
/// erased text named.
///
/// # Errors
///
/// The database's.
pub(crate) async fn recompute(
    cx: &PgCx,
    tenant: &str,
    keys: &BTreeSet<String>,
) -> Result<(), String> {
    if keys.is_empty() || !is_on(cx, tenant).await? {
        return Ok(());
    }
    let public = Public::of(cx, tenant).await?;
    for k in keys {
        apply_key(cx, tenant, &public, k).await?;
    }
    Ok(())
}

/// The work key that computes every report of the tenant again.
const TENANT_KEY: &str = "tenant";

/// Waits until nothing computes the tenant's reports, and keeps the worker and every build
/// out until the unit of work ends: the lock the worker takes for a pass
/// ([`scatter_projection::Backend::lock_tenant`]), which leaves a tenant whose lock is held
/// to its next pass.
async fn hold<C: PgClient>(c: &C, tenant: &str) -> Result<(), String> {
    c.execute(
        "SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))",
        &[&PROJECTION, &tenant],
    )
    .await
    .map(|_| ())
    .map_err(|e| sql(&e))
}

/// Takes from the queue what the tenant's waiting rows name of the text of its pages, for
/// an erasure of one (03 §9.6; 0126 A57). A title's key and a category's are queued by the
/// revision that names it and by the edit that no longer does, so an erasure finds no row
/// of them from its own keys: each such row, waiting or given up on, goes, and one row
/// that computes every report again stands for them all. The worker, not the erasure,
/// then reads all of the tenant's pages once, and only where such a row waited.
///
/// The erasure first waits for the pass or the build of the tenant's reports that is under
/// way, and none begins until it has ended ([`hold`]; 0126 A80). One that crossed it would
/// read the pages as they were before the erasure and store, after the erasure had computed
/// the entries it changes ([`recompute`]), a title that only the erased text named. So this
/// is called before the erasure writes a row of the views, for some of which a pass waits
/// (`crate::threads::link_again`), and neither waits for the other in turn (03 §9.10).
///
/// The rows are deleted and not changed in place: a worker that failed and records its
/// error afterwards ([`crate::PgBackend`]'s `fail`) then finds no row of theirs to write it
/// on.
///
/// # Errors
///
/// The database's.
pub(crate) async fn unname_queued(cx: &PgCx, tenant: &str) -> Result<(), String> {
    hold(cx, tenant).await?;
    cx.execute(
        "WITH named AS (
             DELETE FROM ops.projection_work
             WHERE projection = $1 AND tenant = $2
               AND (key LIKE 'title:%' OR key LIKE 'category:%')
             RETURNING 1
         )
         INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key, restricts)
         SELECT $1, $2, 0, 0, $3, true WHERE EXISTS (SELECT 1 FROM named)",
        &[&PROJECTION, &tenant, &TENANT_KEY],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// The work key of a title.
#[must_use]
pub fn title_key(ns: i32, title: &str) -> String {
    format!("title:{ns}:{title}")
}

/// The work key of a category.
#[must_use]
pub fn category_key(name: &str) -> String {
    format!("category:{name}")
}

// --- Per-key recompute ----------------------------------------------------------------

/// The page a title has, for a recompute: one that stands, as the build's `alive` has it, a
/// thread with its home. Visible means an anonymous reader may read it.
struct PageAt {
    page_id: i64,
    is_redirect: bool,
    visible: bool,
}

async fn page_at<C: PgClient>(
    c: &C,
    tenant: &str,
    public: &Public,
    ns: i32,
    title: &str,
) -> Result<Option<PageAt>, String> {
    let row = c
        .query_opt(
            concat!(
                "SELECT page_id, is_redirect, ",
                crate::page_visible!("view.page", "$4", "$5"),
                " AS visible
                 FROM view.page
                 WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted
                   AND latest_offset IS NOT NULL AND ",
                crate::home_stands!("view.page"),
            ),
            &[&tenant, &ns, &title, &public.namespaces, &public.pages],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.map(|r| PageAt {
        page_id: r.get(0),
        is_redirect: r.get(1),
        visible: r.get(2),
    }))
}

/// Visible pages linking to a title: the pages a build counts, so a thread's links go with
/// its talk page when that is deleted (21 §2.5; 0047 A47).
async fn incoming<C: PgClient>(
    c: &C,
    tenant: &str,
    public: &Public,
    key: &str,
) -> Result<i64, String> {
    let row = c
        .query_one(
            concat!(
                "SELECT COUNT(DISTINCT l.from_page) FROM view.page_link l
                 JOIN view.page s ON s.tenant = l.tenant AND s.page_id = l.from_page
                 WHERE l.tenant = $1 AND l.target_kind = 6 AND l.target_id = $2 AND ",
                crate::page_visible!("s", "$3", "$4"),
            ),
            &[&tenant, &key, &public.namespaces, &public.pages],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.get(0))
}

async fn put<C: PgClient>(
    c: &C,
    tenant: &str,
    report: &str,
    key: &str,
    listed: bool,
    sort: Option<i64>,
) -> Result<(), String> {
    match listed.then_some(sort) {
        Some(sort) => {
            let (ns, title) = key.split_once(':').unwrap_or(("0", key));
            let detail = json!({"ns": ns.parse::<i64>().unwrap_or(0), "title": title});
            c.execute(
                "INSERT INTO view.report_entry (tenant, report, scope, key, sort_value, detail)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (tenant, report, scope, key)
                 DO UPDATE SET sort_value = EXCLUDED.sort_value, detail = EXCLUDED.detail",
                &[&tenant, &report, &LOCAL, &key, &sort, &detail],
            )
            .await
            .map_err(|e| sql(&e))?;
        }
        None => {
            c.execute(
                "DELETE FROM view.report_entry
                 WHERE tenant = $1 AND report = $2 AND scope = $3 AND key = $4",
                &[&tenant, &report, &LOCAL, &key],
            )
            .await
            .map_err(|e| sql(&e))?;
        }
    }
    Ok(())
}

/// Recomputes every title-keyed entry for one title: whether it is wanted or most linked,
/// and, for the visible page holding it, whether it is a dead end, lonely, uncategorized,
/// or in many categories. A category page's title also recomputes its category.
///
/// # Errors
///
/// The database's.
pub async fn recompute_title<C: PgClient>(
    c: &C,
    tenant: &str,
    public: &Public,
    ns: i32,
    title: &str,
) -> Result<(), String> {
    let key = format!("{ns}:{title}");
    let page = page_at(c, tenant, public, ns, title).await?;
    let links_in = incoming(c, tenant, public, &key).await?;
    let wanted = page.is_none() && ns >= 0 && links_in > 0;
    put(c, tenant, "WantedPages", &key, wanted, Some(links_in)).await?;
    let most = links_in > 1 && page.as_ref().is_none_or(|p| p.visible);
    put(c, tenant, "MostLinkedPages", &key, most, Some(links_in)).await?;

    let (mut deadend, mut lonely, mut uncat, mut cats_n) = (false, false, false, 0i64);
    if let Some(p) = page.as_ref().filter(|p| p.visible) {
        let row = c
            .query_one(
                "SELECT (SELECT COUNT(*) FROM view.page_link WHERE tenant = $1 AND from_page = $2),
                        (SELECT COUNT(DISTINCT category) FROM view.page_category
                          WHERE tenant = $1 AND page_id = $2)",
                &[&tenant, &p.page_id],
            )
            .await
            .map_err(|e| sql(&e))?;
        let (out, cats): (i64, i64) = (row.get(0), row.get(1));
        let content = ns == 0 && !p.is_redirect;
        deadend = content && out == 0;
        lonely = content && links_in == 0;
        uncat = !p.is_redirect && cats == 0;
        cats_n = cats;
    }
    put(c, tenant, "DeadendPages", &key, deadend, None).await?;
    put(c, tenant, "LonelyPages", &key, lonely, None).await?;
    put(
        c,
        tenant,
        "UncategorizedPages",
        &key,
        uncat && ns == 0,
        None,
    )
    .await?;
    put(
        c,
        tenant,
        "UncategorizedCategories",
        &key,
        uncat && ns == 14,
        None,
    )
    .await?;
    put(
        c,
        tenant,
        "UncategorizedTemplates",
        &key,
        uncat && ns == 10,
        None,
    )
    .await?;
    put(c, tenant, "MostCategories", &key, cats_n > 1, Some(cats_n)).await?;
    if ns == 14 {
        recompute_category(c, tenant, public, title).await?;
    }
    Ok(())
}

/// Recomputes one category's entries: wanted (members, no page), most linked (members),
/// unused (a page, no members).
///
/// # Errors
///
/// The database's.
pub async fn recompute_category<C: PgClient>(
    c: &C,
    tenant: &str,
    public: &Public,
    name: &str,
) -> Result<(), String> {
    let key = format!("14:{name}");
    let members: i64 = c
        .query_one(
            concat!(
                "SELECT COUNT(DISTINCT m.page_id) FROM view.page_category m
                 JOIN view.page s ON s.tenant = m.tenant AND s.page_id = m.page_id
                 WHERE m.tenant = $1 AND m.category = $2 AND ",
                crate::page_visible!("s", "$3", "$4"),
            ),
            &[&tenant, &name, &public.namespaces, &public.pages],
        )
        .await
        .map_err(|e| sql(&e))?
        .get(0);
    let page = page_at(c, tenant, public, 14, name).await?;
    let wanted = page.is_none() && members > 0;
    put(c, tenant, "WantedCategories", &key, wanted, Some(members)).await?;
    let most = members > 0 && page.as_ref().is_none_or(|p| p.visible);
    put(c, tenant, "MostLinkedCategories", &key, most, Some(members)).await?;
    let unused = page.as_ref().is_some_and(|p| p.visible && !p.is_redirect) && members == 0;
    put(c, tenant, "UnusedCategories", &key, unused, None).await?;
    Ok(())
}

/// The keys a page whose visibility changed reaches: its title and its subpages', their
/// talk pages' (0047 A48), the titles of the threads all of them are home to, and the link targets and categories of
/// all of them. A thread is hidden and shown with its home (09 §4.4) and is a page of
/// its own, whose posts link and are categorised under its own ID: without it a report
/// went on listing a title that only a thread behind the restriction links to (21 §2.5;
/// 0047 A47).
async fn expand_page<C: PgClient>(
    c: &C,
    tenant: &str,
    page_id: i64,
) -> Result<BTreeSet<String>, String> {
    let mut keys = BTreeSet::new();
    let Some(row) = c
        .query_opt(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page_id],
        )
        .await
        .map_err(|e| sql(&e))?
    else {
        return Ok(keys);
    };
    let (ns, title): (i32, String) = (row.get(0), row.get(1));
    let rows = c
        .query(
            "SELECT p.page_id, p.ns, p.title FROM view.page p
             WHERE p.tenant = $1 AND p.ns = $2 AND (p.title = $3 OR p.title LIKE $4)",
            &[&tenant, &ns, &title, &format!("{}/%", like_escape(&title))],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut ids: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    for r in &rows {
        keys.insert(title_key(r.get(1), &r.get::<_, String>(2)));
    }
    // Their talk pages, which a restriction may take with them (09 §4.4), and so the
    // threads those are home to, below. One a restriction left alone is worked out
    // again to what it was.
    let subjects: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let talk = c
        .query(
            "SELECT p.page_id, p.ns, p.title FROM view.talk_page k
             JOIN view.page p ON p.tenant = k.tenant AND p.page_id = k.page_id
             WHERE k.tenant = $1 AND k.target_kind = 1 AND k.target_id = ANY($2)
               AND p.page_id <> ALL($3)",
            &[&tenant, &subjects, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &talk {
        ids.push(r.get(0));
        keys.insert(title_key(r.get(1), &r.get::<_, String>(2)));
    }
    let threads = c
        .query(
            "SELECT p.page_id, p.ns, p.title FROM view.thread t
             JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.page_id
             WHERE t.tenant = $1 AND t.talk_page_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &threads {
        ids.push(r.get(0));
        keys.insert(title_key(r.get(1), &r.get::<_, String>(2)));
    }
    for r in c
        .query(
            "SELECT target_id FROM view.page_link
             WHERE tenant = $1 AND from_page = ANY($2) AND target_kind = 6",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?
    {
        keys.insert(format!("title:{}", r.get::<_, String>(0)));
    }
    for r in c
        .query(
            "SELECT DISTINCT category FROM view.page_category WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?
    {
        keys.insert(category_key(&r.get::<_, String>(0)));
    }
    Ok(keys)
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Recomputes one work key.
async fn apply_key<C: PgClient>(
    c: &C,
    tenant: &str,
    public: &Public,
    key: &str,
) -> Result<(), String> {
    if let Some(rest) = key.strip_prefix("title:") {
        if let Some((ns, title)) = rest.split_once(':')
            && let Ok(ns) = ns.parse::<i32>()
        {
            recompute_title(c, tenant, public, ns, title).await?;
        }
    } else if let Some(name) = key.strip_prefix("category:") {
        recompute_category(c, tenant, public, name).await?;
    }
    Ok(())
}

// --- Builds --------------------------------------------------------------------------

/// The set-based queries of a build: `(report, SQL)`, each selecting `(key, sort_value)`
/// with `$1` the tenant, `$2` the hidden namespaces and `$3` the hidden pages.
const BUILD: &[(&str, &str)] = &[
    (
        "WantedPages",
        "SELECT i.key, i.n FROM incoming i
         WHERE split_part(i.key, ':', 1)::int >= 0
           AND NOT EXISTS (SELECT 1 FROM alive a WHERE a.key = i.key)",
    ),
    (
        "MostLinkedPages",
        "SELECT i.key, i.n FROM incoming i
         WHERE i.n > 1 AND (NOT EXISTS (SELECT 1 FROM alive a WHERE a.key = i.key)
                            OR EXISTS (SELECT 1 FROM vis v WHERE v.key = i.key))",
    ),
    (
        "DeadendPages",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 0 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM view.page_link l WHERE l.tenant = $1 AND l.from_page = v.page_id)",
    ),
    (
        "LonelyPages",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 0 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM incoming i WHERE i.key = v.key)",
    ),
    (
        "UncategorizedPages",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 0 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM view.page_category c WHERE c.tenant = $1 AND c.page_id = v.page_id)",
    ),
    (
        "UncategorizedCategories",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 14 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM view.page_category c WHERE c.tenant = $1 AND c.page_id = v.page_id)",
    ),
    (
        "UncategorizedTemplates",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 10 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM view.page_category c WHERE c.tenant = $1 AND c.page_id = v.page_id)",
    ),
    (
        "MostCategories",
        "SELECT v.key, n FROM vis v
         JOIN LATERAL (SELECT COUNT(DISTINCT c.category) AS n FROM view.page_category c
                       WHERE c.tenant = $1 AND c.page_id = v.page_id) x ON true
         WHERE n > 1",
    ),
    (
        "WantedCategories",
        "SELECT '14:' || m.category, m.n FROM members m
         WHERE NOT EXISTS (SELECT 1 FROM alive a WHERE a.key = '14:' || m.category)",
    ),
    (
        "MostLinkedCategories",
        "SELECT '14:' || m.category, m.n FROM members m
         WHERE NOT EXISTS (SELECT 1 FROM alive a WHERE a.key = '14:' || m.category)
            OR EXISTS (SELECT 1 FROM vis v WHERE v.key = '14:' || m.category)",
    ),
    (
        "UnusedCategories",
        "SELECT v.key, NULL::bigint FROM vis v
         WHERE v.ns = 14 AND NOT v.is_redirect
           AND NOT EXISTS (SELECT 1 FROM members m WHERE m.category = v.title)",
    ),
];

/// The query of [`BUILD`] that makes `report`'s entries.
fn build_of(report: &Report) -> Option<&'static str> {
    BUILD
        .iter()
        .find(|(name, _)| *name == report.name)
        .map(|(_, select)| *select)
}

/// The common tables of a build's queries.
const BUILD_WITH: &str = concat!(
    "WITH
  alive AS (SELECT ns::text || ':' || title AS key FROM view.page
            WHERE tenant = $1 AND NOT deleted AND latest_offset IS NOT NULL
              AND ",
    crate::home_stands!("view.page"),
    "),
  vis AS (SELECT page_id, ns, title, is_redirect, ns::text || ':' || title AS key FROM view.page
          WHERE tenant = $1 AND ",
    crate::page_visible!("view.page", "$2", "$3"),
    "),
  incoming AS (SELECT l.target_id AS key, COUNT(DISTINCT l.from_page) AS n
               FROM view.page_link l JOIN vis s ON s.page_id = l.from_page
               WHERE l.tenant = $1 AND l.target_kind = 6 GROUP BY l.target_id),
  members AS (SELECT c.category, COUNT(DISTINCT c.page_id) AS n
              FROM view.page_category c JOIN vis s ON s.page_id = c.page_id
              WHERE c.tenant = $1 GROUP BY c.category)
"
);

/// Rebuilds every projection-backed report of a tenant from `view`, in one transaction,
/// and records each report's state. The named operation "rebuild projection `report` for
/// tenant T from `view`" (03 §6.1).
///
/// # Errors
///
/// The database's.
pub async fn rebuild(pool: &Pool, tenant: &str) -> Result<u64, String> {
    // On the request's connection ([`triplespace_db::lease`]) where no unit of work is
    // open on it; otherwise on one of its own.
    let conn = triplespace_db::lease::get(pool)
        .await
        .map_err(|e| e.to_string())?;
    if conn.begin().await.map_err(|e| sql(&e))? {
        let built = rebuild_in(&conn, tenant).await;
        let ended = conn.finish(built.is_ok()).await.map_err(|e| sql(&e));
        let n = built?;
        ended?;
        return Ok(n);
    }
    drop(conn);
    let mut conn = pool.get().await.map_err(|e| e.to_string())?;
    let tx = conn.transaction().await.map_err(|e| sql(&e))?;
    let n = rebuild_in(&*tx, tenant).await?;
    tx.commit().await.map_err(|e| sql(&e))?;
    Ok(n)
}

/// The rebuild inside a caller's unit of work: the tenant's entries replaced from a scan
/// of `view`, the state rows updated. It waits for an erasure of a text that is under way,
/// and for the worker's pass, so that it stores nothing of what they take (0126 A80).
///
/// # Errors
///
/// The database's.
pub async fn rebuild_in<C: crate::common::Partitions>(c: &C, tenant: &str) -> Result<u64, String> {
    hold(c, tenant).await?;
    // What asked for a build has it with this one (0047 A51).
    c.execute(
        "DELETE FROM ops.projection_work WHERE projection = $1 AND tenant = $2 AND key = $3",
        &[&PROJECTION, &tenant, &TENANT_KEY],
    )
    .await
    .map_err(|e| sql(&e))?;
    let public = Public::of(c, tenant).await?;
    c.execute(
        "DELETE FROM view.report_entry WHERE tenant = $1 AND scope = $2",
        &[&tenant, &LOCAL],
    )
    .await
    .map_err(|e| sql(&e))?;
    let mut total = 0u64;
    for (report, select) in BUILD {
        let n = c
            .execute(
                &format!(
                    "{BUILD_WITH}
                     INSERT INTO view.report_entry (tenant, report, scope, key, sort_value, detail)
                     SELECT $1, '{report}', 'local', q.key, q.sort,
                            jsonb_build_object('ns', split_part(q.key, ':', 1)::int,
                                               'title', substr(q.key, strpos(q.key, ':') + 1))
                     FROM ({select}) AS q(key, sort)"
                ),
                &[&tenant, &public.namespaces, &public.pages],
            )
            .await
            .map_err(|e| sql(&e))?;
        c.execute(
            "INSERT INTO view.report_state (tenant, report, scope, mode, computed_at, row_count)
             VALUES ($1, $2, $3, 'projection', now(), $4)
             ON CONFLICT (tenant, report, scope)
             DO UPDATE SET mode = 'projection', computed_at = now(), row_count = EXCLUDED.row_count",
            &[&tenant, report, &LOCAL, &i64::try_from(n).unwrap_or(i64::MAX)],
        )
        .await
        .map_err(|e| sql(&e))?;
        total += n;
    }
    Ok(total)
}

/// Whether a tenant's reports are on. A request that holds a connection asks this on it
/// before [`ensure_built`], which takes one of its own: a request that holds one connection
/// and waits for another deadlocks once as many are in flight as the pool has connections.
///
/// # Errors
///
/// The database's.
pub async fn is_on<C: PgClient>(c: &C, tenant: &str) -> Result<bool, String> {
    Ok(c.query_opt(
        "SELECT 1 FROM view.report_state WHERE tenant = $1 LIMIT 1",
        &[&tenant],
    )
    .await
    .map_err(|e| sql(&e))?
    .is_some())
}

/// Turns a tenant's reports on, building them, unless they are on already. The state rows
/// are committed before the build reads `view`, so a write that begins once they are either
/// is in the build or queues its work. Of one that asked before and commits after the build
/// has read, a hiding queues its keys all the same, an erasure is waited for
/// ([`rebuild_in`]; 0126 A80), and an edit's keys are lost ([`queue`]).
///
/// The build is queued with the state rows, as work that computes every report, and taken
/// from the queue by the build that does it. So the reports are read live until one has
/// ended ([`restriction_waits`]), and where this one fails, or its process ends, the worker
/// builds them: they would otherwise be on and empty for good (0047 A51).
///
/// # Errors
///
/// The database's.
pub async fn ensure_built(pool: &Pool, tenant: &str) -> Result<bool, String> {
    let conn = triplespace_db::lease::get(pool)
        .await
        .map_err(|e| e.to_string())?;
    if is_on(&**conn, tenant).await? {
        return Ok(false);
    }
    let names: Vec<&str> = projection_reports().map(|r| r.name).collect();
    conn.execute(
        "WITH on_now AS (
             INSERT INTO view.report_state (tenant, report, scope, mode)
             SELECT $1, r, $3, 'projection' FROM unnest($2::text[]) AS r
             ON CONFLICT DO NOTHING RETURNING 1
         )
         INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key, restricts)
         SELECT $4, $1, 0, 0, $5, true WHERE EXISTS (SELECT 1 FROM on_now)",
        &[&tenant, &names, &LOCAL, &PROJECTION, &TENANT_KEY],
    )
    .await
    .map_err(|e| sql(&e))?;
    drop(conn);
    rebuild(pool, tenant).await?;
    Ok(true)
}

/// The key of a thread whose links are to be written again before the reports that count
/// them ([`crate::threads`]). Migration `0099_hidden_posts` alone queues one: it can take the
/// links of a thread with a hidden post, and cannot tell those of its other posts, whose
/// texts are in the log (0126 A76).
const THREAD_KEY: &str = "thread:";

/// The `report` consumer for the worker (03 §6.1): a tenant's queued keys, recomputed in
/// one unit of work; a `tenant` key rebuilds the tenant instead, and the other keys of
/// the batch are then already covered.
pub struct ReportConsumer;

impl<B: Backend<Cx = PgCx>> Consumer<B> for ReportConsumer {
    fn name(&self) -> &'static str {
        PROJECTION
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        tenant: &'a str,
        keys: &'a [String],
    ) -> BoxFuture<'a, Result<usize, String>> {
        Box::pin(async move {
            let mut all = BTreeSet::new();
            for id in keys.iter().filter_map(|k| k.strip_prefix(THREAD_KEY)) {
                let thread: u64 = id.parse().map_err(|e| format!("`{THREAD_KEY}{id}`: {e}"))?;
                all.extend(crate::threads::link_again(&*cx, tenant, thread).await?);
            }
            // Where the reports are off, none has an entry to compute.
            if !is_on(cx.conn(), tenant).await? {
                return Ok(keys.len());
            }
            if keys.iter().any(|k| k == TENANT_KEY) {
                let n = rebuild_in(&*cx, tenant).await?;
                return Ok(usize::try_from(n).unwrap_or(usize::MAX));
            }
            let public = Public::of(&*cx, tenant).await?;
            for k in keys.iter().filter(|k| !k.starts_with(THREAD_KEY)) {
                if let Some(id) = k.strip_prefix("page:").and_then(|i| i.parse::<i64>().ok()) {
                    all.extend(expand_page(&*cx, tenant, id).await?);
                } else {
                    all.insert(k.clone());
                }
            }
            for k in &all {
                apply_key(&*cx, tenant, &public, k).await?;
            }
            Ok(all.len())
        })
    }
}

// --- Reading -------------------------------------------------------------------------

/// One row of a report, as `list=querypage` and `GET /reports/{name}` give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The namespace of the page or title listed.
    pub ns: i32,
    /// Its title, without the namespace.
    pub title: String,
    /// The value: a count, bytes, or a time (ISO 8601), as a string; empty when none.
    pub value: String,
    /// More: a redirect's target, a double redirect's middle and end, a label.
    pub extra: Value,
}

/// A report's state in a tenant, for `GET /reports` and the report page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// `index`, `projection` or `batch`.
    pub mode: String,
    /// When its last full build finished.
    pub computed_at: Option<String>,
    /// How many entries it has. `None` for a report with no stored entries, and while a
    /// restriction's work waits, when the count would still tell of what is hidden.
    pub row_count: Option<i64>,
    /// Work queued for the tenant's reports and not yet applied.
    pub waiting: i64,
    /// Whether a restriction's work is among it, so that a projection report is computed
    /// as it is read ([`live`]; 0126 A51).
    pub live: bool,
}

/// A report's state.
///
/// # Errors
///
/// The database's.
pub async fn state<C: PgClient>(c: &C, tenant: &str, report: &Report) -> Result<State, String> {
    let waiting: i64 = c
        .query_one(
            "SELECT COUNT(*) FROM ops.projection_work WHERE projection = $1 AND tenant = $2",
            &[&PROJECTION, &tenant],
        )
        .await
        .map_err(|e| sql(&e))?
        .get(0);
    if report.backing == Backing::Index {
        return Ok(State {
            mode: "index".into(),
            computed_at: None,
            row_count: None,
            waiting: 0,
            live: false,
        });
    }
    // Asked before the entries are counted, as [`read`] asks: a worker that ends between
    // the two leaves a count of what is public.
    let live = restriction_waits(c, tenant).await?;
    let row = c
        .query_opt(
            "SELECT mode, to_char(computed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    (SELECT COUNT(*) FROM view.report_entry e
                      WHERE e.tenant = s.tenant AND e.report = s.report AND e.scope = s.scope)
             FROM view.report_state s WHERE tenant = $1 AND report = $2 AND scope = $3",
            &[&tenant, &report.name, &LOCAL],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(match row {
        Some(r) => State {
            mode: r.get(0),
            computed_at: r.get(1),
            row_count: (!live).then(|| r.get(2)),
            waiting,
            live,
        },
        None => State {
            mode: "projection".into(),
            computed_at: None,
            row_count: None,
            waiting,
            live,
        },
    })
}

/// A page of a report: up to `limit` rows from `offset`, and whether there are more.
///
/// A projection report's are its stored entries, unless a restriction's work waits
/// ([`restriction_waits`]): then they are what its build selects now ([`live`]). So the
/// rows, their counts and the paging are those the worker is about to store, and no read
/// answers with what the restriction hides for the worker's lag (0047 §4.5; 0126 A51).
///
/// A stored entry is given only while a public page bears its title, links it or is in the
/// category, asked in the statement that reads the entries (`stored`; 0126 A80). Which
/// work waits does not say what the entries name: the work of the edit that took a title
/// from a page may be given up on, or thrown away, and hiding the page or its older text
/// afterwards finds nothing of the title to queue. A page of the report may so hold fewer
/// rows than were asked for while others follow.
///
/// # Errors
///
/// The database's.
pub async fn read<C: crate::common::Partitions>(
    c: &C,
    tenant: &str,
    report: &Report,
    offset: i64,
    limit: i64,
    lang: &str,
) -> Result<(Vec<Row>, bool), String> {
    let mut rows = match report.backing {
        Backing::Projection if restriction_waits(c, tenant).await? => {
            live(c, tenant, report, offset, limit + 1).await?
        }
        Backing::Projection => return stored(c, tenant, report, offset, limit).await,
        Backing::Index => {
            let public = Public::of(c, tenant).await?;
            read_index(c, tenant, &public, report, offset, limit + 1, lang).await?
        }
    };
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    Ok((rows, more))
}

/// The stored entries of a projection report: of the `limit` from `offset`, those that a
/// public page gives a name to now, and whether others follow the `limit`. An entry comes
/// from a page that bears its title, from a link to it or from the members of its
/// category ([`BUILD`]), so one with none of the three public is left of what was, whatever
/// has or has not become of the work that was to take it out.
async fn stored<C: crate::common::Partitions>(
    c: &C,
    tenant: &str,
    report: &Report,
    offset: i64,
    limit: i64,
) -> Result<(Vec<Row>, bool), String> {
    let public = Public::of(c, tenant).await?;
    let found = c
        .query(
            &format!(
                "SELECT e.ns, e.title, COALESCE(e.sort_value::text, ''),
                        EXISTS (SELECT 1 FROM view.page p
                                 WHERE {VISIBLE} AND p.ns = e.ns AND p.title = e.title)
                        OR EXISTS (SELECT 1 FROM view.page_link l
                                   JOIN view.page p ON p.tenant = l.tenant AND p.page_id = l.from_page
                                   WHERE l.tenant = $1 AND l.target_kind = 6 AND l.target_id = e.key
                                     AND {VISIBLE})
                        OR e.ns = 14 AND EXISTS (
                                   SELECT 1 FROM view.page_category m
                                   JOIN view.page p ON p.tenant = m.tenant AND p.page_id = m.page_id
                                   WHERE m.tenant = $1 AND m.category = e.title AND {VISIBLE})
                 FROM (SELECT key, sort_value, (detail->>'ns')::int AS ns, detail->>'title' AS title
                       FROM view.report_entry WHERE tenant = $1 AND report = $4 AND scope = $5
                       ORDER BY sort_value DESC, key OFFSET $6 LIMIT $7) e
                 ORDER BY e.sort_value DESC, e.key"
            ),
            &[
                &tenant,
                &public.namespaces,
                &public.pages,
                &report.name,
                &LOCAL,
                &offset,
                &(limit + 1),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    let asked = usize::try_from(limit).unwrap_or(usize::MAX);
    let rows = found
        .iter()
        .take(asked)
        .filter(|r| r.get(3))
        .map(listed)
        .collect();
    Ok((rows, found.len() > asked))
}

/// A projection report's row: the namespace, the title and the value.
fn listed(r: &tokio_postgres::Row) -> Row {
    Row {
        ns: r.get(0),
        title: r.get(1),
        value: r.get(2),
        extra: Value::Null,
    }
}

/// Up to `limit` rows of a projection report from `offset`, as its build selects them now,
/// under the restrictions as they stand, in the order of the stored entries. It reads every
/// page of the tenant, so a caller that serves several readers computes it once for them.
///
/// # Errors
///
/// The database's, or a report that has no build.
pub async fn live<C: crate::common::Partitions>(
    c: &C,
    tenant: &str,
    report: &Report,
    offset: i64,
    limit: i64,
) -> Result<Vec<Row>, String> {
    let select =
        build_of(report).ok_or_else(|| format!("reports: `{}` has no build", report.name))?;
    let public = Public::of(c, tenant).await?;
    Ok(c.query(
        &format!(
            "{BUILD_WITH}
             SELECT split_part(q.key, ':', 1)::int, substr(q.key, strpos(q.key, ':') + 1),
                    COALESCE(q.sort::text, '')
             FROM ({select}) AS q(key, sort)
             ORDER BY q.sort DESC, q.key OFFSET $4 LIMIT $5"
        ),
        &[&tenant, &public.namespaces, &public.pages, &offset, &limit],
    )
    .await
    .map_err(|e| sql(&e))?
    .iter()
    .map(listed)
    .collect())
}

/// The visible-page condition on `p`, with `$2` and `$3` the hidden namespaces and pages.
const VISIBLE: &str = concat!("p.tenant = $1 AND ", crate::page_visible!("p", "$2", "$3"));

#[allow(clippy::too_many_lines)]
async fn read_index<C: crate::common::Partitions>(
    c: &C,
    tenant: &str,
    public: &Public,
    report: &Report,
    offset: i64,
    limit: i64,
    lang: &str,
) -> Result<Vec<Row>, String> {
    let page_column = |order: &str, value: &str| {
        format!(
            "SELECT p.ns, p.title, {value} FROM view.page p
             WHERE {VISIBLE} AND p.ns = 0 AND NOT p.is_redirect
             ORDER BY {order}, p.title COLLATE \"C\" OFFSET $4 LIMIT $5"
        )
    };
    let simple = |q: String| async move {
        Ok::<_, String>(
            c.query(
                &q,
                &[&tenant, &public.namespaces, &public.pages, &offset, &limit],
            )
            .await
            .map_err(|e| sql(&e))?
            .iter()
            .map(|r| Row {
                ns: r.get(0),
                title: r.get(1),
                value: r.get(2),
                extra: Value::Null,
            })
            .collect::<Vec<_>>(),
        )
    };
    match report.name {
        "ShortPages" => simple(page_column("p.len ASC NULLS FIRST", "COALESCE(p.len, 0)::text")).await,
        "LongPages" => simple(page_column("p.len DESC NULLS LAST", "COALESCE(p.len, 0)::text")).await,
        "AncientPages" => {
            simple(page_column(
                "p.latest_at ASC NULLS FIRST",
                "COALESCE(to_char(p.latest_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '')",
            ))
            .await
        }
        "FewestRevisions" => simple(page_column("p.revisions ASC", "p.revisions::text")).await,
        "MostRevisions" => simple(page_column("p.revisions DESC", "p.revisions::text")).await,
        "ListRedirects" | "BrokenRedirects" | "DoubleRedirects" => {
            let condition = match report.name {
                "BrokenRedirects" => {
                    "AND r.interwiki IS NULL AND r.target_ns >= 0 AND NOT EXISTS (
                       SELECT 1 FROM view.page t WHERE t.tenant = $1 AND t.ns = r.target_ns
                         AND t.title = r.target_title AND NOT t.deleted AND t.latest_offset IS NOT NULL)"
                }
                "DoubleRedirects" => "AND m.page_id IS NOT NULL",
                _ => "",
            };
            // The redirect in the middle is read only where an anonymous reader may read it
            // (0047 §4.5; 0118 §8): where it leads is its content, so a redirect to a
            // hidden redirect is listed as a redirect and not as a double one.
            let q = format!(
                "SELECT p.ns, p.title, r.target_ns, r.target_title, r.interwiki, r.fragment,
                        m.ns, m.title, r2.target_ns, r2.target_title, r2.interwiki
                 FROM view.redirect r
                 JOIN view.page p ON p.tenant = r.tenant AND p.page_id = r.page_id
                 LEFT JOIN view.page m ON m.tenant = r.tenant AND m.ns = r.target_ns
                      AND m.title = r.target_title AND m.is_redirect AND NOT m.deleted
                      AND m.latest_offset IS NOT NULL
                      AND NOT (m.ns = ANY($2) OR m.page_id = ANY($3))
                 LEFT JOIN view.redirect r2 ON r2.tenant = m.tenant AND r2.page_id = m.page_id
                 WHERE r.tenant = $1 AND {VISIBLE} {condition}
                 ORDER BY p.ns, p.title COLLATE \"C\" OFFSET $4 LIMIT $5"
            );
            Ok(c
                .query(
                    &q,
                    &[&tenant, &public.namespaces, &public.pages, &offset, &limit],
                )
                .await
                .map_err(|e| sql(&e))?
                .iter()
                .map(|r| {
                    let target = json!({
                        "ns": r.get::<_, Option<i32>>(2),
                        "title": r.get::<_, String>(3),
                        "interwiki": r.get::<_, Option<String>>(4),
                        "fragment": r.get::<_, Option<String>>(5),
                    });
                    let mut extra = json!({"target": target});
                    if report.name == "DoubleRedirects" {
                        extra["final"] = json!({
                            "ns": r.get::<_, Option<i32>>(8),
                            "title": r.get::<_, Option<String>>(9),
                            "interwiki": r.get::<_, Option<String>>(10),
                        });
                    }
                    Row {
                        ns: r.get(0),
                        title: r.get(1),
                        value: String::new(),
                        extra,
                    }
                })
                .collect())
        }
        "ListProperties" => {
            // Local properties (0047 §4.2), numbered, with their label in the language.
            let rows = c
                .query(
                    "SELECT e.id,
                       (SELECT text FROM view.term t WHERE t.tenant = e.tenant AND t.entity_id = e.id
                          AND t.kind = 1 AND t.lang = $5 LIMIT 1)
                     FROM view.entity e
                     WHERE e.tenant = $1 AND e.type = 'property' AND NOT e.deleted
                       AND e.id ~ '^P[0-9]+$' AND NOT (e.id = ANY($2))
                       AND NOT (e.type = ANY($6)) AND NOT $7
                     ORDER BY substr(e.id, 2)::bigint OFFSET $3 LIMIT $4",
                    &[
                        &tenant,
                        &public.entities,
                        &offset,
                        &limit,
                        &lang,
                        &public.entity_types,
                        &public.local_graph,
                    ],
                )
                .await
                .map_err(|e| sql(&e))?;
            Ok(rows
                .iter()
                .map(|r| Row {
                    ns: 122,
                    title: r.get(0),
                    value: String::new(),
                    extra: json!({"label": r.get::<_, Option<String>>(1)}),
                })
                .collect())
        }
        "SitelinkConflicts" => crate::sitelinks::lost(c, tenant, public, offset, limit).await,
        "DeniedSitelinks" => crate::link_hosts::denied(c, tenant, public, offset, limit).await,
        other => Err(format!("reports: no reader for `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct File {
        page: Vec<Entry>,
    }

    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        mediawiki_name: Option<String>,
        status: String,
        report: Option<toml::Value>,
    }

    /// The catalogue agrees with the registry, which is the authority: every report here
    /// is a served report there, with its MediaWiki name and its backing.
    #[test]
    fn the_catalogue_follows_the_registry() {
        let f: File = toml::from_str(include_str!("../../../docs/registry/special-pages.toml"))
            .expect("special-pages.toml parses");
        for r in REPORTS {
            let e = f
                .page
                .iter()
                .find(|e| e.name == r.name)
                .unwrap_or_else(|| panic!("{} is in the registry", r.name));
            assert_eq!(e.status, "served", "{}", r.name);
            assert_eq!(e.mediawiki_name.as_deref(), r.mediawiki_name, "{}", r.name);
            let backing = e
                .report
                .as_ref()
                .and_then(|t| t.get("backing"))
                .and_then(toml::Value::as_str);
            assert_eq!(backing, Some(r.backing.name()), "{}", r.name);
        }
        for (name, _) in BUILD {
            assert_eq!(
                by_name(name).map(|r| r.backing),
                Some(Backing::Projection),
                "{name}"
            );
        }
        assert_eq!(BUILD.len(), projection_reports().count());
        assert_eq!(by_name("wantedpages").map(|r| r.name), Some("WantedPages"));
        assert_eq!(
            by_name("Mostlinked").map(|r| r.name),
            Some("MostLinkedPages")
        );
        assert!(
            by_name("WantedTemplates").is_none(),
            "not served by this build"
        );
    }
}
