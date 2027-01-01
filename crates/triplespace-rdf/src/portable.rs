//! A tenant's contents as a MediaWiki dump that a stock MediaWiki imports whole (0130): the
//! way out, should Triplespace fail; and `Special:Export`'s document, of the pages asked for
//! (0047 A45). It is the XML [`crate::xml`] plans, with what only Triplespace has written as what
//! MediaWiki or Wikibase has in its place:
//!
//! - **Content models** no MediaWiki extension provides become the core model the registry
//!   names (`mediawiki` in `content-models.toml`): the source text, or the definition as JSON.
//!   A model of an extension's is written as itself: the new wiki is taken to have it.
//! - **Talk pages** become wikitext, one revision per thread revision, each by its author.
//! - **Keyed entities** (`domain:example.org`) become JSON pages; a value that names one
//!   becomes its key, and its property an `external-id`.
//! - **Another wiki's entities** (`WDQ42`, `XDP1`) have no ID in stock Wikibase, which refuses
//!   a whole item over one foreign property. Each one the local graph names or adds to becomes
//!   a **stand-in**, a local entity holding the tenant's own statements about it, the terms it
//!   was last known by, and the URL it stands for. Its number is in a range kept for its wiki
//!   (`WDQ42` is `Q1000000042`), so it takes none of the tenant's own and is the same in every
//!   export. [`StandIns::table`] lists them, and a whole tenant's export gives each a page
//!   under its own ID too, in a namespace of its wiki's (`Wikidata entity:Q42`).
//!
//! What has no form is counted, never dropped silently ([`Left`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::future::Future;

use mwdump::{Namespace, PageHeader, Revision, SiteInfo, Writer};
use scatter_keyed::KeyedRegistry;
use scatter_log_postgres::sequences::{self, Sequence};
use scatter_log_postgres::{PgClient, ids};
use scatter_providers::{Registry, UpstreamRef};
use scatter_wikibase_changeset::LocalState;
use scatter_wikibase_ids::{IdForm, TriplespaceId as _};
use scatter_wikibase_model::EntityId;
use scatter_wikibase_model::entity::{Entity, EntityType};
use scatter_wikibase_model::id::{StatementId, Subject};
use scatter_wikibase_model::statement::{Reference, Snak, SnakGroups, SnakKind, Statement};
use scatter_wikibase_model::value::{DataType, DataValue};
use sha2::{Digest, Sha256};
use tokio_postgres::GenericClient;
use triplespace_projections::acl_read::{Held, Hidden};
use triplespace_projections::common::Partitions;
use triplespace_projections::entities::EntityProjection;
use triplespace_projections::read::iso8601;
use triplespace_projections::revision_state;

use crate::bundle::Reader;
use crate::xml::{
    BuildError, Kind, PagePlan, Plan, RevisionPlan, Selection, content, db, format_of, page_header,
    prefixed, read_parts, revision_of,
};

/// The highest number a Wikibase item or property may have: its ID column is a signed 32-bit
/// integer.
const MAX_NUMBER: u64 = 2_147_483_647;

/// The first number of a stand-in. The tenant's own items and properties are all below it.
const FIRST_STAND_IN: u64 = 1_000_000_000;

/// The first item or property number of each Wikibase's stand-ins (0130 §4), by provider slug, in
/// order: a range runs to the next one's start, and the last to [`PAGES`]. An entity's number
/// is added to it. A range is never moved, or a later export would name another entity by
/// an ID an earlier one gave away.
const RANGES: [(&str, u64); 4] = [
    ("wikidata", FIRST_STAND_IN),
    ("librarybase", 1_400_000_000),
    ("internetdomains", 1_450_000_000),
    ("osmwiki", 1_500_000_000),
];

/// The first number kept for the items that will hold the statements of the tenant's own pages
/// (0130 §8), a page's ID added to it. Nothing is given one yet: page statements are not built.
const PAGES: u64 = 1_600_000_000;

/// The first number of the stand-ins of every other provider and of a tenant's entity
/// sources, whose IDs are not numbers of that size: a digest of the ID picks the number.
const POOL: u64 = 1_900_000_000;

/// The property that says what a stand-in stands for: the start of Wikidata's range, which
/// no `P0` will ever take.
const STANDS_FOR: u64 = FIRST_STAND_IN;

/// The first namespace of the pages that give stand-ins their own IDs: provider number
/// *n* has `20000 + 2n`, and its talk namespace the next. A tenant's own start at 3000.
const FIRST_NAMESPACE: i64 = 20_000;

/// The Thread namespace.
const THREAD: i32 = 214;

/// Who the revisions this export adds are by.
pub const EXPORTER: &str = "Triplespace export";

/// A talk page's wikitext as of a revision, which the crate that renders discussions gives.
pub trait TalkText {
    /// The text of talk page `page` (or, where `is_talk` is false, of the one thread that
    /// `page` is) after revision `upto`, as the export's reader may see it.
    fn text(
        &self,
        page: u64,
        is_talk: bool,
        upto: u64,
    ) -> impl Future<Output = Result<String, BuildError>> + Send;
}

/// What the export could not carry, by what it is.
pub type Left = BTreeMap<&'static str, u64>;

