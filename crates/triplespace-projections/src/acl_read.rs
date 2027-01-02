//! The one viewer (09 §9.2; 0118 §3): the current ACLs along a target's enclosure chain,
//! read from `view.acl` (0016 §4; 0023 §2; 0056 §2–§5), for the routes that decide a read
//! with [`scatter_actors::read_decision`] and the writes that refuse a deleted target; and
//! the chain's index, for what cannot build a chain per row.
//!
//! The chain defines and the index follows it. What encloses what is stated once here and
//! read by both: a page and its subpages (`as_enclosing`), a subject and its talk page
//! (`as_talk`), a user whose name is hidden and their pages (`as_users_page`), a deleted
//! home and its threads ([`home_stands!`](crate::home_stands)), a set and its members
//! ([`Partitions::members_of`]), an entity and every graph that holds it ([`Held`]), and
//! a page an erasure took whole and what it was under ([`crate::gone`]).
//! [`Viewer`] holds the two for one request.
//!
//! - [`page_chain`]: a page, the pages it is a subpage of, its sets, its namespace, the
//!   `pages` graph and the tenant; for a talk page, also its subject, a page or an entity,
//!   where the subject's restriction takes the talk page, and for a user's page the user's
//!   `actor` ACL.
//! - [`thread_chain`]: a thread, and its home talk page or board, which encloses it
//!   (09 §4.4), with that talk page's own chain, and for a user talk page the user's
//!   `actor` ACL, which hides their name and so their talk page (09 §6.3);
//!   [`thread_readable`], whether a principal may read a thread now, as a notification's
//!   recipient must (16 §5.2).
//! - [`entity_chain`]: an entity, the namespace of its type, every graph that holds a
//!   record of it, its sets and the tenant.
//! - [`title_chain`]: a title no page holds yet, for a `create`: its reservation
//!   ([`reservation`], 09 §4.8), the namespace, the `pages` graph and the tenant.
//! - [`listing_chain`]: the page a thread is listed on through a page target, its talk
//!   page (a board is its own), for the `edit` that `create`, `attach`, `move` and `pin`
//!   need there (09 §2).
//! - [`record_acls`]: the `record` ACLs of a set of records, which hide parts of them.
//! - [`removed`]: whether a moderation restriction is in force anywhere on a chain, which
//!   is what makes a thread or page deleted for everyone, its deletion group included,
//!   when it comes to writing.
//! - [`hidden`]: the index, for one principal on a tenant: what a list leaves out because
//!   a restriction on it or on what encloses it refuses the principal (0056 §5; 09 §5.3),
//!   with which of that is removed and not absent ([`Hidden::removed`]), for the reads
//!   that list, count, link and look up pages by title, ID or revision.
//! - [`Viewer::hidden_names`]: which of some actors' names the viewer may not see, because
//!   a username-hiding `actor` ACL it does not satisfy is in force (09 §6.3).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use scatter_actors::acl::SetMember;
use scatter_actors::evaluate::Effective;
use scatter_actors::{Acl, ReadKind, Target as AclTarget, Timestamp};
use scatter_log_postgres::PgClient;
use scatter_wikibase_model::entity::EntityType;
use serde_json::Value;

use crate::common::Partitions;
use crate::gone::{self, Stood};
use crate::threads::TARGET_PAGE;

const NS_THREAD_I64: i64 = scatter_threads::NS_THREAD as i64;

/// The `Thread` namespace, 214.
pub(crate) const NS_THREAD: i32 = scatter_threads::NS_THREAD;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// The current ACLs of these targets, in the order given; targets with none are skipped.
/// They come through [`Partitions::acls`], which a server's read path answers from L0.
pub async fn current<C: Partitions>(
    client: &C,
    tenant: &str,
    targets: &[AclTarget],
) -> Result<Vec<Acl>, String> {
    let keys: Vec<String> = targets.iter().map(AclTarget::key).collect();
    let mut by_key = client.acls(tenant, &keys).await?;
    Ok(keys.iter().filter_map(|k| by_key.remove(k)).collect())
}

/// The current ACL of each of these targets, by key, asked of `view.acl`.
///
/// # Errors
///
/// The database's, or a row that is not an ACL.
pub async fn acls_by_key<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
) -> Result<BTreeMap<String, Acl>, String> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = client
        .query(
            "SELECT target, restrictions, read_kind, extra FROM view.acl
             WHERE tenant = $1 AND target = ANY($2)",
            &[&tenant, &keys],
        )
        .await
        .map_err(|e| sql(&e))?;
    rows.iter().map(acl_of).collect()
}

/// The sets each of these `kind` members is in, asked of `view.set_member`.
///
/// # Errors
///
/// The database's.
pub async fn sets_by_member<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    ids: &[String],
) -> Result<BTreeMap<String, Vec<u64>>, String> {
    let mut out: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = client
        .query(
            "SELECT id, set_id FROM view.set_member
             WHERE tenant = $1 AND kind = $2 AND id = ANY($3) ORDER BY id, set_id",
            &[&tenant, &kind, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &rows {
        if let Ok(set) = u64::try_from(r.get::<_, i64>(1)) {
            out.entry(r.get(0)).or_default().push(set);
        }
    }
    Ok(out)
}

/// A `view.acl` row, selected as `target, restrictions, read_kind, extra`, as its ACL.
pub fn acl_of(r: &tokio_postgres::Row) -> Result<(String, Acl), String> {
    let key: String = r.get(0);
    let mut v = serde_json::Map::new();
    v.insert("target".into(), Value::String(key.clone()));
    v.insert("restrictions".into(), r.get::<_, Value>(1));
    if let Some(k) = r.get::<_, Option<String>>(2) {
        v.insert("read_kind".into(), Value::String(k));
    }
    if let Some(Value::Object(extra)) = r.get::<_, Option<Value>>(3) {
        v.extend(extra);
    }
    let acl: Acl =
        serde_json::from_value(Value::Object(v)).map_err(|e| format!("view.acl `{key}`: {e}"))?;
    Ok((key, acl))
}

/// The ACLs of a tenant whose `read` restriction bears on something other than its own
/// target, asked of `view.acl`: every confidential one, a deletion that kept one
/// (09 §5.2), every `actor` ACL, which hides the user's pages and the threads on their
/// talk page (09 §6.3), and a moderation restriction on a tenant, a graph, a namespace or
/// a set. They are what the index is built from ([`hidden`]), and few. A deletion of one
/// page, entity or record is not among them: it is the row's own flag (`view.page.deleted`
/// and, for the threads the page is home to, [`HOME_STANDS`]).
///
/// # Errors
///
/// The database's, or a row that is not an ACL.
pub async fn enclosing_acls<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<Acl>, String> {
    let rows = client
        .query(
            "SELECT target, restrictions, read_kind, extra FROM view.acl
             WHERE tenant = $1
               AND (read_kind = 'confidential' OR extra ? 'confidential'
                    OR target LIKE 'acl:actor:%'
                    OR (read_kind = 'moderation'
                        AND (target LIKE 'acl:tenant:%' OR target LIKE 'acl:graph:%'
                             OR target LIKE 'acl:namespace:%' OR target LIKE 'acl:set:%')))
             ORDER BY target",
            &[&tenant],
        )
        .await
        .map_err(|e| sql(&e))?;
    rows.iter().map(|r| acl_of(r).map(|(_, acl)| acl)).collect()
}

/// The members of each of these sets, asked of `view.set_member`: the table the chain
/// reads a member's sets from ([`sets_by_member`]), read the other way.
///
/// # Errors
///
/// The database's.
pub async fn members_by_set<C: PgClient>(
    client: &C,
    tenant: &str,
    sets: &[u64],
) -> Result<BTreeMap<u64, Vec<SetMember>>, String> {
    let mut out: BTreeMap<u64, Vec<SetMember>> = BTreeMap::new();
    if sets.is_empty() {
        return Ok(out);
    }
    let ids: Vec<i64> = sets.iter().filter_map(|s| i64::try_from(*s).ok()).collect();
    let rows = client
        .query(
            "SELECT set_id, kind, id FROM view.set_member
             WHERE tenant = $1 AND set_id = ANY($2) ORDER BY set_id, kind, id",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &rows {
        let Ok(set) = u64::try_from(r.get::<_, i64>(0)) else {
            continue;
        };
        let id: String = r.get(2);
        let member = match r.get::<_, String>(1).as_str() {
            "page" => match id.parse() {
                Ok(p) => SetMember::Page(p),
                Err(_) => continue,
            },
            _ => SetMember::Entity(id),
        };
        out.entry(set).or_default().push(member);
    }
    Ok(out)
}

/// Whether a moderation `read` restriction is in force on the chain: the target, or what
/// encloses it, is deleted, hidden or taken down.
#[must_use]
pub fn removed(chain: &[Acl], at: Timestamp) -> bool {
    chain.iter().any(|a| {
        a.restriction_at(scatter_actors::acl::READ, at).is_some()
            && a.read_kind != Some(ReadKind::Confidential)
    })
}

// ---------------------------------------------------------------------------------------
// The enclosure rules (09 §4.4, §6.3). Each is stated once here. A chain builder applies
// it to the ACL of a target that encloses the one being read; the index ([`hidden`])
// applies the same function to an ACL the viewer does not satisfy, to learn what it does
// to the targets it encloses. So the chain and the index are two readings of one
// definition (09 §9.2; 0118 §3), and the test of 09 §5.8 case 9 holds them to it.
// ---------------------------------------------------------------------------------------

/// A page's ACL as it encloses a **subpage**: everything but a deletion, which is of the
/// page alone, as in MediaWiki; a confidential restriction the deletion kept is still in
/// force. `None` when nothing is left.
fn as_enclosing(mut acl: Acl) -> Option<Acl> {
    if acl.read_kind == Some(ReadKind::Moderation) {
        acl.restrictions.remove(scatter_actors::acl::READ);
        acl.read_kind = None;
        if let Some(c) = acl.confidential.take() {
            acl.restrictions
                .insert(scatter_actors::acl::READ.to_string(), c);
            acl.read_kind = Some(ReadKind::Confidential);
        }
    }
    acl.talk = false;
    acl.confidential_talk = false;
    (!acl.restrictions.is_empty()).then_some(acl)
}

/// A subject's ACL, a page's or an entity's, as it bears on its **talk page** (09 §4.4;
/// 0056 A24; 0023 A35): all of it when the restriction took the talk page (`talk`). On a
/// deleted confidential subject the two restrictions say so separately: `talk` is the
/// deletion's and `confidential_talk` the kept confidential restriction's, and each reaches
/// the talk page only with its own flag. `None` when neither took it.
///
/// Only a `read` restriction takes the talk page: an entity undeleted before 0023 A35 left
/// its deletion's `talk` on what remained of the ACL, and one that was confidential what its
/// restriction had taken in `confidential_talk`.
fn as_talk(mut acl: Acl) -> Option<Acl> {
    match acl.read_kind {
        None => return None,
        Some(ReadKind::Confidential) => {
            return (acl.talk || acl.confidential_talk).then_some(acl);
        }
        Some(ReadKind::Moderation) if acl.confidential.is_none() => {
            return acl.talk.then_some(acl);
        }
        Some(ReadKind::Moderation) => {}
    }
    match (acl.talk, acl.confidential_talk) {
        (true, true) => Some(acl),
        (true, false) => {
            acl.confidential = None;
            Some(acl)
        }
        (false, true) => {
            // The kept restriction alone: the talk page is confidential and not deleted.
            let kept = acl.confidential.take()?;
            acl.restrictions
                .insert(scatter_actors::acl::READ.to_string(), kept);
            acl.read_kind = Some(ReadKind::Confidential);
            Some(acl)
        }
        (false, false) => None,
    }
}

/// A user's `actor` ACL as it bears on their **user and user talk pages** and the
/// subpages of both (09 §6.3): the pages carry the hidden name in their titles, so
/// outside the group they are absent, as a page under a confidential restriction is, and
/// not shown as removed. `None` when the ACL does not restrict `read`.
fn as_users_page(acl: &Acl) -> Option<Acl> {
    let read = acl.restrictions.get(scatter_actors::acl::READ)?.clone();
    Some(Acl {
        target: acl.target.clone(),
        restrictions: BTreeMap::from([(scatter_actors::acl::READ.to_string(), read)]),
        read_kind: Some(ReadKind::Confidential),
        parts: Vec::new(),
        reserved: None,
        talk: false,
        confidential_talk: false,
        name: None,
        members: Vec::new(),
        confidential: None,
    })
}

/// The stronger kind of `read` restriction on this ACL that is in force at `at` and the
/// viewer does not satisfy: the test [`scatter_actors::read_decision`] makes for one ACL
/// of a chain, where a confidential refusal makes the target absent and comes before a
/// moderation one, which removes it. `None` when the viewer satisfies every one.
fn unmet(acl: &Acl, who: &Effective, at: Timestamp) -> Option<ReadKind> {
    let mut found = None;
    for (kind, r) in acl.read_restrictions_at(at) {
        if acl.left_to(kind, r, who) {
            continue;
        }
        match kind {
            ReadKind::Confidential => return Some(ReadKind::Confidential),
            ReadKind::Moderation => found = Some(ReadKind::Moderation),
        }
    }
    found
}

/// The principal that passes no `read` restriction and holds `read`: what is public. A
/// stored public form (a report, a count, the Interface messages, a cacheable answer) is
/// computed for it (09 §9.3). It is not `Effective::default()`, which holds nothing and so
/// reads nothing.
#[must_use]
pub fn public() -> Effective {
    Effective {
        permissions: BTreeSet::from([scatter_actors::acl::READ.to_string()]),
        ..Effective::default()
    }
}

/// The SQL that is true of a `view.page` row, named by the alias given, whose home
/// stands (09 §4.4): a thread goes with its home, so one homed on a deleted talk page or
/// board is served at no address and named in no list, as the deleted page is not. It is
/// the form a page's deletion takes for what the page is home to, beside the row's own
/// `deleted`, and like it is the same for every viewer: the deletion group reads a
/// deleted page where deleted pages are read, not in a list. A home that has no row, its
/// subject's title having gone with an erasure, says it in `view.gone` (0126 A85). True of
/// every page that is not a thread, and only the `Thread` namespace (214) is looked up. A literal, so that a
/// statement written as one can hold it: `concat!("… AND ", home_stands!("p"))`.
#[macro_export]
macro_rules! home_stands {
    ($alias:literal) => {
        concat!(
            "(",
            $alias,
            ".ns <> 214 OR NOT EXISTS (SELECT 1 FROM view.thread home_t ",
            "LEFT JOIN view.page home_p ON home_p.tenant = home_t.tenant ",
            "AND home_p.page_id = home_t.talk_page_id ",
            "LEFT JOIN view.gone home_g ON home_p.page_id IS NULL ",
            "AND home_g.tenant = home_t.tenant AND home_g.kind = 2 ",
            "AND home_g.id = home_t.talk_page_id::text ",
            "WHERE home_t.tenant = ",
            $alias,
            ".tenant AND home_t.page_id = ",
            $alias,
            ".page_id AND home_t.talk_page_id <> home_t.page_id ",
            "AND coalesce(home_p.deleted, home_g.deleted)))"
        )
    };
}

/// The SQL that is true of a `view.page` row, named by the alias given, that a list may
/// name for this viewer (09 §5.3, §9.3; 0118 §4): the page is written and not deleted, its
/// home stands ([`home_stands!`]), and the viewer's index hides neither its namespace nor
/// the page. `$ns` and `$ids` name the parameters that carry [`Hidden::namespace_list`]
/// and [`Hidden::page_ids`]. The tenant's own restriction empties the list before it is
/// asked ([`Hidden::every_page`]). This is the one page-visible predicate: every list of
/// pages, a stored public form's among them, is filtered with it. A literal, as
/// [`home_stands!`] is.
#[macro_export]
macro_rules! page_visible {
    ($alias:literal, $ns:literal, $ids:literal) => {
        concat!(
            "(NOT ",
            $alias,
            ".deleted AND ",
            $alias,
            ".latest_offset IS NOT NULL AND NOT (",
            $alias,
            ".ns = ANY(",
            $ns,
            ") OR ",
            $alias,
            ".page_id = ANY(",
            $ids,
            ")) AND ",
            $crate::home_stands!($alias),
            ")"
        )
    };
}

/// [`home_stands!`] of `view.page` named in full, for a statement that gives it no alias.
pub const HOME_STANDS: &str = home_stands!("view.page");

/// Whether a page is listed at all: it is not deleted and its home stands
/// ([`HOME_STANDS`]). `false` for a page that does not exist.
///
/// # Errors
///
/// The database's.
pub async fn page_stands<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<bool, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    Ok(client
        .query_opt(
            concat!(
                "SELECT NOT p.deleted AND ",
                home_stands!("p"),
                " FROM view.page p WHERE p.tenant = $1 AND p.page_id = $2"
            ),
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .is_some_and(|r| r.get(0)))
}

/// The chain's index (09 §9.2; 0118 §3): what one viewer may not read on a tenant, in
/// the form a list is filtered with. A target here is **left out** of every list, count
/// and link. Most are **absent** (09 §5.3): a confidential restriction the viewer does
/// not satisfy is on the target or on what encloses it, and looked up it is missing. The
/// rest, named again in [`Self::removed`], are **removed**: a moderation restriction on
/// what encloses them, and no confidential one, so that at their own address they answer
/// with the notice of a deleted thing (09 §6).
///
/// It says absent exactly where [`scatter_actors::read_decision`] does over the target's
/// chain, because it is built by the enclosure rules the chain builders apply, from the
/// same ACLs and the same `view.set_member`, through the same [`Partitions`] lookups: on a
/// server's read path, the tenant's L0 entries under one epoch.
///
/// It is computed per request from the ACLs that enclose something, which are few (a
/// private tenant has one), so a list filters by it with one array parameter instead of
/// evaluating a chain per row. The deletion of one page or entity is not here: it is the
/// row's own flag, and for the threads a deleted page is home to, [`HOME_STANDS`], both
/// the same for every viewer. A hidden revision part is `view.activity.visibility`. What
/// this means for an activity row is stated once, as SQL, in
/// [`crate::feed::visible_targets`]: the feeds and an export bundle's reader both run it
/// (0006 A31).
///
/// Not covered by either form: `statement` and `property` targets, which no emitter reads
/// (0118 Q13).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hidden {
    /// The tenant itself is restricted (a private tenant, 09 §4.7), or the viewer does not
    /// hold `read`: nothing is readable.
    pub tenant: bool,
    /// The `pages` graph is restricted: no page is readable.
    pub all_pages: bool,
    /// Namespaces whose pages are left out.
    pub namespaces: BTreeSet<i32>,
    /// Pages and threads that are left out, by page ID: those restricted themselves, the
    /// members of a hidden set, the talk page a restriction on a page or an entity took, a
    /// hidden user's pages, the subpages of each, and the threads they are home to.
    pub pages: BTreeSet<u64>,
    /// The keys of hidden `namespace` and `set` targets, whose own log events (a
    /// `protect/*` naming `acl:namespace:4`) are absent with them (09 §5.3).
    pub acl_keys: BTreeSet<String>,
    /// Entities that are left out, by ID: those restricted themselves and the members of
    /// a hidden set. An entity namespace among [`Self::namespaces`] hides its entities too
    /// ([`Self::entity`]).
    pub entities: BTreeSet<String>,
    /// Graphs restricted: an entity one of them holds a record of is left out (`local`,
    /// `mirror/wikidata`, …).
    pub graphs: BTreeSet<String>,
    /// Which of the above a moderation restriction removes and no confidential one hides.
    pub removed: Removed,
}

/// The part of a [`Hidden`] that is removed and not absent: each member is also in the
/// field of the same name there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    /// The tenant.
    pub tenant: bool,
    /// The `pages` graph.
    pub all_pages: bool,
    /// Namespaces.
    pub namespaces: BTreeSet<i32>,
    /// Pages and threads: the threads on a hidden user's talk page (09 §6.3), and what a
    /// set under a moderation restriction holds.
    pub pages: BTreeSet<u64>,
    /// Entities.
    pub entities: BTreeSet<String>,
    /// Graphs.
    pub graphs: BTreeSet<String>,
}

