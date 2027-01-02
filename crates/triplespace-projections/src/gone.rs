//! Where a thing stood that an erasure took whole (09 §6.6, §9.2; 0126 A83).
//!
//! A page erased whole has no row of `view.page`, so nothing says any more which namespace
//! it was in, which pages it was under or whose page it was, and a restriction on one of
//! those would stop hiding its records, the records about it and their events. So the
//! `erase` record says it, in its basis ([`Stood`]): the number of its namespace, the
//! IDs of the pages that enclosed it, never a title. The basis is public to no one, and a
//! copy of the log made for the public holds its leaf alone.
//!
//! `view.gone` holds one row for each such thing, written from the `erase` record as it is
//! appended (`apply`), before the thing's own rows go, and again by a rebuild. The two
//! forms of the read model ([`crate::acl_read`]) read it where a page or an entity has no
//! row of its own: the restrictions themselves are asked as they stand, so that one that
//! is lifted or added later acts on what was erased as on what stands.
//!
//! **A page that stands is under one that is gone until it is moved** (`moved_since`;
//! 0126 A84). The `erase` record of a page and every move of a page are in one partition,
//! the tenant's `pages`, so the offset of the record, which the row keeps, tells which
//! moves came after it. That is asked as the row is read and nothing is taken out of it,
//! so the order in which the two are projected decides nothing.
//!
//! **A talk page has its title from the page it is about**, so it has none once that page is
//! gone, and no row, while the threads begun there stay. So the page's `erase` record says
//! where its talk page stood too, and a row here holds it ([`Stood::of_talk`]; 0126 A85). A
//! talk page that never got a row, since another page had its title (`unnamed`), has one
//! here as well, which says for whose title it waits. So does one whose first thread was
//! erased, where no record says which title its page had then (`somewhere`; 0126 A86). An
//! entity's talk page keeps its row: its title is the entity's ID.
//!
//! **What is above and below a talk page without a title is kept in the rows**, since no
//! title tells it: a talk page above it in its `pages`, and one below it in `encloses`, or
//! where that one has no title either in `pages` of its own. Talk pages are begun and named
//! after the row was written, and `begun`, `titled` and `below` are all that changes which
//! stand above and below: each writes what it changes, in the order of the log, so that a
//! rebuild comes to the same rows.
//!
//! **An `erase` record from before this says nothing of it** (`derived`). What its
//! targets are still tells a thread, which is in a namespace of its own. Of any other page
//! the namespace is not known, not of one that holds a file either, since a file page can
//! be moved; its row says so by naming none, and nothing is guessed. Its own ACL and a set
//! name it by its ID, and still hide it. Its talk page is taken for being in every place it
//! can have been (`beside`), since the threads there are text that still stands. In a
//! namespace that has subpages it is taken for being under every talk page there and over
//! each that is a subpage, whenever they were begun: the rows name none of them, and it is
//! asked as they are read (`unplaced`).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use scatter_actors::acl::SetMember;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_log_postgres::ids::partition_to_db;
use scatter_log_postgres::reads::Slice;
use scatter_wikibase_ids::{IdForm, TriplespaceId as _};
use scatter_wikibase_model::id::EntityId;
use serde::{Deserialize, Serialize};

use crate::acl_read::{self, NS_THREAD};
use crate::backend::PgCx;
use crate::common::{describe, partition_info, target_kind};
use crate::erasure::{Erase, Targets};
use crate::threads::{TARGET_ACTOR, TARGET_PAGE};

/// The User talk namespace.
const NS_USER_TALK: i32 = 3;
/// The Board namespace.
const NS_BOARD: i32 = 310;

/// What a thing was under when an erasure took it whole (payloads.md §6): the least that
/// decides who may read its records, by numbers and keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stood {
    /// The page or the entity.
    #[serde(flatten)]
    pub what: SetMember,
    /// An entity's type, which its ID does not always spell.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    /// A page's namespace; for a thread, its own and its home's. None where the log does
    /// not say.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub namespaces: BTreeSet<i32>,
    /// A thread's home: its talk page or board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<u64>,
    /// The pages it was a subpage of; for a thread, those its home was.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pages: BTreeSet<u64>,
    /// The subject pages whose restriction reaches it with their talk page.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub subjects: BTreeSet<u64>,
    /// The users whose page it was, or whose talk page it was on.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub actors: BTreeSet<String>,
    /// The pages that were its subpages, each of which it encloses until that one is moved;
    /// for a talk page, those below it that have no title too.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub encloses: BTreeSet<u64>,
    /// Of a thread, the talk pages its records named ([`crate::talk_begun`]): one of them
    /// may have begun a talk page that other threads are on. None where the record does not
    /// say it, which is another thing than that there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talks: Option<Vec<Named>>,
}

/// A talk page, and the offset of the first record of a thread that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    /// The talk page's ID.
    pub id: u64,
    /// The record's offset.
    pub offset: u64,
}

impl Stood {
    fn of(what: SetMember) -> Self {
        Self {
            what,
            entity_type: None,
            namespaces: BTreeSet::new(),
            home: None,
            pages: BTreeSet::new(),
            subjects: BTreeSet::new(),
            actors: BTreeSet::new(),
            encloses: BTreeSet::new(),
            talks: None,
        }
    }

    /// Whether it was a thread, which a hidden user's ACL removes where it makes their
    /// pages absent (09 §6.3).
    #[must_use]
    pub(crate) fn is_thread(&self) -> bool {
        self.namespaces.contains(&NS_THREAD)
    }

