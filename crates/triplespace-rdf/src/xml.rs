//! Assembling `Special:Export`'s MediaWiki XML from the live store (0047 §8.1; 21 §4.2;
//! 0005 A119): the selected document pages from the tenant's `pages` partition, one
//! `<revision>` per record, and the selected local entities as `wikibase-item` and
//! `wikibase-property` pages, one `<revision>` per `view.entity_revision` row with the
//! canonical JSON of the local-graph state after it. History is the newest records up
//! to the caps (`export.max_history` per page, `export.max_entity_history` per entity),
//! or the current revision alone. The parts the reader may not read are decided by
//! [`crate::bundle::Reader`] exactly as the `records` format decides them (21 §4.4): a
//! withheld or erased text, comment or attestation is written as MediaWiki writes
//! revision-deleted content, and a record withheld whole is left out, a target with
//! none left being listed as missing. The XML is written through RevisionChest's `mwdump` (0112 §2).
//!
//! Two phases, so that a refusal (`413` for a selection over `export.sync_revisions`)
//! comes before any byte of the body: [`plan`] reads the metadata of the revisions the
//! caps keep, the database cutting each target's history and stopping one row past the
//! limit, and decides what is withheld; [`crate::portable::write_chunks`] then reads each
//! revision's content and hands the document on chunk by chunk, waiting for each to be taken,
//! in the form a stock MediaWiki can import.
//!
//! **Not yet:** mirrored pages from `pages/{repo}` (13 §2.6), since no such partition is
//! projected yet; `templates`, which waits for `view.transclusion` (0047 A33) and is
//! answered with a notice; files as `<upload>` elements (out of scope).

use std::collections::{BTreeMap, BTreeSet};

use mwdump::{Namespace, PageHeader, Revision, SiteInfo};
use scatter_integrity::bundle::Withhold;
use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log_postgres::{PgClient, ids, log};
use scatter_titles::{FirstLetterOnly, Namespaces, Title};
use scatter_wikibase_model::EntityId;
use tokio_postgres::GenericClient;
use triplespace_projections::common::Partitions;
use triplespace_projections::common::target_kind;
use triplespace_projections::pages::TenantNames;
use triplespace_projections::read::iso8601;
use triplespace_projections::revision_state;

use crate::bundle::{Offsets, PartitionRef, Reader, Shown, Sources, published, redact};
pub use crate::records::BuildError;
use scatter_wikibase_ids::TriplespaceId as _;

/// MediaWiki's `$wgExportPagelistLimit`: how many pages `addns` or `addcat` may add.
pub const PAGELIST_LIMIT: i64 = 5000;

/// What to export.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    /// Page IDs, each with its title as asked.
    pub pages: Vec<(u64, String)>,
    /// Local entity IDs, each as asked.
    pub entities: Vec<(String, String)>,
    /// Talk pages, each with its title and the threads attached to it, for an export that
    /// writes them as wikitext ([`crate::portable`]).
    pub talk: Vec<(u64, String, Vec<u64>)>,
    /// Every revision, up to the caps, rather than the current one.
    pub history: bool,
    /// Revisions per page, at most (`export.max_history`).
    pub max_page_history: usize,
    /// Revisions per entity, at most (`export.max_entity_history`).
    pub max_entity_history: usize,
    /// `templates`: accepted, and answered with a notice until `view.transclusion`
    /// exists (0047 A33).
    pub templates: bool,
    /// What another document already holds ([`Plan::written`]): a revision of a page or
    /// an entity that it wrote as this reader would have it is not written again, and a
    /// page left with none is not written, nor counted as missing. A revision it left out,
    /// or wrote with less than this reader may read, is written (08 §6.9).
    pub beside: BTreeMap<(u64, u64), Option<Withhold>>,
}

/// The `<siteinfo>` of a tenant's export: its names for the namespaces, and what the
/// caller knows of the site.
#[must_use]
pub fn site_info(
    names: &TenantNames,
    lang: &str,
    sitename: &str,
    dbname: &str,
    base: &str,
    generator: &str,
) -> SiteInfo {
    let mut namespaces: Vec<Namespace> = names
        .source()
        .namespaces
        .iter()
        .map(|n| {
            let case = if n.case_sensitive {
                "case-sensitive"
            } else {
                "first-letter"
            };
            namespace(i64::from(n.id), case, &n.name)
        })
        .collect();
    namespaces.sort_by_key(|n| n.key);
    namespaces.dedup_by_key(|n| n.key);
    // Every field set, so the writer writes each one as MediaWiki does.
    let mut site = SiteInfo::default();
    site.lang = Some(lang.to_string());
    site.sitename = Some(sitename.to_string());
    site.dbname = Some(dbname.to_string());
    site.base = Some(base.to_string());
    site.generator = Some(generator.to_string());
    site.case = Some("first-letter".into());
    site.namespaces = namespaces;
    site
}