impl Removed {
    const NONE: Self = Self {
        tenant: false,
        all_pages: false,
        namespaces: BTreeSet::new(),
        pages: BTreeSet::new(),
        entities: BTreeSet::new(),
        graphs: BTreeSet::new(),
    };
}

/// What leaves a target out, from the dimensions that name it, each as (left out, removed
/// only): absent where one of them hides it, removed where they only remove it.
fn kind_of(dimensions: &[(bool, bool)]) -> Option<ReadKind> {
    if dimensions.iter().any(|(out, removed)| *out && !*removed) {
        Some(ReadKind::Confidential)
    } else if dimensions.iter().any(|(out, _)| *out) {
        Some(ReadKind::Moderation)
    } else {
        None
    }
}

/// Adds `v` to a dimension as hidden (`Confidential`) or removed (`Moderation`): hidden
/// comes before removed, whichever is met first.
fn leave_out<T: Ord + Clone>(
    all: &mut BTreeSet<T>,
    removed: &mut BTreeSet<T>,
    v: T,
    kind: ReadKind,
) {
    match kind {
        ReadKind::Confidential => {
            removed.remove(&v);
            all.insert(v);
        }
        ReadKind::Moderation => {
            if all.insert(v.clone()) {
                removed.insert(v);
            }
        }
    }
}

/// [`leave_out`] for a dimension that is one flag.
fn leave_out_all(all: &mut bool, removed: &mut bool, kind: ReadKind) {
    match kind {
        ReadKind::Confidential => *removed = false,
        ReadKind::Moderation => *removed = !*all,
    }
    *all = true;
}

impl Hidden {
    /// Nothing hidden: for writes, which decide with the target's own chain, and for
    /// principals that satisfy every restriction.
    pub const NONE: Self = Self {
        tenant: false,
        all_pages: false,
        namespaces: BTreeSet::new(),
        pages: BTreeSet::new(),
        acl_keys: BTreeSet::new(),
        entities: BTreeSet::new(),
        graphs: BTreeSet::new(),
        removed: Removed::NONE,
    };

    /// Whether nothing is hidden, so a query may skip the filter.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.tenant
            && !self.all_pages
            && self.namespaces.is_empty()
            && self.pages.is_empty()
            && self.acl_keys.is_empty()
            && self.entities.is_empty()
            && self.graphs.is_empty()
    }

    /// Whether a page (or thread) in a namespace is left out of a list: absent or removed.
    #[must_use]
    pub fn page(&self, ns: i32, page_id: u64) -> bool {
        self.tenant
            || self.all_pages
            || self.namespaces.contains(&ns)
            || self.pages.contains(&page_id)
    }

    /// What leaves a page (or thread) out, as the chain names it: `Confidential` where it
    /// is absent, `Moderation` where it is removed, `None` where the index leaves it in.
    #[must_use]
    pub fn page_kind(&self, ns: i32, page_id: u64) -> Option<ReadKind> {
        let r = &self.removed;
        kind_of(&[
            (self.tenant, r.tenant),
            (self.all_pages, r.all_pages),
            (self.namespaces.contains(&ns), r.namespaces.contains(&ns)),
            (self.pages.contains(&page_id), r.pages.contains(&page_id)),
        ])
    }

    /// Whether every page is left out, so a page list is empty.
    #[must_use]
    pub fn every_page(&self) -> bool {
        self.tenant || self.all_pages
    }

    /// The hidden page IDs as `bigint`s, for an `= ANY($n)` parameter.
    #[must_use]
    pub fn page_ids(&self) -> Vec<i64> {
        self.pages
            .iter()
            .filter_map(|p| i64::try_from(*p).ok())
            .collect()
    }

    /// The hidden namespaces, for an `= ANY($n)` parameter.
    #[must_use]
    pub fn namespace_list(&self) -> Vec<i32> {
        self.namespaces.iter().copied().collect()
    }

    /// Whether an entity is left out: the tenant, its namespace, a graph that holds a
    /// record of it, itself or a set it is in. `held` is how it is held ([`Held`]): its
    /// type, and every graph whose record contributes to the view that is served.
    #[must_use]
    pub fn entity(&self, id: &str, held: &Held) -> bool {
        self.tenant
            || self.entities.contains(id)
            || held.graphs().any(|g| self.graphs.contains(g))
            || self.namespaces.contains(&held.namespace(id))
    }

    /// What leaves an entity out, as [`Self::page_kind`] says of a page.
    #[must_use]
    pub fn entity_kind(&self, id: &str, held: &Held) -> Option<ReadKind> {
        let r = &self.removed;
        let mut dimensions = vec![
            (self.tenant, r.tenant),
            (self.entities.contains(id), r.entities.contains(id)),
        ];
        dimensions.extend(
            held.graphs()
                .map(|g| (self.graphs.contains(g), r.graphs.contains(g))),
        );
        let ns = held.namespace(id);
        dimensions.push((self.namespaces.contains(&ns), r.namespaces.contains(&ns)));
        kind_of(&dimensions)
    }

    /// Whether every entity is left out, so an entity list is empty.
    #[must_use]
    pub fn every_entity(&self) -> bool {
        self.tenant
    }

    /// The hidden entity IDs, for an `= ANY($n)` parameter.
    #[must_use]
    pub fn entity_ids(&self) -> Vec<String> {
        self.entities.iter().cloned().collect()
    }

    /// The restricted graphs, for an `= ANY($n)` parameter over the graphs that hold an
    /// entity ([`held_in`]).
    #[must_use]
    pub fn graph_list(&self) -> Vec<String> {
        self.graphs.iter().cloned().collect()
    }

    /// The hidden entity namespaces, for the array parameter of [`row_of_type`] and
    /// [`of_type`]: the types whose namespace is hidden.
    #[must_use]
    pub fn entity_types(&self) -> Vec<String> {
        ENTITY_NAMESPACES
            .iter()
            .filter(|(_, ns)| self.namespaces.contains(ns))
            .map(|(t, _)| (*t).to_string())
            .collect()
    }
}

/// Each entity type's namespace (namespaces.toml; 0017 §1), as `activity::title_of` maps
/// them.
pub const ENTITY_NAMESPACES: &[(&str, i32)] = &[
    ("item", 120),
    ("property", 122),
    ("lexeme", 146),
    ("domain", 210),
    ("keyword", 212),
    ("notation", 216),
    ("remote", 314),
];

/// The namespace of an entity type (`item`, `property`, …), where it has one. A form or a
/// sense, which a source's own entity may be (05 §6.2), is its lexeme's.
#[must_use]
pub fn type_namespace(entity_type: &str) -> Option<i32> {
    let entity_type = match entity_type {
        "form" | "sense" => "lexeme",
        other => other,
    };
    ENTITY_NAMESPACES
        .iter()
        .find(|(t, _)| *t == entity_type)
        .map(|(_, ns)| *ns)
}

/// The namespace of an entity by its ID alone: a keyed type's by its prefix, a property's
/// by `P`, a lexeme's by `L`, an item's otherwise. Every ID has one, so that no entity is
/// outside every restriction for want of a type (09 §4.4). An entity that is held, or whose
/// source is declared, answers with its type instead ([`Held::namespace`]), which the ID's
/// letters do not always spell.
///
/// The type letter is the one before the number, not the first the ID has: a foreign ID
/// opens with its provider's code, which may itself hold a `Q`, a `P` or an `L`
/// (`LBQ5` is Librarybase's item 5, not a lexeme), and a restricted Item namespace
/// covers it. A colon whose prefix is no keyed type's is an entity source's ID, `mhc:Q1`,
/// and the letter is the one of the source's own ID after it (05 §6.2), whether or not
/// anything declares the source.
#[must_use]
pub fn entity_namespace(id: &str) -> i32 {
    let own = match id.split_once(':') {
        Some((kind, _)) if EntityType::parse(kind).is_keyed() => {
            return type_namespace(kind).unwrap_or(ITEM);
        }
        Some((_, upstream)) => upstream,
        None => id,
    };
    // A form or a sense (`L5-F1`) is its lexeme's.
    let whole = own.split_once('-').map_or(own, |(entity, _)| entity);
    let letters = whole.trim_end_matches(|c: char| c.is_ascii_digit());
    match letters.chars().next_back() {
        Some('P') => 122,
        Some('L') => 146,
        _ => ITEM,
    }
}

/// The Item namespace, which an entity is in whose type has none of its own, as it is
/// titled (`Item:`).
const ITEM: i32 = 120;

/// How an entity is held (09 §9.2; 0118 §3): its type, and every graph whose record
/// contributes to the view that is served, which for a member of a cluster are every
/// member's. An entity's chain names each of them, so that an entity fused from two
/// graphs answers to a restriction on either; the gates had each chosen one graph, or
/// none (the audit of 2026-12-08, R20 and §5). Made only here: from the entity as read
/// ([`Held::of`]), from the tables ([`Held::read`]), or for a record of one graph that is
/// decided by itself ([`Held::record`]).
///
/// A graph an erasure took the whole entity from holds it still, and an entity that is gone
/// is of the type it was ([`Former`]): what is left of it must not show because the graph
/// that was restricted has let it go (0126 A83).
/// It is kept with an entity's composition in L1 (`e:`; 03 §12.1), which is what
/// deriving `serde` is for.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Held {
    entity_type: Option<String>,
    graphs: BTreeSet<String>,
}

impl Held {
    /// How an entity that was read is held: its resolved type and its contributions'
    /// graphs.
    #[must_use]
    pub fn of(current: &crate::read::Current) -> Self {
        let read = current.resolved.entity.entity_type.name().to_string();
        Self {
            entity_type: current.former.or_type(Some(read)),
            graphs: current
                .contributions
                .iter()
                .map(|c| c.graph.clone())
                .chain(current.former.graphs.iter().cloned())
                .collect(),
        }
    }