/// Everything of `tenant` that has a page or an entity: what the export asks for, and what
/// it leaves out, which is what is deleted and what has no form in the document. `hidden` is
/// what the export's reader may not read. With `beyond`, the reader of a document already
/// written, a talk page or a thread that reader may read is not asked for again. A page or
/// an entity is, since a revision of it may be hidden from that reader and not from this
/// one: the caller gives the plan what the other document wrote ([`Selection::beside`]),
/// and only what it lacks is written (08 §6.9).
///
/// # Errors
///
/// A database failure.
#[allow(clippy::too_many_lines)]
pub async fn whole_tenant<C: GenericClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    beyond: Option<&Hidden>,
    site: &SiteInfo,
) -> Result<(Selection, Left), BuildError> {
    let mut left = Left::new();
    let mut selection = Selection {
        history: true,
        max_page_history: usize::MAX,
        max_entity_history: usize::MAX,
        ..Selection::default()
    };
    // A talk page has no record of its own, so no `latest_offset`: its threads do.
    let rows = client
        .query(
            concat!(
                "SELECT p.page_id, p.ns, p.title, p.content_model,
                    coalesce((SELECT array_agg(a.thread_id ORDER BY a.thread_id)
                              FROM view.thread_attachment a
                              WHERE a.tenant = p.tenant AND a.talk_page_id = p.page_id), '{}')
             FROM view.page p
             WHERE p.tenant = $1 AND NOT p.deleted
               AND (p.latest_offset IS NOT NULL OR p.content_model = 'triplespace-talk')
               AND ",
                triplespace_projections::home_stands!("p"),
                " ORDER BY p.ns, p.title"
            ),
            &[&tenant],
        )
        .await
        .map_err(db)?;
    let mut threads = Vec::new();
    let mut attached = BTreeSet::new();
    for r in &rows {
        let id = u64::try_from(r.get::<_, i64>(0)).unwrap_or_default();
        let (ns, model): (i32, String) = (r.get(1), r.get(3));
        let title = prefixed(site, i64::from(ns), r.get(2));
        if hidden.page(ns, id) {
            *left.entry("pages the reader may not read").or_default() += 1;
            continue;
        }
        let written = beyond.is_some_and(|b| !b.page(ns, id));
        match model.as_str() {
            "triplespace-talk" => {
                // Of a page the other reader's file has, the threads that file has.
                let mut of: Vec<u64> = r
                    .get::<_, Vec<i64>>(4)
                    .into_iter()
                    .filter_map(|t| u64::try_from(t).ok())
                    .filter(|t| !hidden.page(THREAD, *t))
                    .collect();
                if let Some(b) = beyond.filter(|_| written) {
                    of.retain(|t| !b.page(THREAD, *t));
                    attached.extend(of);
                    continue;
                }
                attached.extend(of.iter().copied());
                if !of.is_empty() {
                    selection.talk.push((id, title, of));
                }
            }
            "triplespace-thread" if written => {}
            "triplespace-thread" => threads.push((id, title)),
            _ => selection.pages.push((id, title)),
        }
    }
    // A thread is written in the talk pages it is attached to, and as a page of its own only
    // where no talk page in the export has it.
    for (id, title) in threads {
        if !attached.contains(&id) {
            selection.talk.push((id, title, vec![id]));
        }
    }
    selection.entities = client
        .query(
            "SELECT id FROM view.entity
             WHERE tenant = $1 AND local_offset IS NOT NULL AND NOT deleted ORDER BY id",
            &[&tenant],
        )
        .await
        .map_err(db)?
        .iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(0)))
        .collect();
    let counts = client
        .query_one(
            "SELECT (SELECT count(*) FROM view.page WHERE tenant = $1 AND deleted),
                    (SELECT count(*) FROM view.entity
                     WHERE tenant = $1 AND local_offset IS NOT NULL AND deleted),
                    (SELECT count(*) FROM view.file WHERE tenant = $1),
                    (SELECT count(*) FROM view.graph_state g
                     WHERE g.tenant = $1 AND g.graph = 'local' AND NOT EXISTS (
                       SELECT 1 FROM view.entity e WHERE e.tenant = g.tenant
                         AND e.id = g.entity_id AND e.local_offset IS NOT NULL))",
            &[&tenant],
        )
        .await
        .map_err(db)?;
    for (i, what) in [
        "deleted pages",
        "deleted entities",
        "files' bytes",
        "entities with a local state that is not composed, or cannot be",
    ]
    .into_iter()
    .enumerate()
    {
        let n = u64::try_from(counts.get::<_, i64>(i)).unwrap_or_default();
        if n > 0 {
            left.insert(what, n);
        }
    }
    Ok((selection, left))
}

/// Takes the talk pages and threads out of a selection's pages, which plans them as pages
/// with records of their own, and selects them as talk pages: a talk page with the threads
/// the reader may know of, a thread as a page of its own. For a selection by title, category
/// or namespace.
///
/// # Errors
///
/// A database failure.
pub async fn select_talk<C: PgClient>(
    client: &C,
    tenant: &str,
    hidden: &Hidden,
    selection: &mut Selection,
) -> Result<(), BuildError> {
    let ids: Vec<i64> = selection
        .pages
        .iter()
        .filter_map(|(id, _)| i64::try_from(*id).ok())
        .collect();
    let rows = client
        .query(
            "SELECT p.page_id, p.content_model,
                    coalesce((SELECT array_agg(a.thread_id ORDER BY a.thread_id)
                              FROM view.thread_attachment a
                              WHERE a.tenant = p.tenant AND a.talk_page_id = p.page_id), '{}')
             FROM view.page p
             WHERE p.tenant = $1 AND p.page_id = ANY($2) AND NOT p.deleted
               AND p.content_model IN ('triplespace-talk', 'triplespace-thread')",
            &[&tenant, &ids],
        )
        .await
        .map_err(db)?;
    let mut threads: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for r in &rows {
        let id = u64::try_from(r.get::<_, i64>(0)).unwrap_or_default();
        let of = if r.get::<_, &str>(1) == "triplespace-thread" {
            vec![id]
        } else {
            r.get::<_, Vec<i64>>(2)
                .into_iter()
                .filter_map(|t| u64::try_from(t).ok())
                .filter(|t| !hidden.page(THREAD, *t))
                .collect()
        };
        threads.insert(id, of);
    }
    for (id, title) in std::mem::take(&mut selection.pages) {
        match threads.remove(&id) {
            Some(of) => selection.talk.push((id, title, of)),
            None => selection.pages.push((id, title)),
        }
    }
    Ok(())
}

/// One foreign entity and the local entity that stands for it.
#[derive(Debug, Clone, PartialEq)]
struct StandIn {
    local: EntityId,
    /// The namespace and title of the page under its own ID, `Wikidata entity:Q42`.
    page: Option<(i64, String)>,
    /// What it stands for, as the provider names it.
    iri: String,
    /// The entity as last known here: its terms and, for a property, its data type.
    known: Option<Entity>,
    /// A property's data type as a snak of the local graph gives it, where nothing better is
    /// known.
    datatype: Option<DataType>,
}