/// A namespace of the `<siteinfo>`, its case always written.
fn namespace(key: i64, case: &str, name: &str) -> Namespace {
    let mut n = Namespace::default();
    n.key = key;
    n.case = Some(case.to_string());
    n.name = name.to_string();
    n
}

/// A page's header: its ID, namespace, title and redirect.
pub(crate) fn page_header(id: u64, ns: i64, title: String, redirect: Option<String>) -> PageHeader {
    let mut h = PageHeader::default();
    h.id = id;
    h.ns = ns;
    h.title = title;
    h.redirect = redirect;
    h
}

/// A title with its namespace's local name, `Project:Scope`.
pub(crate) fn prefixed(site: &SiteInfo, ns: i64, title: &str) -> String {
    match site.namespaces.iter().find(|n| n.key == ns) {
        Some(n) if !n.name.is_empty() => format!("{}:{title}", n.name),
        _ if ns == 0 => title.to_string(),
        _ => format!("{ns}:{title}"),
    }
}

/// Who made a revision, as the dump names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Contributor {
    /// A registered account, by user ID and name; an `imported>Name` has ID 0, as the
    /// source wrote it.
    User(u64, String),
    /// An anonymous edit.
    Ip(String),
    /// No attestation to show.
    Hidden,
}

/// One revision to write.
#[derive(Debug, Clone)]
pub(crate) struct RevisionPlan {
    pub(crate) partition: u64,
    pub(crate) offset: u64,
    pub(crate) revid: u64,
    pub(crate) parent: u64,
    pub(crate) time: u64,
    pub(crate) contributor: Contributor,
    pub(crate) comment: Option<String>,
    pub(crate) minor: bool,
    /// For a page's move, the record that holds the text it kept (0006 A78).
    pub(crate) text_offset: Option<u64>,
    /// What this reader is not shown of it; for a move, the text it kept as well, where
    /// the reader is not shown that of the record that holds it.
    pub(crate) withhold: Option<Withhold>,
}

/// What a page is: a document page, a local entity, or a talk page made of threads.
#[derive(Debug, Clone)]
pub(crate) enum Kind {
    Page,
    Entity(EntityId),
    /// A talk page, whose revisions are its threads' (0019 §2). Only [`crate::portable`] plans one.
    Talk,
}

/// One page to write, with its revisions oldest first.
#[derive(Debug, Clone)]
pub(crate) struct PagePlan {
    pub(crate) head: PageHeader,
    pub(crate) kind: Kind,
    pub(crate) model: String,
    pub(crate) revisions: Vec<RevisionPlan>,
    /// Another document holds the page ([`Selection::beside`]): these are the revisions
    /// it lacks, and what an export adds to a page it writes whole is not added again.
    pub(crate) partial: bool,
}

/// An export planned: what [`crate::portable::write_chunks`] writes.
#[derive(Debug, Clone)]
pub struct Plan {
    pub(crate) site: SiteInfo,
    pub(crate) pages: Vec<PagePlan>,
    /// The titles asked for that the export does not hold: absent, deleted, or nothing
    /// of them readable.
    pub missing: Vec<String>,
    /// What the export says about itself: `templates` added nothing, and the like.
    pub notices: Vec<String>,
}

impl Plan {
    /// The records the export writes, each with what it withholds of it: what a second
    /// document for a reader who may read more takes as [`Selection::beside`].
    #[must_use]
    pub fn written(&self) -> BTreeMap<(u64, u64), Option<Withhold>> {
        self.pages
            .iter()
            .flat_map(|p| &p.revisions)
            .map(|r| ((r.partition, r.offset), r.withhold.clone()))
            .collect()
    }

    /// The records the export is written from: each revision's, and for a move the one that
    /// holds the text it kept. A talk page's text is made of posts of any of its threads, so
    /// it may be written from any record of its partition.
    #[must_use]
    pub fn sources(&self) -> Sources {
        let mut out = Sources::new();
        for page in &self.pages {
            for r in &page.revisions {
                let read = out.entry(r.partition).or_insert_with(|| Some(Vec::new()));
                if matches!(page.kind, Kind::Talk) {
                    *read = None;
                } else if let Some(offsets) = read {
                    offsets.extend(std::iter::once(r.offset).chain(r.text_offset));
                }
            }
        }
        out
    }

    /// The revisions the export holds.
    #[must_use]
    pub fn revisions(&self) -> usize {
        self.pages.iter().map(|p| p.revisions.len()).sum()
    }

    /// The pages the export holds.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.pages.len()
    }
}

pub(crate) fn db(e: impl std::fmt::Display) -> BuildError {
    BuildError::Database(e.to_string())
}