    /// How an entity is held, from `view.entity` and `view.entity_source`: its own graphs
    /// and those of every other member of its cluster. For an ID no graph holds, no graph,
    /// and the type its source declares where it is a source's; any other's namespace is
    /// read from the ID ([`entity_namespace`]).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn read<C: Partitions>(client: &C, tenant: &str, id: &str) -> Result<Self, String> {
        let mut ids = vec![id.to_string()];
        if let Some(m) = client.membership(tenant, id).await? {
            ids.extend(m.members.into_iter().filter(|x| x != id));
        }
        Self::of_records(client, tenant, id, &ids).await
    }

    /// How an entity is held by its own records alone, whatever cluster it is in: what
    /// decides whether it is a member anyone may read (09 §9.7), which the other
    /// members' graphs have no part in, and what a list reads ([`held_in`]).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn own<C: PgClient>(client: &C, tenant: &str, id: &str) -> Result<Self, String> {
        Self::of_records(client, tenant, id, &[id.to_string()]).await
    }

    /// The type of `id` and the graphs that hold a record of any of `ids`, or held one
    /// until an erasure took it whole.
    async fn of_records<C: PgClient>(
        client: &C,
        tenant: &str,
        id: &str,
        ids: &[String],
    ) -> Result<Self, String> {
        let row = client
            .query_one(
                &format!(
                    "SELECT (SELECT e.type FROM view.entity e
                             WHERE e.tenant IN ($1, '') AND e.id = $3
                             ORDER BY e.tenant DESC LIMIT 1),
                            ARRAY(SELECT s.graph FROM view.entity_source s
                                  WHERE s.tenant IN ($1, '') AND s.entity_id = ANY($2)),
                            ({}), ({})",
                    former_type("$3", "$1"),
                    taken_from("ANY($2)", "$1"),
                ),
                &[&tenant, &ids, &id],
            )
            .await
            .map_err(|e| sql(&e))?;
        let former = Former {
            entity_type: row.get(2),
            graphs: row.get(3),
        };
        Ok(Self {
            entity_type: former.or_type(row.get(0)),
            graphs: row
                .get::<_, Vec<String>>(1)
                .into_iter()
                .chain(former.graphs)
                .collect(),
        })
    }

    /// How an entity is held, as a statement that read it found: its `view.entity.type`,
    /// every `view.entity_source.graph` of its ID, and what it was ([`Former`]).
    #[must_use]
    pub fn stored(
        entity_type: Option<String>,
        graphs: impl IntoIterator<Item = String>,
        former: Former,
    ) -> Self {
        Self {
            entity_type: former.or_type(entity_type),
            graphs: graphs.into_iter().chain(former.graphs).collect(),
        }
    }

    /// One record of an entity, in the graph that holds it: a record is published or
    /// withheld by its own graph, whatever else holds the entity (09 §9.7).
    #[must_use]
    pub fn record(graph: &str) -> Self {
        Self {
            entity_type: None,
            graphs: BTreeSet::from([graph.to_string()]),
        }
    }

    /// The local graph alone: what a write to an entity's local record is made in, when
    /// the entity's other graphs have been decided already.
    #[must_use]
    pub fn local() -> Self {
        Self::record("local")
    }

    /// With one more graph: the one a record being decided is in.
    #[must_use]
    pub fn and(mut self, graph: &str) -> Self {
        self.graphs.insert(graph.to_string());
        self
    }

    /// The type, where it is known: its row's, or what else is known of it ([`Former`]).
    #[must_use]
    pub fn entity_type(&self) -> Option<&str> {
        self.entity_type.as_deref()
    }

    /// The graphs.
    pub fn graphs(&self) -> impl Iterator<Item = &str> {
        self.graphs.iter().map(String::as_str)
    }

    /// The entity's namespace: its type's, or the one its ID spells where its type is not
    /// known or has no namespace of its own ([`entity_namespace`]).
    #[must_use]
    pub fn namespace(&self, id: &str) -> i32 {
        self.entity_type
            .as_deref()
            .and_then(type_namespace)
            .unwrap_or_else(|| entity_namespace(id))
    }

    /// Where the entity's talk page stands, and its title there (14 §1.3): the talk
    /// namespace of [`Self::namespace`], so that the two are never of different types, and
    /// the ID, or a keyed type's key, which is how its own page is titled
    /// (`Domain talk:wikipedia.org`).
    #[must_use]
    pub fn talk<'a>(&self, id: &'a str) -> Option<(i32, &'a str)> {
        let title = match id.split_once(':') {
            Some((kind, key)) if EntityType::parse(kind).is_keyed() => key,
            _ => id,
        };
        scatter_titles::talk_number(self.namespace(id)).map(|ns| (ns, title))
    }
}

/// What an entity was before an erasure took it whole ([`crate::gone`]): its type, and the
/// graph the erasure took it from, a mirror or a source after a takedown (01 §5.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Former {
    /// The type its `erase` record names, or the one its source declares ([`former_type`]).
    pub entity_type: Option<String>,
    /// The graphs it was taken from.
    pub graphs: Vec<String>,
}

impl Former {
    /// What the entity `id` was, with the graphs that any of `ids`, the members of its
    /// cluster, was taken from.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn read<C: PgClient>(
        client: &C,
        tenant: &str,
        id: &str,
        ids: &[String],
    ) -> Result<Self, String> {
        let row = client
            .query_one(
                &format!(
                    "SELECT ({}), ({})",
                    former_type("$2", "$1"),
                    taken_from("ANY($3)", "$1")
                ),
                &[&tenant, &id, &ids],
            )
            .await
            .map_err(|e| sql(&e))?;
        Ok(Self {
            entity_type: row.get(0),
            graphs: row.get(1),
        })
    }

    /// The entity's type, of which `stored` is what its row says: the type it was where
    /// that is none that has a namespace.
    fn or_type(&self, stored: Option<String>) -> Option<String> {
        match stored {
            Some(t) if type_namespace(&t).is_some() => Some(t),
            other => self.entity_type.clone().or(other),
        }
    }
}

/// The SQL of [`Former::entity_type`], a scalar, for the ID and tenant expressions: what is
/// known of an entity's type beside its row. The type its `erase` record names, or the one
/// the tenant declares for a source's ID ([`crate::entity_sources::declared_type`]), which
/// an entity erased before its record said a type has still, and one nothing holds.
#[must_use]
pub fn former_type(id: &str, tenant: &str) -> String {
    format!(
        "SELECT coalesce((SELECT g.entity_type FROM view.gone g
                          WHERE g.tenant IN ({tenant}, '') AND g.kind = {} AND g.id = {id}
                            AND g.entity_type IS NOT NULL
                          ORDER BY g.tenant DESC LIMIT 1),
                         ({}))",
        crate::common::target_kind::ENTITY,
        crate::entity_sources::declared_type(id, tenant)
    )
}

/// The SQL of [`Former::graphs`], an array, for the ID expression (or `ANY(ids)`) and the
/// tenant expression.
#[must_use]
pub fn taken_from(id: &str, tenant: &str) -> String {
    format!(
        "ARRAY(SELECT unnest(taken_g.graphs) FROM view.gone taken_g
               WHERE taken_g.tenant IN ({tenant}, '') AND taken_g.kind = {}
                 AND taken_g.id = {id})",
        crate::common::target_kind::ENTITY
    )
}

/// The SQL that is true of an entity, named by the ID expression `id` on the tenant
/// expression `tenant`, that one of the graphs of the array parameter `graphs` holds a
/// record of, or held one until an erasure took it whole: the form [`Hidden::graph_list`] takes in a list, where a row is left out
/// when any graph that holds it is restricted, as its chain reads ([`Held`]). It reads the
/// entity's own records ([`Held::own`]), not those of the other members of a cluster it
/// is in, which [`Held::read`] adds. The two differ for one case alone: a member in a
/// restricted graph leaves a cluster the tenant decides (09 §9.7; 0118 A10), so nothing
/// of it is in another member's view, but stays in one the shared view decides, where a
/// list names the other members and their own addresses do not serve them (0118 Q15).
#[must_use]
pub fn held_in(id: &str, tenant: &str, graphs: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM view.entity_source held_s
                  WHERE held_s.entity_id = {id} AND held_s.tenant IN ({tenant}, '')
                    AND held_s.graph = ANY({graphs}))
          OR {} && {graphs})",
        taken_from(id, tenant)
    )
}

/// The SQL that is true of an entity, by an ID expression on a tenant expression, that is
/// in the namespace of one of the types of the array parameter `types`
/// ([`Hidden::entity_types`]), whatever of it is left: by its row, by what else is known of
/// its type ([`former_type`]) and by its ID, as [`Held::namespace`] has it.
#[must_use]
pub fn of_type(id: &str, tenant: &str, types: &str) -> String {
    let row = format!(
        "(SELECT {} FROM view.entity x WHERE x.tenant IN ({tenant}, '') AND x.id = {id}
          ORDER BY x.tenant DESC LIMIT 1)",
        with_namespace("x.type")
    );
    format!("({} = ANY({types}))", placed_type(&row, id, tenant))
}

/// [`of_type`] for a list of rows of `view.entity` under `alias`, which has each row's type
/// at hand. The tenant is `$1`, and nothing is asked where `types` is empty.
#[must_use]
pub fn row_of_type(alias: &str, types: &str) -> String {
    format!(
        "(cardinality({types}::text[]) > 0 AND {} = ANY({types}))",
        placed_type(
            &with_namespace(&format!("{alias}.type")),
            &format!("{alias}.id"),
            "$1"
        )
    )
}

/// The SQL of the type whose namespace an entity is in, never null: `row`, the type of its
/// row where that has a namespace, or else what [`former_type`] has of it, or what its ID
/// spells.
fn placed_type(row: &str, id: &str, tenant: &str) -> String {
    format!(
        "coalesce({row},
                  (SELECT {} FROM (SELECT ({})) AS former_t(v)),
                  {})",
        with_namespace("former_t.v"),
        former_type(id, tenant),
        spelled_type(id)
    )
}

/// The SQL of a type expression as the type whose namespace it is in, null for a type with
/// none ([`type_namespace`]).
fn with_namespace(entity_type: &str) -> String {
    let types: Vec<String> = ENTITY_NAMESPACES
        .iter()
        .map(|(t, _)| format!("'{t}'"))
        .collect();
    format!(
        "CASE WHEN {entity_type} IN ({}) THEN {entity_type}
              WHEN {entity_type} IN ('form', 'sense') THEN 'lexeme' END",
        types.join(", ")
    )
}

/// The SQL of [`entity_namespace`], as the entity type whose namespace it is.
fn spelled_type(id: &str) -> String {
    let keyed: Vec<String> = ENTITY_NAMESPACES
        .iter()
        .filter(|(t, _)| EntityType::parse(t).is_keyed())
        .map(|(t, _)| format!("'{t}'"))
        .collect();
    format!(
        "CASE WHEN split_part({id}, ':', 1) IN ({}) AND {id} LIKE '%:%'
              THEN split_part({id}, ':', 1)
              ELSE CASE substring(split_part(substr({id}, strpos({id}, ':') + 1), '-', 1)
                                  FROM '([^0-9])[0-9]*$')
                     WHEN 'P' THEN 'property' WHEN 'L' THEN 'lexeme' ELSE 'item' END END",
        keyed.join(", ")
    )
}

/// What `who` may not read on the tenant at `at` (see [`Hidden`]): the tenant's enclosing
/// ACLs, the members of the sets among them, and one statement each for the talk pages,
/// user pages, subpages and threads they enclose, where there are any.
///
/// Each step is the reverse of a leg of a chain builder below and applies the same rule
/// to the same ACL: where [`page_chain`] adds an enclosing ACL to a page's chain, this
/// adds the page to the index for a viewer the ACL refuses.
///
/// # Errors
///
/// The database's.
pub async fn hidden<C: Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    at: Timestamp,
) -> Result<Hidden, String> {
    Ok(index(client, tenant, who, at).await?.0)
}