/// The foreign entities the export writes as local ones, and how a local entity reads with
/// them in place (implements 0130 §4).
#[derive(Debug, Clone, Default)]
pub struct StandIns {
    of: BTreeMap<EntityId, StandIn>,
    /// The local IDs given to stand-ins.
    taken: BTreeSet<EntityId>,
    /// The namespaces of the pages under stand-ins' own IDs, by number.
    namespaces: BTreeMap<i64, String>,
    /// The local IDs a document already holds.
    written: BTreeSet<EntityId>,
    /// The foreign IDs a document already has a page under.
    named: BTreeSet<EntityId>,
    /// The last item and property number the tenant has given out, by type letter.
    last: BTreeMap<char, u64>,
    /// The tenant's concept base, for the URL of a value that names a lexeme of its own.
    base: String,
}

/// The data type a property has in stock Wikibase (implements 0130 §3). A keyed entity is named by its
/// key; a lexeme, which is always another wiki's until local lexemes are built, by its URL.
/// A type an extension provides (`edtf`, `localMedia`, `math`) is written as itself.
#[must_use]
pub fn datatype(of: &DataType) -> DataType {
    match of {
        DataType::WikibaseDomain
        | DataType::WikibaseKeyword
        | DataType::WikibaseNotation
        | DataType::WikibaseRemote => DataType::ExternalId,
        DataType::WikibaseLexeme | DataType::WikibaseForm | DataType::WikibaseSense => {
            DataType::Url
        }
        other => other.clone(),
    }
}

/// The key of a keyed entity, `example.org` of `domain:example.org`; `None` for any other ID,
/// one of an entity source included, which has a colon too (`mhc:Q1`, 0078 §2).
fn keyed(id: &EntityId) -> Option<&str> {
    let (name, key) = id.keyed_parts()?;
    KeyedRegistry::default_registry().by_name(name)?;
    Some(key)
}

/// Whether an ID is another wiki's: a provider's (`WDQ42`) or an entity source's (`mhc:Q1`).
fn is_foreign(id: &EntityId) -> bool {
    match id.form() {
        IdForm::Local => false,
        IdForm::Foreign => true,
        IdForm::Keyed => keyed(id).is_none(),
    }
}

/// What a foreign entity's provider names it.
fn iri_of(id: &EntityId, registry: &Registry) -> Option<String> {
    let foreign = registry.parse_foreign_id(id.as_str()).ok()?;
    UpstreamRef::of(&foreign).concept_iri(registry)
}

/// Whether a value of this entity type names a lexeme or a part of one.
fn is_lexical(entity_type: &str) -> bool {
    matches!(entity_type, "lexeme" | "form" | "sense")
}

/// A foreign entity met in the local graph: whether it is a property, and the data type
/// a snak gave it.
type Met = BTreeMap<EntityId, (bool, Option<DataType>)>;

/// Adds the foreign entities `entity` names to `met`: the subject, properties, values and
/// badges. A lexeme is left out, since a value that names one is written as its URL.
fn meet(entity: &Entity, met: &mut Met) {
    let mut add = |id: &EntityId, property: bool, dt: Option<&DataType>| {
        if is_foreign(id) {
            let row = met.entry(id.clone()).or_default();
            row.0 |= property;
            if row.1.is_none() {
                row.1 = dt.cloned();
            }
        }
    };
    add(
        &entity.id,
        entity.entity_type == EntityType::Property,
        entity.datatype.as_ref(),
    );
    for snak in entity.all_statements().flat_map(Statement::snaks) {
        let implied = match &snak.kind {
            SnakKind::Value(v) => Some(implied_datatype(v)),
            _ => None,
        };
        add(
            &snak.property,
            true,
            snak.datatype.as_ref().or(implied.as_ref()),
        );
        if let SnakKind::Value(DataValue::EntityId(v)) = &snak.kind
            && !is_lexical(&v.entity_type)
        {
            add(&v.id, v.entity_type == "property", None);
        }
    }
    for badge in entity.sitelinks.values().flat_map(|l| &l.badges) {
        add(badge, false, None);
    }
}

/// The plainest data type that holds a value, for a property nothing else is known of.
fn implied_datatype(value: &DataValue) -> DataType {
    match value {
        DataValue::EntityId(v) => match v.entity_type.as_str() {
            "property" => DataType::WikibaseProperty,
            "domain" => DataType::WikibaseDomain,
            "keyword" => DataType::WikibaseKeyword,
            "notation" => DataType::WikibaseNotation,
            "remote" => DataType::WikibaseRemote,
            "lexeme" => DataType::WikibaseLexeme,
            _ => DataType::WikibaseItem,
        },
        DataValue::GlobeCoordinate(_) => DataType::GlobeCoordinate,
        DataValue::Quantity(_) => DataType::Quantity,
        DataValue::MonolingualText(_) => DataType::MonolingualText,
        DataValue::Time(_) => DataType::Time,
        _ => DataType::String,
    }
}

impl StandIns {
    /// None yet, for a tenant's export.
    ///
    /// # Errors
    ///
    /// A database failure, or a tenant whose own numbers reach the stand-ins' ranges.
    pub async fn of_tenant<C: GenericClient + PgClient>(
        client: &C,
        tenant: &str,
        base: &str,
    ) -> Result<Self, BuildError> {
        let mut last: BTreeMap<char, u64> = PgClient::query(
            client,
            "SELECT left(id, 1), max(substr(id, 2)::bigint) FROM view.entity
             WHERE tenant = $1 AND id ~ '^[PQ][0-9]+$' GROUP BY 1",
            &[&tenant],
        )
        .await
        .map_err(db)?
        .iter()
        .filter_map(|r| {
            Some((
                r.get::<_, &str>(0).chars().next()?,
                u64::try_from(r.get::<_, i64>(1)).ok()?,
            ))
        })
        .collect();
        for (letter, name) in [('Q', "item"), ('P', "property")] {
            let given = sequences::last(client, tenant, &Sequence::Entity(name.into()))
                .await
                .map_err(db)?
                .unwrap_or(0);
            let l = last.entry(letter).or_default();
            *l = (*l).max(given);
            if *l >= FIRST_STAND_IN {
                return Err(BuildError::Database(format!(
                    "`{tenant}` has given out {letter}{l}, and numbers from {FIRST_STAND_IN} are kept for \
                     other wikis' entities"
                )));
            }
        }
        Ok(Self {
            last,
            base: base.trim_end_matches('/').to_string(),
            ..Self::default()
        })
    }