/// The namespace that holds an entity's page, the page's content model, by the entity's type
/// (namespaces.toml; 0041 §3), and its title there: a keyed entity's key, and any other's
/// ID, a source's with its name (`Item:mhc:Q1`; 05 §6.2).
pub(crate) fn entity_page<'i>(id: &'i EntityId, entity_type: &str) -> (i64, &'static str, &'i str) {
    let keyed = match id.keyed_parts() {
        Some(("domain", key)) => Some((210, "triplespace-domain", key)),
        Some(("keyword", key)) => Some((212, "triplespace-keyword", key)),
        Some(("notation", key)) => Some((216, "triplespace-notation", key)),
        Some(("remote", key)) => Some((314, "triplespace-remote", key)),
        _ => None,
    };
    keyed.unwrap_or_else(|| match entity_type {
        "property" => (122, "wikibase-property", id.as_str()),
        "lexeme" => (146, "wikibase-lexeme", id.as_str()),
        _ => (120, "wikibase-item", id.as_str()),
    })
}

/// The `format` of a content model, from the registry.
pub(crate) fn format_of(model: &str) -> String {
    scatter_pages::ContentModels::embedded()
        .get(model)
        .and_then(|m| m.format.clone())
        .unwrap_or_else(|| "application/json".into())
}

/// The contributor of an activity row, from its actor.
fn contributor(
    key: Option<&str>,
    name: Option<&str>,
    kind: Option<&str>,
    raw: Option<&str>,
    issuer: Option<&str>,
    subject: Option<&str>,
) -> Contributor {
    let Some(key) = key else {
        return Contributor::Hidden;
    };
    match kind {
        // An address that was erased is none: the actor is written by its key, as a user
        // with no account (07 §1.4; 0126 A61).
        Some("anonymous") => match raw.or(name) {
            Some(address) => Contributor::Ip(address.to_string()),
            None => Contributor::User(0, key.to_string()),
        },
        Some("imported") => Contributor::User(0, raw.or(name).unwrap_or(key).to_string()),
        _ => {
            let id = subject
                .filter(|_| issuer != Some(scatter_actors::issuer::ACTOR))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            Contributor::User(id, name.unwrap_or(key).to_string())
        }
    }
}

/// MediaWiki's comment field: the automatic summary, then the user's comment (0001 §6).
fn comment_text(
    op: Option<&str>,
    args: Option<&str>,
    log_type: Option<&str>,
    log_action: Option<&str>,
    comment: Option<&str>,
) -> Option<String> {
    let mut s = String::new();
    if let Some(op) = op {
        s.push_str("/* ");
        s.push_str(op);
        if let Some(args) = args {
            s.push(':');
            s.push_str(args);
        }
        s.push_str(" */");
    } else if let (Some(t), Some(a)) = (log_type, log_action) {
        s.push_str("/* ");
        s.push_str(t);
        s.push('/');
        s.push_str(a);
        s.push_str(" */");
    }
    if let Some(c) = comment {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(c);
    }
    (!s.is_empty()).then_some(s)
}

/// How many rows a query may return for `limit`: one more, which says the limit is passed.
pub(crate) fn one_past(limit: usize) -> i64 {
    i64::try_from(limit).map_or(i64::MAX, |l| l.saturating_add(1))
}

/// A history cap as the database takes it: at least one.
pub(crate) fn cap_of(cap: usize) -> i64 {
    i64::try_from(cap.max(1)).unwrap_or(i64::MAX)
}