    /// Where a page stands now, for the erasure that is about to take it; or, where it is
    /// gone already, where it stood. `None` for a page of which neither is known.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn of_page<C: PgClient>(
        client: &C,
        tenant: &str,
        page: u64,
    ) -> Result<Option<Self>, String> {
        let id = i64::try_from(page).map_err(|e| e.to_string())?;
        let Some(row) = client
            .query_opt(
                "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
                &[&tenant, &id],
            )
            .await
            .map_err(|e| describe(&e))?
        else {
            // The record that says it now is later than the moves since the last one.
            let Some(mut stood) = page_of(client, tenant, page).await? else {
                return Ok(None);
            };
            stood.encloses = subpages_of(client, tenant, page).await?;
            return Ok(Some(stood));
        };
        Self::at(client, tenant, page, row.get(0), row.get(1))
            .await
            .map(Some)
    }

    /// Where a page stands by its namespace and title.
    async fn at<C: PgClient>(
        client: &C,
        tenant: &str,
        page: u64,
        ns: i32,
        title: &str,
    ) -> Result<Self, String> {
        let mut pages = acl_read::ancestors(client, tenant, Some(page), ns, title).await?;
        pages.extend(unplaced_over(client, tenant, ns, title).await?);
        let mut talks = vec![page];
        talks.extend(&pages);
        Ok(Self {
            namespaces: BTreeSet::from([ns]),
            subjects: acl_read::subjects_of(client, tenant, &talks)
                .await?
                .into_iter()
                .map(|s| s.page)
                .collect(),
            actors: acl_read::users_of(client, tenant, ns, title)
                .await?
                .iter()
                .map(ToString::to_string)
                .collect(),
            encloses: subpages_of(client, tenant, page).await?,
            pages: pages.into_iter().collect(),
            ..Self::of(SetMember::Page(page))
        })
    }

    /// Where the talk page of a page stands, for the erasure that is about to take the page
    /// and with it the talk page's title, which is the page's. `None` for a page no thread
    /// was begun on, for a board, which is its own talk page, and for a talk page of which
    /// it is not known: a second erasure of its page does not know more.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn of_talk<C: PgClient>(
        client: &C,
        tenant: &str,
        page: u64,
    ) -> Result<Option<Self>, String> {
        let Some((_, talk)) = talk_pages(client, tenant, [page]).await?.pop() else {
            return Ok(None);
        };
        match row_of(client, tenant, talk).await? {
            Some((_, true)) => Ok(None),
            _ => Self::of_page(client, tenant, talk).await,
        }
    }

    /// Where a thread stands, for the erasure that is about to take it: under its home,
    /// and under whatever its home is under; and where each talk page stands that goes with
    /// it, as the last thread there (`threads::clear`), one that waits for its title too.
    /// `records` are the thread's.
    ///
    /// # Errors
    ///
    /// The database's, or a record that is no thread's.
    pub async fn of_thread<C: PgClient>(
        client: &C,
        tenant: &str,
        thread: u64,
        records: &[(u64, Record)],
    ) -> Result<Vec<Self>, String> {
        let id = i64::try_from(thread).map_err(|e| e.to_string())?;
        let Some(row) = client
            .query_opt(
                "SELECT talk_page_id, target_kind, target_id FROM view.thread
                 WHERE tenant = $1 AND page_id = $2",
                &[&tenant, &id],
            )
            .await
            .map_err(|e| describe(&e))?
        else {
            return Ok(page_of(client, tenant, thread).await?.into_iter().collect());
        };
        let home = row
            .get::<_, Option<i64>>(0)
            .and_then(|h| u64::try_from(h).ok())
            .filter(|h| *h != thread);
        let under = match home {
            Some(h) => Self::of_page(client, tenant, h).await?,
            None => None,
        };
        let mut stood = Self {
            what: SetMember::Page(thread),
            home,
            encloses: BTreeSet::new(),
            talks: crate::talk_begun::named_by(records)?,
            ..under.unwrap_or_else(|| Self::of(SetMember::Page(thread)))
        };
        stood.namespaces.insert(NS_THREAD);
        if row.get::<_, i16>(1) == TARGET_ACTOR {
            stood.actors.insert(row.get(2));
        }
        let mut out = vec![stood];
        for r in client
            .query(
                "SELECT t.talk_page_id FROM view.talk_page_thread t
                 LEFT JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.talk_page_id
                 WHERE t.tenant = $1 AND t.thread_id = $2
                   AND (p.content_model = 'triplespace-talk' AND NOT p.reserved
                        OR p.page_id IS NULL AND EXISTS (
                             SELECT 1 FROM view.gone g WHERE g.tenant = t.tenant
                               AND g.kind = $3 AND g.id = t.talk_page_id::text
                               AND g.waits IS NOT NULL))
                   AND NOT EXISTS (SELECT 1 FROM view.talk_page_thread o
                                   WHERE o.tenant = t.tenant AND o.talk_page_id = t.talk_page_id
                                     AND o.thread_id <> t.thread_id)
                 ORDER BY 1",
                &[&tenant, &id, &target_kind::PAGE],
            )
            .await
            .map_err(|e| describe(&e))?
        {
            let talk = u64::try_from(r.get::<_, i64>(0)).map_err(|e| e.to_string())?;
            out.extend(Self::of_page(client, tenant, talk).await?);
        }
        Ok(out)
    }

    /// Where an entity stands: of which type it is, a source's of the type its source
    /// declares (05 §6.2). The graph it is taken from needs no
    /// telling, since the `erase` record is in its partition.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn of_entity<C: PgClient>(
        client: &C,
        tenant: &str,
        id: &str,
    ) -> Result<Self, String> {
        let held = acl_read::Held::own(client, tenant, id).await?;
        Ok(Self {
            entity_type: held
                .entity_type()
                .filter(|t| acl_read::type_namespace(t).is_some())
                .map(str::to_string),
            ..Self::of(SetMember::Entity(id.to_string()))
        })
    }

    /// How `view.gone` names it: by the kinds of `view.activity`.
    fn key(&self) -> (i16, String) {
        match &self.what {
            SetMember::Page(p) => (target_kind::PAGE, p.to_string()),
            SetMember::Entity(e) => (target_kind::ENTITY, e.clone()),
        }
    }

    /// The ID of a page; `None` for an entity.
    fn page(&self) -> Option<u64> {
        match self.what {
            SetMember::Page(p) => Some(p),
            SetMember::Entity(_) => None,
        }
    }

    fn read(r: &tokio_postgres::Row, page: u64) -> Self {
        let ids = |i: usize| -> BTreeSet<u64> {
            r.get::<_, Vec<i64>>(i)
                .into_iter()
                .filter_map(|p| u64::try_from(p).ok())
                .collect()
        };
        Self {
            namespaces: r.get::<_, Vec<i32>>(0).into_iter().collect(),
            home: r
                .get::<_, Option<i64>>(1)
                .and_then(|p| u64::try_from(p).ok()),
            pages: ids(2),
            subjects: ids(3),
            actors: r.get::<_, Vec<String>>(4).into_iter().collect(),
            encloses: ids(5),
            ..Self::of(SetMember::Page(page))
        }
    }
}

