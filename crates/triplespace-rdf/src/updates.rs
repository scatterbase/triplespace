//! The SPARQL Update stream: the delta consumer that writes `view.rdf_delta`, and the
//! reads that serve it (02 §6; 03 §4.11; 08 §10.5).
//!
//! **The consumer** ([`DeltaConsumer`]) is a tier-3 consumer of composition
//! (`triplespace_projections::rdf_work` queues its work). For each queued entity it renders
//! the public form of the tenant's `resolved` and `local` graphs exactly as a dump does,
//! compares the canonical lines with what the stream last showed (`view.rdf_shown`), and
//! stores the difference under the next `seq`. It holds one lock for the instance while it
//! writes, so `seq` order is commit order.
//!
//! **Turning a stream on** ([`reconcile`]) makes the tenant's row in `ops.tenant_epoch`
//! and queues a fill: the consumer records what every entity shows, without deltas, and
//! starts a new epoch. A dump taken after that carries the cursor the stream continues
//! from.
//!
//! **Shared rows** are rendered once, under [`RESERVED_BASE`], and stored with the
//! empty-string tenant; a tenant's stream reads them with its own base in place of the
//! reserved one ([`for_tenant`]), except over the spans of `seq` in which the tenant
//! overlays the entity (`view.rdf_overlay`), where its own deltas stand instead.
//!
//! **An entity that is hidden** (deleted, or behind a read restriction) leaves the stream
//! without its content (0032 A20): its delta holds patterns, not triples, and the deltas
//! the stream already stored for it are rewritten the same way, in the restriction's unit
//! of work ([`erased`]; 0126 A51). **An entity whose content is erased** leaves the same
//! way, in the erasure's. So does each entity whose public form held something of the
//! hidden or the erased one, the target of an inverse rule or a member of its cluster, and
//! the consumer then inserts what is left of each.
//!
//! **Not yet:** the `metadata` graph and so `graphs=full`; mirror source graphs; the batch
//! files under `/dumps/updates/`; a tenant's own provider list, every
//! tenant reading every shared provider as its dump does.
//!
//! About 0032 §1–§6 and 0083 §7.

use std::collections::{BTreeMap, BTreeSet};

use oxrdf::{NamedNode, Triple};
use scatter_actors::{
    Effective, GrantRegistry, Group, GroupRegistry, Principal, ReadDecision, Timestamp, evaluate,
    read_decision,
};
use scatter_keyed::KeyedRegistry;
use scatter_log_postgres::PgClient;
use scatter_projection::{Backend, BoxFuture, Consumer};
use scatter_providers::Registry;
use scatter_vocab::wikibase;
use scatter_wikibase_ids::TriplespaceIris;
use scatter_wikibase_ids::rdf::upstream_nodes;
use scatter_wikibase_model::entity::Sitelink;
use scatter_wikibase_model::sites::{SiteRegistry, host_and_path};
use scatter_wikibase_model::{EntityId, Hasher, PageInfo};
use scatter_wikibase_rdf::{
    Delta, GraphDelta, IriScheme, Namespaces, Produce, Renderer, SiteFacts, Sites as _,
    canonical_lines, diff, page_title, retract_about, retract_request, retract_subject,
    update_request,
};
use triplespace_projections::acl_read;
use triplespace_projections::backend::PgCx;
use triplespace_projections::common::{Partitions, indexable};
use triplespace_projections::entities::EntityProjection;
use triplespace_projections::entity_sources::registry_for;
use triplespace_projections::link_hosts::{self, HostLists};
use triplespace_projections::own_pages::{self, Own};
use triplespace_projections::rdf_work::{CONSUMER, Change};
use triplespace_projections::read::{self, add_derived_terms, iso8601};

use crate::{LOCAL, now_micros, skolemize};

/// The base a shared row is rendered under (0032 A16). `.invalid` is reserved (RFC 2606),
/// so no IRI of any instance begins with it; a tenant's stream writes its own base in its
/// place.
pub const RESERVED_BASE: &str = "https://tenant.invalid/";

/// Incremented by any change to how a triple is written, since `DELETE DATA` matches only
/// a byte-identical triple (03 §4.11). It is part of every epoch.
pub const RENDERING_VERSION: i32 = 1;

pub use triplespace_projections::rdf_work::FILL_KEY;

/// The graphs the stream carries today.
pub const GRAPHS: [&str; 2] = ["resolved", "local"];

/// The advisory lock of the one sequencer ("rdfdelta").
const SEQUENCER: i64 = 0x7264_6664_656c_7461;

