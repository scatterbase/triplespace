//! Reading an entity back (0012 §2.1; 0013 §5.1): the same contributions the projection
//! resolves, with what a reader needs beside the state — the page ID, the latest revision
//! and its time, which graph asserts each statement, and the local offset a base revision
//! names. The API's `wbgetentities` and every write module read through here.

use std::collections::BTreeMap;

use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::id::StatementId;
use scatter_wikibase_resolve::{Contribution, Correction, Resolved, resolve_with};

use crate::common::Partitions;
use crate::entities::EntityProjection;
use scatter_wikibase_ids::{IdForm, TriplespaceId as _};

/// One row's version of an entity (03 §9.3): the view it is in (the tenant's, or the
/// shared view's, `""`, for a mirrored entity), its `resolved_version`, its `generation`,
/// and the transaction that last wrote the row (`xmin`). `resolved_version` is drawn from
/// one sequence and never repeats for an entity (0119 §5); the writing transaction is kept
/// beside it, as it was while a per-row counter could start again (0014 A40).
pub type Version = (String, i64, i32, i64);

/// The versions of each of `ids` on `tenant`, from `view.entity`: the tenant's row and the
/// shared view's, which between them decide what [`current`] reads (03 §9.3). An ID with
/// neither is not in the map. Every recomposition moves `resolved_version`, a member's
/// included when another member of its cluster changes (04 §4.4), and hiding or erasing
/// moves `generation` (0014 §5). An ID the tenant's own redirect retired is not in the map
/// either: the shared view may still hold it, but on the tenant it is an alias (04 §4.1).
///
/// # Errors
///
/// The database's.
pub async fn versions<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    ids: &[String],
) -> Result<BTreeMap<String, Vec<Version>>, String> {
    let mut out: BTreeMap<String, Vec<Version>> = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = client
        .query(
            "SELECT id, tenant, resolved_version, generation, xmin::text::bigint FROM view.entity
             WHERE id = ANY($2) AND (tenant = $1 OR tenant = '')
               AND NOT EXISTS (SELECT 1 FROM view.retired r
                                WHERE r.tenant = $1 AND r.entity_id = id AND r.target IS NOT NULL)
             ORDER BY id, tenant",
            &[&tenant, &ids],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    for r in &rows {
        out.entry(r.get(0))
            .or_default()
            .push((r.get(1), r.get(2), r.get(3), r.get(4)));
    }
    Ok(out)
}

/// An entity as it stands.
#[derive(Debug, Clone)]
pub struct Current {
    /// The resolved view, with per-statement provenance.
    pub resolved: Resolved,
    /// The contributions, local first then mirrors in provider order: for a member of a
    /// cluster, every member's (04 §4.4).
    pub contributions: Vec<Contribution>,
    /// The local corrections (rank overrides and suppressions).
    pub corrections: BTreeMap<StatementId, Correction>,
    /// The page ID (0013 §6).
    pub page_id: u64,
    /// The latest revision ID: the local graph's where it has one, else the newest
    /// mirror record's (provider-ranged, 0018 §2).
    pub lastrevid: Option<u64>,
    /// When it last changed, µs since the epoch: the latest of its records' times, an
    /// adopted revision's being the source's (05 §7.3; 0035 A19).
    pub modified: u64,
    /// The latest local record's offset: what a base revision stands for (0006 §8).
    pub local_offset: Option<u64>,
    /// The latest local record's revision ID.
    pub local_revid: Option<u64>,
    /// The cluster it is a member of on the tenant, where it is in one (04 §4).
    pub cluster: Option<crate::identity::Membership>,
    /// What it was before an erasure, where one took it or a member of its cluster from
    /// a mirror or a source.
    pub former: crate::acl_read::Former,
    /// The tenant's own pages it links to, by the URL each link is given (06 §4.6): none
    /// where its links are as they are stored ([`held`]).
    pub pages: crate::own_pages::Linked,
}

impl Current {
    /// Whether the local graph asserts the statement with this GUID.
    #[must_use]
    pub fn is_local_statement(&self, id: &StatementId) -> bool {
        self.resolved
            .statements
            .iter()
            .any(|s| s.members.contains(id) && s.graphs.iter().any(|g| g == "local"))
    }

    /// The local graph's own state of this entity, if it contributes; another member's
    /// local state is not this entity's.
    #[must_use]
    pub fn local(&self) -> Option<&scatter_wikibase_model::entity::Entity> {
        self.contributions
            .iter()
            .find(|c| c.graph == "local" && c.entity.id == self.resolved.entity.id)
            .map(|c| &c.entity)
    }
}

impl Current {
    /// The statements of the resolved view that say exactly what an upstream says, which RDF
    /// names as the upstream names them (05 §1.5; 0002 A43): every member asserted by a
    /// mirror or entity source graph, and no local correction on any member. A statement the
    /// local graph or a derived graph asserts, or whose rank or membership a correction
    /// changes, is the instance's. Each is given with the entity its upstream names it
    /// after: the subject of its ID, as a foreign ID, or, for a key-mapped provider's
    /// statement under a keyed subject, the item the graph's state was mapped from, which
    /// the contribution carries (0002 A44). A statement fused from two mirrors is the
    /// first member's, in provider order. One whose upstream the registry cannot name (a
    /// keyed subject no item was mapped onto, a source entity) is left out: it is named
    /// under the instance's base.
    #[must_use]
    pub fn upstream_statements(
        &self,
        registry: &scatter_providers::Registry,
    ) -> BTreeMap<StatementId, scatter_providers::UpstreamRef> {
        let mirrors: std::collections::HashSet<String> = registry
            .providers()
            .iter()
            .chain(registry.sources())
            .map(scatter_providers::Provider::mirror_graph)
            .collect();
        let mapped_from = |graph: &str| -> Option<scatter_providers::UpstreamRef> {
            let item = self
                .contributions
                .iter()
                .find(|c| c.graph == graph)?
                .upstream_id
                .as_deref()?;
            let provider = registry
                .providers()
                .iter()
                .find(|p| p.mirror_graph() == graph)?;
            scatter_providers::UpstreamRef::mapped(provider, item)
        };
        self.resolved
            .entity
            .all_statements()
            .zip(&self.resolved.statements)
            .filter(|(_, prov)| {
                !prov.graphs.is_empty()
                    && prov.graphs.iter().all(|g| mirrors.contains(g))
                    && !prov
                        .members
                        .iter()
                        .any(|m| self.corrections.contains_key(m))
            })
            .filter_map(|(s, prov)| {
                let id = s.id.clone()?;
                // As stored: a cluster's member reads another's statements under its own
                // ID (04 §4.9), and its upstream names them after the one that holds them.
                let subject = prov.members.first().unwrap_or(&id).entity_id()?;
                let upstream = match subject.form() {
                    scatter_wikibase_ids::IdForm::Foreign => registry
                        .parse_foreign_id(subject.as_str())
                        .ok()
                        .map(|f| scatter_providers::UpstreamRef::of(&f))?,
                    scatter_wikibase_ids::IdForm::Keyed => mapped_from(&prov.graphs[0])?,
                    scatter_wikibase_ids::IdForm::Local => return None,
                };
                Some((id, upstream))
            })
            .collect()
    }
}

/// Adds a keyed entity's derived label and alias (0009 §5) where the resolved state has
/// no `mul` label of its own.
pub fn add_derived_terms(entity: &mut scatter_wikibase_model::entity::Entity) {
    let Some((t, key)) = entity
        .id
        .keyed_parts()
        .map(|(t, k)| (t.to_string(), k.to_string()))
    else {
        return;
    };
    let Some(kt) = scatter_keyed::KeyedRegistry::default_registry().by_name(&t) else {
        return;
    };
    let Some(label) = kt.derived_label(&key) else {
        return;
    };
    if !entity.labels.contains_key("mul") {
        entity.labels.insert("mul".into(), label.clone());
    }
    if label != key {
        let aliases = entity.aliases.entry("mul".into()).or_default();
        if !aliases.contains(&key) {
            aliases.push(key);
        }
    }
}

/// The keyed entity a key-mapped provider's own item ID is an alias of (05 §4.1): `XDQ9`
/// → `domain:example.org` when `view.keyed_map` says the provider wrote `Q9` under that
/// key, for the tenant or the instance. `None` for anything else: a local or keyed ID, a
/// foreign ID of an unregistered provider, or one the map does not hold, which is then
/// an ordinary foreign item or missing.
pub async fn mapped_alias<C: Partitions>(
    client: &C,
    registry: &scatter_providers::Registry,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<EntityId>, String> {
    if id.form() != scatter_wikibase_ids::IdForm::Foreign {
        return Ok(None);
    }
    let Ok(foreign) = registry.parse_foreign_id(id.as_str()) else {
        return Ok(None);
    };
    let row = client
        .query_opt(
            "SELECT keyed_type, key FROM view.keyed_map
             WHERE provider = $1 AND upstream_id = $2 AND (tenant = $3 OR tenant = '')
             ORDER BY tenant DESC LIMIT 1",
            &[
                &foreign.provider().slug.as_str(),
                &foreign.upstream_id().as_str(),
                &tenant,
            ],
        )
        .await
        .map_err(|e| e.to_string())?;
    row.map(|r| {
        let keyed_type: String = r.get(0);
        let key: String = r.get(1);
        EntityId::parse(&format!("{keyed_type}:{key}")).map_err(|e| e.to_string())
    })
    .transpose()
}

/// The most redirects [`alias`] follows from one ID.
const MOST_REDIRECTS: usize = 8;

/// The entity an ID stands for where it is an alias (04 §4.1, §4.12): the IDs it leads
/// through, each retired in its turn, and the entity at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alias {
    /// The IDs between, in order: none for a redirect straight to the entity. An answer that
    /// follows the alias changes when one of them comes to stand for something else.
    pub through: Vec<EntityId>,
    /// The entity it stands for.
    pub target: EntityId,
}

/// What `id` is an alias of on `tenant`: an ID a redirect retired, upstream's in a mirror or
/// one in the tenant's local graph, through a chain of them, and a key-mapped provider's own
/// item ID ([`mapped_alias`]). `None` for an ID that is no alias, and for one whose redirects
/// lead back to it.
///
/// An ID a graph still holds on the tenant stands for itself: ask this of an ID that
/// [`current`] finds nothing for.
///
/// # Errors
///
/// The database's.
// 0004 §1 (A30)
pub async fn alias<C: Partitions>(
    client: &C,
    registry: &scatter_providers::Registry,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Alias>, String> {
    let mut path: Vec<EntityId> = vec![id.clone()];
    while path.len() <= MOST_REDIRECTS {
        let at = &path[path.len() - 1];
        let next = match mapped_alias(client, registry, tenant, at).await? {
            Some(keyed) => Some(keyed),
            None => crate::identity::retired_to(client, tenant, &[at.as_str().to_string()])
                .await?
                .into_values()
                .find_map(|to| EntityId::parse(&to).ok()),
        };
        let Some(next) = next else {
            // The end of the way: `id` itself where it leads nowhere.
            let mut through = path.split_off(1);
            return Ok(through.pop().map(|target| Alias { through, target }));
        };
        if path.contains(&next) {
            return Ok(None);
        }
        path.push(next);
    }
    Ok(None)
}

/// Reads an entity's current state on a tenant: `None` when no graph holds it. A link to a
/// host the tenant's lists refuse is not in it (06 §4.4), and one to a host the tenant has
/// an alias for is under the alias (06 §4.3).
pub async fn current<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Current>, String> {
    let mut found = held(client, order, tenant, id).await?;
    if let Some(c) = &mut found {
        c.pages = permitted(client, tenant, &mut c.resolved.entity).await?;
    }
    Ok(found)
}

/// Takes out of `entity`, read on `tenant`, the links to a host the tenant's lists refuse
/// (06 §4.4), gives those to the tenant's own pages the titles they have now (06 §4.6), and
/// puts the others under the tenant's own site aliases (06 §4.3): the last step of every read
/// of an entity, after whatever cache it came from. Answers the tenant's pages it links to.
///
/// # Errors
///
/// The database's.
// 0026 §3 (A18)
pub async fn permitted<C: Partitions>(
    client: &C,
    tenant: &str,
    entity: &mut scatter_wikibase_model::entity::Entity,
) -> Result<crate::own_pages::Linked, String> {
    if entity.sitelinks.is_empty() {
        return Ok(crate::own_pages::Linked::new());
    }
    let rules = client.link_rules(tenant).await?;
    let pages = crate::own_pages::place(client, tenant, &rules, entity).await?;
    rules.apply(entity);
    Ok(pages)
}

/// [`current`], as an edit starts from: with the local graph's own links to a host the lists
/// refuse, which no reader is shown, so that an edit of something else keeps them and one
/// that leaves them out takes them away. Every link is as it is stored, under no alias of
/// the tenant's own.
pub async fn for_edit<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Current>, String> {
    let mut found = held(client, order, tenant, id).await?;
    if let Some(c) = &mut found
        && !c.resolved.entity.sitelinks.is_empty()
    {
        let rules = client.link_rules(tenant).await?;
        let refused = rules.take_refused(&mut c.resolved.entity);
        let local = |site: &String| {
            let from = c
                .contributions
                .iter()
                .find(|x| x.entity.sitelinks.contains_key(site));
            from.is_some_and(|x| x.graph == "local")
        };
        let kept: Vec<_> = refused.into_iter().filter(|(s, _)| local(s)).collect();
        c.resolved.entity.sitelinks.extend(kept);
    }
    Ok(found)
}

/// [`current`], before the tenant's lists of hosts are applied ([`permitted`]): what a cache
/// keeps, so that a change of a list makes nothing in it wrong.
pub async fn held<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Current>, String> {
    let own = order.parts(client, tenant, id, None).await?;
    if own.sources.is_empty() {
        return Ok(None);
    }
    // A member of a cluster reads as the cluster's fused body, under its own ID (04 §4.4).
    let crate::entities::Fused {
        contributions,
        corrections,
        membership: cluster,
        canon,
    } = order.with_cluster(client, tenant, id, &own, None).await?;
    let modified = own.modified();
    let crate::entities::Parts { local, headers, .. } = own;
    let Some(mut resolved) = resolve_with(&contributions, &corrections, &canon) else {
        return Ok(None);
    };
    resolved.entity.id = id.clone();
    if let Some(m) = &cluster {
        under_member(&mut resolved.entity, m);
    }
    // A link whose page another entity has is not shown (06 §4.5).
    let alone = [id.as_str().to_string()];
    crate::sitelinks::drop_lost(
        client,
        order,
        tenant,
        &mut resolved.entity,
        &contributions,
        cluster.as_ref().map_or(&alone[..], |m| &m.members[..]),
    )
    .await?;
    let page_id = headers
        .iter()
        .filter_map(|h| h.page_id)
        .max()
        .ok_or_else(|| format!("no record for `{id}` carries a page ID (0013 §6)"))?;
    // A mirror's or a source's entity that has no state from it is one that was taken down,
    // or that the tenant writes about before it has come.
    let held = |m: &str| {
        let foreign = |c: &&Contribution| c.graph != "local" && c.graph != crate::inverse::GRAPH;
        let mut states = contributions.iter().filter(foreign);
        states.any(|c| c.entity.id.as_str() == m)
    };
    let own = vec![id.as_str().to_string()];
    let members = cluster.as_ref().map_or(&own, |m| &m.members);
    let taken: Vec<String> = members
        .iter()
        .filter(|m| EntityId::parse(m).is_ok_and(|e| e.form() != IdForm::Local) && !held(m))
        .cloned()
        .collect();
    let former = if taken.is_empty() {
        crate::acl_read::Former::default()
    } else {
        crate::acl_read::Former::read(client, tenant, id.as_str(), &taken).await?
    };
    let local_revid = local.latest.as_ref().and_then(|h| h.revid);
    let newest = headers.iter().max_by_key(|h| h.appended_at);
    Ok(Some(Current {
        lastrevid: local_revid.or_else(|| newest.and_then(|h| h.revid)),
        modified,
        local_offset: local.latest.as_ref().map(|h| h.offset),
        local_revid,
        page_id,
        resolved,
        contributions,
        corrections,
        cluster,
        former,
        pages: crate::own_pages::Linked::new(),
    }))
}

/// Names the fused body's statements after the member it is read as (04 §4.9): a GUID
/// whose subject is another member of the cluster takes the member's ID and keeps its
/// UUID, which is the statement's identity. The provenance keeps the GUIDs as stored.
fn under_member(
    entity: &mut scatter_wikibase_model::entity::Entity,
    cluster: &crate::identity::Membership,
) {
    let subject = scatter_wikibase_model::id::Subject::Entity(entity.id.clone());
    for statement in entity.statements.values_mut().flatten() {
        let Some(guid) = &statement.id else { continue };
        if let Some(from) = guid.entity_id()
            && from != entity.id
            && cluster.members.iter().any(|m| m == from.as_str())
        {
            statement.id = Some(guid.with_subject(&subject));
        }
    }
}

/// One graph's cursor for an entity (0002 §8.4), as the provenance response shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphState {
    /// The graph: `local`, `mirror/wikidata`, …
    pub graph: String,
    /// When the graph's current record for the entity was appended or synced.
    pub synced_at: std::time::SystemTime,
    /// The upstream version that record carries (Wikidata's `lastrevid`), for a mirror.
    pub upstream_version: Option<String>,
    /// The job that wrote it, if a job did.
    pub job_id: Option<i64>,
    /// The graph's history policy, `full` or `latest` (0002 §2), from its registry entry.
    pub history: Option<String>,
}

/// What the serving tables say about an entity beside its state (0012 §5, provenance).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Standing {
    /// When the instance first held the entity.
    pub first_seen: Option<std::time::SystemTime>,
    /// The retention policy (0002 §5), where one is set.
    pub retention: Option<String>,
    /// The canonical ID of its identity cluster (0004 §4); itself when it is in none.
    pub canonical_id: Option<String>,
    /// The cluster, where it is in one.
    pub cluster_id: Option<i64>,
    /// Whether a `read` ACL has deleted it (0023 §4).
    pub deleted: bool,
    /// Each graph that holds a record for it.
    pub graphs: Vec<GraphState>,
}