/// The subpages of one page, or those that one that is gone encloses still; and of a talk
/// page those below it that have no title, whose rows name it. The `erase` record says them
/// too: a rebuild, in which this one never had its title, does not find it above them.
async fn subpages_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page: u64,
) -> Result<BTreeSet<u64>, String> {
    let found = acl_read::subpages(client, tenant, std::iter::once(page)).await?;
    let mut out: BTreeSet<u64> = found.into_iter().map(|(_, sub)| sub).collect();
    let page = i64::try_from(page).map_err(|e| e.to_string())?;
    let untitled = client
        .query(
            &format!(
                "SELECT t.page_id FROM ({}) t WHERE t.pages @> ARRAY[$2::bigint]",
                untitled_talks()
            ),
            &[&tenant, &page],
        )
        .await
        .map_err(|e| describe(&e))?;
    out.extend(untitled.iter().filter_map(first_id));
    Ok(out)
}

/// The page ID in a row's first column.
fn first_id(r: &tokio_postgres::Row) -> Option<u64> {
    u64::try_from(r.get::<_, i64>(0)).ok()
}

/// The talk namespaces that have subpages: where a talk page can be above another.
fn nested() -> &'static [i32] {
    static NESTED: OnceLock<Vec<i32>> = OnceLock::new();
    NESTED.get_or_init(|| {
        scatter_titles::Namespaces::embedded()
            .iter()
            .filter_map(|n| n.talk.filter(|t| *t != n.id && acl_read::has_subpages(*t)))
            .collect()
    })
}

/// The same as an SQL array.
fn nested_sql() -> String {
    format!("ARRAY{:?}", nested())
}

/// The SQL of the rows, of the tenant `$1`, of the talk pages without a title in a
/// namespace that has subpages. A thread's row names its home's namespace and is none.
fn untitled_talks() -> String {
    format!(
        "SELECT CASE WHEN n.kind = {page} THEN n.id::bigint END AS page_id, n.namespaces, n.pages
         FROM view.gone n WHERE n.tenant = $1 AND n.kind = {page} AND n.enclosed
           AND n.home IS NULL AND n.namespaces && {nested}",
        page = target_kind::PAGE,
        nested = nested_sql()
    )
}

/// The SQL of every talk page of the tenant `$1` in a namespace that has subpages, with a
/// title or without.
fn nested_talks() -> String {
    format!(
        "SELECT p.page_id, ARRAY[p.ns] AS namespaces FROM view.page p
         WHERE p.tenant = $1 AND p.ns = ANY({})
         UNION ALL
         SELECT u.page_id, u.namespaces FROM ({}) u",
        nested_sql(),
        untitled_talks()
    )
}

/// The SQL that is true of the row `row` of `view.gone` where it is a talk page's in a
/// namespace that has subpages and no record says where it stood (0126 A85). What was
/// above it or below it is not known then, and neither is which talk pages begun since have
/// a title that was above its own. So it is under every talk page of its namespaces and
/// over each that is a subpage of any. Its row names none of them.
pub(crate) fn unplaced(row: &str) -> String {
    format!(
        "({row}.erase_offset IS NULL AND {row}.waits IS NULL AND {row}.home IS NULL
          AND {row}.namespaces && {})",
        nested_sql()
    )
}

/// The SQL that is true of the page `page` that stands where the row `row` of a talk page
/// that is [`unplaced`] is over it.
pub(crate) fn under_unplaced(page: &str, row: &str) -> String {
    format!(
        "({page}.ns = ANY({row}.namespaces) AND {page}.ns = ANY({}) AND {page}.title LIKE '_%/%')",
        nested_sql()
    )
}

/// The talk pages [`unplaced`] that are over a title, as [`under_unplaced`] has it.
pub(crate) async fn unplaced_over<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Vec<u64>, String> {
    if !nested().contains(&ns) || acl_read::ancestor_titles(title).is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT CASE WHEN g.kind = $2 THEN g.id::bigint END FROM view.gone g
                 WHERE g.tenant = $1 AND g.kind = $2 AND g.enclosed
                   AND $3 = ANY(g.namespaces) AND {}",
                unplaced("g")
            ),
            &[&tenant, &target_kind::PAGE, &ns],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .filter_map(first_id)
        .collect())
}

/// Where a page stood that is gone, or `None` for one that is not.
///
/// # Errors
///
/// The database's.
pub async fn page_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page: u64,
) -> Result<Option<Stood>, String> {
    let Some((mut stood, unplaced)) = row_of(client, tenant, page).await? else {
        return Ok(None);
    };
    if unplaced {
        let namespaces: Vec<i32> = stood.namespaces.iter().copied().collect();
        let id = i64::try_from(page).map_err(|e| e.to_string())?;
        let over = client
            .query(
                &format!(
                    "SELECT t.page_id FROM ({}) t WHERE t.namespaces && $2 AND t.page_id <> $3",
                    nested_talks()
                ),
                &[&tenant, &namespaces, &id],
            )
            .await
            .map_err(|e| describe(&e))?;
        stood.pages = over.iter().filter_map(first_id).collect();
        let over: Vec<u64> = stood.pages.iter().copied().collect();
        let subjects = acl_read::subjects_of(client, tenant, &over).await?;
        stood.subjects.extend(subjects.into_iter().map(|s| s.page));
    }
    Ok(Some(stood))
}