fn e(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn pack(lines: &[String]) -> Vec<u8> {
    lines.join("\n").into_bytes()
}

fn unpack(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Lines rendered under [`RESERVED_BASE`] as the tenant at `base` shows them, in canonical
/// order again, since the base is part of what they sort by.
#[must_use]
pub fn for_tenant(lines: &[String], base: &str) -> Vec<String> {
    let base = if base.ends_with('/') {
        base.to_string()
    } else {
        format!("{base}/")
    };
    let from = format!("<{RESERVED_BASE}");
    let to = format!("<{base}");
    let mut out: Vec<String> = lines.iter().map(|l| l.replace(&from, &to)).collect();
    out.sort_unstable();
    out
}

/// Takes out of a delta what a tenant with a list of hosts of its own is not shown (06
/// §4.4): every line about a page on a host `lists` refuses, and the count of an entity's
/// links. What the stream stores has the farm's blocklist applied and no tenant's list, since
/// one delta of a shared entity is every tenant's, so the count in it is not the tenant's;
/// the tenant's dump leaves it out as well.
///
/// A page is known by its type, which comes and goes with it, or by what is said of nothing
/// else: its badges, its language and its site.
// 0026 §3 (A18)
fn take_refused(delta: &mut Delta, lists: &HostLists) {
    if !lists.has_own() {
        return;
    }
    let refused = |iri: &str| lists.refuses(host_and_path(iri).0).is_some();
    let pages: BTreeSet<String> = delta
        .deleted
        .iter()
        .chain(&delta.inserted)
        .filter_map(|l| terms(l))
        .filter(|(_, p, o)| match *p {
            TYPE => *o == Some(ARTICLE),
            IN_LANGUAGE | PART_OF => true,
            p => [wikibase::BADGE, wikibase::WIKI_GROUP]
                .iter()
                .any(|v| v.as_str() == p),
        })
        .map(|(s, _, _)| s)
        .filter(|s| refused(s))
        .map(str::to_string)
        .collect();
    let shown = |l: &String| {
        terms(l).is_none_or(|(s, p, _)| p != wikibase::SITELINKS.as_str() && !pages.contains(s))
    };
    delta.deleted.retain(shown);
    delta.inserted.retain(shown);
}

/// Gives the pages of a delta the titles they have on a tenant with site aliases of its own
/// (06 §4.3). What the stream stores is under the embedded aliases, as the links are, so a
/// page on a host only the tenant has an alias for is there by its path, which the page's
/// IRI gives the title for. A line's reading depends on the line alone, so what is deleted
/// is what was inserted. One of the tenant's own pages has its title there already.
// 0026 §2 (A21)
fn under_aliases(delta: &mut Delta, sites: &SiteRegistry, pages: Option<&Own>) {
    if sites.sites().is_empty() {
        return;
    }
    let own = |host: &str| sites.sites().iter().find(|s| s.host == host);
    for side in [&mut delta.deleted, &mut delta.inserted] {
        let mut titles = Vec::new();
        side.retain(|l| {
            // An entity's own names have a language; a page's has none where its site has
            // no alias.
            let Some((page, NAME, None)) = terms(l).filter(|_| l.ends_with("\" .")) else {
                return true;
            };
            if pages.is_some_and(|p| p.is_address(page)) {
                return true;
            }
            let Some(site) = own(host_and_path(page).0) else {
                return true;
            };
            let scheme = page.split(':').next().unwrap_or_default();
            let Ok(link) = sites.sitelink_at(page, &[scheme]) else {
                return true;
            };
            let page = NamedNode::new_unchecked(page);
            titles.extend(page_title(&page, &link.title, site.language.as_deref()));
            false
        });
        if !titles.is_empty() {
            side.extend(canonical_lines(&titles));
            side.sort_unstable();
        }
    }
}

/// The reference or value node a line is about, if its subject is one: an IRI ending
/// `/reference/{hash}` or `/value/{hash}`, under the instance's base or a provider's.
fn shared_node(line: &str) -> Option<&str> {
    let subject = line.strip_prefix('<')?.split_once('>')?.0;
    let (rest, hash) = subject.rsplit_once('/')?;
    let hex = !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit());
    (hex && (rest.ends_with("/reference") || rest.ends_with("/value"))).then_some(subject)
}

const ABOUT: &str = "http://schema.org/about";
const NAME: &str = "http://schema.org/name";
const PART_OF: &str = "http://schema.org/isPartOf";
const IN_LANGUAGE: &str = "http://schema.org/inLanguage";
const ARTICLE: &str = "http://schema.org/Article";
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// The subject, predicate and object of an N-Triples line with an IRI subject; the object
/// only where it is an IRI.
fn terms(line: &str) -> Option<(&str, &str, Option<&str>)> {
    let (subject, rest) = line.strip_prefix('<')?.split_once("> <")?;
    let (predicate, rest) = rest.split_once("> ")?;
    let object = rest
        .strip_suffix(" .")
        .and_then(|o| o.strip_prefix('<'))
        .and_then(|o| o.strip_suffix('>'));
    Some((subject, predicate, object))
}

/// What a hidden entity's deltas are rewritten with (0032 A20). A sitelink's node is
/// named by the title it links to and a site's is shared by every entity linked there, so
/// neither is ever named: the first goes by what it is about, the second stays.
#[derive(Default)]
struct Retraction {
    /// Patterns for the nodes that are about the entity.
    abouts: BTreeSet<String>,
    /// Subjects that are never named.
    unnamed: BTreeSet<String>,
}

impl Retraction {
    fn learn(&mut self, lines: &[String]) {
        for (subject, predicate, object) in lines.iter().filter_map(|l| terms(l)) {
            if predicate == ABOUT {
                self.unnamed.insert(subject.to_string());
                if let Some(o) = object {
                    self.abouts.insert(retract_about(ABOUT, o));
                }
            } else if predicate == PART_OF {
                self.unnamed.insert(subject.to_string());
                if let Some(o) = object {
                    self.unnamed.insert(o.to_string());
                }
            }
        }
    }

    /// The patterns that take out every subject of `gone` and, of `came`, every subject
    /// but the reference and value nodes, which another entity may show.
    fn patterns(&self, gone: &[String], came: &[String]) -> Vec<String> {
        let mut subjects: BTreeSet<&str> =
            gone.iter().filter_map(|l| terms(l)).map(|t| t.0).collect();
        subjects.extend(
            came.iter()
                .filter(|l| shared_node(l).is_none())
                .filter_map(|l| terms(l))
                .map(|t| t.0),
        );
        let mut out: Vec<String> = self.abouts.iter().cloned().collect();
        out.extend(
            subjects
                .into_iter()
                .filter(|s| !self.unnamed.contains(*s))
                .map(retract_subject),
        );
        out
    }
}

/// Turns the delta that hides an entity (`hidden`, and it showed something) into one
/// without content, and rewrites the
/// deltas the stream stored for the entity before it the same way (0032 A20): each
/// keeps its `seq` and holds patterns for the subjects it touched, so a consumer that
/// reads the range afterwards is sent no triple of the entity, and one that had read it
/// is sent the patterns next.
// 0032 §5 (A20, A21); 02 §6.3.
async fn retract(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
    id: &str,
    hidden: bool,
    shown: &[String],
    delta: &mut Delta,
) -> Result<Vec<String>, String> {
    // With nothing shown there is no pattern to send, and what was stored for the
    // entity is rewritten all the same: an entity that had left the stream before its
    // content was erased still has the rows that said it.
    if !hidden {
        return Ok(Vec::new());
    }
    let rows = cx
        .query(
            "SELECT seq, deleted, inserted, retracted FROM view.rdf_delta
              WHERE tenant = $1 AND graph = $2 AND entity_id = $3
                AND (length(deleted) > 0 OR length(inserted) > 0)
              ORDER BY seq",
            &[&tenant, &graph, &id],
        )
        .await
        .map_err(e)?;
    let side = |r: &tokio_postgres::Row, i: usize| unpack(&r.get::<_, Vec<u8>>(i));
    let mut retraction = Retraction::default();
    retraction.learn(shown);
    for r in &rows {
        retraction.learn(&side(r, 1));
        retraction.learn(&side(r, 2));
    }
    for r in &rows {
        let seq: i64 = r.get(0);
        let mut patterns: BTreeSet<String> = side(r, 3).into_iter().collect();
        patterns.extend(retraction.patterns(&side(r, 1), &side(r, 2)));
        let patterns: Vec<String> = patterns.into_iter().collect();
        cx.execute(
            "UPDATE view.rdf_delta SET deleted = ''::bytea, inserted = ''::bytea, retracted = $2
              WHERE seq = $1",
            &[&seq, &pack(&patterns)],
        )
        .await
        .map_err(e)?;
    }
    let patterns = retraction.patterns(&delta.deleted, &[]);
    delta.deleted.clear();
    Ok(patterns)
}

/// What a tenant's graphs are rendered with.
struct Context {
    tenant: String,
    base: String,
    registry: Registry,
    order: EntityProjection,
    reader: Effective,
}

impl Context {
    async fn load(cx: &PgCx, tenant: &str) -> Result<Option<Self>, String> {
        let base = if tenant.is_empty() {
            RESERVED_BASE.to_string()
        } else {
            let row = cx
                .query_opt(
                    "SELECT config->>'base' FROM view.registry
                      WHERE tenant = '' AND kind = 'tenant' AND code = $1",
                    &[&tenant],
                )
                .await
                .map_err(e)?;
            match row.and_then(|r| r.get::<_, Option<String>>(0)) {
                Some(b) => b,
                None => return Ok(None),
            }
        };
        let registry = registry_for(cx, tenant).await?;
        let slugs: Vec<&str> = registry
            .providers()
            .iter()
            .map(|p| p.slug.as_str())
            .collect();
        let order = EntityProjection::new(&slugs, &registry);
        // The anonymous reader under the tenant's own groups, as a dump evaluates it.
        let mut groups = GroupRegistry::default_registry().clone();
        let rows = cx
            .query(
                "SELECT code, config FROM view.registry
                  WHERE tenant = $1 AND kind = 'group' ORDER BY code",
                &[&tenant],
            )
            .await
            .map_err(e)?;
        for r in rows {
            let name: String = r.get(0);
            let config: serde_json::Value = r.get(1);
            if let Ok(g) = Group::from_config(&name, &config, &groups) {
                let _ = groups.set_group(g);
            }
        }
        let reader = evaluate(
            &Principal::anonymous(),
            &groups,
            GrantRegistry::default_registry(),
        );
        Ok(Some(Self {
            tenant: tenant.to_string(),
            base,
            registry,
            order,
            reader,
        }))
    }

    fn readable(&self, chain: &[scatter_actors::Acl]) -> bool {
        read_decision(&self.reader, chain, Timestamp(now_micros())) == ReadDecision::Readable
    }

    /// Whether an anonymous reader may read the tenant at all: a tenant that is not
    /// public has no stream, as it has no dump (02 §6.4).
    async fn public(&self, cx: &PgCx) -> Result<bool, String> {
        if self.tenant.is_empty() {
            return Ok(true);
        }
        acl_read::tenant_readable(cx, &self.tenant, &self.reader, Timestamp(now_micros())).await
    }
}

/// The public form of one entity on a tenant, per graph, as canonical skolemized lines.
#[derive(Default)]
struct Shown {
    /// Whether any graph holds the entity for the tenant at all.
    exists: bool,
    graphs: BTreeMap<&'static str, Vec<String>>,
    provider: Option<String>,
}

fn lines(triples: &[Triple]) -> Vec<String> {
    let skolem: Vec<Triple> = triples.iter().map(skolemize).collect();
    canonical_lines(&skolem)
}

/// Renders what a dump of the tenant would write for `id` now: the chain of
/// `Walk::entity`, one entity at a time.
async fn render<C: Partitions + PgClient>(
    cx: &C,
    ctx: &Context,
    id: &EntityId,
) -> Result<Shown, String> {
    let mut shown = Shown::default();
    let deleted = cx
        .query_opt(
            "SELECT bool_or(deleted) FROM view.entity
              WHERE tenant IN ($1, '') AND id = $2 HAVING count(*) > 0",
            &[&ctx.tenant, &id.as_str()],
        )
        .await
        .map_err(e)?
        .and_then(|r| r.get::<_, Option<bool>>(0));
    // With the farm's blocklist applied and not the tenant's own list, which the stream is
    // read through ([`take_refused`]).
    let Some(mut current) = read::held(cx, &ctx.order, &ctx.tenant, id).await? else {
        return Ok(shown);
    };
    // The tenant's own pages are named as its dump names them, whose aliases say their
    // language: a change of those begins the stream again.
    let links = cx.link_rules(&ctx.tenant).await?;
    let pages = own_pages::place(cx, &ctx.tenant, &links, &mut current.resolved.entity).await?;
    read::permitted(cx, "", &mut current.resolved.entity).await?;
    shown.exists = true;
    let serving = current.contributions.first().map(|c| c.graph.clone());
    shown.provider = serving
        .as_deref()
        .and_then(|g| g.strip_prefix("mirror/"))
        .map(str::to_string);
    if deleted != Some(false) {
        return Ok(shown);
    }
    // Every graph that contributes to what is published (09 §9.2).
    let held = acl_read::Held::of(&current);
    let chain = acl_read::entity_chain(cx, &ctx.tenant, id.as_str(), &held).await?;
    if !ctx.readable(&chain) {
        return Ok(shown);
    }
    let iris = IriScheme::new(
        Namespaces::with_wiki_path(&ctx.base),
        TriplespaceIris::new(&ctx.registry, KeyedRegistry::default_registry()),
    );
    let hasher = Hasher::local().with_iris(std::sync::Arc::new(
        scatter_wikibase_ids::value_iri::ValueIris::new(
            &ctx.registry,
            Some(&iris.namespaces().entity()),
        ),
    ));

    let mut entity = current.resolved.entity.clone();
    add_derived_terms(&mut entity);
    let page = PageInfo {
        lastrevid: current.lastrevid,
        modified: Some(iso8601(current.modified)),
        ..PageInfo::default()
    };
    let upstream = upstream_nodes(&ctx.registry, &current.upstream_statements(&ctx.registry));
    let own = own_pages::nodes(&mut entity, &pages);
    let sites = |l: &Sitelink| -> Option<SiteFacts> {
        if own.iter().any(|(node, _)| l.url.as_ref() == Some(node)) {
            links.sites.facts(l)
        } else {
            SiteRegistry::default_registry().facts(l)
        }
    };
    let mut triples = Renderer::new(&iris, &hasher, Produce::DUMP_FILE)
        .with_upstream(&upstream)
        .with_sites(&sites)
        .entity(&entity, Some(&page));
    for (node, url) in &own {
        triples.extend(crate::document_page(node, url));
    }
    shown.graphs.insert("resolved", lines(&triples));

    if let Some(local) = current.local() {
        // The chain above named the local graph among the entity's.
        {
            let page = PageInfo {
                lastrevid: current.local_revid,
                ..PageInfo::default()
            };
            let triples = Renderer::new(&iris, &hasher, LOCAL).entity(local, Some(&page));
            shown.graphs.insert("local", lines(&triples));
        }
    }
    Ok(shown)
}

async fn shown_row(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
    id: &str,
) -> Result<Option<(Vec<String>, Option<String>)>, String> {
    Ok(cx
        .query_opt(
            "SELECT triples, provider FROM view.rdf_shown
              WHERE tenant = $1 AND graph = $2 AND entity_id = $3",
            &[&tenant, &graph, &id],
        )
        .await
        .map_err(e)?
        .map(|r| (unpack(&r.get::<_, Vec<u8>>(0)), r.get(1))))
}

async fn store_shown(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
    id: &str,
    provider: Option<&str>,
    new: Option<&[String]>,
) -> Result<(), String> {
    match new {
        Some(new) => cx
            .execute(
                "INSERT INTO view.rdf_shown (tenant, graph, entity_id, provider, triples)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (tenant, graph, entity_id)
                 DO UPDATE SET provider = EXCLUDED.provider, triples = EXCLUDED.triples",
                &[&tenant, &graph, &id, &provider, &pack(new)],
            )
            .await
            .map_err(e)?,
        None => cx
            .execute(
                "DELETE FROM view.rdf_shown
                  WHERE tenant = $1 AND graph = $2 AND entity_id = $3",
                &[&tenant, &graph, &id],
            )
            .await
            .map_err(e)?,
    };
    Ok(())
}

/// Counts the reference and value nodes an entity stopped and started showing, and takes
/// out of `delta.deleted` the triples of a node another entity still shows (0032 A17).
/// A node a tenant's rows drop is kept while a shared row shows it, and one the shared
/// rows drop while any tenant's rows show it: either may leave an orphan node behind,
/// never a missing one.
async fn count_nodes(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
    old: &[String],
    new: &[String],
    delta: &mut Delta,
) -> Result<(), String> {
    let nodes = |ls: &[String]| -> BTreeSet<String> {
        ls.iter()
            .filter_map(|l| shared_node(l))
            .map(str::to_string)
            .collect()
    };
    let (was, is) = (nodes(old), nodes(new));
    let added: Vec<&String> = is.difference(&was).collect();
    let removed: Vec<&String> = was.difference(&is).collect();
    if !added.is_empty() {
        cx.execute(
            "INSERT INTO view.rdf_node (tenant, graph, node, uses)
             SELECT $1, $2, n, 1 FROM unnest($3::text[]) n
             ON CONFLICT (tenant, graph, node) DO UPDATE SET uses = view.rdf_node.uses + 1",
            &[&tenant, &graph, &added],
        )
        .await
        .map_err(e)?;
    }
    if removed.is_empty() {
        return Ok(());
    }
    cx.execute(
        "UPDATE view.rdf_node SET uses = uses - 1
          WHERE tenant = $1 AND graph = $2 AND node = ANY($3)",
        &[&tenant, &graph, &removed],
    )
    .await
    .map_err(e)?;
    cx.execute(
        "DELETE FROM view.rdf_node WHERE tenant = $1 AND graph = $2 AND uses <= 0",
        &[&tenant, &graph],
    )
    .await
    .map_err(e)?;
    let kept: BTreeSet<String> = cx
        .query(
            "SELECT DISTINCT node FROM view.rdf_node
              WHERE graph = $2 AND node = ANY($3)
                AND (tenant = $1 OR tenant = '' OR $1 = '')",
            &[&tenant, &graph, &removed],
        )
        .await
        .map_err(e)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    delta
        .deleted
        .retain(|l| shared_node(l).is_none_or(|n| !kept.contains(n)));
    Ok(())
}

async fn next_seq(cx: &PgCx) -> Result<i64, String> {
    Ok(cx
        .query_one("SELECT nextval('view.rdf_delta_seq')", &[])
        .await
        .map_err(e)?
        .get(0))
}

/// Whether the tenant holds a row of the entity, and whether the shared rows do. The
/// shared stream's own entities are its own.
async fn rows_of(cx: &PgCx, tenant: &str, id: &str) -> Result<(bool, bool), String> {
    if tenant.is_empty() {
        return Ok((true, false));
    }
    let r = cx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.entity WHERE tenant = $1 AND id = $2),
                    EXISTS (SELECT 1 FROM view.entity WHERE tenant = '' AND id = $2)",
            &[&tenant, &id],
        )
        .await
        .map_err(e)?;
    Ok((r.get(0), r.get(1)))
}