    /// The SQL that sets a Wikibase's ID counters to the tenant's last item and property,
    /// which importing does not (0130 §5): without it the first item made on the new wiki
    /// would be `Q1`, and refused. New ones go on from the tenant's own, below every
    /// stand-in. For `maintenance/run.php sql`.
    #[must_use]
    pub fn counters(&self) -> String {
        let mut out = String::from(
            "-- Written by `triplespace mediawiki-dump`. Run it once, after the import:\n\
             --   php maintenance/run.php sql after-import.sql\n",
        );
        for (letter, id_type) in [('Q', "wikibase-item"), ('P', "wikibase-property")] {
            let n = self.last.get(&letter).copied().unwrap_or(0);
            let _ = write!(
                out,
                "DELETE FROM /*_*/wb_id_counters WHERE id_type = '{id_type}';\n\
                 INSERT INTO /*_*/wb_id_counters (id_value, id_type) VALUES ({n}, '{id_type}');\n"
            );
        }
        out
    }

    /// The local ID that stands for `id`, a property's or an item's: its number in its wiki's
    /// range, or one its digest picks in the pool, where a clash takes the next that is free.
    fn number(
        &mut self,
        id: &EntityId,
        property: bool,
        registry: &Registry,
    ) -> Result<EntityId, BuildError> {
        let letter = if property { 'P' } else { 'Q' };
        let own = registry.parse_foreign_id(id.as_str()).ok();
        let ranged = own.as_ref().and_then(|f| {
            let at = RANGES
                .iter()
                .position(|(slug, _)| !f.provider().source && *slug == f.provider().slug)?;
            let end = RANGES.get(at + 1).map_or(PAGES, |(_, first)| *first);
            // Another type's number would be taken for an item's: `WDM42` is not `WDQ42`.
            let n: u64 = f
                .upstream_id()
                .strip_prefix(letter)
                .and_then(|n| n.parse().ok())?;
            Some(RANGES[at].1 + n).filter(|n| *n < end)
        });
        let mut n = ranged.unwrap_or_else(|| {
            let digest = Sha256::digest(id.as_str().as_bytes());
            let mut head = [0; 8];
            head.copy_from_slice(&digest[..8]);
            POOL + u64::from_be_bytes(head) % (MAX_NUMBER - POOL)
        });
        loop {
            let local = EntityId::parse(&format!("{letter}{n}")).map_err(db)?;
            if self.taken.insert(local.clone()) {
                return Ok(local);
            }
            n = if n >= MAX_NUMBER { POOL } else { n + 1 };
        }
    }

    /// Finds every foreign entity the planned revisions name, as the plan's `reader` may see
    /// them, and gives each that has none yet its stand-in.
    ///
    /// # Errors
    ///
    /// A database failure.
    pub async fn survey<C: Partitions + GenericClient>(
        &mut self,
        client: &C,
        reader: &Reader,
        registry: &Registry,
        order: &EntityProjection,
        plan: &Plan,
    ) -> Result<(), BuildError> {
        let tenant = reader.viewer.tenant.as_str();
        let mut met = Met::new();
        for page in &plan.pages {
            let Kind::Entity(id) = &page.kind else {
                continue;
            };
            if keyed(id).is_some() {
                continue; // written as it is, not as an entity
            }
            if is_foreign(id) {
                met.entry(id.clone()).or_default().0 |= page.model == "wikibase-property";
            }
            for r in &page.revisions {
                let Some(state) = state_of(client, page, r).await? else {
                    continue;
                };
                if let Some(e) = &state.entity {
                    meet(e, &mut met);
                }
                if let Some(to) = state.redirect_to.filter(is_foreign) {
                    met.entry(to).or_default().0 |= page.model == "wikibase-property";
                }
            }
        }
        // One the reader before could not read is looked at again, for what is known of it.
        met.retain(|id, _| !self.of.contains_key(id));
        let unknown = self.of.iter().filter(|(_, s)| s.known.is_none());
        met.extend(unknown.map(|(id, _)| (id.clone(), (false, None))));
        if met.is_empty() {
            return Ok(());
        }
        for (id, (property, dt)) in met {
            // What is known of an entity the reader may not read is not said.
            let held = Held::read(client, tenant, id.as_str()).await.map_err(db)?;
            let known = if reader.viewer.hidden.entity(id.as_str(), &held) {
                None
            } else {
                triplespace_projections::read::current(client, order, tenant, &id)
                    .await
                    .map_err(db)?
                    .map(|c| c.resolved.entity)
            };
            if let Some(s) = self.of.get_mut(&id) {
                if known.is_some() {
                    s.known = known;
                    self.written.remove(&s.local);
                }
                continue;
            }
            let iri = iri_of(&id, registry).unwrap_or_else(|| format!("{}/entity/{id}", self.base));
            let local = self.number(&id, property, registry)?;
            let page = registry.parse_foreign_id(id.as_str()).ok().map(|f| {
                let p = f.provider();
                let ns = FIRST_NAMESPACE + 2 * i64::from(p.number);
                self.namespaces
                    .entry(ns)
                    .or_insert_with(|| format!("{} entity", p.name));
                // `Q42` of `WDQ42` and of `mhc:Q42`: with the type's letter, which some
                // providers' own IDs leave out.
                let own = id
                    .as_str()
                    .strip_prefix(if p.source { &p.slug } else { &p.code })
                    .unwrap_or(id.as_str());
                (ns, own.trim_start_matches(':').to_string())
            });
            self.of.insert(
                id,
                StandIn {
                    local,
                    page,
                    iri,
                    known,
                    datatype: dt,
                },
            );
        }
        Ok(())
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.of.len()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.of.is_empty()
    }

    /// The number and name of each namespace that holds the pages under stand-ins' own IDs.
    #[must_use]
    pub fn namespaces(&self) -> &BTreeMap<i64, String> {
        &self.namespaces
    }

    /// The foreign ID, the local ID in its place and the URL it stands for, tab-separated, a
    /// line each, under a header.
    #[must_use]
    pub fn table(&self) -> String {
        let mut out = String::from("triplespace\tmediawiki\tstands_for\n");
        for (id, s) in &self.of {
            let _ = writeln!(out, "{id}\t{}\t{}", s.local, s.iri);
        }
        out
    }