/// The row of a page that is gone as it is written, and whether it is [`unplaced`].
async fn row_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page: u64,
) -> Result<Option<(Stood, bool)>, String> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT g.namespaces, g.home, g.pages, g.subjects, g.actors, g.encloses, {}
                 FROM view.gone g WHERE g.tenant = $1 AND g.kind = $2 AND g.id = $3",
                unplaced("g")
            ),
            &[&tenant, &target_kind::PAGE, &page.to_string()],
        )
        .await
        .map_err(|e| describe(&e))?
        .map(|r| (Stood::read(&r, page), r.get(6))))
}

/// Where a page stood that is gone, as far as it is known to have stood there: what a right
/// that holds only in a namespace or a set is asked about ([`acl_read::page_scope`]). Of a
/// talk page that is held to be wherever it can have been, which hides it under each of
/// those places ([`beside`], [`somewhere`]), nothing is known, and a right over one place it
/// may never have been in is not given. Nothing for a page that is not gone.
///
/// # Errors
///
/// The database's.
// 0016 §3 (A60)
pub(crate) async fn scope_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page: u64,
) -> Result<Stood, String> {
    let known = client
        .query_opt(
            "SELECT g.erase_offset IS NOT NULL OR g.waits IS NOT NULL
             FROM view.gone g WHERE g.tenant = $1 AND g.kind = $2 AND g.id = $3",
            &[&tenant, &target_kind::PAGE, &page.to_string()],
        )
        .await
        .map_err(|e| describe(&e))?
        .is_some_and(|r| r.get(0));
    let none = || Stood::of(SetMember::Page(page));
    let Some(stood) = page_of(client, tenant, page).await? else {
        return Ok(none());
    };
    // No record need say that a thread was in the threads' namespace.
    Ok(if known || stood.is_thread() {
        stood
    } else {
        none()
    })
}

/// Whether an erasure took this page or entity of the tenant whole: it may still be named
/// as the target of an ACL, which restricts its records and what is about it.
///
/// # Errors
///
/// The database's.
pub async fn is_gone<C: PgClient>(
    client: &C,
    tenant: &str,
    what: &SetMember,
) -> Result<bool, String> {
    let (kind, id) = Stood::of(what.clone()).key();
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.gone WHERE tenant = $1 AND kind = $2 AND id = $3",
            &[&tenant, &kind, &id],
        )
        .await
        .map_err(|e| describe(&e))?
        .is_some())
}

/// The pages gone from under what refuses a viewer, each with where it stood: one of
/// `pages` as its home or a page above it, a talk page of one of `subjects`, or a page of
/// one of `actors`. Those a namespace alone decides are found where the rows are read
/// ([`crate::feed::visible_targets`]). One that is [`unplaced`] is under each of `pages`
/// that is a talk page where it can have been, and only those are given as above it.
pub(crate) async fn under<C: PgClient>(
    client: &C,
    tenant: &str,
    pages: &[i64],
    subjects: &[i64],
    actors: &[String],
) -> Result<Vec<(u64, Stood)>, String> {
    if pages.is_empty() && subjects.is_empty() && actors.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "WITH over AS MATERIALIZED (
                   SELECT t.page_id, t.namespaces FROM ({talks}) t WHERE t.page_id = ANY($3))
                 SELECT g.namespaces, g.home,
                        CASE WHEN {unplaced} THEN ARRAY(
                          SELECT o.page_id FROM over o WHERE o.namespaces && g.namespaces
                             AND o.page_id::text <> g.id) ELSE g.pages END,
                        g.subjects, g.actors, g.encloses, g.id
                 FROM view.gone g
                 WHERE g.tenant = $1 AND g.kind = $2 AND g.enclosed
                   AND (g.home = ANY($3) OR g.pages && $3 OR g.subjects && $4 OR g.actors && $5
                        OR {unplaced} AND EXISTS (
                             SELECT 1 FROM over o WHERE o.namespaces && g.namespaces
                                AND o.page_id::text <> g.id))
                   AND NOT EXISTS (SELECT 1 FROM view.page p WHERE p.tenant = g.tenant
                                   AND p.page_id = CASE WHEN g.kind = $2 THEN g.id::bigint END)",
                talks = nested_talks(),
                unplaced = unplaced("g")
            ),
            &[&tenant, &target_kind::PAGE, &pages, &subjects, &actors],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .filter_map(|r| {
            let page = r.get::<_, String>(6).parse().ok()?;
            Some((page, Stood::read(r, page)))
        })
        .collect())
}

/// Writes the rows of what an `erase` record took whole, in the transaction that appends
/// it. What it says replaces what was known; what is only derived never does.
pub(crate) async fn apply(cx: &PgCx, record: &Record) -> Result<usize, String> {
    let Some(erase) = Erase::read(record)? else {
        return Ok(0);
    };
    let from = partition_info(cx, record.header().partition).await?;
    let tenant = from.tenant.as_str();
    let said = !erase.stood.is_empty();
    let stood = if said {
        erase.stood.clone()
    } else {
        derived(cx, tenant, record, &erase)
            .await?
            .into_iter()
            .collect()
    };
    let at = i64::try_from(record.header().offset).map_err(|e| e.to_string())?;
    let mut rows = 0;
    for s in &stood {
        // The graph it is taken from, which held it. A source's or a mirror's entity whose
        // local records are erased is still that graph's.
        let graphs: Vec<&str> = match &s.what {
            SetMember::Entity(id)
                if from.name != "local"
                    || EntityId::parse(id).is_ok_and(|id| id.form() == IdForm::Local) =>
            {
                vec![&from.name]
            }
            _ => Vec::new(),
        };
        let known = if said { Known::Said(at) } else { Known::Not };
        rows += put(cx, tenant, s, &graphs, known).await?;
        if said {
            rows += below(cx, tenant, s).await?;
        }
    }
    // The talk page of a page that is gone has no title either, which was the page's. A
    // record that does not say where it stood leaves it to where the page did.
    for (page, talk) in talk_pages(cx, tenant, stood.iter().filter_map(Stood::page)).await? {
        let of = |id: u64| stood.iter().find(|s| s.page() == Some(id));
        if let (Some(page), None) = (of(page), of(talk)) {
            let moved = was_moved(cx, record, &erase).await?;
            let stood = beside(cx, tenant, talk, page, moved).await?;
            rows += untold(cx, tenant, talk, &stood).await?;
        }
    }
    for (page, id) in entities(cx, tenant, record, &erase).await? {
        rows += crate::threads::name_entity_talk(cx, tenant, page, &id).await?;
    }
    Ok(usize::try_from(rows).unwrap_or(usize::MAX))
}