/// Closes the tenant's overlay of a shared entity at `seq` where it `follows` the shared
/// row again, and opens one there where it has just stopped doing so.
async fn mark_overlay(
    cx: &PgCx,
    tenant: &str,
    id: &str,
    seq: i64,
    follows: bool,
    opens: bool,
) -> Result<(), String> {
    if follows {
        cx.execute(
            "UPDATE view.rdf_overlay SET to_seq = $3
              WHERE tenant = $1 AND entity_id = $2 AND to_seq IS NULL",
            &[&tenant, &id, &seq],
        )
        .await
        .map_err(e)?;
    } else if opens {
        cx.execute(
            "INSERT INTO view.rdf_overlay (tenant, entity_id, from_seq)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            &[&tenant, &id, &seq],
        )
        .await
        .map_err(e)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // one per column
async fn store_delta(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
    provider: Option<&str>,
    id: &str,
    version: Option<i64>,
    delta: &Delta,
    retracted: &[String],
    txn: i64,
    seq: i64,
) -> Result<(), String> {
    cx.execute(
        "INSERT INTO view.rdf_delta
           (seq, tenant, graph, provider, entity_id, resolved_version, deleted, inserted, txn,
            retracted)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        &[
            &seq,
            &tenant,
            &graph,
            &provider,
            &id,
            &version,
            &pack(&delta.deleted),
            &pack(&delta.inserted),
            &txn,
            &pack(retracted),
        ],
    )
    .await
    .map_err(e)?;
    Ok(())
}

/// The entity an ID names, if the stream can hold it: the queue has no work for an ID that no
/// index can hold (03 §4.3), and nothing is recorded of it.
fn streamed(id: &str) -> Option<EntityId> {
    EntityId::parse(id).ok().filter(|_| indexable(&[id]))
}

/// Records what one entity shows now, and stores the delta from what it showed. With
/// `withdrawn`, the entity is taken to show nothing and to be hidden, whatever it would
/// render: it leaves the stream without its content, as a hidden entity does, for the
/// erasure that has just taken some of that content ([`erased`]).
async fn apply_entity(
    cx: &PgCx,
    ctx: &Context,
    change: &Change,
    withdrawn: bool,
) -> Result<usize, String> {
    let Some(id) = streamed(&change.entity_id) else {
        return Ok(0);
    };
    let now = if withdrawn {
        Shown {
            exists: true,
            ..Shown::default()
        }
    } else {
        render(cx, ctx, &id).await?
    };
    apply_shown(cx, ctx, change, &id, now).await
}

/// [`apply_entity`], given what the entity shows now.
async fn apply_shown(
    cx: &PgCx,
    ctx: &Context,
    change: &Change,
    id: &EntityId,
    now: Shown,
) -> Result<usize, String> {
    let tenant = ctx.tenant.as_str();
    // On a tenant, an entity it holds no row of is the shared row's, unless the tenant
    // hides it: then, as when it overlays it, its own deltas stand in the shared ones'
    // place (08 §10.5).
    let (own, shared) = rows_of(cx, tenant, id.as_str()).await?;
    let hidden = now.exists && now.graphs.is_empty();
    let follows = shared && !own && !hidden;
    let version: Option<i64> = cx
        .query_opt(
            "SELECT resolved_version FROM view.entity
              WHERE tenant IN ($1, '') AND id = $2 ORDER BY tenant DESC LIMIT 1",
            &[&tenant, &id.as_str()],
        )
        .await
        .map_err(e)?
        .and_then(|r| r.get(0));

    let mut written = 0;
    for graph in GRAPHS {
        let was = shown_row(cx, tenant, graph, id.as_str()).await?;
        let shared_was = if shared && graph == "resolved" {
            shown_row(cx, "", graph, id.as_str())
                .await?
                .map(|(l, _)| for_tenant(&l, &ctx.base))
        } else {
            None
        };
        let (old, new): (Vec<String>, Option<Vec<String>>) = if follows {
            // The overlay is gone: back to what the shared stream shows, whose later
            // deltas carry it on from here.
            match &was {
                Some((l, _)) => (l.clone(), None),
                None => continue,
            }
        } else {
            let old = was
                .as_ref()
                .map(|(l, _)| l)
                .or(shared_was.as_ref())
                .cloned()
                .unwrap_or_default();
            (
                old,
                Some(now.graphs.get(graph).cloned().unwrap_or_default()),
            )
        };
        let target = match &new {
            Some(n) => n.clone(),
            None => shared_was.clone().unwrap_or_default(),
        };
        let mut delta = diff(&old, &target);
        // An overlay's own nodes are counted on the tenant; the shared row's stay the
        // shared stream's.
        let counted_old = if was.is_some() { old.as_slice() } else { &[] };
        let counted_new = new.as_deref().unwrap_or(&[]);
        count_nodes(cx, tenant, graph, counted_old, counted_new, &mut delta).await?;
        // A hidden entity leaves without its content, here and in what was stored.
        let retracted = retract(cx, tenant, graph, id.as_str(), hidden, &old, &mut delta).await?;

        let seq = next_seq(cx).await?;
        if !tenant.is_empty() && shared && graph == "resolved" {
            mark_overlay(cx, tenant, id.as_str(), seq, follows, was.is_none()).await?;
        }
        let keep = match &new {
            // Nothing to hold for a graph the entity is not in, unless the row is what
            // marks a hidden shared entity as the tenant's own.
            Some(n) if n.is_empty() && !(shared && graph == "resolved") => None,
            Some(n) => Some(n.as_slice()),
            None => None,
        };
        store_shown(
            cx,
            tenant,
            graph,
            id.as_str(),
            now.provider.as_deref(),
            keep,
        )
        .await?;
        if delta.is_empty() && retracted.is_empty() {
            continue;
        }
        let provider = if tenant.is_empty() {
            now.provider
                .clone()
                .or_else(|| was.as_ref().and_then(|(_, p)| p.clone()))
        } else {
            None
        };
        store_delta(
            cx,
            tenant,
            graph,
            provider.as_deref(),
            id.as_str(),
            version,
            &delta,
            &retracted,
            change.txn,
            seq,
        )
        .await?;
        written += 1;
    }
    Ok(written)
}

/// How many entities a fill records in one unit of work, by default.
pub const FILL_BATCH: i64 = 1000;

static FILL_BATCH_NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(FILL_BATCH);

/// Sets how many entities a fill records in one unit of work, for the process: a test's
/// way to a fill of several batches over a handful of entities.
pub fn set_fill_batch(entities: i64) {
    FILL_BATCH_NOW.store(entities.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// Records what one entity shows now, with no delta: a fill's step. `again` is for an
/// entity the fill has already recorded and that changed since, whose earlier record is
/// replaced.
async fn fill_entity(
    cx: &PgCx,
    ctx: &Context,
    raw: &str,
    start: i64,
    again: bool,
) -> Result<bool, String> {
    let tenant = ctx.tenant.as_str();
    let Some(id) = streamed(raw) else {
        return Ok(false);
    };
    let now = render(cx, ctx, &id).await?;
    let (own, shared) = rows_of(cx, tenant, raw).await?;
    // A shared entity the tenant holds no row of is the shared stream's, unless the
    // tenant hides it: then the tenant overlays it with nothing, as when a change of it
    // is applied ([`apply_shown`]; 08 §10.5; 0032 A25).
    let hidden = now.exists && now.graphs.is_empty();
    let follows = !tenant.is_empty() && shared && !own && !hidden;
    let overlays = !tenant.is_empty() && shared && (own || hidden);
    if again {
        cx.execute(
            "DELETE FROM view.rdf_overlay WHERE tenant = $1 AND entity_id = $2",
            &[&tenant, &raw],
        )
        .await
        .map_err(e)?;
    }
    if follows {
        // Nothing of it is the tenant's to record.
        if again {
            for graph in GRAPHS {
                store_shown(cx, tenant, graph, raw, None, None).await?;
            }
        }
        return Ok(false);
    }
    if overlays {
        cx.execute(
            "INSERT INTO view.rdf_overlay (tenant, entity_id, from_seq) VALUES ($1, $2, $3)",
            &[&tenant, &raw, &start],
        )
        .await
        .map_err(e)?;
    }
    for graph in GRAPHS {
        let new = now.graphs.get(graph).cloned().unwrap_or_default();
        let old = if again {
            shown_row(cx, tenant, graph, raw)
                .await?
                .map(|(l, _)| l)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let keep = !new.is_empty() || (overlays && graph == "resolved");
        if !keep && old.is_empty() && !again {
            continue;
        }
        let mut none = Delta::default();
        count_nodes(cx, tenant, graph, &old, &new, &mut none).await?;
        store_shown(
            cx,
            tenant,
            graph,
            raw,
            now.provider.as_deref(),
            keep.then_some(new.as_slice()),
        )
        .await?;
    }
    Ok(true)
}

/// One batch of a fill (0032 A15, A19): records what the next entities of the tenant
/// show, with no deltas, and what the entities in `changed` show where the fill had
/// already recorded them. The first batch empties what the stream stored for the tenant;
/// the last starts the tenant's epoch where the fill began. A batch that is not the last
/// queues the next, so each is a unit of work of its own and a large mirror's fill
/// commits as it goes.
async fn fill(
    cx: &PgCx,
    ctx: &Context,
    at: Option<String>,
    start: Option<i64>,
    shared: bool,
    changed: &[String],
) -> Result<usize, String> {
    let tenant = ctx.tenant.as_str();
    let (at, start, shared) = if let (Some(at), Some(start)) = (at, start) {
        (at, start, shared)
    } else {
        for statement in CLEAR {
            cx.execute(statement, &[&tenant]).await.map_err(e)?;
        }
        (String::new(), next_seq(cx).await?, false)
    };
    let mut n = 0;
    // What changed behind the fill is recorded again; what changed ahead of it is read
    // when the fill gets there. In the second pass every entity the tenant holds a row
    // of is behind it.
    let behind: Vec<String> = cx
        .query(
            "SELECT DISTINCT x FROM unnest($1::text[]) x
              WHERE (x <= $2 AND $2 <> '')
                 OR ($3 AND EXISTS (SELECT 1 FROM view.entity o
                                     WHERE o.tenant = $4 AND o.id = x))",
            &[&changed, &at, &shared, &tenant],
        )
        .await
        .map_err(e)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    for raw in &behind {
        n += usize::from(fill_entity(cx, ctx, raw, start, true).await?);
    }
    let batch = FILL_BATCH_NOW.load(std::sync::atomic::Ordering::Relaxed);
    let hides = hides_shared(cx, ctx).await?;
    if shared && hides.is_none() {
        return finish_fill(cx, tenant, start).await.map(|()| n);
    }
    let ids = fill_ids(cx, tenant, &at, batch, hides.as_ref().filter(|_| shared)).await?;
    for raw in &ids {
        // In the second pass an entity may have been recorded already, as one that
        // changed behind the first.
        n += usize::from(fill_entity(cx, ctx, raw, start, shared).await?);
    }
    let last = i64::try_from(ids.len()).unwrap_or(i64::MAX) < batch;
    // The first pass ends where the second begins, if the tenant hides anything.
    let (done, at, shared) = match (last, shared) {
        (true, false) if hides.is_some() => (false, Some(String::new()), true),
        (true, _) => (true, None, shared),
        (false, _) => (false, ids.last().cloned(), shared),
    };
    if done {
        finish_fill(cx, tenant, start).await?;
    } else {
        cx.execute(
            "UPDATE ops.tenant_epoch
                SET filled = false, fill_at = $2, fill_start = $3, fill_shared = $4
              WHERE tenant = $1",
            &[&tenant, &at, &start, &shared],
        )
        .await
        .map_err(e)?;
        cx.execute(
            "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
             VALUES ($1, $2, 0, 0, $3)",
            &[&CONSUMER, &tenant, &FILL_KEY],
        )
        .await
        .map_err(e)?;
    }
    Ok(n)
}

/// The hidden IDs, types and graphs of a tenant's index, as parameters.
type Hides = (Vec<String>, Vec<String>, Vec<String>);

/// What the tenant hides of entities from the stream's reader, for a fill's second pass;
/// `None` for the shared stream and for a tenant that hides no entity.
async fn hides_shared(cx: &PgCx, ctx: &Context) -> Result<Option<Hides>, String> {
    if ctx.tenant.is_empty() {
        return Ok(None);
    }
    let index = acl_read::hidden(cx, &ctx.tenant, &ctx.reader, Timestamp(now_micros())).await?;
    let (ids, types, graphs) = (index.entity_ids(), index.entity_types(), index.graph_list());
    Ok(
        (!ids.is_empty() || !types.is_empty() || !graphs.is_empty())
            .then_some((ids, types, graphs)),
    )
}

/// The next entities of a fill after `at`: the tenant's own in the first pass, and with
/// `hides` the second pass's (0032 A25), the shared entities the tenant hides and holds
/// no row of, which the first pass does not meet. Without the second a fill, which
/// empties the tenant's overlays, would leave their shared deltas in the tenant's stream.
/// The index names candidates; [`fill_entity`] decides each by its chain.
async fn fill_ids(
    cx: &PgCx,
    tenant: &str,
    at: &str,
    batch: i64,
    hides: Option<&Hides>,
) -> Result<Vec<String>, String> {
    let rows = if let Some((ids, types, graphs)) = hides {
        cx.query(
            &format!(
                "SELECT e.id FROM view.entity e
                  WHERE e.tenant = '' AND e.id > $2 AND NOT e.deleted
                    AND NOT ({})
                    AND NOT EXISTS (SELECT 1 FROM view.entity o
                                     WHERE o.tenant = $1 AND o.id = e.id)
                  ORDER BY e.id LIMIT $6",
                triplespace_projections::queries::entities::readable("e", "$3", "$4", "$5")
            ),
            &[&tenant, &at, ids, types, graphs, &batch],
        )
        .await
    } else {
        cx.query(
            "SELECT id FROM view.entity WHERE tenant = $1 AND id > $2 ORDER BY id LIMIT $3",
            &[&tenant, &at, &batch],
        )
        .await
    };
    Ok(rows.map_err(e)?.iter().map(|r| r.get(0)).collect())
}

/// Ends a fill: the tenant's epoch begins where the fill did. This is the one place an epoch
/// begins, and its number is the clock in microseconds, or one past the old where that is
/// ahead, as the L0 epoch's is ([`triplespace_projections::common::bump_l0_epoch`]): so no
/// stream repeats an epoch that readers hold positions in, neither that of a restored
/// database, whose original may have begun others since the backup, nor that of a tenant made
/// again under the slug of an erased one.
// 0032 §6 (A29)
async fn finish_fill(cx: &PgCx, tenant: &str, start: i64) -> Result<(), String> {
    cx.execute(
        "UPDATE ops.tenant_epoch
            SET epoch = greatest(epoch + 1, (extract(epoch FROM clock_timestamp()) * 1000000)::bigint),
                filled = true, rendering_version = $2, horizon = $3,
                fill_at = NULL, fill_start = NULL, fill_shared = false
          WHERE tenant = $1",
        &[&tenant, &RENDERING_VERSION, &start],
    )
    .await
    .map_err(e)?;
    Ok(())
}

/// Takes entities whose content an erasure has just taken, or a `read` restriction has
/// just hidden, out of a tenant's stream, in the unit of work of the one or the other (02
/// §6.3; 0032 A23; 03 §9.10; 0126 A51): for each, every delta the stream stored for it
/// loses its two sides and holds patterns, what the stream last showed of it is
/// forgotten, and a delta of patterns is stored, so that no row of the stream holds an
/// erased or hidden triple once that commits and a consumer that had read one is told to
/// drop the entity. Nothing of what was taken is written, on either side of any delta. The composition an erasure made, or the dispatch of a hiding, has queued
/// the entity for the consumer, which then finds that the stream shows nothing of it and
/// inserts its whole public form, as for an entity restored: nothing for an entity that
/// is itself hidden. `tenant` is `""` for the shared stream.
///
/// Returns the deltas written; none for a tenant with no stream, one that is loading or
/// filling (the fill records what every entity shows afterwards and keeps no delta from
/// before it).
///
/// # Errors
///
/// The database's, as text.
// 0032 §5 (A23): the entity's rows; the metadata graph's are not built.
pub async fn erased(cx: &PgCx, tenant: &str, ids: &[String]) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    // The sequencer's lock, as the consumer takes it: this writes `seq`.
    cx.execute("SELECT pg_advisory_xact_lock($1)", &[&SEQUENCER])
        .await
        .map_err(e)?;
    let state = cx
        .query_opt(
            "SELECT filled, rendering_version, loading FROM ops.tenant_epoch
              WHERE tenant = $1 AND enabled FOR UPDATE",
            &[&tenant],
        )
        .await
        .map_err(e)?;
    let Some(state) = state else {
        return Ok(0);
    };
    if state.get::<_, bool>(2)
        || !state.get::<_, bool>(0)
        || state.get::<_, i32>(1) != RENDERING_VERSION
    {
        return Ok(0);
    }
    let Some(ctx) = Context::load(cx, tenant).await? else {
        return Ok(0);
    };
    // A tenant an anonymous reader may not read is not skipped: its stream is not
    // written while it is private, and still holds what it stored while it was public.
    let txn: i64 = cx
        .query_one("SELECT pg_current_xact_id()::text::bigint", &[])
        .await
        .map_err(e)?
        .get(0);
    let mut n = 0;
    for id in ids {
        let change = Change {
            txn,
            entity_id: id.clone(),
        };
        n += apply_entity(cx, &ctx, &change, true).await?;
    }
    Ok(n)
}

/// [`erased`] for a shared entity taken down in a mirror partition (01 §5.4): the shared
/// stream, and each tenant whose own rows of the stream hold the entity, since a tenant
/// that overlays it showed the mirror's content with its own.
///
/// # Errors
///
/// The database's, as text.
pub async fn erased_shared(cx: &PgCx, id: &str) -> Result<usize, String> {
    let rows = cx
        .query(
            "SELECT tenant FROM view.rdf_shown WHERE entity_id = $1 AND tenant <> ''
             UNION
             SELECT tenant FROM view.rdf_delta WHERE entity_id = $1 AND tenant <> ''
             ORDER BY 1",
            &[&id],
        )
        .await
        .map_err(e)?;
    let mut n = erased(cx, "", &[id.to_string()]).await?;
    for r in rows {
        let tenant: String = r.get(0);
        n += erased(cx, &tenant, &[id.to_string()]).await?;
    }
    Ok(n)
}

/// The delta consumer (0032 §2).
pub struct DeltaConsumer;

impl<B: Backend<Cx = PgCx>> Consumer<B> for DeltaConsumer {
    fn name(&self) -> &'static str {
        CONSUMER
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        tenant: &'a str,
        keys: &'a [String],
    ) -> BoxFuture<'a, Result<usize, String>> {
        Box::pin(async move {
            let cx = &*cx;
            // One sequencer: whoever writes `seq` holds this until it commits, so no row
            // with a lower `seq` commits after one with a higher (03 §4.11).
            cx.execute("SELECT pg_advisory_xact_lock($1)", &[&SEQUENCER])
                .await
                .map_err(e)?;
            let state = cx
                .query_opt(
                    "SELECT filled, rendering_version, loading, fill_at, fill_start, fill_shared
                       FROM ops.tenant_epoch
                      WHERE tenant = $1 AND enabled FOR UPDATE",
                    &[&tenant],
                )
                .await
                .map_err(e)?;
            let Some(state) = state else {
                return Ok(0);
            };
            // 0032 §2 (A18, A19): a load has the stream off; its end queues the
            // fill that covers whatever was queued before it began.
            if state.get::<_, bool>(2) {
                return Ok(0);
            }
            let Some(ctx) = Context::load(cx, tenant).await? else {
                return Ok(0);
            };
            if !ctx.public(cx).await? {
                return Ok(0);
            }
            let filled: bool = state.get(0);
            let version: i32 = state.get(1);
            if !filled || version != RENDERING_VERSION {
                // A fill reads every entity as it stands, a batch to a unit of work; an
                // entity that changes behind it is recorded again, without a delta.
                let changed: Vec<String> = keys
                    .iter()
                    .filter_map(|k| Change::parse(k))
                    .filter(|c| c.entity_id != "*")
                    .map(|c| c.entity_id)
                    .collect();
                // A rendering that changed under a stream that was filled starts over.
                let (at, start, shared) = if filled {
                    (None, None, false)
                } else {
                    (state.get(3), state.get(4), state.get(5))
                };
                return fill(cx, &ctx, at, start, shared, &changed).await;
            }
            // One transaction's changes together and in the order they were queued, each
            // entity once, so that an edit's deltas are contiguous in `seq`.
            let mut changes: Vec<Change> = Vec::new();
            for change in keys.iter().filter_map(|k| Change::parse(k)) {
                if change.entity_id == "*" {
                    continue;
                }
                changes.retain(|c| c.entity_id != change.entity_id);
                changes.push(change);
            }
            let mut order: Vec<i64> = Vec::new();
            for c in &changes {
                if !order.contains(&c.txn) {
                    order.push(c.txn);
                }
            }
            let mut n = 0;
            for txn in order {
                for change in changes.iter().filter(|c| c.txn == txn) {
                    n += apply_entity(cx, &ctx, change, false).await?;
                }
            }
            Ok(n)
        })
    }
}

/// Brings `ops.tenant_epoch` in line with the `updates.enabled` setting of every tenant
/// (02 §6.2): a tenant whose stream was turned on gets its row and a queued fill, with the
/// shared stream's beside it; one whose stream was turned off stops queueing work and
/// drops what it stored. Returns the tenants whose state changed.
///
/// # Errors
///
/// The database's.
pub async fn reconcile<C: PgClient>(client: &C) -> Result<Vec<String>, String> {
    let rows = client
        .query(
            "SELECT t.code,
                    coalesce(
                      (SELECT coalesce(s.config->'record'->'value', s.config->'value')
                         FROM view.registry s
                        WHERE s.tenant = t.code AND s.kind = 'site' AND s.code = 'updates.enabled'),
                      (SELECT coalesce(d.config->'record'->'value', d.config->'value')
                         FROM view.registry d
                        WHERE d.tenant = '' AND d.kind = 'template'
                          AND d.code = 'site:updates.enabled'),
                      'false'::jsonb) = 'true'::jsonb,
                    (SELECT enabled FROM ops.tenant_epoch x WHERE x.tenant = t.code)
               FROM view.registry t
              WHERE t.tenant = '' AND t.kind = 'tenant'
                AND NOT EXISTS (SELECT 1 FROM ops.rebuild)",
            &[],
        )
        .await
        .map_err(e)?;
    if rows.is_empty() {
        // A rebuild has emptied the views, and what they say of a setting it has not come to
        // would turn off a stream that is on (0013 A133).
        return Ok(Vec::new());
    }
    let mut changed = Vec::new();
    let mut any_on = false;
    for r in &rows {
        let tenant: String = r.get(0);
        let want: bool = r.get(1);
        let have: Option<bool> = r.get(2);
        any_on |= want;
        if want != have.unwrap_or(false) {
            set_enabled(client, &tenant, want).await?;
            changed.push(tenant);
        }
    }
    let shared: Option<bool> = client
        .query_opt(
            "SELECT enabled FROM ops.tenant_epoch WHERE tenant = ''",
            &[],
        )
        .await
        .map_err(e)?
        .map(|r| r.get(0));
    if any_on != shared.unwrap_or(false) {
        set_enabled(client, "", any_on).await?;
        changed.push(String::new());
    }
    Ok(changed)
}

/// Turns one tenant's stream on or off, whatever its setting says; [`reconcile`] is what
/// follows the setting.
///
/// # Errors
///
/// The database's.
pub async fn set_enabled<C: PgClient>(client: &C, tenant: &str, on: bool) -> Result<(), String> {
    if on {
        client
            .execute(
                "INSERT INTO ops.tenant_epoch (tenant, rendering_version, enabled, filled)
                 VALUES ($1, $2, true, false)
                 ON CONFLICT (tenant) DO UPDATE
                   SET enabled = true, filled = false, loading = false,
                       fill_at = NULL, fill_start = NULL",
                &[&tenant, &RENDERING_VERSION],
            )
            .await
            .map_err(e)?;
        client
            .execute(
                "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
                 VALUES ($1, $2, 0, 0, $3)",
                &[&CONSUMER, &tenant, &FILL_KEY],
            )
            .await
            .map_err(e)?;
    } else {
        client
            .execute(
                "UPDATE ops.tenant_epoch
                    SET enabled = false, filled = false, loading = false,
                        fill_at = NULL, fill_start = NULL
                  WHERE tenant = $1",
                &[&tenant],
            )
            .await
            .map_err(e)?;
        for statement in CLEAR {
            client.execute(statement, &[&tenant]).await.map_err(e)?;
        }
    }
    Ok(())
}

/// The statements that empty a tenant's stream: its deltas, what it was shown, its nodes
/// and its overlays.
const CLEAR: [&str; 4] = [
    "DELETE FROM view.rdf_delta WHERE tenant = $1",
    "DELETE FROM view.rdf_shown WHERE tenant = $1",
    "DELETE FROM view.rdf_node WHERE tenant = $1",
    "DELETE FROM view.rdf_overlay WHERE tenant = $1",
];

/// The retention sweep (03 §4.11): deletes each stream's deltas older than its tenant's
/// `updates.retention` (the instance's default for the shared stream; thirty days where
/// neither says), and moves the stream's horizon past what it deleted. Returns the rows
/// deleted.
///
/// # Errors
///
/// The database's.
pub async fn sweep<C: PgClient>(client: &C) -> Result<u64, String> {
    let rows = client
        .query(
            "SELECT t.tenant,
                    coalesce(
                      (SELECT coalesce(s.config->'record'->>'value', s.config->>'value')
                         FROM view.registry s
                        WHERE s.tenant = t.tenant AND s.tenant <> '' AND s.kind = 'site'
                          AND s.code = 'updates.retention'),
                      (SELECT coalesce(d.config->'record'->>'value', d.config->>'value')
                         FROM view.registry d
                        WHERE d.tenant = '' AND d.kind = 'template'
                          AND d.code = 'site:updates.retention'),
                      'P30D')
               FROM ops.tenant_epoch t WHERE t.enabled",
            &[],
        )
        .await
        .map_err(e)?;
    let mut n = 0;
    for r in &rows {
        let (tenant, retention): (String, String) = (r.get(0), r.get(1));
        n += sweep_tenant(client, &tenant, &retention).await?;
    }
    Ok(n)
}

/// Deletes one stream's deltas older than `retention`, an ISO 8601 duration.
///
/// # Errors
///
/// The database's, a malformed duration among them.
pub async fn sweep_tenant<C: PgClient>(
    client: &C,
    tenant: &str,
    retention: &str,
) -> Result<u64, String> {
    let row = client
        .query_one(
            "WITH gone AS (
               DELETE FROM view.rdf_delta
                WHERE tenant = $1 AND time < now() - $2::text::interval RETURNING seq)
             SELECT count(*), max(seq) FROM gone",
            &[&tenant, &retention],
        )
        .await
        .map_err(e)?;
    let n: i64 = row.get(0);
    if let Some(last) = row.get::<_, Option<i64>>(1) {
        // A shared delta is part of every tenant's stream.
        client
            .execute(
                "UPDATE ops.tenant_epoch SET horizon = greatest(horizon, $2)
                  WHERE tenant = $1 OR $1 = ''",
                &[&tenant, &last],
            )
            .await
            .map_err(e)?;
    }
    Ok(u64::try_from(n).unwrap_or(0))
}

/// A position in a tenant's stream, `{epoch}:{seq}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// The tenant's epoch: when it began, in microseconds since 1970, or a small number where
    /// it began before epochs were taken from the clock (0032 A29). A cursor is good against
    /// the same epoch alone, and nothing orders them.
    pub epoch: i64,
    /// The last `seq` applied.
    pub seq: i64,
}