/// Reads an entity's [`Standing`]: the tenant's own rows over the shared ones.
pub async fn standing<C: Partitions>(
    client: &C,
    tenant: &str,
    id: &EntityId,
) -> Result<Standing, String> {
    let err = |e: tokio_postgres::Error| e.to_string();
    let entity = client
        .query_opt(
            "SELECT first_seen, retention, canonical_id, cluster_id, deleted FROM view.entity
             WHERE id = $1 AND tenant IN ($2, '') ORDER BY tenant DESC LIMIT 1",
            &[&id.as_str(), &tenant],
        )
        .await
        .map_err(err)?;
    let mut out = Standing::default();
    if let Some(r) = entity {
        out.first_seen = r.get(0);
        out.retention = r.get(1);
        out.canonical_id = r.get(2);
        out.cluster_id = r.get(3);
        out.deleted = r.get(4);
    }
    let rows = client
        .query(
            "SELECT s.graph, s.synced_at, s.upstream_version, s.job_id,
                    (SELECT g.config->>'history' FROM view.registry g
                     WHERE g.kind = 'graph' AND g.code = s.graph AND g.tenant IN ($2, '')
                     ORDER BY g.tenant DESC LIMIT 1)
             FROM view.entity_source s
             WHERE s.entity_id = $1 AND s.tenant IN ($2, '')
             ORDER BY s.graph <> 'local', s.graph",
            &[&id.as_str(), &tenant],
        )
        .await
        .map_err(err)?;
    out.graphs = rows
        .iter()
        .map(|r| GraphState {
            graph: r.get(0),
            synced_at: r.get(1),
            upstream_version: r.get(2),
            job_id: r.get(3),
            history: r.get(4),
        })
        .collect();
    Ok(out)
}

/// `YYYY-MM-DDTHH:MM:SSZ` from microseconds since the epoch.
#[must_use]
pub fn iso8601(micros: u64) -> String {
    let secs = micros / 1_000_000;
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}