    /// The ID an entity has in the export.
    fn id(&self, id: &EntityId) -> EntityId {
        self.of
            .get(id)
            .map_or_else(|| id.clone(), |s| s.local.clone())
    }

    fn snak(&self, snak: &Snak) -> Snak {
        let kind = match &snak.kind {
            SnakKind::Value(DataValue::EntityId(v)) => {
                SnakKind::Value(if let Some(key) = keyed(&v.id) {
                    DataValue::String(key.to_string())
                } else if is_lexical(&v.entity_type) {
                    DataValue::String(self.lexical_url(&v.id))
                } else {
                    let mut v = v.clone();
                    v.id = self.id(&v.id);
                    DataValue::EntityId(v)
                })
            }
            other => other.clone(),
        };
        let property = self.id(&snak.property);
        let datatype = snak.datatype.as_ref().map(datatype);
        // A hash is of the snak as it was; Wikibase computes its own.
        let same = property == snak.property && kind == snak.kind && datatype == snak.datatype;
        let hash = snak.hash.clone().filter(|_| same);
        Snak {
            property,
            kind,
            datatype,
            hash,
        }
    }

    /// The URL of a lexeme, a form or a sense.
    fn lexical_url(&self, id: &EntityId) -> String {
        iri_of(id, Registry::default_registry())
            .unwrap_or_else(|| format!("{}/entity/{id}", self.base))
    }

    fn snaks(&self, groups: &SnakGroups) -> SnakGroups {
        groups
            .iter()
            .map(|(p, s)| (self.id(p), s.iter().map(|s| self.snak(s)).collect()))
            .collect()
    }

    fn statement(&self, s: &Statement) -> Statement {
        Statement {
            id: s.id.as_ref().map(|id| match id.entity_id() {
                Some(subject) => id.with_entity(&self.id(&subject)),
                None => id.clone(),
            }),
            mainsnak: self.snak(&s.mainsnak),
            rank: s.rank,
            qualifiers: self.snaks(&s.qualifiers),
            references: s
                .references
                .iter()
                .map(|r| {
                    let snaks = self.snaks(&r.snaks);
                    let hash = r.hash.clone().filter(|_| snaks == r.snaks);
                    Reference { snaks, hash }
                })
                .collect(),
        }
    }

    /// An entity of the local graph as stock Wikibase can hold it: foreign entities by their
    /// stand-ins, keyed entities by their keys, and each property by a data type it has.
    #[must_use]
    pub fn entity(&self, e: &Entity) -> Entity {
        let mut out = e.clone();
        out.id = self.id(&e.id);
        if e.entity_type == EntityType::Property {
            let stand_in = self.of.get(&e.id);
            out.datatype = Some(
                e.datatype
                    .as_ref()
                    .or_else(|| stand_in.and_then(|s| s.known.as_ref()?.datatype.as_ref()))
                    .or_else(|| stand_in.and_then(|s| s.datatype.as_ref()))
                    .map_or(DataType::String, datatype),
            );
        }
        out.statements = e
            .statements
            .iter()
            .map(|(p, s)| (self.id(p), s.iter().map(|s| self.statement(s)).collect()))
            .collect();
        for link in out.sitelinks.values_mut() {
            for badge in &mut link.badges {
                *badge = self.id(badge);
            }
        }
        out
    }

    /// What a revision of `id`'s local state is written as.
    fn state(&self, id: &EntityId, property: bool, state: &LocalState) -> String {
        if let Some(to) = &state.redirect_to {
            return format!(
                "{{\"entity\":\"{}\",\"redirect\":\"{}\"}}",
                self.id(id),
                self.id(to)
            );
        }
        let empty;
        let entity = if let Some(e) = &state.entity {
            e
        } else {
            empty = bare(id, property);
            &empty
        };
        self.entity(entity).to_canonical_json()
    }

    /// The last revision of a stand-in: the tenant's own statements, if it has any, with the
    /// terms the entity was last known by and the URL it stands for.
    fn last(&self, id: &EntityId, s: &StandIn, own: Option<&LocalState>) -> String {
        let property = s.local.type_code() == Some('P');
        let mut e = self.entity(
            &own.and_then(|o| o.entity.clone())
                .unwrap_or_else(|| bare(id, property)),
        );
        if let Some(known) = &s.known {
            for (lang, text) in &known.labels {
                e.labels.entry(lang.clone()).or_insert_with(|| text.clone());
            }
            for (lang, text) in &known.descriptions {
                e.descriptions
                    .entry(lang.clone())
                    .or_insert_with(|| text.clone());
            }
            for (lang, texts) in &known.aliases {
                e.aliases
                    .entry(lang.clone())
                    .or_insert_with(|| texts.clone());
            }
        }
        if e.labels.is_empty() {
            e.labels.insert("en".into(), id.to_string());
        }
        let p = stands_for();
        let mut claim = Statement::new(Snak::value(
            p.clone(),
            DataValue::String(s.iri.clone()),
            Some(DataType::Url),
        ));
        claim.id = Some(StatementId::name_based(
            &Subject::Entity(s.local.clone()),
            &[b"stands-for", id.as_str().as_bytes()],
        ));
        e.statements.insert(p, vec![claim]);
        e.to_canonical_json()
    }
}

/// The property that says what a stand-in stands for.
fn stands_for() -> EntityId {
    EntityId::parse(&format!("P{STANDS_FOR}")).expect("a property ID")
}

/// An entity with nothing said of it.
fn bare(id: &EntityId, property: bool) -> Entity {
    let t = if property {
        EntityType::Property
    } else {
        EntityType::Item
    };
    Entity::new(id.clone(), t)
}