/// [`hidden`], and whether any enclosing ACL refuses the viewer at all. One may refuse
/// and hide nothing yet (a hidden user with no page), so that the index is empty now and
/// would not be after a write that no ACL record marks: only where none refuses is
/// "nothing is hidden" safe to remember under the tenant's epoch.
#[allow(clippy::too_many_lines)]
async fn index<C: Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    at: Timestamp,
) -> Result<(Hidden, bool), String> {
    let mut h = Hidden::default();
    // A principal without `read` reads nothing, as the chain answers it (09 §9.2).
    if !who.holds(scatter_actors::acl::READ) {
        h.tenant = true;
        return Ok((h, true));
    }
    let mut refused = false;
    // Pages left out by a leg other than their user's hidden name, with what leaves
    // each out; and the user pages of hidden names, which are absent themselves while
    // the threads homed on them are removed (09 §6.3).
    let mut pages: BTreeMap<u64, ReadKind> = BTreeMap::new();
    let mut user_pages: BTreeSet<u64> = BTreeSet::new();
    let mut gone: BTreeMap<u64, ReadKind> = BTreeMap::new();
    let note = |pages: &mut BTreeMap<u64, ReadKind>, page: u64, kind: ReadKind| {
        let e = pages.entry(page).or_insert(kind);
        if kind == ReadKind::Confidential {
            *e = kind;
        }
    };
    // Subjects whose restriction took their talk page, and hides it: by page ID, and the
    // entities among them by their own.
    let mut talk_of: BTreeSet<u64> = BTreeSet::new();
    let mut talk_of_entity: BTreeSet<String> = BTreeSet::new();
    let hides_talk = |acl: &Acl| {
        as_talk(acl.clone()).and_then(|a| unmet(&a, who, at)) == Some(ReadKind::Confidential)
    };
    let mut sets: BTreeMap<u64, ReadKind> = BTreeMap::new();
    let mut actors: Vec<String> = Vec::new();
    for acl in client.enclosing_acls(tenant).await? {
        let Some(kind) = unmet(&acl, who, at) else {
            continue;
        };
        refused = true;
        // Every kind is named, so that a new one does not compile until this says what
        // it encloses (0118 §12 rule 2; A2).
        match &acl.target {
            AclTarget::Tenant(t) if t == tenant => {
                leave_out_all(&mut h.tenant, &mut h.removed.tenant, kind);
            }
            AclTarget::Graph(g) if g == "pages" => {
                leave_out_all(&mut h.all_pages, &mut h.removed.all_pages, kind);
            }
            AclTarget::Graph(g) => {
                leave_out(&mut h.graphs, &mut h.removed.graphs, g.clone(), kind);
            }
            AclTarget::Namespace(n) => {
                h.acl_keys.insert(acl.target.key());
                if let Ok(n) = i32::try_from(*n) {
                    leave_out(&mut h.namespaces, &mut h.removed.namespaces, n, kind);
                }
            }
            AclTarget::Set(id) => {
                h.acl_keys.insert(acl.target.key());
                note_set(&mut sets, *id, kind);
            }
            AclTarget::Page(p) => {
                // The page itself: hidden by a confidential restriction. Its deletion is
                // the row's flag, not the index's.
                if kind == ReadKind::Confidential {
                    note(&mut pages, *p, kind);
                }
                // Its talk page, where the restriction took it ([`as_talk`]): here only
                // as far as it is hidden, since a deletion that took the talk page
                // deleted it too, which is that row's flag.
                if hides_talk(&acl) {
                    talk_of.insert(*p);
                }
            }
            AclTarget::Entity(e) => {
                if kind == ReadKind::Confidential {
                    leave_out(&mut h.entities, &mut h.removed.entities, e.clone(), kind);
                }
                // Its talk page likewise, which is a page.
                if hides_talk(&acl) {
                    talk_of_entity.insert(e.clone());
                }
            }
            // The user's pages, below ([`as_users_page`]).
            AclTarget::Actor(key) => actors.push(key.to_string()),
            // These enclose no page or entity: a statement, a property and a record are
            // redacted where they are read (09 §4.4, §6.3; a `read` ACL on the first two
            // is honoured by neither form yet, 0118 Q13), and a blob's takedown joins the
            // chain of what shows it. Another tenant's ACL is not this tenant's.
            AclTarget::Tenant(_)
            | AclTarget::Statement(_)
            | AclTarget::Property(_)
            | AclTarget::Record { .. }
            | AclTarget::Blob(_) => {}
        }
    }
    // A set encloses its members, read from `view.set_member` as the chain reads a
    // member's sets (09 §9.2).
    if !sets.is_empty() {
        let ids: Vec<u64> = sets.keys().copied().collect();
        for (set, members) in client.members_of(tenant, &ids).await? {
            let Some(kind) = sets.get(&set).copied() else {
                continue;
            };
            for m in members {
                match m {
                    SetMember::Page(p) => note(&mut pages, p, kind),
                    SetMember::Entity(e) => {
                        leave_out(&mut h.entities, &mut h.removed.entities, e, kind);
                    }
                }
            }
        }
    }
    let entities = entity_pages(client, tenant, &talk_of_entity).await?;
    talk_of.extend(entities.into_values());
    for p in talk_pages(client, tenant, &talk_of).await? {
        note(&mut pages, p, ReadKind::Confidential);
    }
    // A page that is gone is hidden by what hides the pages it was under, whose talk page
    // it was or whose page it was ([`gone_chain`]).
    let refusing: Vec<i64> = ids_of(pages.keys());
    for (page, stood) in gone::under(client, tenant, &refusing, &ids_of(&talk_of), &actors).await? {
        // A talk page that is gone encloses its subpages still, with its subject's
        // restriction too, as one that stands does ([`talk_pages`]). What else hides it
        // hides them without it.
        let by_subject = !stood.subjects.is_disjoint(&talk_of);
        let by_user = actors
            .iter()
            .any(|a| stood.actors.contains(a))
            .then_some(stood.is_thread());
        // A user's page that is gone may be home to threads still, and goes with those that
        // stand ([`users_pages`]): what was begun there is removed, as on theirs.
        if by_user == Some(false) {
            user_pages.insert(page);
        }
        if by_subject {
            note(&mut pages, page, ReadKind::Confidential);
        }
        let kinds = stood
            .pages
            .iter()
            .chain(&stood.home)
            .filter_map(|p| pages.get(p).copied())
            .chain(by_subject.then_some(ReadKind::Confidential))
            .chain((by_user == Some(true)).then_some(ReadKind::Moderation));
        for kind in kinds.collect::<Vec<_>>() {
            note(&mut gone, page, kind);
        }
    }
    users_pages(client, tenant, &actors, &mut user_pages).await?;
    let everything = kind_of(&[
        (h.tenant, h.removed.tenant),
        (h.all_pages, h.removed.all_pages),
    ]) == Some(ReadKind::Confidential);
    if !everything {
        // A page encloses its subpages, where its namespace has them (09 §4.4), with
        // what hides it: a kept or plain confidential restriction, a set it is in, the
        // subject's restriction that took it. A user's subpages came with their pages.
        for (root, sub) in subpages(client, tenant, pages.keys().copied()).await? {
            if let Some(kind) = pages.get(&root).copied() {
                note(&mut pages, sub, kind);
            }
        }
        for (page, kind) in &gone {
            note(&mut pages, *page, *kind);
        }
        // A thread is enclosed by its home talk page or board (09 §4.4): hidden with a
        // hidden home, and removed with a home that a set's moderation restriction
        // removes or that is a hidden user's, as with a thread for a hidden user
        // (09 §6.3).
        let homes: Vec<i64> = pages
            .keys()
            .chain(&user_pages)
            .filter_map(|p| i64::try_from(*p).ok())
            .collect();
        let nss = h.namespace_list();
        if !(homes.is_empty() && nss.is_empty() && actors.is_empty()) {
            let threads = client
                .query(
                    "SELECT t.page_id, t.talk_page_id,
                            CASE WHEN p.ns IS NULL THEN coalesce(g.namespaces, '{}')
                                 ELSE ARRAY[p.ns] END
                     FROM view.thread t
                     LEFT JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.talk_page_id
                     LEFT JOIN view.gone g ON p.page_id IS NULL AND g.tenant = t.tenant
                       AND g.kind = $6 AND g.id = t.talk_page_id::text
                     WHERE t.tenant = $1
                       AND (t.talk_page_id = ANY($2) OR p.ns = ANY($3) OR g.namespaces && $3
                            OR (t.target_kind = $4 AND t.target_id = ANY($5)))",
                    &[
                        &tenant,
                        &homes,
                        &nss,
                        &crate::threads::TARGET_ACTOR,
                        &actors,
                        &crate::common::target_kind::PAGE,
                    ],
                )
                .await
                .map_err(|e| sql(&e))?;
            let mut found: Vec<(u64, ReadKind)> = Vec::new();
            for r in &threads {
                let Ok(thread) = u64::try_from(r.get::<_, i64>(0)) else {
                    continue;
                };
                let home = r
                    .get::<_, Option<i64>>(1)
                    .and_then(|x| u64::try_from(x).ok());
                let by_home = home.and_then(|x| pages.get(&x).copied());
                let by_ns = |ns: &i32| {
                    kind_of(&[(h.namespaces.contains(ns), h.removed.namespaces.contains(ns))])
                };
                // A board's own, or those of one that is gone.
                let nss: Vec<i32> = r.get(2);
                let kind = if by_home == Some(ReadKind::Confidential)
                    || nss
                        .iter()
                        .any(|ns| by_ns(ns) == Some(ReadKind::Confidential))
                {
                    ReadKind::Confidential
                } else {
                    ReadKind::Moderation
                };
                found.push((thread, kind));
            }
            for (thread, kind) in found {
                note(&mut pages, thread, kind);
            }
        }
    }
    for p in user_pages {
        note(&mut pages, p, ReadKind::Confidential);
    }
    for (page, kind) in pages {
        leave_out(&mut h.pages, &mut h.removed.pages, page, kind);
    }
    Ok((h, refused))
}

/// One reader of one tenant at one instant (09 §9.2; 0118 §3): the principal, the tenant,
/// the time and the tenant's L0 epoch, built once per request at the edge. It holds both
/// forms of the read model. **The chain defines**: a read of one target is
/// [`scatter_actors::read_decision`] over the target's enclosure chain ([`Self::page`],
/// [`Self::thread`], [`Self::entity`], [`Self::decide`]), and the chain builders are this
/// module's, one for each kind of target. **The hidden set is its index**
/// ([`Self::hidden`]): what a list is filtered with, built by the same enclosure rules
/// from the same ACLs and set members under the one epoch. And it **redacts**: the groups
/// whose restrictions the viewer passes are what a feed row's hidden parts are tested
/// against ([`crate::feed`]), and [`Self::hidden_names`] the names it may not see.
// implements 0118 §3 (A38)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// The tenant read.
    pub tenant: String,
    /// The evaluated principal.
    pub who: Effective,
    /// The instant every restriction is tested at.
    pub at: Timestamp,
    /// The tenant's L0 epoch the ACLs and set members were read under (03 §12.2).
    pub epoch: i64,
    /// The groups whose `read` restrictions the viewer passes: its own and those they
    /// include (09 §3.2).
    pub groups: Vec<String>,
    /// Whether one of its groups includes `"*"`, every group but [`Self::excluded`].
    pub every: bool,
    /// What `"*"` leaves out.
    pub excluded: Vec<String>,
    /// The chain's index: what is left out of every list for the viewer.
    pub hidden: Hidden,
}

impl Default for Viewer {
    /// A viewer that passes no restriction and holds nothing, with nothing hidden: for a
    /// test to fill in.
    fn default() -> Self {
        Self::with("", &Effective::default(), Timestamp(0), 0, Hidden::NONE)
    }
}

impl Viewer {
    /// The viewer of `tenant` for an evaluated principal at `at`, its index read through
    /// `client`: on a server's read path an L0 reader, whose entries under the tenant's
    /// epoch both forms then share, and which remembers the principals for whom no ACL
    /// refuses anything, so that most requests read no ACL at all.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn build<C: Partitions>(
        client: &C,
        tenant: &str,
        who: &Effective,
        at: Timestamp,
    ) -> Result<Self, String> {
        let epoch = client.l0_epoch(tenant).await?;
        let principal = principal_key(who);
        if client.nothing_hidden(tenant, &principal).await? {
            return Ok(Self::with(tenant, who, at, epoch, Hidden::NONE));
        }
        let (hidden, refused) = index(client, tenant, who, at).await?;
        if !refused && hidden.is_empty() {
            client.remember_nothing_hidden(tenant, &principal).await?;
        }
        Ok(Self::with(tenant, who, at, epoch, hidden))
    }

    /// A viewer whose index is given: [`Hidden::NONE`] for a write, which decides with
    /// its target's own chain.
    #[must_use]
    pub fn with(tenant: &str, who: &Effective, at: Timestamp, epoch: i64, hidden: Hidden) -> Self {
        Self {
            tenant: tenant.to_string(),
            who: who.clone(),
            at,
            epoch,
            groups: who
                .groups
                .iter()
                .chain(&who.reads_as)
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            every: who.reads_every,
            excluded: who.reads_excluded.iter().cloned().collect(),
            hidden,
        }
    }

    /// Whether `other` is shown the same: the same principal's reads under the same index.
    /// What was read for the one is then as well read for the other, as a stream asks when
    /// its reader's rights were read again.
    #[must_use]
    pub fn reads_alike(&self, other: &Self) -> bool {
        principal_key(&self.who) == principal_key(&other.who) && self.hidden == other.hidden
    }

    /// Of these records, each its partition, its offset and its stored visibility bits, the
    /// hidden parts that are left to this viewer (0023 §5; 09 §6.2; 0126 A62, A63, A72): by
    /// partition and offset, the MediaWiki bits of those parts. A `record` ACL leaves what
    /// it hides to the group it names, the deletion group or, for a suppression, the
    /// suppression group, so one who passes the deletion group alone is left nothing of a
    /// suppressed part; and to a member only as far as no block and no credential takes
    /// that reading away ([`scatter_actors::Acl::left_to`]). A part erased in the log is
    /// left to nobody. A record with no hidden part is not asked about, so an ordinary read
    /// costs nothing. One named twice, as a revision and as the holder of a move's text, is
    /// asked for the parts of both.
    ///
    /// Whoever answers with such a part says that it is hidden, and lets no shared cache
    /// keep the answer.
    ///
    /// # Errors
    ///
    /// The database's, as text.
    pub async fn left_parts<C: Partitions>(
        &self,
        client: &C,
        records: impl IntoIterator<Item = (u64, u64, i16)>,
    ) -> Result<HashMap<(u64, u64), i16>, String> {
        let mut asked: BTreeMap<u64, BTreeMap<u64, i16>> = BTreeMap::new();
        for (partition, offset, visibility) in records {
            let hidden = crate::activity::hidden_parts(visibility);
            if hidden != 0 {
                *asked
                    .entry(partition)
                    .or_default()
                    .entry(offset)
                    .or_default() |= hidden;
            }
        }
        let mut out = HashMap::new();
        for (partition, hidden) in asked {
            let offsets: Vec<u64> = hidden.keys().copied().collect();
            for (offset, acl) in record_acls(client, &self.tenant, partition, &offsets).await? {
                let left = acl
                    .restriction_at(scatter_actors::acl::READ, self.at)
                    .is_some()
                    && unmet(&acl, &self.who, self.at).is_none();
                let bits = hidden[&offset] & crate::moderation::visibility_bits(&acl, false);
                if left && bits != 0 {
                    out.insert((partition, offset), bits);
                }
            }
        }
        Ok(out)
    }

    /// The read of a target whose chain this is.
    #[must_use]
    pub fn decide(&self, chain: &[Acl]) -> scatter_actors::ReadDecision {
        scatter_actors::read_decision(&self.who, chain, self.at)
    }

    /// The read of a page or a thread by its ID ([`page_chain`]).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn page<C: Partitions>(
        &self,
        client: &C,
        page_id: u64,
    ) -> Result<scatter_actors::ReadDecision, String> {
        Ok(self.decide(&page_chain(client, &self.tenant, page_id).await?))
    }

    /// The read of a thread ([`thread_chain`]); `None` when no thread has the page ID.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn thread<C: Partitions>(
        &self,
        client: &C,
        thread: u64,
    ) -> Result<Option<scatter_actors::ReadDecision>, String> {
        Ok(thread_chain(client, &self.tenant, thread)
            .await?
            .map(|chain| self.decide(&chain)))
    }

    /// The read of an entity as it is held ([`entity_chain`]).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn entity<C: Partitions>(
        &self,
        client: &C,
        id: &str,
        held: &Held,
    ) -> Result<scatter_actors::ReadDecision, String> {
        Ok(self.decide(&entity_chain(client, &self.tenant, id, held).await?))
    }

    /// Which of these actors' names the viewer may not see (09 §6.3), of its tenant at its
    /// instant: the one place a caller outside this crate learns it (09 §9.9). It is for
    /// what is withheld by its author, a record's parts or a field that names them; a
    /// response that writes an actor takes a [`crate::shown::ShownActor`] instead.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn hidden_names<C: PgClient>(
        &self,
        client: &C,
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>, String> {
        hidden_actors(client, &self.tenant, keys, &self.who, self.at).await
    }
}

/// What of a principal decides its reads: the key L0 remembers "nothing is hidden" under.
fn principal_key(who: &Effective) -> String {
    let join = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(",");
    format!(
        "{}|{}|{}|{}|{:?}|{}",
        join(&who.groups),
        join(&who.reads_as),
        who.reads_every,
        join(&who.reads_excluded),
        who.hidden_reads,
        who.holds(scatter_actors::acl::READ),
    )
}

/// Page IDs as the database has them.
fn ids_of<'a>(pages: impl IntoIterator<Item = &'a u64>) -> Vec<i64> {
    pages
        .into_iter()
        .filter_map(|p| i64::try_from(*p).ok())
        .collect()
}

/// Notes a set as refusing with `kind`, a confidential refusal before a moderation one.
fn note_set(sets: &mut BTreeMap<u64, ReadKind>, id: u64, kind: ReadKind) {
    let e = sets.entry(id).or_insert(kind);
    if kind == ReadKind::Confidential {
        *e = kind;
    }
}