/// By what a row of `view.gone` is known.
#[derive(Debug, Clone, Copy)]
enum Known {
    /// The record at this offset, which took the thing, says it.
    Said(i64),
    /// No record does.
    Not,
    /// The title is that of this page, which has it; `None` for a user without a name.
    Waits(Option<i64>),
}

/// Writes the row of one thing: over what is there where the record that took it says it.
async fn put(
    cx: &PgCx,
    tenant: &str,
    s: &Stood,
    graphs: &[&str],
    known: Known,
) -> Result<u64, String> {
    let (erased_at, waits) = match known {
        Known::Said(at) => (s.page().map(|_| at), None),
        Known::Not => (None, None),
        Known::Waits(holder) => (None, holder),
    };
    let db = |ids: &BTreeSet<u64>| -> Vec<i64> {
        ids.iter().filter_map(|p| i64::try_from(*p).ok()).collect()
    };
    let (kind, id) = s.key();
    let deleted = match s.page() {
        Some(page) => crate::moderation::is_deleted(cx, tenant, page).await?,
        None => false,
    };
    cx.execute(
        &format!(
            "INSERT INTO view.gone AS g (tenant, kind, id, entity_type, namespaces, home,
                                         pages, subjects, actors, encloses, graphs,
                                         erase_offset, deleted, waits)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             ON CONFLICT (tenant, kind, id) DO UPDATE SET
               graphs = ARRAY(SELECT x FROM unnest(g.graphs || EXCLUDED.graphs) x
                              GROUP BY x ORDER BY x){}",
            if matches!(known, Known::Said(_)) {
                ", entity_type = coalesce(EXCLUDED.entity_type, g.entity_type),
                   namespaces = EXCLUDED.namespaces, home = EXCLUDED.home,
                   pages = EXCLUDED.pages, subjects = EXCLUDED.subjects,
                   actors = EXCLUDED.actors, encloses = EXCLUDED.encloses,
                   erase_offset = EXCLUDED.erase_offset, deleted = EXCLUDED.deleted,
                   waits = EXCLUDED.waits"
            } else {
                ""
            }
        ),
        &[
            &tenant,
            &kind,
            &id,
            &s.entity_type,
            &s.namespaces.iter().copied().collect::<Vec<i32>>(),
            &s.home.and_then(|h| i64::try_from(h).ok()),
            &db(&s.pages),
            &db(&s.subjects),
            &s.actors.iter().cloned().collect::<Vec<String>>(),
            &db(&s.encloses),
            &graphs,
            &erased_at,
            &deleted,
            &waits,
        ],
    )
    .await
    .map_err(|e| describe(&e))
}

/// Puts a talk page above those without a title that the SQL condition `which` on the row
/// `g` is true of, and the pages whose restriction takes it with them. Its parameters begin
/// at `$5`.
async fn put_above(
    cx: &PgCx,
    tenant: &str,
    talk: u64,
    subjects: &BTreeSet<u64>,
    which: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<u64, String> {
    let talk = vec![i64::try_from(talk).map_err(|e| e.to_string())?];
    let subjects: Vec<i64> = subjects
        .iter()
        .filter_map(|p| i64::try_from(*p).ok())
        .collect();
    let mut all: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
        vec![&tenant, &target_kind::PAGE, &talk, &subjects];
    all.extend(params);
    cx.execute(
        &format!(
            "UPDATE view.gone g SET
               pages = ARRAY(SELECT DISTINCT x FROM unnest(g.pages || $3) x ORDER BY x),
               subjects = ARRAY(SELECT DISTINCT x FROM unnest(g.subjects || $4) x ORDER BY x)
             WHERE g.tenant = $1 AND g.kind = $2 AND g.enclosed AND g.home IS NULL
               AND g.namespaces && {} AND NOT (g.pages @> $3 AND g.subjects @> $4) AND {which}",
            nested_sql()
        ),
        &all,
    )
    .await
    .map_err(|e| describe(&e))
}

/// Writes the row of a talk page of which no record says where it stood, but in which places
/// it can have been.
async fn untold(cx: &PgCx, tenant: &str, talk: u64, stood: &Stood) -> Result<u64, String> {
    let rows = put(cx, tenant, stood, &[], Known::Not).await?;
    // It is over those too that wait for the title of a subpage, whose rows name it.
    let waiting = format!(
        "g.waits IN (SELECT p.page_id FROM view.page p
           JOIN view.gone o ON o.tenant = p.tenant AND o.kind = $2
            AND o.id = ($3::bigint[])[1]::text AND {} AND {}
           WHERE p.tenant = $1)",
        unplaced("o"),
        under_unplaced("p", "o")
    );
    Ok(rows + put_above(cx, tenant, talk, &stood.subjects, &waiting, &[]).await?)
}

/// Writes where a talk page stands that was begun while its page had one of these titles, and
/// nothing says which: it has none of them itself, and is held to be in the talk namespace of
/// each, and each user's whose page one is (0126 A86).
pub(crate) async fn somewhere(
    cx: &PgCx,
    tenant: &str,
    talk: u64,
    page: u64,
    titles: &BTreeSet<(i32, String)>,
) -> Result<u64, String> {
    let mut stood = Stood {
        subjects: BTreeSet::from([page]),
        ..Stood::of(SetMember::Page(talk))
    };
    for (ns, title) in titles {
        if let Some(ns) = scatter_titles::talk_number(*ns) {
            stood.namespaces.insert(ns);
            let users = acl_read::users_of(cx, tenant, ns, title).await?;
            stood.actors.extend(users.iter().map(ToString::to_string));
        }
    }
    let mut rows = 0;
    if let Some(ns) = stood.namespaces.iter().find(|ns| nested().contains(ns)) {
        rows += begun(cx, tenant, talk, page, Some(*ns)).await?;
    }
    Ok(rows + untold(cx, tenant, talk, &stood).await?)
}