/// The local state a revision left, where the reader may read it.
async fn state_of<C: PgClient>(
    client: &C,
    page: &PagePlan,
    r: &RevisionPlan,
) -> Result<Option<LocalState>, BuildError> {
    match read_parts(client, page, r, &mut String::new()).await? {
        Some(hidden) if !hidden.text => {}
        _ => return Ok(None),
    }
    let row = client
        .query_opt(
            "SELECT state, tenant FROM view.entity_revision
             WHERE partition = $1 AND \"offset\" = $2",
            &[
                &ids::partition_to_db(r.partition),
                &i64::try_from(r.offset).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(db)?;
    let Some(row) = row else { return Ok(None) };
    let state = revision_state::decode(&row.get::<_, Vec<u8>>(0)).map_err(db)?;
    revision_state::typed(client, row.get(1), state)
        .await
        .map(Some)
        .map_err(db)
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    /// Pages.
    pub pages: u64,
    /// Revisions.
    pub revisions: u64,
    /// Pages by content model here and as written.
    pub models: BTreeMap<(String, String), u64>,
    /// The namespaces that hold a page.
    pub namespaces: BTreeSet<i64>,
    /// Corrections of another wiki's statements (a rank, a suppression), which stand on a
    /// statement the new wiki does not have.
    pub corrections: u64,
    /// The MediaWiki extensions whose content models or data types the export uses.
    pub extensions: BTreeSet<String>,
}

/// The order pages are written in: what others need comes first, as an importer that
/// renders on the way would have it.
fn rank(page: &PagePlan) -> (u8, i64) {
    let rank = match (&page.kind, page.head.ns) {
        (Kind::Talk, _) => 5,
        (_, 122) => 0,
        (_, 828) => 1,
        (_, 10) => 2,
        (_, 120) => 3,
        _ => 4,
    };
    (rank, page.head.ns)
}

/// The extension that provides a data type stock Wikibase does not have.
fn extension_of(dt: &DataType) -> Option<&'static str> {
    match dt {
        DataType::Edtf => Some("Wikibase EDTF"),
        DataType::LocalMedia => Some("Wikibase Local Media"),
        DataType::Math => Some("Math"),
        DataType::MusicalNotation => Some("Score"),
        _ => None,
    }
}

/// What an export of this form is written with.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// The time of the revisions the export adds, µs since the epoch.
    pub now: u64,
    /// Whether each stand-in gets a page under its own ID, redirecting to it. Only a wiki
    /// whose settings name those namespaces has a place for them, so `Special:Export`'s
    /// documents, which go anywhere, leave them out.
    pub own_ids: bool,
    /// How much is gathered before it is written on.
    pub chunk: usize,
}