/// A hidden user's own user and user-talk pages carry the name (09 §6.3): absent for
/// those outside the actor ACL's group, with their subpages ([`as_users_page`]; the
/// chain's leg is [`users_acls`], which says whose name a page's is).
async fn users_pages<C: PgClient>(
    client: &C,
    tenant: &str,
    actors: &[String],
    out: &mut BTreeSet<u64>,
) -> Result<(), String> {
    if actors.is_empty() {
        return Ok(());
    }
    let pages = client
        .query(
            "SELECT p.page_id FROM view.page p
             JOIN view.actor a ON a.tenant = p.tenant AND a.actor_key = ANY($2) AND a.name IS NOT NULL
             WHERE p.tenant = $1 AND p.ns IN (2, 3)
               AND (p.title = a.name OR left(p.title, length(a.name) + 1) = a.name || '/')
               AND (a.local OR NOT EXISTS (SELECT 1 FROM view.actor o
                                           WHERE o.tenant = $1 AND o.name = a.name AND o.local))",
            &[&tenant, &actors],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in pages {
        if let Ok(p) = u64::try_from(r.get::<_, i64>(0)) {
            out.insert(p);
        }
    }
    Ok(())
}

/// The talk pages of these subjects, pages or entities, by page ID (`view.talk_page`): what
/// a restriction that took the talk page reaches (`talk`; 09 §4.4).
async fn talk_pages<C: PgClient>(
    client: &C,
    tenant: &str,
    subjects: &BTreeSet<u64>,
) -> Result<Vec<u64>, String> {
    if subjects.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = subjects.iter().map(u64::to_string).collect();
    Ok(client
        .query(
            "SELECT page_id FROM view.talk_page
             WHERE tenant = $1 AND target_kind = $2 AND target_id = ANY($3)",
            &[&tenant, &TARGET_PAGE, &ids],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| u64::try_from(r.get::<_, i64>(0)).ok())
        .collect())
}

/// The subpages of each of these pages, as (root, subpage), where the root's namespace
/// has subpages. The subpages of a root are a range of the byte-order title index
/// (migration 0020): `Root/` up to the character after `/`, one index scan per root,
/// rather than a prefix test against every page. A root that is gone has no title, and
/// encloses the pages that were its subpages then ([`Stood::encloses`]), each until it is
/// moved ([`gone::moved_since`]); a talk page of which it is not known where it stood, each
/// subpage of its namespaces ([`gone::unplaced`]).
pub(crate) async fn subpages<C: PgClient>(
    client: &C,
    tenant: &str,
    roots: impl Iterator<Item = u64>,
) -> Result<Vec<(u64, u64)>, String> {
    let roots: Vec<i64> = roots.filter_map(|p| i64::try_from(p).ok()).collect();
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT r.page_id, p.page_id FROM view.page r
                 JOIN view.page p ON p.tenant = r.tenant AND p.ns = r.ns
                  AND p.title COLLATE \"C\" > (r.title || '/') COLLATE \"C\"
                  AND p.title COLLATE \"C\" < (r.title || '0') COLLATE \"C\"
                 WHERE r.tenant = $1 AND r.page_id = ANY($2)
                   AND (r.ns = ANY($3) OR ((r.ns >= 3000 OR r.ns BETWEEN 100 AND 199)
                        AND r.ns % 2 = 0 AND NOT r.ns = ANY($4)))
                 UNION
                 SELECT g.id::bigint, p.page_id FROM view.gone g
                 JOIN view.page p ON p.tenant = g.tenant AND p.page_id = ANY(g.encloses)
                 WHERE g.tenant = $1 AND g.kind = $5 AND g.id = ANY($2::bigint[]::text[])
                   AND NOT {}
                 UNION
                 SELECT g.id::bigint, p.page_id FROM view.gone g
                 JOIN view.page p ON p.tenant = g.tenant AND {}
                 WHERE g.tenant = $1 AND g.kind = $5 AND g.id = ANY($2::bigint[]::text[])
                   AND {}",
                gone::moved_since("p.page_id"),
                gone::under_unplaced("p", "g"),
                gone::unplaced("g")
            ),
            &[
                &tenant,
                &roots,
                &subpage_namespaces(),
                &registry_numbers(),
                &crate::common::target_kind::PAGE,
            ],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| {
            Some((
                u64::try_from(r.get::<_, i64>(0)).ok()?,
                u64::try_from(r.get::<_, i64>(1)).ok()?,
            ))
        })
        .collect())
}

/// Whether the tenant is private to the principal: a `tenant` ACL whose confidential
/// `read` restriction it does not satisfy (09 §4.7). Everything of the tenant is then
/// absent for it; this is the one lookup the entity routes need, where [`hidden`] serves
/// page reads.
pub async fn tenant_hidden<C: Partitions>(
    client: &C,
    tenant: &str,
    effective: &Effective,
    at: Timestamp,
) -> Result<bool, String> {
    Ok(
        current(client, tenant, &[AclTarget::Tenant(tenant.to_string())])
            .await?
            .iter()
            .any(|a| unmet(a, effective, at) == Some(ReadKind::Confidential)),
    )
}

/// Whether the principal may read the tenant at all (09 §4.7):
/// [`scatter_actors::read_decision`] over the tenant's own ACL. It is what a dump, a bundle and the update stream ask before they
/// serve anything of the tenant, and it differs from [`tenant_hidden`] for one principal:
/// one that does not hold `read` reads no tenant, and no tenant is private to it.
///
/// # Errors
///
/// The database's.
pub async fn tenant_readable<C: Partitions>(
    client: &C,
    tenant: &str,
    effective: &Effective,
    at: Timestamp,
) -> Result<bool, String> {
    let chain = current(client, tenant, &[AclTarget::Tenant(tenant.to_string())]).await?;
    Ok(scatter_actors::read_decision(effective, &chain, at)
        == scatter_actors::ReadDecision::Readable)
}

/// Which of these actors' names the principal may not see: those with an `actor` ACL
/// whose `read` restriction is in force at `at` and does not leave the name to it
/// ([`scatter_actors::Acl::left_to`]; 09 §6.3). The decision is made per request from the
/// ACL, so the suppression group keeps seeing the name and an expired hide lapses by itself. Asked
/// for the actors of the rows being served, never the tenant's whole list. It is this
/// crate's alone: a caller outside asks its viewer ([`Viewer::hidden_names`],
/// [`Viewer::actors`]), so that the question has one answer (09 §9.9; 0128 §1).
pub(crate) async fn hidden_actors<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
    who: &Effective,
    at: Timestamp,
) -> Result<std::collections::HashSet<String>, String> {
    if keys.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let targets: Vec<String> = keys.iter().map(|k| format!("acl:actor:{k}")).collect();
    let rows = client
        .query(
            "SELECT target, restrictions, read_kind, extra FROM view.acl
             WHERE tenant IN ($1, '') AND target = ANY($2)",
            &[&tenant, &targets],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut out = std::collections::HashSet::new();
    for r in &rows {
        let (key, acl) = acl_of(r)?;
        let refused = acl
            .read_restrictions_at(at)
            .any(|(kind, r)| !acl.left_to(kind, r, who));
        if refused && let Some(actor) = key.strip_prefix("acl:actor:") {
            out.insert(actor.to_string());
        }
    }
    Ok(out)
}

/// Which of these actors another tenant of the instance hides at `at`: those with an
/// `actor` ACL there whose `read` restriction is in force, whatever group it names. It is
/// asked for keys this tenant has no row for, which are another tenant's accounts where
/// they are anyone's: a principal's groups here are not that tenant's, so none passes its
/// restriction, and the account is shown to nobody outside it (09 §9.9; 0128 A9).
pub(crate) async fn hidden_elsewhere<C: PgClient>(
    client: &C,
    tenant: &str,
    keys: &[String],
    at: Timestamp,
) -> Result<std::collections::HashSet<String>, String> {
    if keys.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let targets: Vec<String> = keys.iter().map(|k| format!("acl:actor:{k}")).collect();
    let rows = client
        .query(
            "SELECT target, restrictions, read_kind, extra FROM view.acl
             WHERE tenant NOT IN ($1, '') AND target = ANY($2)",
            &[&tenant, &targets],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut out = std::collections::HashSet::new();
    for r in &rows {
        let (key, acl) = acl_of(r)?;
        if acl.read_restrictions_at(at).next().is_some()
            && let Some(actor) = key.strip_prefix("acl:actor:")
        {
            out.insert(actor.to_string());
        }
    }
    Ok(out)
}

/// Every number the registry lists.
fn registry_numbers() -> Vec<i32> {
    scatter_titles::Namespaces::embedded()
        .iter()
        .map(|n| n.id)
        .collect()
}

/// The registry's namespaces where `/` makes subpages (namespaces.toml).
fn subpage_namespaces() -> Vec<i32> {
    scatter_titles::Namespaces::embedded()
        .iter()
        .filter(|n| n.subpages)
        .map(|n| n.id)
        .collect()
}

/// Whether `/` makes subpages in `ns`: a registry namespace that has them, or a tenant's
/// own subject namespace, which always does (10 §1.3 rule 4), so that no read of the
/// tenant's names is needed on this path.
pub(crate) fn has_subpages(ns: i32) -> bool {
    match scatter_titles::Namespaces::embedded().get(ns) {
        Some(n) => n.subpages,
        None => scatter_titles::is_tenant_number(ns) && ns % 2 == 0,
    }
}

/// The titles of a subpage's ancestors, nearest first: `A/B/C` → `A/B`, `A`.
pub(crate) fn ancestor_titles(title: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut t = title;
    while let Some((head, _)) = t.rsplit_once('/') {
        if head.is_empty() {
            break;
        }
        out.push(head.to_string());
        t = head;
    }
    out
}

/// The pages enclosing a title as subpages enclose (09 §4.4), where its namespace has them;
/// for the title of a page, those among them that are gone and enclosed it, where it has
/// not been moved since.
pub(crate) async fn ancestors<C: PgClient>(
    client: &C,
    tenant: &str,
    page: Option<u64>,
    ns: i32,
    title: &str,
) -> Result<Vec<u64>, String> {
    if !has_subpages(ns) {
        return Ok(Vec::new());
    }
    let titles = ancestor_titles(title);
    if titles.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            &format!(
                "SELECT page_id FROM view.page WHERE tenant = $1 AND ns = $2 AND title = ANY($3)
                 UNION
                 SELECT CASE WHEN g.kind = $4 THEN g.id::bigint END FROM view.gone g
                 WHERE g.tenant = $1 AND g.kind = $4 AND g.encloses @> ARRAY[$5::bigint]
                   AND NOT {}",
                gone::moved_since("$5::bigint")
            ),
            &[
                &tenant,
                &ns,
                &titles,
                &crate::common::target_kind::PAGE,
                &page.and_then(|p| i64::try_from(p).ok()),
            ],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| u64::try_from(r.get::<_, i64>(0)).ok())
        .collect())
}

/// The sets any of these pages is a member of (0056 §3; `view.set_member`).
async fn sets_of<C: Partitions>(
    client: &C,
    tenant: &str,
    pages: &[u64],
) -> Result<Vec<u64>, String> {
    let ids: Vec<String> = pages.iter().map(u64::to_string).collect();
    let sets: BTreeSet<u64> = client
        .sets_of(tenant, "page", &ids)
        .await?
        .into_values()
        .flatten()
        .collect();
    Ok(sets.into_iter().collect())
}

/// As whose page a chain is built: its own, or a thread's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leg {
    /// The page is the target.
    Own,
    /// The page is the home of the thread that is the target.
    Home,
}

/// The `actor` ACLs of the user whose page a title is: in the User and User talk
/// namespaces, the account named by the title up to its first `/` (09 §6.3). For the page
/// itself they make it absent ([`as_users_page`]); for a thread homed there they stand as
/// they are, and remove it. The account is the tenant's own; a name only actors of other
/// issuers have is theirs, so that hiding one of them still hides a page under its name.
async fn users_acls<C: Partitions>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
    leg: Leg,
) -> Result<Vec<Acl>, String> {
    let users = users_of(client, tenant, ns, title).await?;
    let targets: Vec<AclTarget> = users.into_iter().map(AclTarget::Actor).collect();
    Ok(current(client, tenant, &targets)
        .await?
        .into_iter()
        .filter_map(|a| match leg {
            Leg::Own => as_users_page(&a),
            Leg::Home => Some(a),
        })
        .collect())
}

/// The users whose page a title is: in the User and User talk namespaces, the accounts
/// with the name before its first `/` ([`users_acls`]).
pub(crate) async fn users_of<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Vec<scatter_actors::ActorKey>, String> {
    if ns != 2 && ns != 3 {
        return Ok(Vec::new());
    }
    // The page's root, read as its user's name (0129 §2, A8).
    let name =
        scatter_actors::UserName::normalize(title.split_once('/').map_or(title, |(root, _)| root));
    Ok(client
        .query(
            "SELECT actor_key FROM view.actor a WHERE tenant = $1 AND name = $2
               AND (local OR NOT EXISTS (SELECT 1 FROM view.actor o
                                         WHERE o.tenant = $1 AND o.name = $2 AND o.local))",
            &[&tenant, &name.as_str()],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| scatter_actors::ActorKey::parse(&r.get::<_, String>(0)).ok())
        .collect())
}

/// What a talk page is about, as an ACL may bear on it from there (09 §4.4).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Subject {
    /// The talk page; for a thread that is gone, the thread.
    pub talk: u64,
    /// The subject's page ID. An entity has one too.
    pub page: u64,
    /// The subject as the target of its ACL: the page or the entity.
    pub target: AclTarget,
}