impl Cursor {
    /// Reads `{epoch}:{seq}`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let (epoch, seq) = s.split_once(':')?;
        Some(Self {
            epoch: epoch.parse().ok()?,
            seq: seq.parse().ok()?,
        })
    }
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.epoch, self.seq)
    }
}

/// Where a tenant's stream stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The newest position: a dump taken now continues from it.
    pub cursor: Cursor,
    /// The `seq` before which the stream cannot be resumed.
    pub horizon: i64,
}

/// The head of a tenant's stream; `None` while it is off or has not recorded its graphs
/// yet. The head is the last delta stored, whoever's it was: `seq` order is commit order,
/// so within one snapshot no delta below it is missing, and a dump that reads it in its
/// own snapshot holds the effect of every delta up to it. A dump taken while work is
/// queued also holds changes whose deltas come later; applying those is harmless, since
/// both operations are set operations (02 §6.4).
///
/// # Errors
///
/// The database's.
pub async fn head<C: PgClient>(client: &C, tenant: &str) -> Result<Option<Head>, String> {
    let row = client
        .query_opt(
            "SELECT t.epoch, t.horizon,
                    greatest(t.horizon, coalesce((SELECT max(seq) FROM view.rdf_delta), 0))
               FROM ops.tenant_epoch t
              WHERE t.tenant = $1 AND t.enabled AND t.filled
                AND (t.tenant = '' OR EXISTS (
                      SELECT 1 FROM ops.tenant_epoch s
                       WHERE s.tenant = '' AND (s.filled OR NOT s.enabled)))",
            &[&tenant],
        )
        .await
        .map_err(e)?;
    Ok(row.map(|r| Head {
        cursor: Cursor {
            epoch: r.get(0),
            seq: r.get(2),
        },
        horizon: r.get(1),
    }))
}