/// Writes what the `erase` record that took a talk page's title says of those around it: it
/// was above those without a title that the record names and no others, which a rebuild,
/// that never gave it its title, could not tell; and it is no longer among those that have
/// one and are enclosed.
async fn below(cx: &PgCx, tenant: &str, stood: &Stood) -> Result<u64, String> {
    let (Some(talk), None) = (stood.page(), stood.home) else {
        return Ok(0);
    };
    if !stood.namespaces.iter().any(|ns| nested().contains(ns)) {
        return Ok(0);
    }
    let named: Vec<String> = stood.encloses.iter().map(ToString::to_string).collect();
    let above = "g.id = ANY($5)";
    let rows = put_above(cx, tenant, talk, &stood.subjects, above, &[&named]).await?;
    let id = i64::try_from(talk).map_err(|e| e.to_string())?;
    let taken = cx
        .execute(
            "UPDATE view.gone g SET
               pages = CASE WHEN g.id = ANY($3) THEN g.pages ELSE array_remove(g.pages, $2) END,
               subjects = CASE WHEN g.id = ANY($3) THEN g.subjects ELSE array_remove(g.subjects, (
                 SELECT k.target_id::bigint FROM view.talk_page k
                 WHERE k.tenant = $1 AND k.page_id = $2 AND k.target_kind = $4)) END,
               encloses = array_remove(g.encloses, $2)
             WHERE g.tenant = $1 AND g.home IS NULL
               AND (g.encloses @> ARRAY[$2::bigint]
                    OR g.enclosed AND g.pages @> ARRAY[$2::bigint] AND NOT g.id = ANY($3))",
            &[&tenant, &id, &named, &TARGET_PAGE],
        )
        .await
        .map_err(|e| describe(&e))?;
    Ok(rows + taken)
}

/// Writes which talk pages without a title are above and below one that is begun on
/// `subject`: those of the pages that are gone and that enclose the subject still, or that
/// it enclosed, as the page does itself until it is moved ([`moved_since`]). It is among
/// what the first enclose, and above the second. `ns` is where it stands, which a rebuild
/// does not know of a page that is erased later: what it writes too much is put right by the
/// record that took that page ([`below`]).
pub(crate) async fn begun(
    cx: &PgCx,
    tenant: &str,
    talk: u64,
    subject: u64,
    ns: Option<i32>,
) -> Result<u64, String> {
    if ns.is_some_and(|ns| !nested().contains(&ns)) {
        return Ok(0);
    }
    let id = |page: u64| i64::try_from(page).map_err(|e| e.to_string());
    let (talk_id, subject_id) = (id(talk)?, id(subject)?);
    let (mut over, mut under) = (Vec::new(), Vec::new());
    for r in cx
        .query(
            &format!(
                "SELECT t.id, g.encloses @> ARRAY[$4::bigint] FROM view.gone g
                 JOIN view.talk_page k ON k.tenant = g.tenant AND k.target_kind = $3
                  AND k.target_id = g.id
                 JOIN view.gone t ON t.tenant = g.tenant AND t.kind = g.kind
                  AND t.id = k.page_id::text AND t.home IS NULL AND t.namespaces && {}
                 WHERE g.tenant = $1 AND g.kind = $2
                   AND (g.encloses @> ARRAY[$4::bigint] OR g.enclosed AND g.pages @> ARRAY[$4::bigint])
                   AND NOT {} AND NOT {}",
                nested_sql(),
                unplaced("t"),
                moved_since("$4::bigint")
            ),
            &[&tenant, &target_kind::PAGE, &TARGET_PAGE, &subject_id],
        )
        .await
        .map_err(|e| describe(&e))?
    {
        let other: String = r.get(0);
        if r.get(1) {
            over.push(other);
        } else {
            under.push(other);
        }
    }
    let mut rows = 0;
    if !over.is_empty() {
        rows += cx
            .execute(
                "UPDATE view.gone g SET encloses = ARRAY(
                   SELECT DISTINCT x FROM unnest(g.encloses || $4::bigint) x ORDER BY x)
                 WHERE g.tenant = $1 AND g.kind = $2 AND g.id = ANY($3)",
                &[&tenant, &target_kind::PAGE, &over, &talk_id],
            )
            .await
            .map_err(|e| describe(&e))?;
    }
    if !under.is_empty() {
        let subjects = BTreeSet::from([subject]);
        rows += put_above(cx, tenant, talk, &subjects, "g.id = ANY($5)", &[&under]).await?;
    }
    Ok(rows)
}

/// Puts a talk page that has just got its title, in `ns`, above those that wait for the
/// title of a subpage of it.
pub(crate) async fn titled(cx: &PgCx, tenant: &str, talk: i64, ns: i32) -> Result<u64, String> {
    if !nested().contains(&ns) {
        return Ok(0);
    }
    let talk = u64::try_from(talk).map_err(|e| e.to_string())?;
    let subjects = acl_read::subjects_of(cx, tenant, &[talk]).await?;
    let subjects: BTreeSet<u64> = subjects.into_iter().map(|s| s.page).collect();
    let waiting = "g.waits IN (SELECT p.page_id FROM view.page t
                     JOIN view.page p ON p.tenant = t.tenant AND p.ns = t.ns
                      AND p.title COLLATE \"C\" > (t.title || '/') COLLATE \"C\"
                      AND p.title COLLATE \"C\" < (t.title || '0') COLLATE \"C\"
                     WHERE t.tenant = $1 AND t.page_id = ANY($3))";
    put_above(cx, tenant, talk, &subjects, waiting, &[]).await
}