/// Writes `plan` for MediaWiki chunk by chunk, and says what it wrote: `emit` is given the
/// document's next bytes once `options.chunk` of them are gathered (a revision is never split,
/// so a chunk is as much larger as its last revision), and is awaited before anything more is
/// read. A slow reader of the export therefore holds the writing back, and no more than one
/// chunk and one revision is in memory at a time. `stand_ins` has surveyed the plan. A tenant may be written as two
/// documents, one after the other, with the same `stand_ins`: the second adds only those the
/// first does not have, or could say less of, and is to have a later `now`.
///
/// # Errors
///
/// A database failure, or `emit`'s: the document then ends without its closing tag.
#[allow(clippy::too_many_lines)]
pub async fn write_chunks<C, T, F, Fut>(
    client: &C,
    plan: &Plan,
    stand_ins: &mut StandIns,
    talk: &T,
    options: Options,
    mut emit: F,
) -> Result<Written, BuildError>
where
    C: PgClient,
    T: TalkText,
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<(), BuildError>>,
{
    let now = options.now;
    let io = |e: mwdump::DumpError| BuildError::Io(e.to_string());
    let models = scatter_pages::ContentModels::embedded();
    let mut written = Written::default();
    let mut w = Writer::new(Vec::new());
    let mut site = plan.site.clone();
    if options.own_ids {
        for (key, name) in &stand_ins.namespaces {
            for (key, name) in [(*key, name.clone()), (key + 1, format!("{name} talk"))] {
                let mut ns = Namespace::default();
                ns.key = key;
                ns.name = name;
                ns.case = Some("case-sensitive".into());
                site.namespaces.push(ns);
            }
        }
    }
    w.start(&site).map_err(io)?;
    for note in &plan.notices {
        w.comment(note).map_err(io)?;
    }
    // The IDs of what the export adds: after every one it writes.
    let mut next_page = plan.pages.iter().map(|p| p.head.id).max().unwrap_or(0) + 1;
    let mut next_rev = plan
        .pages
        .iter()
        .flat_map(|p| &p.revisions)
        .map(|r| r.revid)
        .max()
        .unwrap_or(0)
        + 1;
    let mut added = |page: Option<u64>| {
        let ids = (page.unwrap_or(next_page), next_rev);
        next_page += u64::from(page.is_none());
        next_rev += 1;
        ids
    };
    let mut wrote = |head: &PageHeader, from: &str, to: &str, n: u64| {
        written.pages += 1;
        written.revisions += n;
        written.namespaces.insert(head.ns);
        *written
            .models
            .entry((from.to_string(), to.to_string()))
            .or_default() += 1;
        if let Some(m) = models.get(to).filter(|m| m.origin != "mediawiki") {
            written.extensions.insert(m.origin.clone());
        }
    };

    // The stand-ins no local record speaks of, and the property that marks them all.
    let spoken_of: BTreeSet<&EntityId> = plan
        .pages
        .iter()
        .filter_map(|p| match &p.kind {
            Kind::Entity(id) => Some(id),
            _ => None,
        })
        .collect();
    let mut made: Vec<(EntityId, String, String)> = Vec::new();
    if !stand_ins.is_empty() {
        let p = stands_for();
        let mut e = bare(&p, true);
        e.datatype = Some(DataType::Url);
        e.labels
            .insert("en".into(), "stands for (Triplespace export)".into());
        e.descriptions.insert(
            "en".into(),
            "the entity of another wiki that this one stands for, outside Triplespace".into(),
        );
        made.push((p, e.to_canonical_json(), String::from("Mark stand-ins")));
    }
    for (id, s) in stand_ins
        .of
        .iter()
        .filter(|(id, _)| !spoken_of.contains(id))
    {
        made.push((
            s.local.clone(),
            stand_ins.last(id, s, None),
            format!("Stand-in for {id} ({})", s.iri),
        ));
    }
    made.retain(|(id, _, _)| !stand_ins.written.contains(id));
    stand_ins
        .written
        .extend(made.iter().map(|(id, _, _)| id.clone()));
    // Those the plan has a page of are written with it, and not again in a second document.
    let planned: Vec<EntityId> = spoken_of
        .iter()
        .filter_map(|id| stand_ins.of.get(id).map(|s| s.local.clone()))
        .collect();
    stand_ins.written.extend(planned);
    made.sort_by_key(|(id, _, _)| id.type_code() != Some('P'));
    for (id, text, comment) in &made {
        let (ns, model) = local_page(id);
        let (page, rev) = added(None);
        let head = page_header(page, ns, prefixed(&site, ns, id.as_str()), None);
        w.open_page(&head).map_err(io)?;
        w.revision(&own_revision(rev, now, comment, model, text))
            .map_err(io)?;
        w.close_page().map_err(io)?;
        wrote(&head, "(stand-in)", model, 1);
        if w.get_mut().len() >= options.chunk {
            emit(std::mem::take(w.get_mut())).await?;
        }
    }
    // A page under each one's own ID, `Wikidata entity:Q42`, that leads to it.
    let own_ids = stand_ins
        .of
        .iter()
        .filter(|(id, _)| options.own_ids && !stand_ins.named.contains(*id));
    let mut named = Vec::new();
    for (id, s) in own_ids {
        named.push(id.clone());
        let Some((ns, own)) = &s.page else { continue };
        let (to, _) = local_page(&s.local);
        let to = prefixed(&site, to, s.local.as_str());
        let (page, rev) = added(None);
        let head = page_header(page, *ns, prefixed(&site, *ns, own), Some(to.clone()));
        w.open_page(&head).map_err(io)?;
        let comment = format!("Redirect {id} to its stand-in");
        let text = format!("#REDIRECT [[{to}]]");
        w.revision(&own_revision(rev, now, &comment, "wikitext", &text))
            .map_err(io)?;
        w.close_page().map_err(io)?;
        wrote(&head, "(stand-in's own ID)", "wikitext", 1);
        if w.get_mut().len() >= options.chunk {
            emit(std::mem::take(w.get_mut())).await?;
        }
    }
    stand_ins.named.extend(named);

    let mut pages: Vec<&PagePlan> = plan.pages.iter().collect();
    pages.sort_by_key(|p| rank(p));
    let mut corrections = 0;
    let mut datatypes: BTreeSet<&'static str> = BTreeSet::new();
    for page in pages {
        let mut head = page.head.clone();
        let mut here = page.model.clone();
        // The stand-in this page is, and whether it is an entity Wikibase can hold.
        let stand_in = match &page.kind {
            Kind::Entity(id) => stand_ins.of.get(id).map(|s| (id, s)),
            _ => None,
        };
        if let Some((_, s)) = stand_in {
            let (ns, model) = local_page(&s.local);
            head.ns = ns;
            head.title = prefixed(&site, ns, s.local.as_str());
            here = model.to_string();
        }
        w.open_page(&head).map_err(io)?;
        let mut n = 0;
        let mut last = None;
        for r in &page.revisions {
            let Some(hidden) = read_parts(client, page, r, &mut here).await? else {
                continue;
            };
            let text = match &page.kind {
                _ if hidden.text && !matches!(page.kind, Kind::Talk) => None,
                Kind::Talk => Some(
                    talk.text(head.id, page.model == "triplespace-talk", r.revid)
                        .await?,
                ),
                Kind::Entity(id) if keyed(id).is_none() => {
                    let state = state_of(client, page, r).await?;
                    let text = state
                        .as_ref()
                        .map(|s| stand_ins.state(id, here == "wikibase-property", s));
                    last = state;
                    text
                }
                _ => content(client, page, r).await?,
            };
            let mut shown = hidden;
            shown.text = text.is_none();
            w.revision(&revision_of(r, shown, text, models.for_mediawiki(&here)))
                .map_err(io)?;
            n += 1;
            if w.get_mut().len() >= options.chunk {
                emit(std::mem::take(w.get_mut())).await?;
            }
        }
        if let Some(state) = &last {
            corrections += u64::try_from(state.corrections.len()).unwrap_or_default();
            if let Some(e) = &state.entity {
                datatypes.extend(e.datatype.as_ref().and_then(extension_of));
            }
        }
        // The document that holds the page whole has the stand-in's own revision.
        if let Some((id, s)) = stand_in.filter(|_| !page.partial) {
            let (_, rev) = added(Some(head.id));
            let comment = format!("Stand-in for {id} ({})", s.iri);
            let text = stand_ins.last(id, s, last.as_ref());
            w.revision(&own_revision(rev, now, &comment, &here, &text))
                .map_err(io)?;
            n += 1;
        }
        w.close_page().map_err(io)?;
        wrote(
            &head,
            if stand_in.is_some() {
                "(stand-in)"
            } else {
                &here
            },
            models.for_mediawiki(&here),
            n,
        );
    }
    let rest = w.finish().map_err(io)?;
    if !rest.is_empty() {
        emit(rest).await?;
    }
    written.corrections = corrections;
    written
        .extensions
        .extend(datatypes.into_iter().map(str::to_string));
    Ok(written)
}

/// The namespace and model of a local item or property.
fn local_page(id: &EntityId) -> (i64, &'static str) {
    if id.type_code() == Some('P') {
        (122, "wikibase-property")
    } else {
        (120, "wikibase-item")
    }
}