/// One event of a stream: the deltas of one composing transaction (03 §4.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The `seq` of its last delta: the cursor after it.
    pub seq: i64,
    /// The composing transaction.
    pub txn: i64,
    /// When its last delta was stored, as Postgres writes a timestamp.
    pub time: String,
    /// The entities it changed, in order, each once.
    pub entities: Vec<String>,
    /// Its deltas, `(graph, delta)`, in `seq` order.
    pub parts: Vec<(String, Delta)>,
    /// What it takes out without naming the triples, `(graph, patterns)`, in `seq`
    /// order: each pattern is one `DELETE WHERE`, applied before the deltas (0032 A20).
    pub retracted: Vec<(String, Vec<String>)>,
}

impl Event {
    /// The event as one SPARQL Update request (02 §6.4). With one graph subscribed its
    /// triples carry no `GRAPH` clause; with more, each is in `{base}graph/{name}`.
    #[must_use]
    pub fn request(&self, base: &str, graphs: &[String]) -> String {
        let base = if base.ends_with('/') {
            base.to_string()
        } else {
            format!("{base}/")
        };
        let iris: Vec<String> = self
            .parts
            .iter()
            .map(|(g, _)| format!("{base}graph/{g}"))
            .collect();
        let parts: Vec<GraphDelta<'_>> = self
            .parts
            .iter()
            .zip(&iris)
            .map(|((_, delta), iri)| GraphDelta {
                graph: (graphs.len() > 1).then_some(iri.as_str()),
                delta,
            })
            .collect();
        let mut requests: Vec<String> = self
            .retracted
            .iter()
            .map(|(g, patterns)| {
                let iri = format!("{base}graph/{g}");
                retract_request((graphs.len() > 1).then_some(iri.as_str()), patterns)
            })
            .collect();
        requests.push(update_request(&parts));
        requests.retain(|r| !r.is_empty());
        requests.join(" ;\n")
    }
}