/// The revision rows of the selected targets in the published partitions, oldest first
/// per target, with their contributors: of each target the newest `page_cap` or
/// `entity_cap` only, each with its parent (the revision before it, kept or not), and
/// of all of them no more than one past `limit`. The cut is the database's, so a long
/// history is never read whole; the count of what the caps keep comes with the rows.
#[allow(clippy::too_many_arguments)]
async fn revision_rows<C: Partitions + GenericClient>(
    client: &C,
    tenant: &str,
    partitions: &[i64],
    page_ids: &[String],
    entity_ids: &[String],
    page_cap: usize,
    entity_cap: usize,
    limit: usize,
) -> Result<BTreeMap<(i16, String), Vec<RevisionPlan>>, BuildError> {
    let rows = PgClient::query(
        client,
        "WITH ranked AS (
           SELECT a.partition, a.\"offset\", a.target_kind, a.target_id,
                  row_number() OVER (PARTITION BY a.target_kind, a.target_id
                                     ORDER BY a.partition DESC, a.\"offset\" DESC) AS newest,
                  lag(a.revid) OVER (PARTITION BY a.target_kind, a.target_id
                                     ORDER BY a.partition, a.\"offset\") AS parent
           FROM view.activity a
           WHERE a.tenant = $1 AND a.partition = ANY($2)
             AND a.kind IN ('edit', 'erased') AND a.revid IS NOT NULL
             AND ((a.target_kind = $3 AND a.target_id = ANY($4))
               OR (a.target_kind = $5 AND a.target_id = ANY($6)))
         ), kept AS (
           SELECT r.partition, r.\"offset\", r.parent, count(*) OVER () AS total
           FROM ranked r
           WHERE r.newest <= CASE WHEN r.target_kind = $3 THEN $7::bigint ELSE $8::bigint END
           ORDER BY r.partition, r.\"offset\" LIMIT $9
         )
         SELECT a.partition, a.\"offset\", a.target_kind, a.target_id, a.revid,
                (EXTRACT(EPOCH FROM a.time) * 1000000)::bigint,
                a.actor_key, ac.name, ac.kind, ac.raw, ac.issuer, ac.subject,
                a.summary_op, a.summary_args, a.log_type, a.log_action, a.comment,
                coalesce(a.minor, false), coalesce(k.parent, 0), k.total,
                (SELECT e.text_offset FROM view.entity_revision e
                 WHERE e.partition = a.partition AND e.\"offset\" = a.\"offset\")
         FROM kept k
         JOIN view.activity a
           ON a.tenant = $1 AND a.partition = k.partition AND a.\"offset\" = k.\"offset\"
         LEFT JOIN LATERAL (
           SELECT x.name, x.kind, x.raw, x.issuer, x.subject FROM view.actor x
           WHERE x.actor_key = a.actor_key AND x.tenant IN (a.tenant, '')
           ORDER BY (x.tenant = a.tenant) DESC LIMIT 1) ac ON true
         ORDER BY a.partition, a.\"offset\"",
        &[
            &tenant,
            &partitions,
            &target_kind::PAGE,
            &page_ids,
            &target_kind::ENTITY,
            &entity_ids,
            &cap_of(page_cap),
            &cap_of(entity_cap),
            &one_past(limit),
        ],
    )
    .await
    .map_err(db)?;
    let total = rows.first().map_or(0, |r| {
        usize::try_from(r.get::<_, i64>(19)).unwrap_or(usize::MAX)
    });
    if total > limit {
        return Err(BuildError::TooLarge {
            records: total,
            limit,
        });
    }
    let mut by_target: BTreeMap<(i16, String), Vec<RevisionPlan>> = BTreeMap::new();
    for r in &rows {
        let get = |i: usize| r.get::<_, Option<String>>(i);
        let plan = RevisionPlan {
            partition: ids::partition_from_db(r.get(0)),
            offset: u64::try_from(r.get::<_, i64>(1)).unwrap_or_default(),
            revid: u64::try_from(r.get::<_, i64>(4)).unwrap_or_default(),
            parent: u64::try_from(r.get::<_, i64>(18)).unwrap_or_default(),
            time: u64::try_from(r.get::<_, i64>(5)).unwrap_or_default(),
            contributor: contributor(
                get(6).as_deref(),
                get(7).as_deref(),
                get(8).as_deref(),
                get(9).as_deref(),
                get(10).as_deref(),
                get(11).as_deref(),
            ),
            comment: comment_text(
                get(12).as_deref(),
                get(13).as_deref(),
                get(14).as_deref(),
                get(15).as_deref(),
                get(16).as_deref(),
            ),
            minor: r.get(17),
            text_offset: r
                .get::<_, Option<i64>>(20)
                .and_then(|o| u64::try_from(o).ok()),
            withhold: None,
        };
        by_target
            .entry((r.get(2), r.get(3)))
            .or_default()
            .push(plan);
    }
    Ok(by_target)
}

/// Whether a reader is not shown the text of a page record of which this is withheld.
fn withholds_text(withhold: Option<&Withhold>) -> bool {
    match withhold {
        None => false,
        Some(Withhold::Parts(parts)) => parts.contains(&scatter_pages::TEXT_PART),
        Some(Withhold::AllParts | Withhold::Record) => true,
    }
}

/// What a reader is not shown of a move: what is withheld of its own record, and the text
/// it kept where the record that holds it withholds it (0006 A78). A move has no text part
/// of its own, and an index past a record's parts is ignored when it is redacted.
fn with_kept_text(own: Option<Withhold>, holder: Option<&Withhold>) -> Option<Withhold> {
    if !withholds_text(holder) || withholds_text(own.as_ref()) {
        return own;
    }
    let mut parts = match own {
        Some(Withhold::Parts(parts)) => parts,
        _ => Vec::new(),
    };
    parts.push(scatter_pages::TEXT_PART);
    Some(Withhold::Parts(parts))
}

/// Gives each talk page the revisions of its threads, in the order they were made, each
/// one's parent the one before it: a talk page's history is composite (16 §6.1).
fn gather_talk(by_target: &mut BTreeMap<(i16, String), Vec<RevisionPlan>>, selection: &Selection) {
    let most = if selection.history {
        selection.max_page_history.max(1)
    } else {
        1
    };
    for (page, _, threads) in &selection.talk {
        let mut all: Vec<RevisionPlan> = threads
            .iter()
            .filter_map(|t| by_target.get(&(target_kind::PAGE, t.to_string())))
            .flatten()
            .cloned()
            .collect();
        all.sort_by_key(|r| (r.partition, r.offset));
        let mut parent = 0;
        for r in &mut all {
            r.parent = parent;
            parent = r.revid;
        }
        // Each thread was held to the limit by itself; the page is one page.
        all.drain(..all.len().saturating_sub(most));
        if !all.is_empty() {
            by_target.insert((target_kind::PAGE, page.to_string()), all);
        }
    }
}

/// Plans the export of `selection` on `tenant` for `reader`, refusing more than `limit`
/// revisions.
///
/// # Errors
///
/// A selection over `limit`, or a database failure.
#[allow(clippy::too_many_lines)]
pub async fn plan<C: Partitions + GenericClient>(
    client: &C,
    tenant: &str,
    reader: &Reader,
    selection: &Selection,
    site: SiteInfo,
    limit: usize,
) -> Result<Plan, BuildError> {
    let mut rows = Vec::new();
    for name in ["pages", "local"] {
        if let Some(r) = published(client, tenant, reader, PartitionRef::Name(name))
            .await
            .map_err(db)?
        {
            rows.push(r);
        }
    }
    let partition_ids: Vec<i64> = rows
        .iter()
        .map(|r| ids::partition_to_db(r.partition))
        .collect();
    let page_ids: Vec<String> = selection
        .pages
        .iter()
        .map(|(id, _)| *id)
        .chain(
            selection
                .talk
                .iter()
                .flat_map(|(_, _, t)| t.iter().copied()),
        )
        .map(|id| id.to_string())
        .collect();
    let entity_ids: Vec<String> = selection
        .entities
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    // Each target's revisions, oldest first, cut to the newest its cap allows, and the
    // selection refused over `limit`: both by the database, before the rows are read.
    let (page_cap, entity_cap) = if selection.history {
        (selection.max_page_history, selection.max_entity_history)
    } else {
        (1, 1)
    };
    let mut by_target = revision_rows(
        client,
        tenant,
        &partition_ids,
        &page_ids,
        &entity_ids,
        page_cap,
        entity_cap,
        limit,
    )
    .await?;
    let offsets: Vec<u64> = by_target
        .values()
        .flatten()
        .flat_map(|r| std::iter::once(r.offset).chain(r.text_offset))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let withhold = reader
        .decide(client, tenant, &partition_ids, Offsets::At(&offsets))
        .await
        .map_err(db)?;
    for revisions in by_target.values_mut() {
        for r in revisions.iter_mut() {
            r.withhold = withhold.get(&(r.partition, r.offset)).cloned();
            if let Some(holder) = r.text_offset {
                r.withhold =
                    with_kept_text(r.withhold.take(), withhold.get(&(r.partition, holder)));
            }
        }
        // A record withheld whole is not written at all.
        revisions.retain(|r| !matches!(r.withhold, Some(Withhold::Record)));
    }
    by_target.retain(|_, revisions| !revisions.is_empty());
    // What another document holds as this reader would have it is not written again
    // (08 §6.9). A talk page's threads are left whole: its text is made of them all.
    let mut partial = BTreeSet::new();
    if !selection.beside.is_empty() {
        let threads: BTreeSet<String> = selection
            .talk
            .iter()
            .flat_map(|(_, _, t)| t.iter().map(ToString::to_string))
            .collect();
        for (key, revisions) in &mut by_target {
            if key.0 == target_kind::PAGE && threads.contains(&key.1) {
                continue;
            }
            let all = revisions.len();
            revisions
                .retain(|r| selection.beside.get(&(r.partition, r.offset)) != Some(&r.withhold));
            if revisions.len() < all {
                partial.insert(key.clone());
            }
        }
        by_target.retain(|_, revisions| !revisions.is_empty());
    }
    gather_talk(&mut by_target, selection);

    // The pages' rows: title, namespace, model, redirect.
    let page_ids_db: Vec<i64> = selection
        .pages
        .iter()
        .map(|(id, _)| *id)
        .chain(selection.talk.iter().map(|(id, _, _)| *id))
        .filter_map(|id| i64::try_from(id).ok())
        .collect();
    let talk_ids: BTreeSet<u64> = selection.talk.iter().map(|(id, _, _)| *id).collect();
    let page_rows = PgClient::query(
        client,
        concat!(
            "SELECT p.page_id, p.ns, p.title, p.content_model, r.target_ns, r.target_title
         FROM view.page p
         LEFT JOIN view.redirect r ON r.tenant = p.tenant AND r.page_id = p.page_id AND p.is_redirect
         WHERE p.tenant = $1 AND p.page_id = ANY($2) AND NOT p.deleted AND ",
            triplespace_projections::home_stands!("p")
        ),
        &[&tenant, &page_ids_db],
    )
    .await
    .map_err(db)?;
    let mut heads: BTreeMap<(i16, String), PagePlan> = BTreeMap::new();
    for r in &page_rows {
        let page_id = u64::try_from(r.get::<_, i64>(0)).unwrap_or_default();
        let ns = i64::from(r.get::<_, i32>(1));
        let model: String = r.get(3);
        let redirect = match (r.get::<_, Option<i32>>(4), r.get::<_, Option<String>>(5)) {
            (Some(tns), Some(title)) => Some(prefixed(&site, i64::from(tns), &title)),
            _ => None,
        };
        heads.insert(
            (target_kind::PAGE, page_id.to_string()),
            PagePlan {
                head: page_header(page_id, ns, prefixed(&site, ns, r.get(2)), redirect),
                kind: if talk_ids.contains(&page_id) {
                    Kind::Talk
                } else {
                    Kind::Page
                },
                model,
                revisions: Vec::new(),
                partial: false,
            },
        );
    }
    let entity_rows = PgClient::query(
        client,
        "SELECT id, type, page_id FROM view.entity
         WHERE tenant = $1 AND id = ANY($2) AND NOT deleted",
        &[&tenant, &entity_ids],
    )
    .await
    .map_err(db)?;
    for r in &entity_rows {
        let text: String = r.get(0);
        let Ok(id) = EntityId::parse(&text) else {
            continue;
        };
        let (ns, model, title) = entity_page(&id, r.get(1));
        heads.insert(
            (target_kind::ENTITY, text.clone()),
            PagePlan {
                head: page_header(
                    u64::try_from(r.get::<_, i64>(2)).unwrap_or_default(),
                    ns,
                    prefixed(&site, ns, title),
                    None,
                ),
                model: model.to_string(),
                kind: Kind::Entity(id),
                revisions: Vec::new(),
                partial: false,
            },
        );
    }

    let mut missing = Vec::new();
    let mut pages = Vec::new();
    let asked = selection
        .pages
        .iter()
        .map(|(id, t)| ((target_kind::PAGE, id.to_string()), t.clone()))
        .chain(
            selection
                .entities
                .iter()
                .map(|(id, t)| ((target_kind::ENTITY, id.clone()), t.clone())),
        )
        .chain(
            selection
                .talk
                .iter()
                .map(|(id, t, _)| ((target_kind::PAGE, id.to_string()), t.clone())),
        );
    let mut seen = BTreeSet::new();
    for (key, title) in asked {
        if !seen.insert(key.clone()) {
            continue;
        }
        match (heads.remove(&key), by_target.remove(&key)) {
            (Some(mut page), Some(revisions)) => {
                page.revisions = revisions;
                page.partial = partial.contains(&key);
                pages.push(page);
            }
            // The other document holds all of it that this reader may read.
            _ if partial.contains(&key) => {}
            _ => missing.push(title),
        }
    }
    let mut notices = Vec::new();
    if selection.templates {
        notices.push(
            "templates: no templates were added; the transclusion index (view.transclusion) is not built yet"
                .to_string(),
        );
    }
    Ok(Plan {
        site,
        pages,
        missing,
        notices,
    })
}

/// The content of a revision after redaction: the text, or `None` where it is hidden or
/// not held. A move's is that of the record it names (0006 A78).
pub(crate) async fn content<C: PgClient>(
    client: &C,
    page: &PagePlan,
    r: &RevisionPlan,
) -> Result<Option<String>, BuildError> {
    if withholds_text(r.withhold.as_ref()) {
        return Ok(None);
    }
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                triplespace_projections::stored_state!("r"),
                ", r.tenant FROM view.entity_revision r
                  WHERE r.partition = $1 AND r.\"offset\" = $2"
            ),
            &[
                &ids::partition_to_db(r.partition),
                &i64::try_from(r.offset).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(db)?;
    let Some((bytes, tenant)) = row.and_then(|row| {
        let bytes: Option<Vec<u8>> = row.get(0);
        bytes.map(|b| (b, row.get::<_, String>(1)))
    }) else {
        return Ok(None);
    };
    Ok(Some(match &page.kind {
        Kind::Page | Kind::Talk => String::from_utf8_lossy(&bytes).into_owned(),
        Kind::Entity(id) => {
            let state = revision_state::decode(&bytes).map_err(db)?;
            let state = revision_state::typed(client, &tenant, state)
                .await
                .map_err(db)?;
            match (&state.entity, &state.redirect_to) {
                (Some(entity), _) => entity.to_canonical_json(),
                (None, Some(to)) => format!(
                    "{{\"entity\":\"{}\",\"redirect\":\"{}\"}}",
                    id.as_str(),
                    to.as_str()
                ),
                (None, None) => String::new(),
            }
        }
    }))
}

/// Which parts of a revision the reader may not read.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HiddenParts {
    pub(crate) text: bool,
    comment: bool,
    user: bool,
}

/// Reads a revision's record as the reader may see it: which parts are hidden, with
/// `model` set to the content model a document page has from this revision on (0047 A37).
/// `None` where only the record's leaf may be shown.
pub(crate) async fn read_parts<C: PgClient>(
    client: &C,
    page: &PagePlan,
    r: &RevisionPlan,
    model: &mut String,
) -> Result<Option<HiddenParts>, BuildError> {
    let slot = log::read(client, r.partition, r.offset).await.map_err(db)?;
    let record = match redact(slot, r.withhold.as_ref()).map_err(db)? {
        Shown::Leaf(_) => return Ok(None),
        Shown::Record { record, .. } => record,
    };
    if matches!(page.kind, Kind::Page)
        && let Ok(Some(v)) = record.body().content().value()
        && let Ok(j) = v.to_json()
        && let Ok(op) = scatter_pages::PageOp::from_json(j)
    {
        match op {
            scatter_pages::PageOp::Create { model: m, .. }
            | scatter_pages::PageOp::Edit { model: Some(m), .. } => *model = m,
            _ => {}
        }
    }
    let parts = record.body().parts();
    let erased = |i: usize| parts.get(i).is_none_or(scatter_log::body::Part::is_erased);
    Ok(Some(HiddenParts {
        text: erased(CONTENT),
        comment: erased(COMMENT),
        user: erased(ATTESTATION),
    }))
}

/// A revision as the document writes it. `text` is `None` where it is hidden.
pub(crate) fn revision_of(
    r: &RevisionPlan,
    hidden: HiddenParts,
    text: Option<String>,
    model: &str,
) -> Revision {
    let mut rev = Revision::default();
    rev.id = r.revid;
    rev.parent_id = (r.parent != 0).then_some(r.parent);
    rev.timestamp = iso8601(r.time);
    match &r.contributor {
        Contributor::User(id, name) => {
            rev.user_id = Some(*id);
            rev.user_name = Some(name.clone());
        }
        Contributor::Ip(ip) => rev.ip = Some(ip.clone()),
        Contributor::Hidden => {}
    }
    rev.user_hidden = hidden.user || r.contributor == Contributor::Hidden;
    rev.comment_hidden = hidden.comment;
    rev.text_hidden = text.is_none();
    rev.minor = r.minor;
    rev.comment = if hidden.comment {
        None
    } else {
        r.comment.clone()
    };
    rev.origin = Some(r.revid);
    rev.model = Some(model.to_string());
    rev.format = Some(format_of(model));
    rev.text = text.unwrap_or_default();
    rev
}

/// The size [`crate::portable::write_chunks`] gathers before it writes on: a chunk of a
/// streamed export.
pub const CHUNK: usize = 64 * 1024;

/// The pages of a namespace, up to [`PAGELIST_LIMIT`]: what `addns` adds (21 §4.2).
///
/// # Errors
///
/// A database failure.
pub async fn pages_in_namespace<C: GenericClient>(
    client: &C,
    tenant: &str,
    ns: i32,
) -> Result<Vec<(u64, i32, String)>, BuildError> {
    let rows = client
        .query(
            concat!(
                "SELECT page_id, ns, title FROM view.page
             WHERE tenant = $1 AND ns = $2 AND NOT deleted
               AND (latest_offset IS NOT NULL OR content_model = 'triplespace-talk')
               AND ",
                triplespace_projections::home_stands!("view.page"),
                " ORDER BY title LIMIT $3"
            ),
            &[&tenant, &ns, &PAGELIST_LIMIT],
        )
        .await
        .map_err(db)?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                u64::try_from(r.get::<_, i64>(0)).unwrap_or_default(),
                r.get(1),
                r.get(2),
            )
        })
        .collect())
}