/// The subjects these pages are the talk pages of (`view.talk_page`); and those whose
/// restriction reached a talk page that is gone ([`Stood::subjects`]).
///
/// A subject is named there by its page ID, and an entity's ACL is keyed by its own ID,
/// which `view.entity` tells, or the log for an entity that has no row any more
/// ([`entities_gone`]).
pub(crate) async fn subjects_of<C: PgClient>(
    client: &C,
    tenant: &str,
    pages: &[u64],
) -> Result<BTreeSet<Subject>, String> {
    let ids: Vec<i64> = pages
        .iter()
        .filter_map(|p| i64::try_from(*p).ok())
        .collect();
    if ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows = client
        .query(
            "SELECT s.talk, s.subject,
                    (SELECT e.id FROM view.entity e
                     WHERE e.tenant IN ($1, '') AND e.page_id = s.subject
                     ORDER BY e.tenant DESC LIMIT 1),
                    EXISTS (SELECT 1 FROM view.page p
                            WHERE p.tenant = $1 AND p.page_id = s.subject)
                     OR EXISTS (SELECT 1 FROM view.gone g WHERE g.tenant = $1
                                AND g.kind = $4 AND g.id = s.subject::text)
             FROM (SELECT k.page_id AS talk,
                          CASE WHEN k.target_kind = $3 THEN k.target_id::bigint END AS subject
                   FROM view.talk_page k
                   WHERE k.tenant = $1 AND k.page_id = ANY($2) AND k.target_kind = $3
                   UNION
                   SELECT CASE WHEN g.kind = $4 THEN g.id::bigint END, unnest(g.subjects)
                   FROM view.gone g
                   WHERE g.tenant = $1 AND g.kind = $4
                     AND g.id = ANY($2::bigint[]::text[])) s",
            &[
                &tenant,
                &ids,
                &TARGET_PAGE,
                &crate::common::target_kind::PAGE,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut out = BTreeSet::new();
    let mut unknown = Vec::new();
    for r in &rows {
        let (Ok(talk), Ok(page)) = (
            u64::try_from(r.get::<_, i64>(0)),
            u64::try_from(r.get::<_, i64>(1)),
        ) else {
            continue;
        };
        // A board is its own talk page.
        if page == talk {
            continue;
        }
        match r.get::<_, Option<String>>(2) {
            Some(id) => {
                let target = AclTarget::Entity(id);
                out.insert(Subject { talk, page, target });
            }
            None if r.get(3) => {
                let target = AclTarget::Page(page);
                out.insert(Subject { talk, page, target });
            }
            None => unknown.push((talk, page)),
        }
    }
    if !unknown.is_empty() {
        let gone = entities_gone(client, tenant).await?;
        for (talk, page) in unknown {
            let target = match gone.get(&page) {
                Some(id) => AclTarget::Entity(id.clone()),
                None => AclTarget::Page(page),
            };
            out.insert(Subject { talk, page, target });
        }
    }
    Ok(out)
}

/// What a talk page is about, as the target of its ACL: a page, or an entity. `None` for a
/// page that is no talk page, for a board, which is its own, and for a user's.
///
/// # Errors
///
/// The database's.
pub async fn talk_subject<C: PgClient>(
    client: &C,
    tenant: &str,
    talk: u64,
) -> Result<Option<AclTarget>, String> {
    let about = crate::queries::threads::talk_target(client, tenant, talk)
        .await
        .map_err(|e| sql(&e))?;
    let Some(subject) = about
        .filter(|(kind, _)| *kind == TARGET_PAGE)
        .and_then(|(_, id)| id.parse::<u64>().ok())
    else {
        return Ok(None);
    };
    Ok(subjects_of(client, tenant, &[talk])
        .await?
        .into_iter()
        .find(|s| s.page == subject)
        .map(|s| s.target))
}

/// The entities that have no row any more, having been erased whole or left by their
/// mirror, and whose restriction took their talk page with it, by page ID. An entity's page
/// ID is in the header of each of its records, which an erasure leaves (01 §5.1), and the
/// log is asked for it by the entity's ID: so the restrictions are read and not the
/// entities, and they are few.
async fn entities_gone<C: PgClient>(
    client: &C,
    tenant: &str,
) -> Result<BTreeMap<u64, String>, String> {
    let ids: BTreeSet<String> = client
        .query(
            "SELECT substr(a.target, 12) FROM view.acl a
             WHERE a.tenant = $1 AND a.target LIKE 'acl:entity:%'
               AND (a.extra ? 'talk' OR a.extra ? 'confidential_talk')
               AND NOT EXISTS (SELECT 1 FROM view.entity e
                               WHERE e.tenant IN ($1, '') AND e.id = substr(a.target, 12))",
            &[&tenant],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let pages = entity_pages(client, tenant, &ids).await?;
    Ok(pages.into_iter().map(|(id, page)| (page, id)).collect())
}

/// The page ID of each of these entities, which its talk page is kept under
/// (`view.talk_page`): from `view.entity`, or from the log for one that has no row any more
/// ([`entities_gone`]). One that was never there has none.
pub(crate) async fn entity_pages<C: PgClient>(
    client: &C,
    tenant: &str,
    ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, u64>, String> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let asked: Vec<&String> = ids.iter().collect();
    let mut out: BTreeMap<String, u64> = client
        .query(
            "SELECT id, page_id FROM view.entity
             WHERE tenant IN ($1, '') AND id = ANY($2) ORDER BY tenant",
            &[&tenant, &asked],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| Some((r.get(0), u64::try_from(r.get::<_, i64>(1)).ok()?)))
        .collect();
    let rest: Vec<String> = ids
        .iter()
        .filter(|id| !out.contains_key(*id))
        .cloned()
        .collect();
    out.extend(
        scatter_log_postgres::reads::page_ids_of(client, Some(tenant), &rest)
            .await
            .map_err(|e| e.to_string())?,
    );
    Ok(out)
}

/// The page ID of an entity (`entity_pages`): what names it as the subject of a thread
/// and its talk page.
///
/// # Errors
///
/// The database's.
pub async fn entity_page<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Option<u64>, String> {
    let ids = BTreeSet::from([id.to_string()]);
    Ok(entity_pages(client, tenant, &ids).await?.remove(id))
}

/// What encloses a page or a title beyond its own ACL, its namespace, the `pages` graph
/// and the tenant (09 §4.4), each by its rule above:
///
/// - its ancestors' ACLs, as a page encloses a subpage ([`as_enclosing`]);
/// - the ACLs of every set it or an ancestor is in;
/// - where it is a talk page, its subject's ACL when that took the talk page
///   ([`as_talk`]), and where an ancestor is one, that subject's as the talk page then
///   encloses a subpage: a subpage of a talk page taken by `talk` is under the
///   restriction, as the index has it;
/// - where it is a user's page, the user's `actor` ACL ([`users_acls`]).
async fn enclosing<C: Partitions>(
    client: &C,
    tenant: &str,
    page: Option<u64>,
    ns: i32,
    title: &str,
    leg: Leg,
) -> Result<Vec<Acl>, String> {
    let mut parents = ancestors(client, tenant, page, ns, title).await?;
    parents.extend(gone::unplaced_over(client, tenant, ns, title).await?);
    let mut members: Vec<u64> = page.into_iter().collect();
    members.extend(&parents);
    let sets = sets_of(client, tenant, &members).await?;
    let subjects = subjects_of(client, tenant, &members).await?;
    let mut targets: Vec<AclTarget> = parents.iter().copied().map(AclTarget::Page).collect();
    targets.extend(sets.into_iter().map(AclTarget::Set));
    let mut chain: Vec<Acl> = current(client, tenant, &targets)
        .await?
        .into_iter()
        .filter_map(|a| match a.target {
            AclTarget::Page(_) => as_enclosing(a),
            _ => Some(a),
        })
        .collect();
    // Asked for all at once: there may be many talk pages of unknown place.
    let of: BTreeSet<AclTarget> = subjects.iter().map(|s| s.target.clone()).collect();
    let of: Vec<AclTarget> = of.into_iter().collect();
    for taken in current(client, tenant, &of)
        .await?
        .into_iter()
        .filter_map(as_talk)
    {
        // What bears on the page itself is more than what does as on one above it.
        let own = subjects
            .iter()
            .any(|s| Some(s.talk) == page && s.target == taken.target);
        chain.extend(if own {
            Some(taken)
        } else {
            as_enclosing(taken)
        });
    }
    chain.extend(users_acls(client, tenant, ns, title, leg).await?);
    Ok(chain)
}

/// The chain of a page: the page, its namespace, the `pages` graph and the tenant; for a
/// talk page, the ACL of its subject too, a page or an entity, when that ACL took the talk
/// page with it (`talk`).
///
/// A thread is a page, and a caller that has a page ID need not know which it has: for a
/// thread this is [`thread_chain`], with the home talk page or board that encloses it
/// (09 §4.4). Without that leg a moderation module given a thread's page ID decided on
/// the thread and its namespace alone, and a thread homed on a confidential or deleted
/// talk page answered as one homed nowhere.
pub async fn page_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Vec<Acl>, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    // Whether it is a thread is read with the page's row, so that a page that is not one
    // costs no statement more than before.
    let row = client
        .query_opt(
            "SELECT p.ns, p.title,
                    EXISTS (SELECT 1 FROM view.thread t
                            WHERE t.tenant = p.tenant AND t.page_id = p.page_id)
             FROM view.page p WHERE p.tenant = $1 AND p.page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?;
    if row.as_ref().is_some_and(|r| r.get::<_, bool>(2))
        && let Some(chain) = thread_chain(client, tenant, page_id).await?
    {
        return Ok(chain);
    }
    let row = row.map(|r| (r.get(0), r.get(1)));
    chain_of_page(client, tenant, page_id, row, Leg::Own).await
}

/// [`page_chain`] for a thread's home, which is not a thread: the home's chain as it
/// encloses the thread ([`Leg::Home`]).
async fn own_page_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Vec<Acl>, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    let row: Option<(i32, String)> = client
        .query_opt(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .map(|r| (r.get(0), r.get(1)));
    chain_of_page(client, tenant, page_id, row, Leg::Home).await
}

/// The chain of a page from its row, `(ns, title)`, when it has one.
async fn chain_of_page<C: Partitions>(
    client: &C,
    tenant: &str,
    page_id: u64,
    row: Option<(i32, String)>,
    leg: Leg,
) -> Result<Vec<Acl>, String> {
    let mut targets = vec![AclTarget::Page(page_id)];
    let stood = match &row {
        Some((ns, _)) => {
            targets.push(AclTarget::Namespace(i64::from(*ns)));
            None
        }
        None => gone::page_of(client, tenant, page_id).await?,
    };
    if let Some(stood) = &stood {
        let nss = stood.namespaces.iter().copied().map(i64::from);
        targets.extend(nss.map(AclTarget::Namespace));
    }
    targets.push(AclTarget::Graph("pages".into()));
    targets.push(AclTarget::Tenant(tenant.to_string()));
    let mut chain = current(client, tenant, &targets).await?;
    // Its ancestors, its sets, its subject and its user (09 §4.4).
    if let Some((ns, title)) = &row {
        chain.extend(enclosing(client, tenant, Some(page_id), *ns, title, leg).await?);
    } else if let Some(stood) = &stood {
        chain.extend(gone_chain(client, tenant, page_id, stood, leg).await?);
    } else {
        let sets: Vec<AclTarget> = sets_of(client, tenant, &[page_id])
            .await?
            .into_iter()
            .map(AclTarget::Set)
            .collect();
        chain.extend(current(client, tenant, &sets).await?);
        // A talk page goes with its subject when the subject's restriction said so.
        for subject in subjects_of(client, tenant, &[page_id]).await? {
            chain.extend(
                current(client, tenant, &[subject.target])
                    .await?
                    .into_iter()
                    .filter_map(as_talk),
            );
        }
    }
    Ok(chain)
}

/// What encloses a page that is gone beyond its own ACL, its namespaces, the `pages` graph
/// and the tenant: what [`enclosing`] and [`thread_chain`] find for one that stands, for
/// the pages and users its `erase` record names ([`Stood`]; 0126 A83). A thread's home
/// bears on it with its own ACL, as on one that stands; each other page as a page
/// encloses a subpage; each subject where its restriction took the talk page; and a user
/// as on their page, or as on a thread of their talk page.
async fn gone_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    page: u64,
    stood: &Stood,
    leg: Leg,
) -> Result<Vec<Acl>, String> {
    let mut members = vec![page];
    members.extend(stood.home.iter().chain(&stood.pages));
    let sets = sets_of(client, tenant, &members).await?;
    let named = subjects_of(client, tenant, &[page]).await?;
    let mut subjects: BTreeSet<AclTarget> = named.into_iter().map(|s| s.target).collect();
    subjects.extend(stood.subjects.iter().copied().map(AclTarget::Page));
    let subjects: Vec<AclTarget> = subjects.into_iter().collect();
    let actors = stood
        .actors
        .iter()
        .filter_map(|a| scatter_actors::ActorKey::parse(a).ok());
    let mut targets: Vec<AclTarget> = Vec::new();
    targets.extend(sets.into_iter().map(AclTarget::Set));
    targets.extend(actors.map(AclTarget::Actor));
    targets.extend(stood.home.map(AclTarget::Page));
    let mut chain: Vec<Acl> = current(client, tenant, &targets)
        .await?
        .into_iter()
        .filter_map(|a| match a.target {
            AclTarget::Actor(_) if leg == Leg::Own && !stood.is_thread() => as_users_page(&a),
            _ => Some(a),
        })
        .collect();
    let of = |pages: &BTreeSet<u64>| -> Vec<AclTarget> {
        pages.iter().copied().map(AclTarget::Page).collect()
    };
    let above = current(client, tenant, &of(&stood.pages)).await?;
    chain.extend(above.into_iter().filter_map(as_enclosing));
    let taken = current(client, tenant, &subjects).await?;
    chain.extend(taken.into_iter().filter_map(as_talk));
    Ok(chain)
}

/// The namespaces and sets that enclose a title along the containment axis, as a scoped
/// group's `within` is tested against them (09 §3.2, §3.4): the namespace, and the sets
/// the page (if any) or one of its ancestors is in.
pub async fn title_scope<C: Partitions>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
    page: Option<u64>,
) -> Result<Vec<AclTarget>, String> {
    let mut members: Vec<u64> = page.into_iter().collect();
    members.extend(ancestors(client, tenant, page, ns, title).await?);
    let mut out = vec![AclTarget::Namespace(i64::from(ns))];
    out.extend(
        sets_of(client, tenant, &members)
            .await?
            .into_iter()
            .map(AclTarget::Set),
    );
    Ok(out)
}

/// [`title_scope`] for a page by ID; for a thread, its home talk page's scope as well,
/// and that talk page's subject's, since a scope encloses the threads its pages are
/// home to. An entity's page ID, by which the talk page names it, has the entity's scope
/// ([`entity_scope`]). A page that is gone is in the scope it stood in, as far as the log
/// says it (`gone::scope_of`), so that who could change its ACL still can (09 §6.6).
pub async fn page_scope<C: Partitions>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Vec<AclTarget>, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    let row = client
        .query_opt(
            "SELECT p.ns, p.title, t.talk_page_id FROM view.page p
             LEFT JOIN view.thread t ON t.tenant = p.tenant AND t.page_id = p.page_id
             WHERE p.tenant = $1 AND p.page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?;
    // What a thread is under: its home, and the subjects of that.
    let (mut out, home, mut subjects) = if let Some(row) = row {
        let (ns, title): (i32, String) = (row.get(0), row.get(1));
        let home: Option<i64> = row.get(2);
        (
            title_scope(client, tenant, ns, &title, Some(page_id)).await?,
            home.and_then(|h| u64::try_from(h).ok()),
            BTreeSet::new(),
        )
    } else {
        let entity = client
            .query_opt(
                "SELECT id FROM view.entity WHERE tenant IN ($1, '') AND page_id = $2
                 ORDER BY tenant DESC LIMIT 1",
                &[&tenant, &id],
            )
            .await
            .map_err(|e| sql(&e))?;
        if let Some(entity) = entity {
            return entity_scope(client, tenant, entity.get(0)).await;
        }
        let stood = gone::scope_of(client, tenant, page_id).await?;
        let mut members = vec![page_id];
        members.extend(&stood.pages);
        let sets = sets_of(client, tenant, &members).await?;
        let nss = stood.namespaces.iter().copied().map(i64::from);
        let mut out: Vec<AclTarget> = nss.map(AclTarget::Namespace).collect();
        out.extend(sets.into_iter().map(AclTarget::Set));
        // The home may have gone with the thread, and with it what says its subject.
        (out, stood.home, stood.subjects)
    };
    if let Some(home) = home.filter(|h| *h != page_id) {
        let subject = client
            .query_opt(
                "SELECT target_id FROM view.talk_page
                 WHERE tenant = $1 AND page_id = $2 AND target_kind = $3",
                &[
                    &tenant,
                    &i64::try_from(home).unwrap_or(i64::MAX),
                    &TARGET_PAGE,
                ],
            )
            .await
            .map_err(|e| sql(&e))?
            .and_then(|r| r.get::<_, String>(0).parse::<u64>().ok());
        subjects.extend(subject);
        for p in std::iter::once(home).chain(subjects) {
            for t in Box::pin(page_scope(client, tenant, p)).await? {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
    }
    Ok(out)
}

/// The sets an entity is a member of (`view.set_member`).
async fn entity_sets_of<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Vec<u64>, String> {
    Ok(client
        .sets_of(tenant, "entity", &[id.to_string()])
        .await?
        .remove(id)
        .unwrap_or_default())
}

/// The chain of an entity (09 §4.4, §9.2): the entity, its namespace, every graph that
/// holds a record of it ([`Held`]), its sets and the tenant.
pub async fn entity_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &str,
    held: &Held,
) -> Result<Vec<Acl>, String> {
    let mut targets = vec![AclTarget::Entity(id.to_string())];
    targets.push(AclTarget::Namespace(i64::from(held.namespace(id))));
    targets.extend(held.graphs().map(|g| AclTarget::Graph(g.to_string())));
    targets.extend(
        entity_sets_of(client, tenant, id)
            .await?
            .into_iter()
            .map(AclTarget::Set),
    );
    targets.push(AclTarget::Tenant(tenant.to_string()));
    current(client, tenant, &targets).await
}

/// [`entity_chain`] of an entity as the tables hold it ([`Held::read`]): for a caller that
/// has not read the entity.
pub async fn held_entity_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Vec<Acl>, String> {
    let held = Held::read(client, tenant, id).await?;
    entity_chain(client, tenant, id, &held).await
}

/// A place in the log: a partition and an offset in it.
pub type Place = (u64, u64);

/// What withdraws a dump, as a dump is tested against it (09 §9.7; 0118 A6, A13, A24,
/// A26): the record that suppressed, erased, took down or put behind a confidential
/// restriction, and the earliest record it reaches, each as a place in the log and, for
/// a dump that does not say what its snapshot saw, as an instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withdrawal {
    /// The record that suppressed, erased, restricted or held.
    pub by: Place,
    /// The earliest record it reaches, where what it reaches is records of one partition
    /// from one offset on: the record a suppression names, the earliest an erasure
    /// names, and the partition's first for an erasure by a key and for a takedown.
    /// `None` for any other target, which a dump of any age could hold.
    pub reaches: Option<Place>,
    /// When `by` was written, as a dump name (`YYYYMMDDTHHMMSSZ`), which sorts as its
    /// instant does.
    pub at: String,
    /// When the earliest record was written, likewise, where the activity table says:
    /// one record suppressed, or every record an erasure names. `None` for any other
    /// target.
    pub since: Option<String>,
}

impl Withdrawal {
    /// Whether it withdraws the dump `name`, whose snapshot saw `seen`: for each
    /// partition the dump names, how many records of it (0118 A26). A dump is withdrawn
    /// by a record it did not see that reaches a record it saw; a partition it does not
    /// name is one it saw nothing of. The clock is not asked: a record's time is set
    /// before its transaction commits, so a dump may be named after a record it did not
    /// see.
    ///
    /// A dump written before dumps said what they saw (`None`) is held to the clock, as
    /// such dumps were: taken at or before the second of `at`, and at or after the
    /// second of `since` where there is one.
    #[must_use]
    pub fn withdraws(
        &self,
        name: &str,
        seen: Option<&std::collections::BTreeMap<u64, u64>>,
    ) -> bool {
        let Some(seen) = seen else {
            return name <= self.at.as_str()
                && self.since.as_deref().is_none_or(|since| since <= name);
        };
        let saw = |(partition, offset): Place| seen.get(&partition).is_some_and(|n| *n > offset);
        !saw(self.by) && self.reaches.is_none_or(saw)
    }
}

/// Where [`withdrawals`] looks, which is as far back as a kept dump could need.
#[derive(Debug, Clone, Copy, Default)]
pub struct Kept<'a> {
    /// The oldest dump that does not say what its snapshot saw, by its name: the records
    /// written at or after its instant are read for it. `None` where every dump says.
    pub oldest: Option<&'a str>,
    /// For each of the tenant's partitions, the fewest records of it that a dump which
    /// says what it saw did see: the records from there on are read. Empty where no
    /// dump says.
    pub fewest: &'a [Place],
    /// The graphs whose records a dump holds. An erasure of another partition's records
    /// reaches nothing in a dump and withdraws none (0118 A26).
    pub held: &'a [&'a str],
}

