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
//! **An `erase` record from before this says nothing of it** (`derived`). What its
//! targets are still tells a thread, which is in a namespace of its own. Of any other page
//! the namespace is not known, not of one that holds a file either, since a file page can
//! be moved; its row says so by naming none, and nothing is guessed. Its own ACL and a set
//! name it by its ID, and still hide it.

use std::collections::BTreeSet;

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
use crate::threads::TARGET_ACTOR;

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
    /// The pages that were its subpages, each of which it encloses until that one is moved.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub encloses: BTreeSet<u64>,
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
        let (ns, title): (i32, String) = (row.get(0), row.get(1));
        let pages = acl_read::ancestors(client, tenant, Some(page), ns, &title).await?;
        let mut talks = vec![page];
        talks.extend(&pages);
        Ok(Some(Self {
            namespaces: BTreeSet::from([ns]),
            subjects: acl_read::subjects_of(client, tenant, &talks)
                .await?
                .into_iter()
                .map(|(_, subject)| subject)
                .collect(),
            actors: acl_read::users_of(client, tenant, ns, &title)
                .await?
                .iter()
                .map(ToString::to_string)
                .collect(),
            encloses: subpages_of(client, tenant, page).await?,
            pages: pages.into_iter().collect(),
            ..Self::of(SetMember::Page(page))
        }))
    }

    /// Where a thread stands, for the erasure that is about to take it: under its home,
    /// and under whatever its home is under; and where each talk page stands that goes with
    /// it, as the last thread there (`threads::clear`).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn of_thread<C: PgClient>(
        client: &C,
        tenant: &str,
        thread: u64,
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
                 JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.talk_page_id
                 WHERE t.tenant = $1 AND t.thread_id = $2
                   AND p.content_model = 'triplespace-talk' AND NOT p.reserved
                   AND NOT EXISTS (SELECT 1 FROM view.talk_page_thread o
                                   WHERE o.tenant = t.tenant AND o.talk_page_id = t.talk_page_id
                                     AND o.thread_id <> t.thread_id)
                 ORDER BY 1",
                &[&tenant, &id],
            )
            .await
            .map_err(|e| describe(&e))?
        {
            let talk = u64::try_from(r.get::<_, i64>(0)).map_err(|e| e.to_string())?;
            out.extend(Self::of_page(client, tenant, talk).await?);
        }
        Ok(out)
    }

    /// Where an entity stands: of which type it is. The graph it is taken from needs no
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
        let mut types: Vec<String> = client
            .query(
                "SELECT type FROM view.entity
                 WHERE tenant IN ($1, '') AND id = $2 AND type IS NOT NULL
                 UNION ALL
                 SELECT entity_type FROM view.gone
                 WHERE tenant IN ($1, '') AND kind = $3 AND id = $2 AND entity_type IS NOT NULL",
                &[&tenant, &id, &target_kind::ENTITY],
            )
            .await
            .map_err(|e| describe(&e))?
            .iter()
            .map(|r| r.get(0))
            .collect();
        types.retain(|t| acl_read::type_namespace(t).is_some());
        Ok(Self {
            entity_type: types.into_iter().next(),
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

/// The subpages of one page, or those that one that is gone encloses still.
async fn subpages_of<C: PgClient>(
    client: &C,
    tenant: &str,
    page: u64,
) -> Result<BTreeSet<u64>, String> {
    let found = acl_read::subpages(client, tenant, std::iter::once(page)).await?;
    Ok(found.into_iter().map(|(_, sub)| sub).collect())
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
    Ok(client
        .query_opt(
            "SELECT namespaces, home, pages, subjects, actors, encloses FROM view.gone
             WHERE tenant = $1 AND kind = $2 AND id = $3",
            &[&tenant, &target_kind::PAGE, &page.to_string()],
        )
        .await
        .map_err(|e| describe(&e))?
        .map(|r| Stood::read(&r, page)))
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
/// ([`crate::feed::visible_targets`]).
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
            "SELECT g.namespaces, g.home, g.pages, g.subjects, g.actors, g.encloses, g.id
             FROM view.gone g
             WHERE g.tenant = $1 AND g.kind = $2 AND g.enclosed
               AND (g.home = ANY($3) OR g.pages && $3 OR g.subjects && $4 OR g.actors && $5)
               AND NOT EXISTS (SELECT 1 FROM view.page p WHERE p.tenant = g.tenant
                               AND p.page_id = CASE WHEN g.kind = $2 THEN g.id::bigint END)",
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
    let tenant = from.tenant;
    let said = !erase.stood.is_empty();
    let stood = if said {
        erase.stood
    } else {
        derived(cx, record, &erase).await?.into_iter().collect()
    };
    let at = i64::try_from(record.header().offset).map_err(|e| e.to_string())?;
    let db = |ids: &BTreeSet<u64>| -> Vec<i64> {
        ids.iter().filter_map(|p| i64::try_from(*p).ok()).collect()
    };
    let mut rows = 0;
    for s in &stood {
        let (kind, id) = s.key();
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
        rows += cx
            .execute(
                &format!(
                    "INSERT INTO view.gone AS g (tenant, kind, id, entity_type, namespaces, home,
                                                 pages, subjects, actors, encloses, graphs,
                                                 erase_offset)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                     ON CONFLICT (tenant, kind, id) DO UPDATE SET
                       graphs = ARRAY(SELECT x FROM unnest(g.graphs || EXCLUDED.graphs) x
                                      GROUP BY x ORDER BY x){}",
                    if said {
                        ", entity_type = coalesce(EXCLUDED.entity_type, g.entity_type),
                           namespaces = EXCLUDED.namespaces, home = EXCLUDED.home,
                           pages = EXCLUDED.pages, subjects = EXCLUDED.subjects,
                           actors = EXCLUDED.actors, encloses = EXCLUDED.encloses,
                           erase_offset = EXCLUDED.erase_offset"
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
                    &(said && kind == target_kind::PAGE).then_some(at),
                ],
            )
            .await
            .map_err(|e| describe(&e))?;
    }
    Ok(usize::try_from(rows).unwrap_or(usize::MAX))
}

/// What the log still says of where a thing stood whose `erase` record does not: that it
/// is gone, and the namespace of a thread, by what its records are. `None` for an erasure
/// that took nothing whole. Migration `0107_gone` writes the same of the records before it.
async fn derived(cx: &PgCx, record: &Record, erase: &Erase) -> Result<Option<Stood>, String> {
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
    let namespaces = thread.then_some(NS_THREAD).into_iter().collect();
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