/// Writes where a talk page stands that has no title: at `named`, which another page has,
/// or for a user without a name, in User talk. It has no row to say it, as one that is gone
/// has none.
pub(crate) async fn unnamed(
    cx: &PgCx,
    tenant: &str,
    talk: u64,
    named: Option<(i32, &str)>,
    actor: Option<&str>,
) -> Result<u64, String> {
    let (mut stood, holder) = match named {
        Some((ns, title)) => (
            Stood::at(cx, tenant, talk, ns, title).await?,
            holder(cx, tenant, ns, title).await?,
        ),
        None => (
            Stood {
                namespaces: BTreeSet::from([NS_USER_TALK]),
                ..Stood::of(SetMember::Page(talk))
            },
            None,
        ),
    };
    stood.actors.extend(actor.map(ToString::to_string));
    put(cx, tenant, &stood, &[], Known::Waits(holder)).await
}

/// The page that has a title, a reservation too. A deleted one does not keep it from
/// another.
async fn holder(cx: &PgCx, tenant: &str, ns: i32, title: &str) -> Result<Option<i64>, String> {
    Ok(cx
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT deleted",
            &[&tenant, &ns, &title],
        )
        .await
        .map_err(|e| describe(&e))?
        .map(|r| r.get(0)))
}

/// Takes the row [`unnamed`] wrote of a talk page that has its title now; the page's own row
/// says where it is, and whether it is deleted. The others that waited for the title of the
/// page that had it wait for this one's.
pub(crate) async fn named(cx: &PgCx, tenant: &str, talk: i64) -> Result<u64, String> {
    let Some(row) = cx
        .query_opt(
            "DELETE FROM view.gone WHERE tenant = $1 AND kind = $2 AND id = $3
             RETURNING deleted, waits, namespaces",
            &[&tenant, &target_kind::PAGE, &talk.to_string()],
        )
        .await
        .map_err(|e| describe(&e))?
    else {
        return Ok(0);
    };
    let mut rows = cx
        .execute(
            "UPDATE view.gone SET waits = $2 WHERE tenant = $1 AND waits = $3",
            &[&tenant, &talk, &row.get::<_, Option<i64>>(1)],
        )
        .await
        .map_err(|e| describe(&e))?;
    for ns in row.get::<_, Vec<i32>>(2) {
        rows += titled(cx, tenant, talk, ns).await?;
    }
    Ok(rows + crate::pages::set_deleted(cx, tenant, talk, row.get(0)).await?)
}

/// Marks a page that is gone deleted or not, as [`crate::pages::set_deleted`] marks one that
/// stands: what it is home to goes with it (09 §4.4; [`home_stands!`](crate::home_stands)).
pub(crate) async fn set_deleted(
    cx: &PgCx,
    tenant: &str,
    page: i64,
    deleted: bool,
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.gone SET deleted = $4
          WHERE tenant = $1 AND kind = $2 AND id = $3 AND deleted IS DISTINCT FROM $4",
        &[&tenant, &target_kind::PAGE, &page.to_string(), &deleted],
    )
    .await
    .map_err(|e| describe(&e))
}

/// The talk pages of these pages, each after its page. A board is its own and is left out.
async fn talk_pages<C: PgClient>(
    client: &C,
    tenant: &str,
    pages: impl IntoIterator<Item = u64>,
) -> Result<Vec<(u64, u64)>, String> {
    let ids: Vec<String> = pages.into_iter().map(|p| p.to_string()).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT target_id, page_id FROM view.talk_page
             WHERE tenant = $1 AND target_kind = $2 AND target_id = ANY($3)
               AND target_id <> page_id::text ORDER BY page_id",
            &[&tenant, &TARGET_PAGE, &ids],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .filter_map(|r| {
            Some((
                r.get::<_, String>(0).parse().ok()?,
                u64::try_from(r.get::<_, i64>(1)).ok()?,
            ))
        })
        .collect())
}

/// Whether a page an `erase` record took whole was ever moved, which its erased records tell
/// still: a page record with no part for a text is a move's. An upload's record has none
/// either and is no page record. Neither has an adopted revision whose source withheld it,
/// and a page with one is taken for moved.
async fn was_moved(cx: &PgCx, record: &Record, erase: &Erase) -> Result<bool, String> {
    let Targets::Offsets(offsets) = &erase.targets else {
        return Ok(true);
    };
    let records = scatter_log_postgres::log::read_many(cx, record.header().partition, offsets)
        .await
        .map_err(|e| e.to_string())?;
    Ok(records
        .iter()
        .filter(|(_, r)| r.header().payload_type == scatter_pages::PAYLOAD_PAGE)
        .any(|(_, r)| r.body().part(scatter_pages::TEXT_PART).is_none()))
}

/// Where the talk page `talk` of a page stood that an erasure took, whose record does not
/// say: in the talk namespace of the page's, and the same user's.
///
/// A talk page does not follow its page to another title. So where the page was moved, and
/// where the record does not say where the page stood either, **the talk page may have been
/// in any namespace** a page's talk page can be in (0126 A85), the tenant's own among them,
/// and it is held to be in each: what is at stake is the text of a discussion, so a
/// restriction on any of them hides it, and where there is none it is read as it was. An
/// entity's, a board's and a thread's are left out, whose talk pages are known. It is not
/// taken for every user's: accounts are hidden as a matter of routine, and each such act
/// would take all of these discussions with it.
///
/// Where one of its namespaces has subpages it is [`unplaced`], and its row names nothing
/// that is above it or below it, though the page's may: which talk pages were begun on those
/// pages since, and which are there of pages that have been moved away, it does not tell.
async fn beside(
    cx: &PgCx,
    tenant: &str,
    talk: u64,
    page: &Stood,
    moved: bool,
) -> Result<Stood, String> {
    let mut stood = Stood {
        namespaces: page
            .namespaces
            .iter()
            .filter_map(|ns| scatter_titles::talk_number(*ns))
            .collect(),
        subjects: page.page().into_iter().collect(),
        actors: page.actors.clone(),
        ..Stood::of(SetMember::Page(talk))
    };
    if moved || stood.namespaces.is_empty() {
        let names = crate::pages::TenantNames::load(cx.conn(), tenant).await?;
        let pages = names.namespaces();
        let pages = pages.iter().filter(|n| {
            n.kind == scatter_titles::Kind::Pages
                && !crate::threads::own_talk_page(n.id)
                && !acl_read::ENTITY_NAMESPACES
                    .iter()
                    .any(|(_, ns)| *ns == n.id)
        });
        let talks = pages.filter_map(|n| n.talk.filter(|t| *t != n.id));
        stood.namespaces.extend(talks);
    }
    Ok(stood)
}