/// What withdraws a dump of the tenant, as far back as `kept` says (09 §9.7):
///
/// - a suppression. A hidden username counts; its unhiding does not, nor does the lifting
///   of a record's suppression (0118 A18): a dump taken while the record was suppressed
///   holds none of it, and the ones taken before are withdrawn already;
/// - an erasure of records of a partition a dump holds (0118 A13, A26), from the earliest
///   record it names, or from the partition's first where it names an entity's key;
/// - an ACL record that put something behind a confidential `read` restriction that was
///   not behind one before (0118 A24), which its activity row says;
/// - a takedown of a mirrored entity (0118 A25), which the dump of any tenant that saw
///   the mirror's partition could hold, or of an item of one of the tenant's own entity
///   sources (0126 A64), which only that tenant's could: its hold's row, which stays when
///   the hold is released.
///
/// # Errors
///
/// The database's.
pub async fn withdrawals<C: PgClient>(
    client: &C,
    tenant: &str,
    kept: &Kept<'_>,
) -> Result<Vec<Withdrawal>, String> {
    const NAME: &str = "YYYYMMDD\"T\"HH24MISS\"Z\"";
    // A record's partition is in a record target as an unsigned number and stored bit for
    // bit as a signed one (`scatter_log_postgres::ids`).
    const TARGET_PARTITION: &str = "(CASE
        WHEN split_part(a.target_id, ':', 1)::numeric > 9223372036854775807
        THEN split_part(a.target_id, ':', 1)::numeric - 18446744073709551616
        ELSE split_part(a.target_id, ':', 1)::numeric END)::bigint";
    let withdraws = format!(
        "((a.log_type = 'suppress' AND a.log_action <> 'unhide-user'
           AND a.params->'restrictions' IS DISTINCT FROM 'null'::jsonb)
          OR (a.log_type = 'erase' AND {held})
          OR (a.log_type = 'protect' AND a.params->'confidential' = 'true'::jsonb))",
        held = scatter_log_postgres::registry::named("a.partition", "$5"),
    );
    let partitions: Vec<i64> = kept
        .fewest
        .iter()
        .map(|(p, _)| scatter_log_postgres::ids::partition_to_db(*p))
        .collect();
    let nexts: Vec<i64> = kept
        .fewest
        .iter()
        .map(|(_, n)| i64::try_from(*n).unwrap_or(i64::MAX))
        .collect();
    // The rows are found twice over, by the instant for the dumps that say nothing and
    // by the place for those that do, each through an index; a row found by both is
    // listed twice, which changes no answer. A name is read back as UTC whatever the
    // session's time zone is.
    let rows = client
        .query(
            &format!(
                "WITH fewest(partition, next) AS (
                   SELECT * FROM unnest($3::bigint[], $4::bigint[])),
                 found AS (
                   SELECT a.* FROM view.activity a
                   WHERE a.tenant = $1 AND $2::text IS NOT NULL
                     AND a.time >= to_timestamp($2, '{NAME}')::timestamp AT TIME ZONE 'UTC'
                     AND {withdraws}
                   UNION ALL
                   SELECT a.* FROM fewest f
                   JOIN view.activity a ON a.tenant = $1 AND a.partition = f.partition
                                       AND a.\"offset\" >= f.next
                   WHERE {withdraws})
                 SELECT a.partition, a.\"offset\",
                        to_char(a.time AT TIME ZONE 'UTC', '{NAME}'),
                        CASE WHEN a.log_type = 'erase' THEN
                          (SELECT CASE WHEN count(*) = jsonb_array_length(a.params->'offsets')
                                       THEN to_char(min(r.time) AT TIME ZONE 'UTC', '{NAME}') END
                           FROM view.activity r
                           WHERE r.tenant = a.tenant AND r.partition = a.partition
                             AND r.\"offset\" IN (
                               SELECT o::bigint
                               FROM jsonb_array_elements_text(a.params->'offsets') o))
                        WHEN a.target_kind = {record} THEN
                          (SELECT to_char(r.time AT TIME ZONE 'UTC', '{NAME}')
                           FROM view.activity r
                           WHERE r.tenant = a.tenant
                             AND r.partition = {TARGET_PARTITION}
                             AND r.\"offset\" = split_part(a.target_id, ':', 2)::bigint
                           LIMIT 1)
                        END,
                        CASE WHEN a.log_type = 'erase' THEN a.partition
                             WHEN a.target_kind = {record} THEN {TARGET_PARTITION} END,
                        CASE WHEN a.log_type = 'erase' THEN coalesce(
                               (SELECT min(o::bigint)
                                FROM jsonb_array_elements_text(a.params->'offsets') o), 0)
                             WHEN a.target_kind = {record}
                             THEN split_part(a.target_id, ':', 2)::bigint END
                 FROM found a
                 UNION ALL
                 SELECT h.partition, h.\"offset\",
                        to_char(h.held_at AT TIME ZONE 'UTC', '{NAME}'), NULL::text,
                        h.partition, 0::bigint
                 FROM view.mirror_hold h {hold_partition}
                 WHERE hp.tenant IS NULL OR hp.tenant = $1",
                record = crate::common::target_kind::RECORD,
                hold_partition = scatter_log_postgres::registry::join("hp", "h.partition"),
            ),
            &[&tenant, &kept.oldest, &partitions, &nexts, &kept.held],
        )
        .await
        .map_err(|e| e.to_string())?;
    let place = |partition: Option<i64>, offset: Option<i64>| -> Option<Place> {
        Some((
            scatter_log_postgres::ids::partition_from_db(partition?),
            u64::try_from(offset?).ok()?,
        ))
    };
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(Withdrawal {
                by: place(r.get(0), r.get(1))?,
                at: r.get(2),
                since: r.get(3),
                reaches: place(r.get(4), r.get(5)),
            })
        })
        .collect())
}

/// The chain a new entity of a namespace is created under (09 §4.4): the namespace, the
/// graph and the tenant. It has no ACL of its own yet and is in no set.
pub async fn new_entity_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    ns: i32,
    graph: &str,
) -> Result<Vec<Acl>, String> {
    let targets = [
        AclTarget::Namespace(i64::from(ns)),
        AclTarget::Graph(graph.to_string()),
        AclTarget::Tenant(tenant.to_string()),
    ];
    current(client, tenant, &targets).await
}

/// The namespaces and sets that enclose an entity, as a scoped group's `within` is tested
/// against them (09 §3.4).
pub async fn entity_scope<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Vec<AclTarget>, String> {
    // The namespace of the entity's type as it is held, as its chain reads it.
    let held = Held::read(client, tenant, id).await?;
    let mut out = vec![AclTarget::Namespace(i64::from(held.namespace(id)))];
    out.extend(
        entity_sets_of(client, tenant, id)
            .await?
            .into_iter()
            .map(AclTarget::Set),
    );
    Ok(out)
}

/// The page ID a reservation holds a title under, while no revision has filled it.
pub async fn reservation<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<Option<u64>, String> {
    Ok(client
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND reserved AND latest_offset IS NULL",
            &[&tenant, &ns, &title],
        )
        .await
        .map_err(|e| sql(&e))?
        .and_then(|r| u64::try_from(r.get::<_, i64>(0)).ok()))
}

/// The chain of a title no page holds: the reservation's ACL when one holds the title,
/// the namespace, the `pages` graph and the tenant, and the title's ancestors and their
/// sets where the namespace has subpages.
pub async fn title_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
    reserved: Option<u64>,
) -> Result<Vec<Acl>, String> {
    let mut targets: Vec<AclTarget> = reserved.into_iter().map(AclTarget::Page).collect();
    targets.push(AclTarget::Namespace(i64::from(ns)));
    targets.push(AclTarget::Graph("pages".into()));
    targets.push(AclTarget::Tenant(tenant.to_string()));
    let mut chain = current(client, tenant, &targets).await?;
    // A subpage is created inside its ancestors and their sets (09 §4.4).
    chain.extend(enclosing(client, tenant, reserved, ns, title, Leg::Own).await?);
    Ok(chain)
}

/// The talk page a target lists threads on, when it has one: for a board, the board.
async fn talk_page_of<C: PgClient>(
    client: &C,
    tenant: &str,
    target: &scatter_threads::Target,
) -> Result<Option<u64>, String> {
    let (kind, id) = crate::threads::target_columns(target);
    Ok(client
        .query_opt(
            "SELECT page_id FROM view.talk_page
             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3",
            &[&tenant, &kind, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .and_then(|r| u64::try_from(r.get::<_, i64>(0)).ok()))
}

/// The page at a title, or the reservation that holds it.
async fn page_at<C: PgClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
) -> Result<(Option<u64>, Option<u64>), String> {
    let page = client
        .query_opt(
            "SELECT page_id FROM view.page
             WHERE tenant = $1 AND ns = $2 AND title = $3 AND NOT reserved",
            &[&tenant, &ns, &title],
        )
        .await
        .map_err(|e| sql(&e))?
        .and_then(|r| u64::try_from(r.get::<_, i64>(0)).ok());
    let reserved = match page {
        Some(_) => None,
        None => reservation(client, tenant, ns, title).await?,
    };
    Ok((page, reserved))
}

/// The chain of the page a target lists threads on (0019 §12, A32; 09 §4.4): the target's talk page,
/// which for a board is the board and for an actor their user talk page. While the target
/// has no talk page, the chain of the title its talk page will take, so that the first
/// thread answers to the talk namespace's ACL, a restricted ancestor and a reservation as
/// every later one does. A page that is its own talk page answers with its own chain, and
/// an actor without a name with the `pages` graph and the tenant.
pub async fn listing_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    target: &scatter_threads::Target,
) -> Result<Vec<Acl>, String> {
    if let Some(talk) = talk_page_of(client, tenant, target).await? {
        return page_chain(client, tenant, talk).await;
    }
    let Some((ns, title)) = crate::threads::talk_title(client, tenant, target).await? else {
        return match target {
            scatter_threads::Target::Page(page) => page_chain(client, tenant, *page).await,
            scatter_threads::Target::Actor(_) => {
                current(
                    client,
                    tenant,
                    &[
                        AclTarget::Graph("pages".into()),
                        AclTarget::Tenant(tenant.to_string()),
                    ],
                )
                .await
            }
        };
    };
    match page_at(client, tenant, ns, &title).await? {
        (Some(page), _) => page_chain(client, tenant, page).await,
        (None, reserved) => title_chain(client, tenant, ns, &title, reserved).await,
    }
}