/// The events of a tenant's stream after `from`, oldest first: at most `limit` deltas,
/// and always whole events (0032 §4). A shared delta is given under the
/// tenant's `base`, and left out over the spans in which the tenant overlaid its entity. No
/// delta says anything of a page the tenant's own list of hosts refuses (06 §4.4).
///
/// # Errors
///
/// The database's.
pub async fn events<C: PgClient>(
    client: &C,
    tenant: &str,
    base: &str,
    graphs: &[String],
    from: i64,
    limit: i64,
) -> Result<Vec<Event>, String> {
    const SELECT: &str = "SELECT d.seq, d.tenant, d.graph, d.entity_id, d.txn, d.time::text,
                                 d.deleted, d.inserted, d.retracted
                            FROM view.rdf_delta d
                           WHERE d.graph = ANY($2)
                             AND (d.tenant = $1 OR (d.tenant = '' AND NOT EXISTS (
                                   SELECT 1 FROM view.rdf_overlay o
                                    WHERE o.tenant = $1 AND o.entity_id = d.entity_id
                                      AND o.from_seq <= d.seq
                                      AND (o.to_seq IS NULL OR d.seq < o.to_seq))))";
    let mut rows = client
        .query(
            &format!("{SELECT} AND d.seq > $3 ORDER BY d.seq LIMIT $4"),
            &[&tenant, &graphs, &from, &limit],
        )
        .await
        .map_err(e)?;
    // The rest of the last event, where the limit fell inside it.
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) >= limit
        && let Some(last) = rows.last()
    {
        let (seq, txn): (i64, i64) = (last.get(0), last.get(4));
        let more = client
            .query(
                &format!(
                    "{SELECT} AND d.seq > $3 AND d.txn = $4
                       AND NOT EXISTS (SELECT 1 FROM view.rdf_delta x
                                        WHERE x.seq > $3 AND x.seq < d.seq AND x.txn <> $4
                                          AND (x.tenant = $1 OR x.tenant = ''))
                     ORDER BY d.seq"
                ),
                &[&tenant, &graphs, &seq, &txn],
            )
            .await
            .map_err(e)?;
        rows.extend(more);
    }
    let links = link_hosts::of(client, tenant).await?;
    let mut out: Vec<Event> = Vec::new();
    for r in &rows {
        let row_tenant: String = r.get(1);
        let entity: Option<String> = r.get(3);
        let txn: i64 = r.get(4);
        let side = |i: usize| {
            let l = unpack(&r.get::<_, Vec<u8>>(i));
            if row_tenant.is_empty() {
                for_tenant(&l, base)
            } else {
                l
            }
        };
        let mut delta = Delta {
            deleted: side(6),
            inserted: side(7),
        };
        // A source graph is given as it is (06 §4.4).
        if r.get::<_, &str>(2) == "resolved" {
            take_refused(&mut delta, &links.lists);
            under_aliases(&mut delta, &links.sites, links.own.as_ref());
        }
        let retracted = side(8);
        if out.last().is_none_or(|ev| ev.txn != txn) {
            out.push(Event {
                seq: 0,
                txn,
                time: String::new(),
                entities: Vec::new(),
                parts: Vec::new(),
                retracted: Vec::new(),
            });
        }
        let Some(ev) = out.last_mut() else { continue };
        ev.seq = r.get(0);
        ev.time = r.get(5);
        if let Some(id) = entity
            && !ev.entities.contains(&id)
        {
            ev.entities.push(id);
        }
        if !retracted.is_empty() {
            ev.retracted.push((r.get(2), retracted));
        }
        ev.parts.push((r.get(2), delta));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 08 §10.5: a shared delta is read under the reading tenant's base.
    #[test]
    fn a_shared_line_takes_the_tenants_base() {
        let shared = vec![
            "<http://www.wikidata.org/entity/Q42> <http://schema.org/name> \"https://tenant.invalid/\" ."
                .to_string(),
            "<https://tenant.invalid/wiki/Special:EntityData/WDQ42> <http://schema.org/about> <http://www.wikidata.org/entity/Q42> ."
                .to_string(),
        ];
        let got = for_tenant(&shared, "https://librarybase.org");
        assert_eq!(
            got[1],
            "<https://librarybase.org/wiki/Special:EntityData/WDQ42> <http://schema.org/about> <http://www.wikidata.org/entity/Q42> ."
        );
        // A literal that happens to hold the reserved base is not an IRI and stays.
        assert!(got[0].ends_with("\"https://tenant.invalid/\" ."));
    }

    // 06 §4.4; 0026 A18: a shared delta says nothing to a wiki of a page its own list
    // refuses, and still names the entity, whose own IRI may be on a refused host.
    #[test]
    fn a_delta_leaves_out_what_the_list_refuses() {
        const WD: &str = "<http://www.wikidata.org/entity/Q42>";
        let all = |host: &str| {
            let page = format!("<https://{host}/wiki/X>");
            vec![
                format!("{page} <{TYPE}> <{ARTICLE}> ."),
                format!("{page} <{ABOUT}> {WD} ."),
                format!("{page} <http://schema.org/name> \"X\"@en ."),
                format!("{page} <{PART_OF}> <https://{host}/> ."),
                format!(
                    "<https://{host}/> <{}> \"wikipedia\" .",
                    wikibase::WIKI_GROUP.as_str()
                ),
            ]
        };
        let entity = [
            format!("<https://wiki.example/wiki/Special:EntityData/WDQ42> <{ABOUT}> {WD} ."),
            format!("{WD} <http://schema.org/name> \"Douglas Adams\"@en ."),
        ];
        let count = format!("{WD} <{}> \"2\" .", wikibase::SITELINKS.as_str());
        let badge = format!(
            "<https://de.wikipedia.org/wiki/Y> <{}> <http://www.wikidata.org/entity/Q17437796> .",
            wikibase::BADGE.as_str()
        );
        let inserted = [
            &entity[..],
            &all("en.wikipedia.org"),
            &all("de.wikipedia.org"),
            &[count],
        ];
        let given = Delta {
            deleted: vec![badge],
            inserted: inserted.concat(),
        };
        let only = vec!["en.wikipedia.org".to_string()];
        let lists = HostLists::new(Vec::new(), link_hosts::HostMode::Deny, only);
        let mut delta = given.clone();
        take_refused(&mut delta, &lists);
        assert!(delta.deleted.is_empty(), "{delta:?}");
        assert_eq!(
            delta.inserted,
            [&entity[..], &all("en.wikipedia.org")].concat()
        );
        // With the farm's list alone the delta is as it was rendered.
        let mut delta = given.clone();
        take_refused(&mut delta, &lists.of_farm());
        assert_eq!(delta.inserted, given.inserted);
    }

    // 06 §4.3; 0026 §2 (A21): a page on a host the wiki has an alias for is named by its
    // title in both sides of a delta, and nothing else said of it changes.
    #[test]
    fn a_delta_names_pages_as_the_wikis_aliases_do() {
        let own = serde_json::json!([
            {"id": "foowiki", "host": "foo.example", "language": "fr"},
            {"id": "barwiki_x", "host": "bar.example"}
        ]);
        let (sites, _) = SiteRegistry::default_registry().with_own(&own);
        let line = |s: &str, p: &str, o: &str| format!("<{s}> <{p}> {o} .");
        let page = "https://foo.example/wiki/Caf%C3%A9_bar";
        let kept = [
            line(page, ABOUT, "<https://foo.example/entity/Q1>"),
            line("https://foo.example/entity/Q1", NAME, "\"Q\"@en"),
            line("https://other.example/wiki/X", NAME, "\"/wiki/X\""),
        ];
        let named = line(page, NAME, "\"/wiki/Caf%C3%A9_bar\"");
        let mut delta = Delta {
            deleted: vec![named.clone()],
            inserted: [&kept[..], &[named]].concat(),
        };
        delta
            .inserted
            .push(line("https://bar.example/wiki/B_c", NAME, "\"/wiki/B_c\""));
        under_aliases(&mut delta, &sites, None);
        let titled = [
            line(page, IN_LANGUAGE, "\"fr\""),
            line(page, NAME, "\"Café bar\"@fr"),
        ];
        assert_eq!(delta.deleted, titled);
        let mut want = [&kept[..], &titled].concat();
        want.push(line("https://bar.example/wiki/B_c", NAME, "\"B c\""));
        want.sort_unstable();
        assert_eq!(delta.inserted, want);
    }

    // 0032 A17: reference and value nodes are told from every other subject.
    #[test]
    fn reference_and_value_nodes_are_recognized() {
        assert_eq!(
            shared_node("<https://x.org/reference/0a1b> <p> <o> ."),
            Some("https://x.org/reference/0a1b")
        );
        assert_eq!(
            shared_node("<http://www.wikidata.org/value/ff00> <p> \"1\" ."),
            Some("http://www.wikidata.org/value/ff00")
        );
        assert_eq!(shared_node("<https://x.org/entity/Q1> <p> <o> ."), None);
        assert_eq!(
            shared_node("<https://x.org/entity/statement/Q1-abc> <p> <o> ."),
            None
        );
    }

    // 0032 A20; 02 §6.3: a hidden entity's deltas name its own nodes and never a
    // sitelink's, which goes by what it is about; a site's node stays; a reference node an
    // earlier delta brought in is left for whoever else shows it.
    #[test]
    fn a_retraction_names_no_content() {
        let line = |s: &str, p: &str, o: &str| format!("<{s}> <{p}> {o} .");
        let shown = vec![
            line(
                "https://en.wikipedia.org/",
                "http://wikiba.se/ontology#wikiGroup",
                "\"wikipedia\"",
            ),
            line(
                "https://en.wikipedia.org/wiki/Secret_title",
                ABOUT,
                "<https://x.org/entity/Q1>",
            ),
            line(
                "https://en.wikipedia.org/wiki/Secret_title",
                PART_OF,
                "<https://en.wikipedia.org/>",
            ),
            line(
                "https://x.org/entity/Q1",
                "http://www.w3.org/2000/01/rdf-schema#label",
                "\"Secret\"@en",
            ),
            line(
                "https://x.org/entity/statement/Q1-ab",
                "https://x.org/prop/statement/P1",
                "\"hidden\"",
            ),
            line(
                "https://x.org/wiki/Special:EntityData/Q1",
                ABOUT,
                "<https://x.org/entity/Q1>",
            ),
        ];
        let mut r = Retraction::default();
        r.learn(&shown);
        let came = vec![
            line(
                "https://x.org/entity/Q1",
                "http://schema.org/description",
                "\"x\"@en",
            ),
            line(
                "https://x.org/reference/0a1b",
                "https://x.org/prop/reference/P2",
                "\"src\"",
            ),
            line(
                "https://en.wikipedia.org/wiki/Secret_title",
                "http://schema.org/name",
                "\"Secret title\"@en",
            ),
        ];
        assert_eq!(
            r.patterns(&shown, &[]),
            [
                "?s <http://schema.org/about> <https://x.org/entity/Q1> . ?s ?p ?o .",
                "<https://x.org/entity/Q1> ?p ?o .",
                "<https://x.org/entity/statement/Q1-ab> ?p ?o .",
            ]
        );
        assert_eq!(
            r.patterns(&[], &came),
            [
                "?s <http://schema.org/about> <https://x.org/entity/Q1> . ?s ?p ?o .",
                "<https://x.org/entity/Q1> ?p ?o .",
            ]
        );
        // A reference node the entity was the last to show goes, by its hash.
        assert!(
            r.patterns(&came, &[])
                .contains(&"<https://x.org/reference/0a1b> ?p ?o .".to_string())
        );
    }

    // 02 §6.4: a cursor is `{epoch}:{seq}`.
    #[test]
    fn a_cursor_round_trips() {
        for epoch in [3, 1_798_761_600_000_000] {
            let c = Cursor { epoch, seq: 41 };
            assert_eq!(Cursor::parse(&c.to_string()), Some(c));
        }
        assert_eq!(Cursor::parse("41"), None);
    }
}