/// The pages in a category, up to [`PAGELIST_LIMIT`]: what `addcat` adds. The category
/// is a title of the Category namespace ([`category_title`]), whose text is the name the
/// category rows are kept under.
///
/// # Errors
///
/// A database failure.
pub async fn pages_in_category<C: GenericClient>(
    client: &C,
    tenant: &str,
    category: &Title,
) -> Result<Vec<(u64, i32, String)>, BuildError> {
    let name = category.text();
    let rows = client
        .query(
            concat!(
                "SELECT p.page_id, p.ns, p.title FROM view.page_category c
             JOIN view.page p ON p.tenant = c.tenant AND p.page_id = c.page_id
             WHERE c.tenant = $1 AND c.category = $2 AND NOT p.deleted AND p.latest_offset IS NOT NULL
               AND ",
                triplespace_projections::home_stands!("p"),
                " ORDER BY c.sortkey, p.page_id LIMIT $3"
            ),
            &[&tenant, &name, &PAGELIST_LIMIT],
        )
        .await
        .map_err(db)?;
    let mut seen = BTreeSet::new();
    Ok(rows
        .iter()
        .map(|r| {
            (
                u64::try_from(r.get::<_, i64>(0)).unwrap_or_default(),
                r.get::<_, i32>(1),
                r.get::<_, String>(2),
            )
        })
        .filter(|(id, _, _)| seen.insert(*id))
        .collect())
}