/// What encloses the page a target lists threads on, as a scoped group's `within` is tested
/// (09 §3.2): the target page's own scope, and its talk page's, by ID or by the title it
/// will take.
pub async fn listing_scope<C: Partitions>(
    client: &C,
    tenant: &str,
    target: &scatter_threads::Target,
) -> Result<Vec<AclTarget>, String> {
    let mut out = match target {
        scatter_threads::Target::Page(page) => page_scope(client, tenant, *page).await?,
        scatter_threads::Target::Actor(_) => Vec::new(),
    };
    let talk = match talk_page_of(client, tenant, target).await? {
        Some(talk) => page_scope(client, tenant, talk).await?,
        None => match crate::threads::talk_title(client, tenant, target).await? {
            Some((ns, title)) => {
                let (page, _) = page_at(client, tenant, ns, &title).await?;
                title_scope(client, tenant, ns, &title, page).await?
            }
            None => Vec::new(),
        },
    };
    for t in talk {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

/// The chain of a thread: the thread, the `Thread` namespace, then its home talk page or
/// board and that page's chain. `None` when no thread has the page ID.
pub async fn thread_chain<C: Partitions>(
    client: &C,
    tenant: &str,
    thread: u64,
) -> Result<Option<Vec<Acl>>, String> {
    let id = i64::try_from(thread).map_err(|e| e.to_string())?;
    let Some(row) = client
        .query_opt(
            "SELECT talk_page_id, target_kind, target_id FROM view.thread WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
    else {
        return Ok(None);
    };
    let home: Option<i64> = row.get(0);
    let mut targets = vec![AclTarget::Page(thread), AclTarget::Namespace(NS_THREAD_I64)];
    // A thread on a user talk page is enclosed by the user: a hidden name hides the
    // threads on their talk page, as it hides the page (09 §6.3).
    if row.get::<_, i16>(1) == crate::threads::TARGET_ACTOR
        && let Ok(key) = scatter_actors::ActorKey::parse(&row.get::<_, String>(2))
    {
        targets.push(AclTarget::Actor(key));
    }
    targets.extend(
        sets_of(client, tenant, &[thread])
            .await?
            .into_iter()
            .map(AclTarget::Set),
    );
    let mut chain = current(client, tenant, &targets).await?;
    match home
        .and_then(|h| u64::try_from(h).ok())
        .filter(|h| *h != thread)
    {
        Some(h) => chain.extend(own_page_chain(client, tenant, h).await?),
        None => chain.extend(
            current(
                client,
                tenant,
                &[
                    AclTarget::Graph("pages".into()),
                    AclTarget::Tenant(tenant.to_string()),
                ],
            )
            .await?,
        ),
    }
    Ok(Some(chain))
}

/// Whether a principal may read a thread now: it exists and its chain reads as
/// `Readable` to them. A thread deleted, or under a confidential restriction they do not
/// satisfy, does not (16 §5.2; 09 §5.3).
///
/// # Errors
///
/// A database failure.
pub async fn thread_readable<C: Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    thread: u64,
) -> Result<bool, String> {
    let at = Timestamp(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
    );
    Ok(match thread_chain(client, tenant, thread).await? {
        Some(chain) => {
            scatter_actors::read_decision(who, &chain, at) == scatter_actors::ReadDecision::Readable
        }
        None => false,
    })
}

/// Whether a principal may read a page now: a thread by [`thread_readable`], any other
/// page by its chain ([`page_chain`]), and a page that does not exist not at all.
///
/// # Errors
///
/// A database failure.
pub async fn page_readable<C: Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    page_id: u64,
) -> Result<bool, String> {
    let id = i64::try_from(page_id).map_err(|e| e.to_string())?;
    let row = client
        .query_opt(
            "SELECT EXISTS (SELECT 1 FROM view.thread t WHERE t.tenant = p.tenant AND t.page_id = p.page_id)
             FROM view.page p WHERE p.tenant = $1 AND p.page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(row) = row else {
        return Ok(false);
    };
    if row.get::<_, bool>(0) {
        return thread_readable(client, tenant, who, page_id).await;
    }
    let chain = page_chain(client, tenant, page_id).await?;
    let at = Timestamp(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
    );
    Ok(scatter_actors::read_decision(who, &chain, at) == scatter_actors::ReadDecision::Readable)
}

/// The `record` ACLs of these records of one partition, by offset.
pub async fn record_acls<C: Partitions>(
    client: &C,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
) -> Result<HashMap<u64, Acl>, String> {
    let targets: Vec<AclTarget> = offsets
        .iter()
        .map(|o| AclTarget::Record {
            partition,
            offset: *o,
        })
        .collect();
    Ok(current(client, tenant, &targets)
        .await?
        .into_iter()
        .filter_map(|a| match a.target {
            AclTarget::Record { offset, .. } => Some((offset, a)),
            _ => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 09 §9.7; 0118 A26: a dump is withdrawn by a record it did not see that reaches a
    // record it saw, whatever the clocks say; one that does not say what it saw is held
    // to the clock.
    #[test]
    fn a_dump_is_held_against_a_withdrawal_by_place() {
        let seen: std::collections::BTreeMap<u64, u64> = [(7, 10), (8, 3)].into();
        let w = |by: Place, reaches: Option<Place>| Withdrawal {
            by,
            reaches,
            at: "20261225T100000Z".into(),
            since: Some("20261225T090000Z".into()),
        };
        // The dump is named after the erasure's second, and did not see its record: the
        // erasure had not committed when the snapshot was taken.
        let after = "20261225T100005Z";
        assert!(w((7, 10), Some((7, 4))).withdraws(after, Some(&seen)));
        assert!(
            !w((7, 10), Some((7, 4))).withdraws(after, None),
            "by the clock"
        );
        // It saw the record that erased: what it holds is the erased form.
        assert!(!w((7, 9), Some((7, 4))).withdraws("20261225T093000Z", Some(&seen)));
        // The record erased was written after the snapshot.
        assert!(!w((7, 12), Some((7, 11))).withdraws(after, Some(&seen)));
        // A target of any age: every dump that did not see the record.
        assert!(w((8, 3), None).withdraws(after, Some(&seen)));
        assert!(!w((8, 2), None).withdraws(after, Some(&seen)));
        // A partition the dump does not name is one it saw nothing of: a takedown in a
        // mirror it never read reaches nothing in it, and a record of a partition made
        // since is one it did not see.
        assert!(!w((9, 5), Some((9, 0))).withdraws(after, Some(&seen)));
        assert!(w((9, 0), None).withdraws(after, Some(&seen)));
        // A dump that says nothing: between the two seconds, inclusive.
        let old = w((7, 10), Some((7, 4)));
        assert!(old.withdraws("20261225T090000Z", None));
        assert!(old.withdraws("20261225T100000Z", None));
        assert!(!old.withdraws("20261225T085959Z", None));
    }

    // 09 §4.4: an entity is under its namespace's ACL, whatever its provider's code spells.
    #[test]
    fn an_entity_namespace_is_read_from_the_letter_before_the_number() {
        for (id, ns) in [
            ("Q5", 120),
            ("P31", 122),
            ("L7", 146),
            ("L7-F1", 146),
            ("WDQ42", 120),
            ("WDP31", 122),
            ("WDL7", 146),
            // A provider code that holds a type letter: Librarybase (`LB`), and ones
            // that hold `Q` or `P`.
            ("LBQ5", 120),
            ("LBP3", 122),
            ("LBL9", 146),
            ("PQQ1", 120),
            ("QPL2", 146),
            ("domain:example.org", 210),
            ("remote:github.com:x", 314),
            // An entity source's ID, by the source's own ID after its name (05 §6.2).
            ("lb:Q5", 120),
            ("lb:P3", 122),
            ("my-wiki:L7-F1", 146),
            // A source may be named as a type is, which is not what its entities are.
            ("property:Q5", 120),
            // Nothing declares this one and its letters say nothing: an item, as its title
            // says, so that a restriction on Item is not escaped.
            ("nonesuch:x", 120),
        ] {
            assert_eq!(entity_namespace(id), ns, "{id}");
        }
        // The number `home_stands!` spells is the Thread namespace's.
        assert!(HOME_STANDS.contains(&format!(".ns <> {NS_THREAD_I64} ")));
        let mut h = Hidden::default();
        h.namespaces.insert(120);
        let unheld = Held::default();
        assert!(
            h.entity("LBQ5", &unheld),
            "a hidden Item namespace hides LBQ5"
        );
        assert!(!h.entity("LBP3", &unheld));
    }

    // 09 §9.2 (0118 §3): an entity that is held answers with its type's namespace, which
    // its ID does not always spell, and with every graph that holds a record of it.
    #[test]
    fn a_held_entity_answers_with_its_type_and_every_graph() {
        let held = Held {
            entity_type: Some("item".into()),
            graphs: BTreeSet::from(["local".to_string(), "source/lb".to_string()]),
        };
        // A source that declares its `P` to be an item: its type decides, not its letters.
        assert_eq!(held.namespace("lb:P5"), 120);
        assert_eq!(Held::default().namespace("lb:P5"), 122);
        // A type with no namespace of its own, or that no one knows, is read from the ID.
        for unplaced in ["lb", "mediainfo"] {
            let held = Held {
                entity_type: Some(unplaced.into()),
                graphs: BTreeSet::new(),
            };
            assert_eq!(held.namespace("lb:Q5"), 120, "{unplaced}");
            assert_eq!(held.namespace("WDL5-F1"), 146, "{unplaced}");
        }
        // A lexeme's part is where its lexeme is, whatever letter the source gives lexemes.
        assert_eq!(type_namespace("form"), type_namespace("lexeme"));
        let mut h = Hidden::default();
        h.namespaces.insert(120);
        assert!(h.entity("lb:P5", &held));
        assert!(h.entity("lb:Q5", &Held::default()));
        assert!(!h.entity("lb:P5", &Held::default()));
        // A restriction on either graph hides it, where the first alone had been read.
        let mut h = Hidden::default();
        h.graphs.insert("source/lb".into());
        assert!(h.entity("lb:Q5", &held));
        assert_eq!(h.entity_kind("lb:Q5", &held), Some(ReadKind::Confidential));
        assert!(!h.entity("lb:Q5", &Held::local()));
    }

    fn acl(json: serde_json::Value) -> Acl {
        serde_json::from_value(json).expect("an ACL")
    }

    fn only(groups: &[&str]) -> Effective {
        Effective {
            groups: groups.iter().map(|g| (*g).to_string()).collect(),
            ..public()
        }
    }

    // 09 §4.4, §5.2 (0118 §3): a subject's restriction reaches its talk page by its own
    // flag, the kept confidential restriction's apart from the deletion's.
    #[test]
    fn a_deleted_confidential_page_takes_its_talk_page_by_each_flag() {
        let at = Timestamp(1);
        let deleted = |talk: bool, confidential_talk: bool| {
            acl(serde_json::json!({
                "target": "acl:page:7",
                "restrictions": {"read": {"group": "sysop"}},
                "read_kind": "moderation",
                "confidential": {"group": "board"},
                "talk": talk,
                "confidential_talk": confidential_talk,
            }))
        };
        let outsider = only(&[]);
        let sysop = only(&["sysop"]);
        let kind = |a: Option<Acl>, who: &Effective| a.and_then(|a| unmet(&a, who, at));
        // Neither took it: the talk page is under nothing of the subject's.
        assert!(as_talk(deleted(false, false)).is_none());
        // The confidential restriction took it and the deletion did not: the talk page
        // is absent outside the board, and not deleted. Both forms had left this out.
        let a = as_talk(deleted(false, true));
        assert_eq!(kind(a.clone(), &outsider), Some(ReadKind::Confidential));
        assert_eq!(kind(a.clone(), &sysop), Some(ReadKind::Confidential));
        assert_eq!(kind(a, &only(&["board"])), None);
        // The deletion took it and the confidential restriction had not: removed, and
        // not absent.
        let a = as_talk(deleted(true, false));
        assert_eq!(kind(a.clone(), &outsider), Some(ReadKind::Moderation));
        assert_eq!(kind(a, &sysop), None);
        // Both.
        let a = as_talk(deleted(true, true));
        assert_eq!(kind(a.clone(), &outsider), Some(ReadKind::Confidential));
        assert_eq!(kind(a, &only(&["board"])), Some(ReadKind::Moderation));
        // A confidential page that is not deleted: by `talk` alone.
        let plain = |talk: bool| {
            acl(serde_json::json!({
                "target": "acl:page:7",
                "restrictions": {"read": {"group": "board"}},
                "read_kind": "confidential",
                "talk": talk,
            }))
        };
        assert!(as_talk(plain(false)).is_none());
        assert_eq!(
            kind(as_talk(plain(true)), &outsider),
            Some(ReadKind::Confidential)
        );
        // An undeletion of an entity left the flags as the deletion had them, before 0023
        // A35: no `read` restriction is left to take anything, or the confidential one's
        // flag is where the deletion had kept it.
        let left = |fields: serde_json::Value| {
            let mut v = serde_json::json!({
                "target": "acl:entity:Q7",
                "restrictions": {"edit": {"group": "sysop"}},
            });
            v.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            acl(v)
        };
        assert!(as_talk(left(serde_json::json!({"talk": true}))).is_none());
        let a = as_talk(left(serde_json::json!({
            "restrictions": {"read": {"group": "board"}},
            "read_kind": "confidential",
            "confidential_talk": true,
        })));
        assert_eq!(kind(a, &sysop), Some(ReadKind::Confidential));
        // A subpage is under the confidential restriction a deletion kept, not under
        // the deletion.
        assert_eq!(
            kind(as_enclosing(deleted(true, true)), &sysop),
            Some(ReadKind::Confidential)
        );
        assert_eq!(
            kind(as_enclosing(deleted(true, true)), &only(&["board"])),
            None
        );
    }

    // 09 §6.3, §9.2: a hidden user's pages are absent, where the threads on their talk
    // page are removed by the same ACL as it stands.
    #[test]
    fn a_hidden_users_page_is_absent_and_not_removed() {
        let at = Timestamp(1);
        let hide = acl(serde_json::json!({
            "target": "acl:actor:local:7",
            "restrictions": {"read": {"group": "suppress"}},
            "read_kind": "moderation",
        }));
        let outsider = only(&["sysop"]);
        assert_eq!(unmet(&hide, &outsider, at), Some(ReadKind::Moderation));
        let page = as_users_page(&hide).expect("it restricts read");
        assert_eq!(unmet(&page, &outsider, at), Some(ReadKind::Confidential));
        assert_eq!(unmet(&page, &only(&["suppress"]), at), None);
        assert_eq!(
            scatter_actors::read_decision(&outsider, [&page], at),
            scatter_actors::ReadDecision::Absent
        );
    }

    // 09 §9.2: the index names what is removed apart from what is absent, and a
    // confidential refusal comes before a moderation one whichever is met first.
    #[test]
    fn the_index_tells_removed_from_absent() {
        let mut h = Hidden::default();
        leave_out(&mut h.pages, &mut h.removed.pages, 7, ReadKind::Moderation);
        leave_out(
            &mut h.pages,
            &mut h.removed.pages,
            8,
            ReadKind::Confidential,
        );
        leave_out(&mut h.pages, &mut h.removed.pages, 9, ReadKind::Moderation);
        leave_out(
            &mut h.pages,
            &mut h.removed.pages,
            9,
            ReadKind::Confidential,
        );
        leave_out(
            &mut h.pages,
            &mut h.removed.pages,
            10,
            ReadKind::Confidential,
        );
        leave_out(&mut h.pages, &mut h.removed.pages, 10, ReadKind::Moderation);
        for page in [7, 8, 9, 10] {
            assert!(h.page(4, page), "{page} is left out of a list");
        }
        assert_eq!(h.page_kind(4, 7), Some(ReadKind::Moderation));
        for page in [8, 9, 10] {
            assert_eq!(h.page_kind(4, page), Some(ReadKind::Confidential), "{page}");
        }
        assert_eq!(h.page_kind(4, 11), None);
        // A removed page in a hidden namespace is absent.
        leave_out(
            &mut h.namespaces,
            &mut h.removed.namespaces,
            4,
            ReadKind::Confidential,
        );
        assert_eq!(h.page_kind(4, 7), Some(ReadKind::Confidential));
        // The flags, as the sets.
        let (mut all, mut removed) = (false, false);
        leave_out_all(&mut all, &mut removed, ReadKind::Moderation);
        assert!(all && removed);
        leave_out_all(&mut all, &mut removed, ReadKind::Confidential);
        assert!(all && !removed);
        leave_out_all(&mut all, &mut removed, ReadKind::Moderation);
        assert!(all && !removed, "hidden stays hidden");
        // A principal that holds nothing is not the public one.
        assert!(public().holds(scatter_actors::acl::READ));
        assert!(!Effective::default().holds(scatter_actors::acl::READ));
    }
}