/// A revision the export adds.
fn own_revision(id: u64, now: u64, comment: &str, model: &str, text: &str) -> Revision {
    let mut rev = Revision::default();
    rev.id = id;
    rev.timestamp = iso8601(now);
    rev.user_id = Some(0);
    rev.user_name = Some(EXPORTER.into());
    rev.comment = Some(comment.into());
    rev.origin = Some(id);
    rev.model = Some(model.into());
    rev.format = Some(format_of(model));
    rev.text = text.into();
    rev
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(s: &str) -> EntityId {
        EntityId::parse(s).unwrap()
    }

    fn stand_ins() -> StandIns {
        let of = |local: &str, iri: &str, datatype| StandIn {
            local: id(local),
            page: None,
            iri: iri.into(),
            known: None,
            datatype,
        };
        StandIns {
            of: [
                (
                    id("WDP31"),
                    of(
                        "P12",
                        "http://www.wikidata.org/entity/P31",
                        Some(DataType::WikibaseItem),
                    ),
                ),
                (
                    id("WDQ5"),
                    of("Q101", "http://www.wikidata.org/entity/Q5", None),
                ),
            ]
            .into(),
            base: "https://wiki.example".into(),
            ..StandIns::default()
        }
    }

    fn entity(v: serde_json::Value) -> Entity {
        Entity::from_value(v).unwrap().entity
    }

    /// 0130 §4: a foreign property or item is its stand-in wherever the entity
    /// names it, and a statement keeps its GUID.
    #[test]
    fn foreign_entities_read_as_their_stand_ins() {
        let snak = |p: &str, v: &str| {
            json!({"snaktype": "value", "property": p, "datavalue": {"type": "wikibase-entityid",
                   "value": {"entity-type": "item", "id": v}}})
        };
        let e = entity(json!({"type": "item", "id": "Q1", "claims": {"WDP31": [{
            "type": "statement", "rank": "normal", "id": "Q1$9C384749-1B0B-50C7-BC75-3D4E5C9AA65A",
            "mainsnak": snak("WDP31", "WDQ5"),
            "qualifiers": {"WDP31": [snak("WDP31", "Q2")]}, "qualifiers-order": ["WDP31"],
            "references": [{"snaks": {"WDP31": [snak("WDP31", "WDQ5")]}, "snaks-order": ["WDP31"]}],
        }]}}));
        let text = stand_ins().entity(&e).to_canonical_json();
        assert!(!text.contains("WD"), "{text}");
        assert!(
            text.contains("\"P12\"") && text.contains("\"Q101\""),
            "{text}"
        );
        assert!(
            text.contains("Q1$9C384749-1B0B-50C7-BC75-3D4E5C9AA65A"),
            "{text}"
        );
        let mut met = Met::new();
        meet(&e, &mut met);
        assert_eq!(
            met.keys().map(EntityId::as_str).collect::<Vec<_>>(),
            ["WDP31", "WDQ5"]
        );
        assert!(met[&id("WDP31")].0 && !met[&id("WDQ5")].0);
    }

    /// 0130 §3: a keyed entity is its key, and a lexeme its URL.
    #[test]
    fn values_wikibase_has_no_type_for_become_strings() {
        let value = |t: &str, v: &str, dt: &str| {
            let s: Snak = serde_json::from_value(json!({"snaktype": "value", "property": "P1",
                "datatype": dt, "datavalue": {"type": "wikibase-entityid",
                "value": {"entity-type": t, "id": v}}}))
            .unwrap();
            let s = stand_ins().snak(&s);
            (s.datatype.unwrap(), s.kind)
        };
        assert_eq!(
            value("domain", "domain:example.org", "wikibase-domain"),
            (
                DataType::ExternalId,
                SnakKind::Value(DataValue::String("example.org".into()))
            )
        );
        assert_eq!(
            value("lexeme", "WDL1", "wikibase-lexeme"),
            (
                DataType::Url,
                SnakKind::Value(DataValue::String(
                    "http://www.wikidata.org/entity/L1".into()
                ))
            )
        );
    }

    /// 0130 §4: a stand-in's number is its entity's own in a range of its wiki's, the same in
    /// every export; one with no such number gets one of the pool's, the same each time too.
    #[test]
    fn a_stand_in_has_the_number_its_wiki_gave() {
        let r = Registry::default_registry();
        let number = |s: &str, property| {
            StandIns::default()
                .number(&id(s), property, r)
                .unwrap()
                .to_string()
        };
        assert_eq!(number("WDQ42", false), "Q1000000042");
        assert_eq!(number("WDP31", true), "P1000000031");
        assert_eq!(number("LBQ6", false), "Q1400000006");
        assert_eq!(number("XDP8", true), "P1450000008");
        // Another type's number is not an item's, and a work's is past any range.
        for other in ["WDM42", "OAW2741809807"] {
            let n: u64 = number(other, false)[1..].parse().unwrap();
            assert!((POOL..=MAX_NUMBER).contains(&n), "{other}: {n}");
            assert_eq!(number(other, false), number(other, false));
        }
        // Two that pick one number are told apart.
        let mut both = StandIns::default();
        let first = both.number(&id("WDQ42"), false, r).unwrap();
        assert_ne!(first, both.number(&id("WDQ42"), false, r).unwrap());
        assert_eq!(stands_for().as_str(), "P1000000000");
    }

    /// Every Wikibase in the registry has a range, and the ranges stand in order, so that none
    /// runs into the next. A provider that joins without one fails here.
    #[test]
    fn every_wikibase_has_a_range() {
        assert!(RANGES.windows(2).all(|w| w[0].1 < w[1].1) && RANGES[3].1 < PAGES && PAGES < POOL);
        for p in Registry::default_registry().providers() {
            let has = |code, t: &str| {
                p.entity_type(code)
                    .is_some_and(|e| e.entity_type == t && e.upstream_prefix == code.to_string())
            };
            assert_eq!(
                RANGES.iter().any(|(slug, _)| *slug == p.slug),
                has('Q', "item") && has('P', "property"),
                "{}",
                p.slug
            );
        }
    }

    /// A stand-in says what it stands for, a property with a data type of Wikibase's; a
    /// statement the tenant made about the foreign entity moves to it.
    #[test]
    fn a_stand_in_carries_what_the_tenant_said_and_what_it_stands_for() {
        let s = stand_ins();
        let own = LocalState {
            entity: Some(entity(
                json!({"type": "item", "id": "WDQ5", "claims": {"P1": [{
                "type": "statement", "rank": "normal",
                "id": "WDQ5$9C384749-1B0B-50C7-BC75-3D4E5C9AA65A",
                "mainsnak": {"snaktype": "somevalue", "property": "P1"}}]}}),
            )),
            ..LocalState::new()
        };
        let text = s.last(&id("WDQ5"), &s.of[&id("WDQ5")], Some(&own));
        assert!(text.contains("\"id\":\"Q101\""), "{text}");
        assert!(text.contains("Q101$9C384749-1B0B"), "{text}");
        assert!(text.contains("http://www.wikidata.org/entity/Q5"), "{text}");
        let property = s.last(&id("WDP31"), &s.of[&id("WDP31")], None);
        assert!(
            property.contains("\"datatype\":\"wikibase-item\""),
            "{property}"
        );
        assert_eq!(
            s.table(),
            "triplespace\tmediawiki\tstands_for\n\
             WDP31\tP12\thttp://www.wikidata.org/entity/P31\n\
             WDQ5\tQ101\thttp://www.wikidata.org/entity/Q5\n"
        );
    }
}