/// A member of a category as `list=categorymembers` lists it: its page, and the sort key
/// it is listed under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The page ID.
    pub page_id: u64,
    /// The namespace.
    pub ns: i32,
    /// The title within the namespace.
    pub title: String,
    /// The sort key the page is listed under: its least, where it holds two.
    pub sortkey: String,
}

/// Up to `limit` members of a category by sort key and then page ID, each page once,
/// starting after `after` (a member's sort key and page ID) where one is given: one page
/// of `list=categorymembers` (0038 §13, A19). `category` is as [`category_title`] gives it.
///
/// # Errors
///
/// A database failure.
pub async fn category_members_after<C: GenericClient>(
    client: &C,
    tenant: &str,
    category: &Title,
    after: Option<(&str, u64)>,
    limit: i64,
) -> Result<Vec<Member>, BuildError> {
    let category = category.text();
    let (key, id) = match after {
        Some((key, id)) => (Some(key), i64::try_from(id).unwrap_or(i64::MAX)),
        None => (None, 0),
    };
    let rows = client
        .query(
            concat!(
                "SELECT p.page_id, p.ns, p.title, min(c.sortkey) AS sortkey FROM view.page_category c
             JOIN view.page p ON p.tenant = c.tenant AND p.page_id = c.page_id
             WHERE c.tenant = $1 AND c.category = $2 AND NOT p.deleted AND p.latest_offset IS NOT NULL
               AND ",
                triplespace_projections::home_stands!("p"),
                "
             GROUP BY p.page_id, p.ns, p.title
             HAVING $3::text IS NULL OR (min(c.sortkey), p.page_id) > ($3::text, $4::bigint)
             ORDER BY min(c.sortkey), p.page_id LIMIT $5"
            ),
            &[&tenant, &category, &key, &id, &limit],
        )
        .await
        .map_err(db)?;
    Ok(rows
        .iter()
        .map(|r| Member {
            page_id: u64::try_from(r.get::<_, i64>(0)).unwrap_or_default(),
            ns: r.get(1),
            title: r.get(2),
            sortkey: r.get(3),
        })
        .collect())
}