/// The entities whose change sets an `erase` record took the content of, each after the
/// page ID its records carry. A rebuild reads those without what they said, so an entity's
/// talk page that was begun on one of them gets its name from here: the entity's ID, which an
/// erasure leaves.
async fn entities(
    cx: &PgCx,
    tenant: &str,
    record: &Record,
    erase: &Erase,
) -> Result<Vec<(u64, EntityId)>, String> {
    let partition = record.header().partition;
    if !erase.part_names().iter().any(|p| p == "content") {
        return Ok(Vec::new());
    }
    let named: Vec<(u64, String)> = match &erase.targets {
        Targets::Key(key) => {
            let owner = Some(tenant).filter(|t| !t.is_empty());
            scatter_log_postgres::reads::page_id_of(cx, owner, key)
                .await
                .map_err(|e| e.to_string())?
                .map(|page| (page, key.clone()))
                .into_iter()
                .collect()
        }
        Targets::Offsets(offsets) => {
            let offsets: Vec<i64> = offsets
                .iter()
                .filter_map(|o| i64::try_from(*o).ok())
                .collect();
            Slice::new(1, 2, 2, 3)
                .query(
                    cx,
                    |records| {
                        format!(
                            "SELECT DISTINCT r.partition, r.page_id, r.key FROM {records} r
                             WHERE r.payload_type = $4 AND r.page_id IS NOT NULL
                               AND r.key IS NOT NULL"
                        )
                    },
                    &[
                        &vec![partition_to_db(partition)],
                        &None::<i64>,
                        &offsets,
                        &crate::common::PAYLOAD_CHANGESET,
                    ],
                )
                .await
                .map_err(|e| e.to_string())?
                .iter()
                .filter_map(|r| {
                    let page = r.get::<_, i64>(Slice::FIRST + 1);
                    Some((u64::try_from(page).ok()?, r.get(Slice::FIRST + 2)))
                })
                .collect()
        }
    };
    let mut out = Vec::new();
    for (page, key) in named {
        if let Some(id) = crate::common::entity_named(cx, &key).await? {
            out.push((page, id));
        }
    }
    Ok(out)
}

/// What the log still says of where a thing stood whose `erase` record does not: that it
/// is gone, and the namespace of a thread, by what its records are. `None` for an erasure
/// that took nothing whole. Migration `0107_gone` writes the same of the records before it.
async fn derived(
    cx: &PgCx,
    tenant: &str,
    record: &Record,
    erase: &Erase,
) -> Result<Option<Stood>, String> {
    if !erase.part_names().iter().any(|p| p == "content") {
        return Ok(None);
    }
    let h = record.header();
    let offsets: Vec<i64> = match &erase.targets {
        Targets::Key(key) => {
            let id = crate::common::entity_named(cx, key).await?;
            return Ok(id.map(|id| Stood::of(SetMember::Entity(id.as_str().to_string()))));
        }
        Targets::Offsets(o) => o.iter().filter_map(|o| i64::try_from(*o).ok()).collect(),
    };
    // By offset and not by subject, it took one record and no page (0006 A39).
    let Some(page) = h.page_id else {
        return Ok(None);
    };
    let thread = !Slice::new(1, 2, 2, 3)
        .query(
            cx,
            |records| {
                format!("SELECT r.partition FROM {records} r WHERE r.payload_type = $4 LIMIT 1")
            },
            &[
                &vec![partition_to_db(h.partition)],
                &None::<i64>,
                &offsets,
                &crate::threads::PAYLOAD,
            ],
        )
        .await
        .map_err(|e| e.to_string())?
        .is_empty();
    // A page that is its own talk page and no thread is a board.
    let ns = if thread {
        Some(NS_THREAD)
    } else {
        let about = crate::queries::threads::talk_target(cx, tenant, page)
            .await
            .map_err(|e| describe(&e))?;
        (about == Some((TARGET_PAGE, page.to_string()))).then_some(NS_BOARD)
    };
    let namespaces = ns.into_iter().collect();
    Ok(Some(Stood {
        namespaces,
        ..Stood::of(SetMember::Page(page))
    }))
}

/// Takes the rows of a tenant's partitions before a replay.
pub(crate) async fn reset(cx: &PgCx, partition: u64) -> Result<(), String> {
    let tenant = partition_info(cx, partition).await?.tenant;
    cx.execute("DELETE FROM view.gone WHERE tenant = $1", &[&tenant])
        .await
        .map_err(|e| describe(&e))?;
    Ok(())
}

/// The SQL that is true of a page that stands, by an ID expression, that was moved after
/// the erasure that the row `g` of `view.gone` is of, and so is no longer among the pages
/// that one encloses. A move's row is the one that names the record that holds its text,
/// which is how a page's moves are found without its other revisions.
pub(crate) fn moved_since(page: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM view.entity_revision moved_r
                 WHERE moved_r.tenant = g.tenant AND moved_r.entity_id = ({page})::text
                   AND moved_r.text_offset IS NOT NULL
                   AND moved_r.\"offset\" > g.erase_offset)"
    )
}

/// The SQL that is true of a page, by an ID expression on the tenant expression `tenant`,
/// that is gone from one of the namespaces of the array parameter `namespaces`.
pub(crate) fn page_in(id: &str, tenant: &str, namespaces: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM view.gone g WHERE g.tenant = {tenant}
                 AND g.kind = {} AND g.id = {id} AND g.namespaces && {namespaces})",
        target_kind::PAGE
    )
}