/// The category a name as written names, with its `Category:` prefix or without: a title
/// of the Category namespace in its normal form (0129 §2, A9), whose text is the name the
/// category rows are kept under. The prefix is the registry's name for the namespace; a
/// name with another prefix, or none, is the whole name. `None` where it is no title.
#[must_use]
pub fn category_title(category: &str) -> Option<Title> {
    let table = Namespaces::embedded();
    let name = match category.split_once(':') {
        Some((prefix, rest))
            if table
                .by_any_name(prefix)
                .is_some_and(|n| n.id == NS_CATEGORY) =>
        {
            rest
        }
        _ => category,
    };
    Title::in_namespace(NS_CATEGORY, name, table, &FirstLetterOnly)
}

/// The Category namespace.
const NS_CATEGORY: i32 = 14;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_are_named_as_the_rows_keep_them() {
        // 0129 §2
        let name = |s: &str| category_title(s).map(|t| t.text().to_string());
        assert_eq!(name("Category:foo_bar").as_deref(), Some("Foo bar"));
        assert_eq!(name(" foo ").as_deref(), Some("Foo"));
        assert_eq!(name("category: Wiki ").as_deref(), Some("Wiki"));
        assert_eq!(name("foo  bar").as_deref(), Some("Foo bar"));
        assert_eq!(name("Help:foo").as_deref(), Some("Help:foo"));
        assert_eq!(name(""), None);
        assert_eq!(name("Category:"), None);
        assert_eq!(name("Category:a#b"), None);
        assert_eq!(category_title("x").map(|t| t.namespace()), Some(14));
    }

    #[test]
    fn contributors_as_the_dump_names_them() {
        assert_eq!(
            contributor(
                Some("local:7"),
                Some("Alice"),
                Some("registered"),
                None,
                Some("local"),
                Some("7")
            ),
            Contributor::User(7, "Alice".into())
        );
        assert_eq!(
            contributor(
                Some("anon:1"),
                None,
                Some("anonymous"),
                Some("127.0.0.1"),
                Some("anon"),
                Some("1")
            ),
            Contributor::Ip("127.0.0.1".into())
        );
        assert_eq!(
            contributor(
                Some("imp:2"),
                None,
                Some("imported"),
                Some("imported>Harej"),
                Some("imp"),
                Some("2")
            ),
            Contributor::User(0, "imported>Harej".into())
        );
        assert_eq!(
            contributor(None, None, None, None, None, None),
            Contributor::Hidden
        );
    }

    #[test]
    fn comments_compose_as_wikibase_does() {
        assert_eq!(
            comment_text(
                Some("wbsetlabel-add"),
                Some("1|en"),
                None,
                None,
                Some("Six")
            )
            .as_deref(),
            Some("/* wbsetlabel-add:1|en */ Six")
        );
        assert_eq!(comment_text(None, None, None, None, None), None);
        assert_eq!(
            comment_text(None, None, Some("move"), Some("move"), None).as_deref(),
            Some("/* move/move */")
        );
    }

    #[test]
    fn titles_take_the_sites_names() {
        let mut site = SiteInfo::default();
        site.namespaces = vec![
            namespace(0, "first-letter", ""),
            namespace(4, "first-letter", "Librarybase"),
        ];
        assert_eq!(prefixed(&site, 0, "Home"), "Home");
        assert_eq!(prefixed(&site, 4, "Home"), "Librarybase:Home");
        assert_eq!(
            prefixed(&site, 120, "Q1"),
            "120:Q1",
            "a namespace the site does not name"
        );
    }
}
