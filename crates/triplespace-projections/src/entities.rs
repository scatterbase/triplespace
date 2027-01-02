//! The resolution projection (step 4; 0013 §5.1–5.2, §7): `view.entity`, `view.term`,
//! `view.identifier` and `view.sitelink` for one subject, recomputed whenever a record about it lands in any
//! source graph.
//!
//! For a subject the projection gathers its contributions from `view.entity_source`: the
//! tenant's local graph, folded from the subject's local records
//! ([`LocalState`]), and each mirror's current
//! state, read from the record the cursor names; resolves them in graph order
//! ([`scatter_wikibase_resolve::resolve`]); and writes the rows. The resolved JSON is
//! stored only where it differs from a single whole-state source (0013 §5.1).
//!
//! Tenant overlays (0018 §6; 0013 §7): a record in a tenant partition recomputes that
//! tenant's `(tenant, id)` row; a record in a shared mirror partition recomputes the shared
//! `('', id)` row and the row of every tenant that holds one for the key.
//!
//! `term`, `identifier`, `sitelink` ([`crate::sitelinks`]) and `entity_ref`
//! ([`crate::refs`]) are tables of this projection
//! rather than projections of their own: they are derived from the same resolution pass,
//! and splitting them would resolve each subject once for each.
//!
//! Clusters (04 §4.4): a member of a tenant's cluster is resolved from every member's
//! graphs, so each member's row holds the cluster's fused body under its own ID, with the
//! cluster's `cluster_id` and `canonical_id`; resolving one member resolves the others, and
//! a link record resolves every entity it reaches. There is no fan-out to referrers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::Slot;
use scatter_log_postgres::PgClient;
use scatter_log_postgres::log;
use scatter_normalize::ValueKey;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step, Target};
use scatter_providers::Registry;
use scatter_wikibase_changeset::apply::{Correction as LocalCorrection, LocalState};
use scatter_wikibase_changeset::{Link, Operation, Retention};
use scatter_wikibase_fusion::key::value_key;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::{EntityId, StatementId};
use scatter_wikibase_model::statement::SnakKind;
use scatter_wikibase_model::value::{DataType, DataValue};
use scatter_wikibase_resolve::{Contribution, Correction, Resolved, resolve, resolve_with};

use crate::backend::PgCx;
use crate::common::{
    PAYLOAD_CHANGESET, Partitions, header_key_for, indexable, operation, parse_surrogate_key,
    partition_info, partition_of, time_of,
};
use crate::sources::entity_subject;
use scatter_wikibase_ids::TriplespaceId as _;

/// The instance's term languages, the languages in which a mirrored entity's terms are
/// shared rows of `view.term` (05 §5.8; 0070 §6; 0082 §6), as a CTE named
/// `shared_term_languages(lang)`. The instance's `entities.term_languages` is the ceiling
/// it sets for every tenant, the `tenancy:entities.term_languages` switch (23 §3.2,
/// §3.4); without one, the default: the instance's content languages, `mul` and `en`.
/// The content languages are every tenant's `site.language` and the instance's default
/// for it (`template:site:site.language`), so each tenant's own language is always among
/// them (0082 A2: what "the instance's content languages" are).
pub const SHARED_TERM_LANGUAGES: &str = "\
    term_ceiling AS (
        SELECT config->'value' AS v FROM view.registry
        WHERE tenant = '' AND kind = 'tenancy' AND code = 'entities.term_languages'
          AND jsonb_typeof(config->'value') = 'array'
    ),
    shared_term_languages(lang) AS (
        SELECT jsonb_array_elements_text(v) FROM term_ceiling
        UNION
        SELECT d.lang FROM (
            SELECT 'mul' AS lang
            UNION SELECT 'en'
            UNION SELECT config->>'value' FROM view.registry
                WHERE tenant <> '' AND kind = 'site' AND code = 'site.language'
            UNION SELECT coalesce(config->'record'->>'value', config->>'value') FROM view.registry
                WHERE tenant = '' AND kind = 'template' AND code = 'site:site.language'
        ) d
        WHERE d.lang IS NOT NULL AND NOT EXISTS (SELECT 1 FROM term_ceiling)
    )";

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// `view.entity`, `view.term`, `view.identifier`, `view.sitelink`, `view.entity_ref`.
#[derive(Debug, Clone)]
pub struct EntityProjection {
    /// Provider slugs in the instance's order (0004 §4), for the order of mirror graphs.
    order: Vec<String>,
}

impl Default for EntityProjection {
    /// The default order of 0004 §4: Wikidata, OpenAlex, then the registry's order.
    fn default() -> Self {
        Self::new(&["wikidata", "openalex"], Registry::default_registry())
    }
}

/// The order of an entity's mirror and source graphs ([`EntityProjection::graph_order`]).
pub(crate) struct GraphOrder {
    slugs: Vec<String>,
    sources: Vec<String>,
}

impl GraphOrder {
    /// A graph's rank: the mirrors in provider order, then the sources, then what is
    /// projected onto the entity (06 §7.4; 0116 A1).
    pub(crate) fn rank(&self, graph: &str) -> (usize, usize) {
        if graph == crate::inverse::GRAPH {
            return (2, 0);
        }
        if let Some(slug) = graph.strip_prefix("mirror/") {
            let at = self.slugs.iter().position(|s| s == slug);
            return (0, at.unwrap_or(usize::MAX));
        }
        let at = graph.strip_prefix("source/").and_then(|name| {
            self.sources
                .iter()
                .position(|s| s.eq_ignore_ascii_case(name))
        });
        (1, at.unwrap_or(usize::MAX))
    }
}

/// One source graph's cursor row.
pub(crate) struct Source {
    pub(crate) tenant: String,
    pub(crate) graph: String,
    pub(crate) offset: u64,
    pub(crate) synced_at: std::time::SystemTime,
}

/// What the local graph contributed, beyond its state.
#[derive(Default)]
pub(crate) struct Local {
    pub(crate) state: LocalState,
    pub(crate) latest: Option<Header>,
    /// The time the latest record shows ([`shown_time`]).
    pub(crate) shown: Option<u64>,
    /// Whether the local records are exactly one whole-state record.
    pub(crate) single_whole: bool,
}

/// One entity's own graphs on a tenant, as [`EntityProjection::parts`] reads them.
pub(crate) struct Parts {
    /// Its cursors, in graph order.
    pub(crate) sources: Vec<Source>,
    /// What the tenant's local graph holds of it.
    pub(crate) local: Local,
    /// Its graphs' states, local first, then the mirrors and sources in provider order.
    pub(crate) contributions: Vec<Contribution>,
    /// The headers of the records those states were read from.
    pub(crate) headers: Vec<Header>,
    /// How many of the contributions are a mirror's or a source's.
    pub(crate) mirror_states: usize,
    /// Whether they name a property a redirect retired, and so are not as their records
    /// have them: each is under the property it stands for (04 §4.10).
    pub(crate) renamed: bool,
}

impl Parts {
    /// When the entity last changed, µs since the epoch: the latest of the times its
    /// records show.
    pub(crate) fn modified(&self) -> u64 {
        let own = usize::from(self.local.latest.is_some());
        self.headers
            .iter()
            .skip(own)
            .map(|h| h.appended_at)
            .chain(self.local.shown)
            .max()
            .unwrap_or(0)
    }
}

/// The time of the source's revision an `adopt` record is, µs since the epoch: `None` for
/// any other record, and for a `--current-only` one, which is the job's own revision
/// (05 §7.3; 0035 A12).
pub(crate) fn source_time(header: &Header, op: &Operation) -> Option<u64> {
    match op {
        Operation::Adopt {
            source_revid,
            source_time,
            ..
        } if header.revid == Some(*source_revid) => crate::feed::parse_timestamp(source_time),
        _ => None,
    }
}

/// The time an entity record shows, in its history and as the entity's `modified`: an
/// adopted revision's source time, else the append time (05 §7.3; 0035 A19).
#[must_use]
pub fn shown_time(header: &Header, op: &Operation) -> u64 {
    source_time(header, op).unwrap_or(header.appended_at)
}

/// What an entity is resolved from ([`EntityProjection::with_cluster`]).
pub(crate) struct Fused {
    /// Every contribution, in graph order.
    pub(crate) contributions: Vec<Contribution>,
    /// Every member's local corrections.
    pub(crate) corrections: BTreeMap<StatementId, Correction>,
    /// The cluster the entity is in on the tenant, where it is in one.
    pub(crate) membership: Option<crate::identity::Membership>,
    /// Each non-canonical member of a cluster the contributions name, as a property or a
    /// value, to its canonical member (04 §4.6–§4.8).
    pub(crate) canon: BTreeMap<String, String>,
}

/// The canon for `contributions` on `tenant`: the canonical member of each property, entity
/// value and badge they name that is a non-canonical member of a cluster, the tenant's or,
/// where the tenant has none of its own for an ID, the shared one.
pub(crate) async fn canon_for<C: Partitions>(
    client: &C,
    tenant: &str,
    contributions: &[Contribution],
) -> Result<BTreeMap<String, String>, String> {
    let mut ids: Vec<String> = contributions
        .iter()
        .flat_map(|c| c.entity.all_statements())
        .flat_map(scatter_wikibase_model::statement::Statement::snaks)
        .flat_map(|snak| {
            let value = match &snak.kind {
                SnakKind::Value(DataValue::EntityId(v)) => Some(v.id.as_str().to_string()),
                _ => None,
            };
            std::iter::once(snak.property.as_str().to_string()).chain(value)
        })
        .collect();
    // Badges are compared only where two graphs may give one link some (0026 §4, A23).
    if contributions.len() > 1 {
        let links = contributions
            .iter()
            .flat_map(|c| c.entity.sitelinks.values());
        ids.extend(links.flat_map(|l| l.badges.iter().map(ToString::to_string)));
    }
    ids.sort();
    ids.dedup();
    client.canonical_map(tenant, &ids).await
}

/// The local graph's corrections, as resolution takes them.
pub(crate) fn corrections_of(local: &Local) -> BTreeMap<StatementId, Correction> {
    local
        .state
        .corrections
        .iter()
        .map(|(k, c)| {
            (
                k.clone(),
                match c {
                    LocalCorrection::Rank(r) => Correction::Rank(*r),
                    LocalCorrection::Suppress => Correction::Suppress,
                },
            )
        })
        .collect()
}

impl EntityProjection {
    /// With the given provider slugs first, then the registry's other providers.
    #[must_use]
    pub fn new(slugs: &[&str], registry: &Registry) -> Self {
        let mut order: Vec<String> = slugs.iter().map(|s| (*s).to_string()).collect();
        for p in registry.providers() {
            if !order.contains(&p.slug) {
                order.push(p.slug.clone());
            }
        }
        Self { order }
    }

    /// The order of an entity's mirror and source graphs on `tenant` (04 §4.4): the
    /// instance's provider order for the entity's type, where its `reconcile:default`
    /// record sets one, else this projection's; then the tenant's sources in the order its
    /// own record gives them. Read only where an entity has more than one such graph.
    pub(crate) async fn graph_order<C: Partitions>(
        &self,
        client: &C,
        tenant: &str,
        id: &EntityId,
    ) -> Result<GraphOrder, String> {
        let policy = crate::identity::Policy::load(client).await?;
        let mut slugs = policy.slugs(id.implied_entity_type()).unwrap_or_default();
        for s in &self.order {
            if !slugs.contains(s) {
                slugs.push(s.clone());
            }
        }
        let sources = crate::identity::TenantPolicy::load(client, tenant)
            .await?
            .source_order()
            .to_vec();
        Ok(GraphOrder { slugs, sources })
    }

    pub(crate) async fn sources<C: Partitions>(
        client: &C,
        tenant: &str,
        id: &EntityId,
    ) -> Result<Vec<Source>, String> {
        let rows = client
            .query(
                "SELECT tenant, graph, \"offset\", synced_at FROM view.entity_source
                 WHERE entity_id = $1 AND (tenant = $2 OR tenant = '')",
                &[&id.as_str(), &tenant],
            )
            .await
            .map_err(|e| sql(&e))?;
        rows.iter()
            .map(|r| {
                Ok(Source {
                    tenant: r.get(0),
                    graph: r.get(1),
                    offset: scatter_log_postgres::ids::from_db(r.get(2))
                        .map_err(|e| e.to_string())?,
                    synced_at: r.get(3),
                })
            })
            .collect()
    }

    /// Folds the tenant's local records for the subject.
    pub(crate) async fn local<C: Partitions>(
        client: &C,
        tenant: &str,
        id: &EntityId,
    ) -> Result<Local, String> {
        let Some(partition) = partition_of(client, tenant, "local").await? else {
            return Ok(Local::default());
        };
        // A keyed subject with local records has a surrogate, written before them; its
        // absence means the instance `log` has not been projected yet, which a rebuild
        // that orders partitions wrongly would do. Fail loudly rather than drop the local
        // contribution.
        let Some(key) = header_key_for(client, id).await? else {
            return Err(format!(
                "`{id}` has local records but no surrogate in view.keyed_surrogate; project the instance log first"
            ));
        };
        // The tier-1 state (0083 §4): one row, and the one record it names, where the
        // table has the key; the fold of every record otherwise (0083 A1).
        if let Some((state, offset, _)) =
            crate::revision_state::graph_state(client, tenant, id.as_str(), "local").await?
            && let Ok(scatter_log::store::Slot::Record(record)) =
                log::read(client, partition, offset).await
            && let Some(op) = operation(&record)?
        {
            let whole = matches!(*op, Operation::Create { .. } | Operation::Adopt { .. });
            return Ok(Local {
                single_whole: state.offsets.len() == 1 && whole,
                latest: Some(record.header().clone()),
                shown: Some(shown_time(record.header(), &op)),
                state,
            });
        }
        let records = log::read_by_key(client, partition, &key)
            .await
            .map_err(|e| e.to_string())?;
        let mut local = Local::default();
        let mut whole = 0usize;
        let mut applied = 0usize;
        for (offset, record) in &records {
            if record.header().payload_type != PAYLOAD_CHANGESET {
                continue;
            }
            let Some(op) = operation(record)? else {
                continue;
            };
            if entity_subject(&op).as_ref() != Some(id) {
                // A surrogate key is shared by nothing else; an entity key names only
                // itself. This guards a stale index, not a design case.
                continue;
            }
            if matches!(*op, Operation::Create { .. } | Operation::Adopt { .. }) {
                whole += 1;
            }
            applied += 1;
            local.state.apply(&op, Some(*offset));
            local.latest = Some(record.header().clone());
            local.shown = Some(shown_time(record.header(), &op));
        }
        local.single_whole = applied == 1 && whole == 1;
        local.state = crate::revision_state::typed(client, tenant, local.state).await?;
        Ok(local)
    }

    /// The state a mirror's cursor names, with its record's header and, for a key-mapped
    /// provider's state under a keyed subject, the provider's own ID of the item it was
    /// mapped from (05 §4.2). `current` is a record the caller holds, the one being
    /// applied: when the cursor names it, it is used as it is rather than read back and
    /// checked again.
    pub(crate) async fn mirror<C: Partitions>(
        client: &C,
        source: &Source,
        current: Option<&Record>,
    ) -> Result<Option<(Entity, Header, Option<String>)>, String> {
        let Some(partition) = partition_of(client, &source.tenant, &source.graph).await? else {
            return Err(format!("graph `{}` has no partition", source.graph));
        };
        let held = current
            .filter(|r| r.header().partition == partition && r.header().offset == source.offset);
        let read;
        let record = if let Some(r) = held {
            r
        } else {
            let slot = log::read(client, partition, source.offset)
                .await
                .map_err(|e| e.to_string())?;
            let Slot::Record(r) = slot else {
                return Ok(None);
            };
            read = r;
            &read
        };
        match operation(record)?.as_deref() {
            Some(Operation::Put {
                entity,
                upstream_id,
                ..
            }) => Ok(Some((
                entity.clone(),
                record.header().clone(),
                upstream_id.clone(),
            ))),
            _ => Ok(None),
        }
    }

    /// One entity's own graphs on `tenant`: the tenant's local state and each shared or
    /// tenant mirror's and source's, in graph order.
    pub(crate) async fn parts<C: Partitions>(
        &self,
        client: &C,
        tenant: &str,
        id: &EntityId,
        current: Option<&Record>,
    ) -> Result<Parts, String> {
        // On the heap: every read and write of an entity holds this future in its own.
        let mut parts = Box::pin(self.as_written(client, tenant, id, current)).await?;
        // What is said with a property the tenant's own redirect retired is said with the
        // one it stands for: the log keeps what was written, and everything composed from
        // here on reads the target (04 §4.10). 0004 §9 (A31)
        let named: BTreeSet<String> = parts
            .contributions
            .iter()
            .flat_map(|c| crate::identity::predicates(&c.entity))
            .collect();
        let named: Vec<String> = named.into_iter().collect();
        let retired = client.retired_properties(tenant, &named).await?;
        if !retired.is_empty() {
            let states = parts.contributions.iter_mut().map(|c| &mut c.entity);
            for entity in states.chain(parts.local.state.entity.as_mut()) {
                crate::identity::rename_predicates(entity, &retired);
            }
            parts.renamed = true;
        }
        Ok(parts)
    }

    /// [`Self::parts`] with each statement under the property its record names.
    async fn as_written<C: Partitions>(
        &self,
        client: &C,
        tenant: &str,
        id: &EntityId,
        current: Option<&Record>,
    ) -> Result<Parts, String> {
        // The cursors and the statements projected onto the entity go down the
        // connection together.
        let (mut sources, projected) = tokio::try_join!(
            Self::sources(client, tenant, id),
            crate::inverse::rows_onto(client, tenant, id),
        )?;
        let foreign = sources.iter().filter(|s| s.graph != "local").count();
        if foreign > 1 {
            let order = self.graph_order(client, tenant, id).await?;
            sources.sort_by_key(|s| (s.graph != "local", order.rank(&s.graph), s.graph.clone()));
        } else {
            sources.sort_by_key(|s| s.graph != "local");
        }
        let has_local = !tenant.is_empty()
            && sources
                .iter()
                .any(|s| s.graph == "local" && s.tenant == tenant);
        let local = if has_local {
            Self::local(client, tenant, id).await?
        } else {
            Local::default()
        };
        let mut contributions = Vec::new();
        let mut headers: Vec<Header> = local.latest.iter().cloned().collect();
        if let Some(e) = &local.state.entity {
            contributions.push(Contribution {
                graph: "local".to_string(),
                entity: e.clone(),
                upstream_id: None,
            });
        }
        let mut mirror_states = 0usize;
        for s in sources
            .iter()
            .filter(|s| s.graph.starts_with("mirror/") || s.graph.starts_with("source/"))
        {
            if let Some((entity, header, upstream_id)) = Self::mirror(client, s, current).await? {
                headers.push(header);
                mirror_states += 1;
                contributions.push(Contribution {
                    graph: s.graph.clone(),
                    entity,
                    upstream_id,
                });
            }
        }
        // An ID the tenant's own redirect retired is an alias of its target and no entity
        // (04 §4.1): no graph's state is served under it.
        if local.state.redirect_to.is_some() {
            contributions.clear();
            mirror_states = 0;
        }
        // A local state made for a foreign or a source's ID by an edit, a link or a
        // correction has the type its ID implies or its source declares (05 §6.2). The
        // graph that holds the entity says what it is.
        if id.form() != IdForm::Local
            && let Some(kind) = contributions
                .iter()
                .find(|c| c.graph != "local")
                .map(|c| c.entity.entity_type.clone())
            && let Some(first) = contributions.first_mut().filter(|c| c.graph == "local")
        {
            first.entity.entity_type = kind;
        }
        // What the tenant's statements project onto the entity is one more contribution,
        // the last (06 §7.4; 0116 A1). An entity no graph holds has no row to carry it:
        // its readers ask `inverse::onto_absent_keyed`.
        if let Some(first) = contributions.first()
            && let Some(entity) =
                crate::inverse::holder(id, first.entity.entity_type.name(), projected)?
        {
            contributions.push(Contribution {
                graph: crate::inverse::GRAPH.to_string(),
                entity,
                upstream_id: None,
            });
        }
        Ok(Parts {
            sources,
            local,
            contributions,
            headers,
            mirror_states,
            renamed: false,
        })
    }

    /// What an entity is resolved from: its own contributions and corrections and, when it
    /// is in a cluster on `tenant`, every other member's too, so that each member's row is
    /// the cluster's fused body (04 §4.4; 0004 A25). The local graphs come first, the
    /// cluster's canonical member's first, then the mirrors and sources in provider order.
    /// An entity no graph holds is in no cluster's body.
    pub(crate) async fn with_cluster<C: Partitions>(
        &self,
        client: &C,
        tenant: &str,
        id: &EntityId,
        own: &Parts,
        current: Option<&Record>,
    ) -> Result<Fused, String> {
        let mut corrections = corrections_of(&own.local);
        let membership = if own.contributions.is_empty() {
            None
        } else {
            client.membership(tenant, id.as_str()).await?
        };
        let Some(m) = &membership else {
            let canon = canon_for(client, tenant, &own.contributions).await?;
            return Ok(Fused {
                contributions: own.contributions.clone(),
                corrections,
                membership: None,
                canon,
            });
        };
        let mut tagged: Vec<(usize, Contribution)> = Vec::new();
        for (i, member) in m.members.iter().enumerate() {
            if member == id.as_str() {
                tagged.extend(own.contributions.iter().cloned().map(|c| (i, c)));
                continue;
            }
            let Ok(other) = EntityId::parse(member) else {
                continue;
            };
            let parts = self.parts(client, tenant, &other, current).await?;
            corrections.extend(corrections_of(&parts.local));
            tagged.extend(parts.contributions.into_iter().map(|c| (i, c)));
        }
        let order = self.graph_order(client, tenant, id).await?;
        tagged.sort_by_key(|(i, c)| (c.graph != "local", order.rank(&c.graph), *i));
        let contributions: Vec<Contribution> = tagged.into_iter().map(|(_, c)| c).collect();
        let canon = canon_for(client, tenant, &contributions).await?;
        Ok(Fused {
            contributions,
            corrections,
            membership,
            canon,
        })
    }

    async fn delete_rows(&self, cx: &PgCx, tenant: &str, id: &EntityId) -> Result<u64, String> {
        let mut n = Self::delete_index_rows(cx, tenant, id.as_str()).await?;
        n += write_sitelinks(cx, tenant, &[id.as_str()], &[]).await?;
        n += crate::refs::write(cx, tenant, &[id.as_str()], &[]).await?;
        crate::rdf_work::queue(cx, tenant, &[id.as_str()]).await?;
        // An entity that is gone projects nothing (06 §7.3), and a property that is
        // gone declares nothing.
        crate::inverse::compose(self, cx, tenant, id, None, None).await?;
        crate::inverse::property_removed(self, cx, tenant, id).await?;
        n += cx
            .execute(
                "DELETE FROM view.entity WHERE tenant = $1 AND id = $2",
                &[&tenant, &id.as_str()],
            )
            .await
            .map_err(|e| sql(&e))?;
        Ok(n)
    }

    /// Whether an entity the tenant asserts nothing about and has in no cluster, whose
    /// resolved state is `json`, is as the shared view has it: the tenant then needs no row of
    /// its own (03 §7). What made one needed is gone: a statement projected onto the entity
    /// (06 §7.4), or a link of the tenant's to a page the entity links to (06 §4.5). One the
    /// tenant has deleted keeps its row, which holds the flag.
    async fn as_shared(
        &self,
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        json: &str,
    ) -> Result<bool, String> {
        let stands: bool = cx
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM view.entity WHERE tenant = '' AND id = $2)
                    AND NOT EXISTS (SELECT 1 FROM view.entity
                                     WHERE tenant = $1 AND id = $2 AND deleted)",
                &[&tenant, &id.as_str()],
            )
            .await
            .map_err(|e| sql(&e))?
            .get(0);
        if !stands {
            return Ok(false);
        }
        let shared = crate::read::held(cx, self, "", id).await?;
        Ok(shared.is_some_and(|s| s.cluster.is_none() && s.resolved.canonical_json() == json))
    }

    /// Takes a tenant's row of an entity it reads as the shared view has it, with the rows
    /// that go with it ([`Self::as_shared`]). The entity is still there: nothing it declares
    /// or projects goes.
    async fn delete_overlay(
        &self,
        cx: &PgCx,
        tenant: &str,
        entity: &Entity,
    ) -> Result<u64, String> {
        let id = entity.id.as_str();
        let n = cx
            .execute(
                "DELETE FROM view.entity WHERE tenant = $1 AND id = $2",
                &[&tenant, &id],
            )
            .await
            .map_err(|e| sql(&e))?;
        if n == 0 {
            return Ok(0);
        }
        let mut n = n + Self::delete_index_rows(cx, tenant, id).await?;
        n += write_sitelinks(cx, tenant, &[id], &[]).await?;
        n += crate::refs::write(cx, tenant, &[id], &[]).await?;
        crate::rdf_work::queue(cx, tenant, &[id]).await?;
        if entity.entity_type.name() == "property" {
            crate::inverse::property_composed(self, cx, tenant).await?;
        }
        Ok(n)
    }

    /// Deletes an entity's terms and identifiers.
    async fn delete_index_rows(cx: &PgCx, tenant: &str, id: &str) -> Result<u64, String> {
        let mut n = 0;
        for statement in [
            "DELETE FROM view.term WHERE tenant = $1 AND entity_id = $2",
            "DELETE FROM view.identifier WHERE tenant = $1 AND entity_id = $2",
        ] {
            n += cx
                .execute(statement, &[&tenant, &id])
                .await
                .map_err(|e| sql(&e))?;
        }
        Ok(n)
    }

    /// Composes `id` on `tenant` as it stands: the tenant's row of the entity with its
    /// terms, identifiers and references, and those of the other members of its cluster
    /// there, each of which holds the fused body. What an erasure does in its own unit of
    /// work (03 §9.10), and the worker's fan-out for a queued key.
    ///
    /// # Errors
    ///
    /// The database's, or a record that does not decode.
    pub(crate) async fn compose(
        &self,
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
    ) -> Result<u64, String> {
        Ok(self.resolve_subject(cx, tenant, id, None).await?
            + self.resolve_members(cx, tenant, id, None).await?)
    }

    /// Recomputes one `(tenant, id)` row and its terms and identifiers.
    pub(crate) async fn resolve_subject(
        &self,
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        current: Option<&Record>,
    ) -> Result<u64, String> {
        self.resolve_subject_at(cx, tenant, id, current, false)
            .await
    }

    /// [`Self::resolve_subject`]: the rows are the subject's state as it stands, with a new
    /// `resolved_version` drawn from `view.resolved_version_seq`, once however many records
    /// of a block it folds (03 §9.3). The block and shared upserts below draw the same way:
    /// implements 0119 §5 (A2).
    ///
    /// `queued` is a composition another entity asked for, the worker's: it takes a tenant's
    /// row that the entity needs no longer ([`Self::as_shared`]).
    #[allow(clippy::too_many_lines)]
    async fn resolve_subject_at(
        &self,
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        current: Option<&Record>,
        queued: bool,
    ) -> Result<u64, String> {
        let own = self.parts(cx, tenant, id, current).await?;
        let Fused {
            contributions,
            corrections,
            membership,
            canon,
        } = self.with_cluster(cx, tenant, id, &own, current).await?;
        let own_corrections = corrections_of(&own.local);
        let Parts {
            sources,
            local,
            headers,
            mirror_states,
            contributions: own_contributions,
            renamed,
        } = own;
        let mut first_seen = sources.iter().map(|s| s.synced_at).min();
        let Some(mut resolved) = resolve_with(&contributions, &corrections, &canon) else {
            return self.delete_rows(cx, tenant, id).await;
        };
        // What the entity's own statements project onto the entities they name: its rows
        // of `view.projected_statement` replaced, and each target whose rows changed
        // queued for composition (06 §7.5; 0116 §5).
        let local_at = local
            .latest
            .as_ref()
            .and_then(|h| i64::try_from(h.offset).ok());
        crate::inverse::compose(self, cx, tenant, id, local.state.entity.as_ref(), local_at)
            .await?;
        // The fused body under the member's own ID.
        resolved.entity.id = id.clone();
        // A member of a cluster is indexed by what its own graphs say: a search finds it by
        // its own label and collapses it into its cluster, and a reference is counted once,
        // by the member that makes it (0004 A27).
        let own_resolved = if membership.is_some() {
            resolve_with(&own_contributions, &own_corrections, &canon)
        } else {
            None
        };
        // Its sitelinks are indexed as its graphs have them, and the one whose page another
        // entity has is left out of what it shows (06 §4.5).
        let links = crate::sitelinks::rows(
            &own_resolved.as_ref().unwrap_or(&resolved).entity,
            &own_contributions,
        );
        let alone = [id.as_str().to_string()];
        crate::sitelinks::drop_lost(
            cx,
            self,
            tenant,
            &mut resolved.entity,
            &contributions,
            membership.as_ref().map_or(&alone[..], |m| &m.members[..]),
        )
        .await?;
        let page_id = headers
            .iter()
            .filter_map(|h| h.page_id)
            .max()
            .ok_or_else(|| format!("no record for `{id}` carries a page ID (0013 §6)"))?;
        let page_id = i64::try_from(page_id).map_err(|e| e.to_string())?;
        // The resolved JSON is needed either way (the stored copy, or the size), so it is
        // built once and the comparison reuses it; the cheap conditions go first.
        let json = resolved.canonical_json();
        if queued
            && !tenant.is_empty()
            && membership.is_none()
            && sources.iter().all(|s| s.tenant.is_empty())
            && self.as_shared(cx, tenant, id, &json).await?
        {
            return self.delete_overlay(cx, tenant, &resolved.entity).await;
        }
        let single_source = contributions.len() == 1
            && own_contributions.len() == 1
            && (mirror_states == 1 || local.single_whole)
            && !renamed
            && resolved.equals_given(&json, &contributions[0].entity);
        let (kind, blob): (&str, Option<Vec<u8>>) = if single_source {
            ("source", None)
        } else {
            ("materialized", Some(json.as_bytes().to_vec()))
        };
        let size = i32::try_from(json.len()).unwrap_or(i32::MAX);
        let surrogate = if id.form() == IdForm::Keyed {
            header_key_for(cx, id)
                .await?
                .and_then(|k| parse_surrogate_key(&k).map(|(_, n)| n))
        } else {
            None
        };
        let local_offset = local
            .latest
            .as_ref()
            .map(|h| i64::try_from(h.offset))
            .transpose()
            .map_err(|e| e.to_string())?;
        let local_revid = local
            .latest
            .as_ref()
            .and_then(|h| h.revid)
            .map(i64::try_from)
            .transpose()
            .map_err(|e| e.to_string())?;
        let retention = local.state.retention.map(|r| match r {
            Retention::Cascade => "cascade",
            Retention::Orphan => "orphan",
            Retention::Retain => "retain",
        });
        let first_seen = first_seen
            .get_or_insert_with(|| {
                time_of(headers.iter().map(|h| h.appended_at).min().unwrap_or(0))
            })
            .to_owned();
        // The four writes are independent once resolution is done; issued together they
        // go down the connection in one flush (tokio-postgres pipelines concurrently
        // polled queries), and the order within each pair (delete, then insert) holds.
        let id_text = id.as_str();
        let type_name = resolved.entity.entity_type.name();
        let cluster_id = membership.as_ref().map(|m| m.cluster_id);
        let canonical_id = membership.as_ref().map(|m| m.canonical.as_str());
        let entity_row = async {
            cx.execute(
                &format!(
                "INSERT INTO view.entity (tenant, id, type, page_id, surrogate, cluster_id, canonical_id, retention,
                                          first_seen, local_offset, local_revid, resolved_version, generation,
                                          resolved_kind, resolved, resolved_size, deleted)
                 VALUES ($1, $2, $3, $4, $5, $13, COALESCE($14, $2), $6, $7, $8, $9,
                         nextval('view.resolved_version_seq'), 0, $10, $11, $12, {})
                 ON CONFLICT (tenant, id) DO UPDATE SET
                   type = EXCLUDED.type, page_id = EXCLUDED.page_id, surrogate = EXCLUDED.surrogate,
                   cluster_id = EXCLUDED.cluster_id, canonical_id = EXCLUDED.canonical_id,
                   retention = EXCLUDED.retention, first_seen = LEAST(view.entity.first_seen, EXCLUDED.first_seen),
                   local_offset = EXCLUDED.local_offset, local_revid = EXCLUDED.local_revid,
                   resolved_version = EXCLUDED.resolved_version,
                   resolved_kind = EXCLUDED.resolved_kind, resolved = EXCLUDED.resolved, resolved_size = EXCLUDED.resolved_size",
                    crate::moderation::entity_deleted("$1", "$2")
                ),
                &[
                    &tenant,
                    &id_text,
                    &type_name,
                    &page_id,
                    &surrogate,
                    &retention,
                    &first_seen,
                    &local_offset,
                    &local_revid,
                    &kind,
                    &blob,
                    &size,
                    &cluster_id,
                    &canonical_id,
                ],
            )
            .await
            .map_err(|e| sql(&e))
        };
        let indexed = own_resolved.as_ref().unwrap_or(&resolved);
        let targets = crate::refs::rows(&indexed.entity);
        let links = sitelinks_under([(id_text, &links)]);
        let subject = [id_text];
        let written = total(
            tokio::join!(
                entity_row,
                Self::write_terms(cx, tenant, id, indexed),
                Self::write_identifiers(cx, tenant, id, indexed),
                write_sitelinks(cx, tenant, &subject, &links),
                crate::refs::write_one(cx, tenant, id, &targets),
            )
            .into(),
        )?;
        crate::rdf_work::queue(cx, tenant, &[id.as_str()]).await?;
        // A property's statements declare what is projected (06 §7.1): a change to them
        // is reconciled once its own rows are written.
        if resolved.entity.entity_type.name() == "property" {
            crate::inverse::property_composed(self, cx, tenant).await?;
        }
        Ok(written)
    }

    /// Replaces the subject's `view.term` rows: one delete, one multi-row insert.
    ///
    /// A tenant's row (a local entity, an overlay) holds every language. A shared row
    /// (`tenant = ''`, a mirrored entity) holds only the instance's term languages (05 §5.8;
    /// 0070 §6; 0082 §6): the other languages stay in the record, which `wbgetentities`
    /// reads. The set is [`SHARED_TERM_LANGUAGES`], applied inside the insert, so the rows
    /// follow the configuration in the store with no extra round trip; a change to it
    /// reaches rows already written when the entity projection is rebuilt.
    async fn write_terms(
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        resolved: &Resolved,
    ) -> Result<u64, String> {
        let mut n = cx
            .execute(
                "DELETE FROM view.term WHERE tenant = $1 AND entity_id = $2",
                &[&tenant, &id.as_str()],
            )
            .await
            .map_err(|e| sql(&e))?;
        let mut kinds: Vec<i16> = Vec::new();
        let mut langs: Vec<&str> = Vec::new();
        let mut ordinals: Vec<i16> = Vec::new();
        let mut texts: Vec<&str> = Vec::new();
        for (kind, lang, ordinal, text) in term_rows(&resolved.entity) {
            kinds.push(kind);
            langs.push(lang);
            ordinals.push(ordinal);
            texts.push(text);
        }
        if !kinds.is_empty() {
            n += cx
                .execute(
                    &format!(
                        "WITH {SHARED_TERM_LANGUAGES}
                         INSERT INTO view.term (tenant, entity_id, kind, lang, ordinal, text)
                         SELECT $1, $2, t.kind, t.lang, t.ordinal, t.text
                         FROM unnest($3::smallint[], $4::text[], $5::smallint[], $6::text[]) AS t(kind, lang, ordinal, text)
                         WHERE $1 <> '' OR t.lang IN (SELECT lang FROM shared_term_languages)"
                    ),
                    &[&tenant, &id.as_str(), &kinds, &langs, &ordinals, &texts],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        Ok(n)
    }

    /// Replaces the subject's `view.identifier` rows: one delete, one multi-row insert.
    /// The same `(property, value, graph)` asserted twice keeps the later statement's
    /// ID, as the row-at-a-time upsert did.
    async fn write_identifiers(
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        resolved: &Resolved,
    ) -> Result<u64, String> {
        let mut n = cx
            .execute(
                "DELETE FROM view.identifier WHERE tenant = $1 AND entity_id = $2",
                &[&tenant, &id.as_str()],
            )
            .await
            .map_err(|e| sql(&e))?;
        let rows = identifier_rows(resolved);
        if rows.is_empty() {
            return Ok(n);
        }
        let mut properties: Vec<&str> = Vec::with_capacity(rows.len());
        let mut keys: Vec<&str> = Vec::with_capacity(rows.len());
        let mut graphs: Vec<&str> = Vec::with_capacity(rows.len());
        let mut sids: Vec<&str> = Vec::with_capacity(rows.len());
        for ((property, key, graph), sid) in &rows {
            properties.push(property);
            keys.push(key.as_str());
            graphs.push(graph);
            sids.push(sid);
        }
        n += cx
            .execute(
                "INSERT INTO view.identifier (tenant, property, value_key, entity_id, graph, statement_id)
                 SELECT $1, t.property, t.value_key, $2, t.graph, t.statement_id
                 FROM unnest($3::text[], $4::text[], $5::text[], $6::text[]) AS t(property, value_key, graph, statement_id)",
                &[&tenant, &id.as_str(), &properties, &keys, &graphs, &sids],
            )
            .await
            .map_err(|e| sql(&e))?;
        Ok(n)
    }

    /// [`Projection::apply_many`] for a block of one partition (0013 §9, A71). A mirror's `put`
    /// whose subject is in no other graph and no tenant's overlay resolves to its own state,
    /// so its rows come from the record alone: they are computed on worker threads and
    /// written with one statement per table for the block. Every other record (another
    /// operation, a keyed subject, a subject named twice in the block, or one another graph
    /// or an overlay also holds) is applied as [`Projection::apply`] applies it.
    async fn apply_block(&self, cx: &PgCx, records: &[Record]) -> Result<Applied, String> {
        let info = partition_info(cx, records[0].header().partition).await?;
        let graph = info.name.clone();
        let mut fast: Vec<(&Record, Arc<Operation>)> = Vec::new();
        let mut slow: Vec<&Record> = Vec::new();
        if !info.tenant.is_empty() || !graph.starts_with("mirror/") {
            slow.extend(records);
        } else {
            for record in records {
                match operation(record)? {
                    Some(op) if matches!(&*op, Operation::Put { id, .. } if id.form() != IdForm::Keyed) =>
                    {
                        fast.push((record, op));
                    }
                    _ => slow.push(record),
                }
            }
        }
        // A subject named twice in the block, or held elsewhere, goes the per-record way.
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for (_, op) in &fast {
            *seen.entry(put(op).0.as_str().to_string()).or_default() += 1;
        }
        let ids: Vec<&str> = seen.keys().map(String::as_str).collect();
        let held: std::collections::BTreeSet<String> = if ids.is_empty() {
            std::collections::BTreeSet::new()
        } else {
            cx.query(
                "SELECT entity_id FROM view.entity_source
                 WHERE entity_id = ANY($1) AND NOT (tenant = '' AND graph = $2)
                 UNION SELECT id FROM view.entity WHERE id = ANY($1) AND tenant <> ''
                 UNION SELECT entity_id FROM view.cluster_member WHERE entity_id = ANY($1)",
                &[&ids, &graph],
            )
            .await
            .map_err(|e| sql(&e))?
            .iter()
            .map(|r| r.get(0))
            .collect()
        };
        let (fast, moved): (Vec<_>, Vec<_>) = fast.into_iter().partition(|(_, op)| {
            let id = put(op).0.as_str();
            seen[id] == 1 && !held.contains(id)
        });
        slow.extend(moved.into_iter().map(|(r, _)| r));
        slow.sort_by_key(|r| r.header().offset);

        let rows = shared_rows(&graph, fast)?;
        let mut n = write_shared_rows(cx, &rows).await?;
        // A tenant's records, each about one entity, touch that entity's rows alone: the
        // keys together, a key's records in order (0013 A93). A shared partition's
        // records reach every tenant's overlay, and a `convert` two entities: in order.
        let one_entity = |record: &&Record| matches!(operation(record), Ok(Some(op)) if !crate::identity::is_link(&op));
        if !info.tenant.is_empty() && slow.len() == records.len() && slow.iter().all(one_entity) {
            let tenant = info.tenant.as_str();
            // The entities whose one source is the tenant's `local` graph are resolved
            // from the block's states and written a table at a time (0013 A95); the
            // rest a key at a time.
            let (written, rest) = self.apply_local_block(cx, &info, records).await?;
            let applied = crate::common::by_key_groups(rest, &|group: Vec<&Record>| {
                Box::pin(self.apply_group(cx, tenant, group))
            })
            .await?;
            return Ok(Applied::rows(
                applied.rows + usize::try_from(n + written).unwrap_or(0),
            ));
        }
        let mut fanout = Vec::new();
        for record in slow {
            n += self.apply_one(cx, record, &mut fanout).await?;
        }
        Ok(Applied {
            rows: usize::try_from(n).unwrap_or(0),
            fanout,
        })
    }

    /// A key's records in a tenant's block. A key that repeats where its rows cannot
    /// differ ([`repeats`]) is resolved once, as it stands after its last record, for
    /// all its records (0013 A93); any other one record after another.
    async fn apply_group(
        &self,
        cx: &PgCx,
        tenant: &str,
        group: Vec<&Record>,
    ) -> Result<Applied, String> {
        let whole = (1..group.len()).all(|i| repeats(&group[..i], group[i]));
        let mut n = 0;
        match (group.last(), whole) {
            (Some(last), true) if group.len() > 1 => {
                if let Some(id) = operation(last)?.as_deref().and_then(entity_subject) {
                    n += self
                        .resolve_subject_at(cx, tenant, &id, Some(last), false)
                        .await?;
                    n += self.resolve_members(cx, tenant, &id, Some(last)).await?;
                }
            }
            _ => {
                // A tenant's record reaches no other tenant: nothing is fanned out.
                let mut none = Vec::new();
                for record in group {
                    n += self.apply_one(cx, record, &mut none).await?;
                }
            }
        }
        Ok(Applied::rows(usize::try_from(n).unwrap_or(0)))
    }

    /// The rows of a tenant's `local` block written a table at a time (0013 A95), for
    /// the entities whose one source is that graph: a local entity nothing mirrors or
    /// overlays, whose state the block's last record of it left (`view.graph_state`,
    /// which the revision-state projection has written for the whole block). Such an
    /// entity resolves to its local state and corrections alone, as
    /// [`Self::resolve_subject`] finds, so the block's are read in two statements (their
    /// sources, their states), resolved in memory, and written with one upsert of
    /// `view.entity` and one delete and one insert each of their terms and identifiers.
    /// A key that repeats is taken only where it may be resolved once ([`repeats`]).
    ///
    /// Returns the rows written and the records left for the caller: every record of
    /// an entity not taken (another source, a foreign or keyed ID, a state that
    /// resolves to nothing, records that may not be resolved once).
    #[allow(clippy::too_many_lines)]
    async fn apply_local_block<'r>(
        &self,
        cx: &PgCx,
        info: &crate::common::PartitionInfo,
        records: &'r [Record],
    ) -> Result<(u64, Vec<&'r Record>), String> {
        let all = || (0, records.iter().collect());
        if info.name != "local" || records.len() < 2 {
            return Ok(all());
        }
        let tenant = info.tenant.as_str();
        // On a tenant that projects statements, the entities that project one, carry
        // one or declare a rule are composed the per-record way, which writes what an
        // entity projects and reads what is projected onto it; the rest of the block
        // is taken here (0116 A5). The rules are read once for the block.
        let rules = if crate::inverse::in_use(cx, tenant).await? {
            let role = crate::roles::bound(cx, tenant, crate::inverse::ROLE).await?;
            Some(crate::inverse::rules(cx, self, tenant, &role).await?)
        } else {
            None
        };
        // The block's records by subject, in the order the subjects first come.
        let mut groups: Vec<(EntityId, Vec<&Record>)> = Vec::new();
        let mut index: BTreeMap<String, usize> = BTreeMap::new();
        for record in records {
            let Some(id) = operation(record)?.as_deref().and_then(entity_subject) else {
                return Ok(all());
            };
            if let Some(&i) = index.get(id.as_str()) {
                groups[i].1.push(record);
            } else {
                index.insert(id.as_str().to_string(), groups.len());
                groups.push((id, vec![record]));
            }
        }
        let candidates: Vec<&str> = groups
            .iter()
            .filter(|(id, group)| {
                id.form() == IdForm::Local
                    && group
                        .iter()
                        .all(|r| r.header().key.as_deref() == Some(id.as_str()))
                    && (1..group.len()).all(|i| repeats(&group[..i], group[i]))
            })
            .map(|(id, _)| id.as_str())
            .collect();
        // A member of a cluster resolves from every member's graphs, not its own alone.
        let clustered: std::collections::BTreeSet<String> = if candidates.is_empty() {
            std::collections::BTreeSet::new()
        } else {
            cx.query(
                "SELECT entity_id FROM view.cluster_member WHERE tenant = $1 AND entity_id = ANY($2)",
                &[&tenant, &candidates],
            )
            .await
            .map_err(|e| sql(&e))?
            .iter()
            .map(|r| r.get(0))
            .collect()
        };
        // An entity that is the source or the target of a projected statement.
        let projected: std::collections::BTreeSet<String> =
            if rules.is_some() && !candidates.is_empty() {
                crate::inverse::touched(cx, tenant, &candidates).await?
            } else {
                std::collections::BTreeSet::new()
            };
        let candidates: Vec<&str> = candidates
            .into_iter()
            .filter(|id| !clustered.contains(*id) && !projected.contains(*id))
            .collect();
        if candidates.is_empty() {
            return Ok(all());
        }
        // An entity's sources: taken when the tenant's `local` graph is the only one.
        let mut sources: BTreeMap<String, Vec<(String, String, std::time::SystemTime)>> =
            BTreeMap::new();
        for r in cx
            .query(
                "SELECT entity_id, tenant, graph, synced_at FROM view.entity_source
                 WHERE entity_id = ANY($1) AND (tenant = $2 OR tenant = '')",
                &[&candidates, &tenant],
            )
            .await
            .map_err(|e| sql(&e))?
        {
            sources
                .entry(r.get(0))
                .or_default()
                .push((r.get(1), r.get(2), r.get(3)));
        }
        let mut states: BTreeMap<String, (Vec<u8>, i64)> = cx
            .query(
                "SELECT entity_id, state, \"offset\" FROM view.graph_state
                 WHERE tenant = $1 AND graph = 'local' AND entity_id = ANY($2)",
                &[&tenant, &candidates],
            )
            .await
            .map_err(|e| sql(&e))?
            .iter()
            .map(|r| (r.get(0), (r.get(1), r.get(2))))
            .collect();
        // What each entity taken is resolved from: its last record, its state, when it
        // was first seen.
        let mut taken: Vec<(&EntityId, &Record, Vec<u8>, std::time::SystemTime)> = Vec::new();
        let mut rest: Vec<&Record> = Vec::new();
        for (id, group) in &groups {
            let last = group.last().expect("a group has a record");
            let first_seen = match sources.get(id.as_str()).map(Vec::as_slice) {
                Some([(t, g, synced)]) if t == tenant && g == "local" => Some(*synced),
                _ => None,
            };
            let offset = i64::try_from(last.header().offset).map_err(|e| e.to_string())?;
            let state = match states.get(id.as_str()) {
                Some((_, o)) if *o == offset => states.remove(id.as_str()).map(|(b, _)| b),
                _ => None,
            };
            match (candidates.contains(&id.as_str()), first_seen, state) {
                (true, Some(first_seen), Some(state)) => {
                    taken.push((id, last, state, first_seen));
                }
                _ => rest.extend(group.iter().copied()),
            }
        }
        let resolve_one = |(id, last, state, first_seen): (
            &EntityId,
            &'r Record,
            Vec<u8>,
            std::time::SystemTime,
        )|
         -> Result<Result<LocalRows, &'r Record>, String> {
            let state = crate::revision_state::decode(&state)?;
            let Some(entity) = state
                .entity
                .as_ref()
                .filter(|_| state.redirect_to.is_none())
            else {
                return Ok(Err(last));
            };
            if let Some(rules) = &rules
                && crate::inverse::concerns(id, entity, rules)
            {
                return Ok(Err(last));
            }
            let contributions = [Contribution {
                graph: "local".to_string(),
                entity: entity.clone(),
                upstream_id: None,
            }];
            let corrections: BTreeMap<StatementId, Correction> = state
                .corrections
                .iter()
                .map(|(k, c)| {
                    (
                        k.clone(),
                        match c {
                            LocalCorrection::Rank(r) => Correction::Rank(*r),
                            LocalCorrection::Suppress => Correction::Suppress,
                        },
                    )
                })
                .collect();
            let Some(resolved) = resolve(&contributions, &corrections) else {
                return Ok(Err(last));
            };
            let h = last.header();
            let page_id = h
                .page_id
                .ok_or_else(|| format!("no record for `{id}` carries a page ID (0013 §6)"))?;
            let whole = matches!(
                operation(last)?.as_deref(),
                Some(Operation::Create { .. } | Operation::Adopt { .. })
            );
            let json = resolved.canonical_json();
            let single_source = state.offsets.len() == 1
                && whole
                && resolved.equals_given(&json, &contributions[0].entity);
            let (kind, blob) = if single_source {
                ("source", None)
            } else {
                ("materialized", Some(json.as_bytes().to_vec()))
            };
            Ok(Ok(LocalRows {
                id: id.as_str().to_string(),
                type_name: resolved.entity.entity_type.name().to_string(),
                page_id: i64::try_from(page_id).map_err(|e| e.to_string())?,
                retention: state.retention.map(|r| match r {
                    Retention::Cascade => "cascade",
                    Retention::Orphan => "orphan",
                    Retention::Retain => "retain",
                }),
                first_seen,
                local_offset: i64::try_from(h.offset).map_err(|e| e.to_string())?,
                local_revid: h
                    .revid
                    .map(i64::try_from)
                    .transpose()
                    .map_err(|e| e.to_string())?,
                kind,
                blob,
                size: i32::try_from(json.len()).unwrap_or(i32::MAX),
                terms: term_rows(&resolved.entity)
                    .into_iter()
                    .map(|(k, l, o, x)| (k, l.to_string(), o, x.to_string()))
                    .collect(),
                identifiers: identifier_rows(&resolved)
                    .into_iter()
                    .map(|((p, key, g), sid)| (p.to_string(), key, g.to_string(), sid.to_string()))
                    .collect(),
                sitelinks: crate::sitelinks::rows(&resolved.entity, &contributions),
                refs: crate::refs::rows(&resolved.entity),
            }))
        };
        let resolved: Vec<_> = if taken.len() < 64 {
            taken.into_iter().map(resolve_one).collect()
        } else {
            crate::common::par_map(taken, resolve_one)
        };
        let mut rows = Vec::with_capacity(resolved.len());
        for r in resolved {
            match r? {
                Ok(row) => rows.push(row),
                // A state that resolves to nothing: the key's records, the full way.
                Err(last) => {
                    let key = last.header().key.as_deref();
                    rest.extend(records.iter().filter(|r| r.header().key.as_deref() == key));
                }
            }
        }
        // An entity that names a property a redirect retired is composed the full way,
        // which puts it under the one it stands for (04 §4.10).
        let named: std::collections::BTreeSet<&String> = rows
            .iter()
            .flat_map(|r| r.refs.iter().map(|(id, _)| id))
            .collect();
        let named: Vec<String> = named.into_iter().cloned().collect();
        let retired = crate::identity::retired_properties(cx, tenant, &named).await?;
        if !retired.is_empty() {
            let (moved, kept): (Vec<_>, Vec<_>) = rows
                .into_iter()
                .partition(|r| r.refs.iter().any(|(id, _)| retired.contains_key(id)));
            rows = kept;
            for id in moved.iter().map(|r| r.id.as_str()) {
                rest.extend(
                    records
                        .iter()
                        .filter(|r| r.header().key.as_deref() == Some(id)),
                );
            }
        }
        rest.sort_by_key(|r| r.header().offset);
        let written = write_local_rows(cx, tenant, &rows).await?;
        Ok((written, rest))
    }

    /// What [`Projection::apply`] does for one record: the subject's row, and on a shared
    /// partition every tenant's overlay of it.
    async fn apply_one(
        &self,
        cx: &PgCx,
        record: &Record,
        fanout: &mut Vec<Target>,
    ) -> Result<u64, String> {
        let info = partition_info(cx, record.header().partition).await?;
        let Some(op) = operation(record)? else {
            return Ok(0);
        };
        let mut ids: Vec<EntityId> = entity_subject(&op).into_iter().collect();
        if !info.tenant.is_empty() && crate::identity::is_link(&op) {
            // A link changes the clusters of the entities it reaches, which the identity
            // projection has recomputed: each is resolved again, inside or outside one.
            let mut seeds: Vec<String> = ids.iter().map(|i| i.as_str().to_string()).collect();
            if let Some(both) = op.link_ids() {
                seeds.extend(both.iter().map(|i| i.as_str().to_string()));
            }
            if let Operation::Convert { local, .. } = &*op {
                seeds.push(local.as_str().to_string());
            }
            if let Operation::Remove {
                link: Some(Link::Redirect { to, .. }),
                ..
            } = &*op
            {
                seeds.push(to.as_str().to_string());
            }
            let mut n = 0;
            for id in crate::identity::component(cx, &info.tenant, seeds).await? {
                if let Ok(id) = EntityId::parse(&id) {
                    n += self
                        .resolve_subject(cx, &info.tenant, &id, Some(record))
                        .await?;
                }
            }
            return Ok(n);
        }
        if let Operation::Convert { local, .. } = &*op {
            ids.push(local.clone());
        }
        let mut n = 0;
        for id in &ids {
            if info.tenant.is_empty() {
                n += self.resolve_subject(cx, "", id, Some(record)).await?;
                n += self.resolve_members(cx, "", id, Some(record)).await?;
                // Every tenant that overlays the entity composes it again, as fan-out:
                // inside the budget where the write has one, by the worker otherwise
                // (03 §6.2; 0083 §2).
                fanout.extend(
                    Self::overlay_tenants(cx, id)
                        .await?
                        .into_iter()
                        .map(|tenant| Target {
                            tenant,
                            key: id.as_str().to_string(),
                        }),
                );
            } else {
                n += self
                    .resolve_subject(cx, &info.tenant, id, Some(record))
                    .await?;
                n += self
                    .resolve_members(cx, &info.tenant, id, Some(record))
                    .await?;
            }
        }
        Ok(n)
    }

    /// Resolves the other members of `id`'s cluster on `tenant` again: each member's row is
    /// the cluster's fused body, so a change to one changes them all (04 §4.4).
    async fn resolve_members(
        &self,
        cx: &PgCx,
        tenant: &str,
        id: &EntityId,
        current: Option<&Record>,
    ) -> Result<u64, String> {
        let Some(m) = crate::identity::membership(cx, tenant, id.as_str()).await? else {
            return Ok(0);
        };
        let mut n = 0;
        for member in m.members.iter().filter(|m| m.as_str() != id.as_str()) {
            if let Ok(other) = EntityId::parse(member) {
                n += self.resolve_subject(cx, tenant, &other, current).await?;
            }
        }
        Ok(n)
    }

    /// The tenants whose rows a shared-partition record about `id` touches: every tenant
    /// with an overlay row or a local cursor for the key.
    pub(crate) async fn overlay_tenants(cx: &PgCx, id: &EntityId) -> Result<Vec<String>, String> {
        let rows = cx
            .query(
                "SELECT tenant FROM view.entity WHERE id = $1 AND tenant <> ''
                 UNION SELECT tenant FROM view.entity_source WHERE entity_id = $1 AND tenant <> ''",
                &[&id.as_str()],
            )
            .await
            .map_err(|e| sql(&e))?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }
}

/// One local entity's rows in its tenant, resolved from its local state alone
/// ([`EntityProjection::apply_local_block`]).
struct LocalRows {
    id: String,
    type_name: String,
    page_id: i64,
    retention: Option<&'static str>,
    first_seen: std::time::SystemTime,
    local_offset: i64,
    local_revid: Option<i64>,
    kind: &'static str,
    blob: Option<Vec<u8>>,
    size: i32,
    /// `(kind, lang, ordinal, text)`.
    terms: Vec<(i16, String, i16, String)>,
    /// `(property, value key, graph, statement ID)`; the key is text only in the
    /// insert's array (0129 §2).
    identifiers: Vec<(String, ValueKey, String, String)>,
    /// Its `view.sitelink` rows.
    sitelinks: Vec<crate::sitelinks::Row>,
    /// `(target, roles)`: its `view.entity_ref` rows ([`crate::refs::rows`]).
    refs: Vec<(String, i16)>,
}

/// Writes [`LocalRows`] for a block (0013 A95): one upsert of `view.entity`, and the
/// terms and identifiers replaced with one delete and one insert each; the columns and
/// the conflict rule are those of [`EntityProjection::resolve_subject`], a row for a row.
#[allow(clippy::too_many_lines)]
async fn write_local_rows(cx: &PgCx, tenant: &str, rows: &[LocalRows]) -> Result<u64, String> {
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let types: Vec<&str> = rows.iter().map(|r| r.type_name.as_str()).collect();
    let pages: Vec<i64> = rows.iter().map(|r| r.page_id).collect();
    let retentions: Vec<Option<&str>> = rows.iter().map(|r| r.retention).collect();
    let first: Vec<std::time::SystemTime> = rows.iter().map(|r| r.first_seen).collect();
    let offsets: Vec<i64> = rows.iter().map(|r| r.local_offset).collect();
    let revids: Vec<Option<i64>> = rows.iter().map(|r| r.local_revid).collect();
    let kinds: Vec<&str> = rows.iter().map(|r| r.kind).collect();
    let blobs: Vec<Option<&[u8]>> = rows.iter().map(|r| r.blob.as_deref()).collect();
    let sizes: Vec<i32> = rows.iter().map(|r| r.size).collect();
    let (mut te, mut tk, mut tl, mut to, mut tx) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut ie, mut ip, mut iv, mut ig, mut is) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for r in rows {
        for (kind, lang, ordinal, text) in &r.terms {
            te.push(r.id.as_str());
            tk.push(*kind);
            tl.push(lang.as_str());
            to.push(*ordinal);
            tx.push(text.as_str());
        }
        for (property, key, graph, sid) in &r.identifiers {
            ie.push(r.id.as_str());
            ip.push(property.as_str());
            iv.push(key.as_str());
            ig.push(graph.as_str());
            is.push(sid.as_str());
        }
    }
    let entity_rows = async {
        cx.execute(
            &format!(
            "INSERT INTO view.entity (tenant, id, type, page_id, surrogate, cluster_id, canonical_id, retention,
                                      first_seen, local_offset, local_revid, resolved_version, generation,
                                      resolved_kind, resolved, resolved_size, deleted)
             SELECT $1, t.id, t.type, t.page_id, NULL, NULL, t.id, t.retention, t.first_seen, t.local_offset,
                    t.local_revid, nextval('view.resolved_version_seq'), 0, t.kind, t.resolved, t.size, {}
             FROM unnest($2::text[], $3::text[], $4::bigint[], $5::text[], $6::timestamptz[], $7::bigint[],
                         $8::bigint[], $9::text[], $10::bytea[], $11::int[])
                  AS t(id, type, page_id, retention, first_seen, local_offset, local_revid, kind, resolved, size)
             ON CONFLICT (tenant, id) DO UPDATE SET
               type = EXCLUDED.type, page_id = EXCLUDED.page_id, surrogate = EXCLUDED.surrogate,
               retention = EXCLUDED.retention, first_seen = LEAST(view.entity.first_seen, EXCLUDED.first_seen),
               local_offset = EXCLUDED.local_offset, local_revid = EXCLUDED.local_revid,
               resolved_version = EXCLUDED.resolved_version,
               resolved_kind = EXCLUDED.resolved_kind, resolved = EXCLUDED.resolved, resolved_size = EXCLUDED.resolved_size",
                crate::moderation::entity_deleted("$1", "t.id")
            ),
            &[
                &tenant, &ids, &types, &pages, &retentions, &first, &offsets, &revids, &kinds,
                &blobs, &sizes,
            ],
        )
        .await
        .map_err(|e| sql(&e))
    };
    // A delete and its insert in order; the tables together.
    let term_rows = async {
        let mut n = cx
            .execute(
                "DELETE FROM view.term WHERE tenant = $1 AND entity_id = ANY($2)",
                &[&tenant, &ids],
            )
            .await
            .map_err(|e| sql(&e))?;
        if !te.is_empty() {
            n += cx
                .execute(
                    "INSERT INTO view.term (tenant, entity_id, kind, lang, ordinal, text)
                     SELECT $1, t.entity_id, t.kind, t.lang, t.ordinal, t.text
                     FROM unnest($2::text[], $3::smallint[], $4::text[], $5::smallint[], $6::text[])
                          AS t(entity_id, kind, lang, ordinal, text)",
                    &[&tenant, &te, &tk, &tl, &to, &tx],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        Ok::<u64, String>(n)
    };
    let identifier_rows = async {
        let mut n = cx
            .execute(
                "DELETE FROM view.identifier WHERE tenant = $1 AND entity_id = ANY($2)",
                &[&tenant, &ids],
            )
            .await
            .map_err(|e| sql(&e))?;
        if !ie.is_empty() {
            n += cx
                .execute(
                    "INSERT INTO view.identifier (tenant, property, value_key, entity_id, graph, statement_id)
                     SELECT $1, t.property, t.value_key, t.entity_id, t.graph, t.statement_id
                     FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[])
                          AS t(entity_id, property, value_key, graph, statement_id)",
                    &[&tenant, &ie, &ip, &iv, &ig, &is],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        Ok::<u64, String>(n)
    };
    let refs: Vec<(&str, &str, i16)> = rows
        .iter()
        .flat_map(|r| {
            r.refs
                .iter()
                .map(|(t, roles)| (r.id.as_str(), t.as_str(), *roles))
        })
        .collect();
    let ref_rows = crate::refs::write(cx, tenant, &ids, &refs);
    let links = sitelinks_under(rows.iter().map(|r| (r.id.as_str(), &r.sitelinks)));
    let link_rows = write_sitelinks(cx, tenant, &ids, &links);
    let written =
        total(tokio::join!(entity_rows, term_rows, identifier_rows, link_rows, ref_rows).into())?;
    crate::rdf_work::queue(cx, tenant, &ids).await?;
    Ok(written)
}

/// Each entity's rows beside its ID, as [`write_sitelinks`] takes them.
fn sitelinks_under<'a>(
    of: impl IntoIterator<Item = (&'a str, &'a Vec<crate::sitelinks::Row>)>,
) -> Vec<(&'a str, &'a crate::sitelinks::Row)> {
    of.into_iter()
        .flat_map(|(id, rows)| rows.iter().map(move |r| (id, r)))
        .collect()
}

/// Replaces the `view.sitelink` rows of `entities` in `tenant` with `rows`, each under the entity it is of:
/// one delete, one insert. An entity with no row in `rows` is left with none. Where a URL came
/// or went, the other entities that hold it are composed again ([`crate::sitelinks::contested`]).
async fn write_sitelinks(
    cx: &PgCx,
    tenant: &str,
    entities: &[&str],
    rows: &[(&str, &crate::sitelinks::Row)],
) -> Result<u64, String> {
    if entities.is_empty() {
        return Ok(0);
    }
    let entities: Vec<&str> = entities.to_vec();
    let was: BTreeSet<crate::sitelinks::Held> = cx
        .query(
            "DELETE FROM view.sitelink WHERE tenant = $1 AND entity_id = ANY($2)
             RETURNING entity_id, url_key, graph",
            &[&tenant, &entities],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let now: BTreeSet<crate::sitelinks::Held> = rows
        .iter()
        .map(|(e, r)| {
            (
                (*e).to_string(),
                r.key.as_str().to_string(),
                r.graph.clone(),
            )
        })
        .collect();
    let changed: Vec<_> = was.symmetric_difference(&now).cloned().collect();
    crate::sitelinks::contested(cx, tenant, &changed, false).await?;
    let mut n = u64::try_from(was.len()).unwrap_or(u64::MAX);
    if rows.is_empty() {
        return Ok(n);
    }
    let of: Vec<&str> = rows.iter().map(|(e, _)| *e).collect();
    let keys: Vec<&str> = rows.iter().map(|(_, r)| r.key.as_str()).collect();
    let hosts: Vec<&str> = rows.iter().map(|(_, r)| r.host.as_str()).collect();
    let sites: Vec<Option<&str>> = rows.iter().map(|(_, r)| r.site_id.as_deref()).collect();
    let titles: Vec<&str> = rows.iter().map(|(_, r)| r.title.as_str()).collect();
    // An array of arrays is a matrix in Postgres; an item ID has no `|`.
    let badges: Vec<String> = rows.iter().map(|(_, r)| r.badges.join("|")).collect();
    let graphs: Vec<&str> = rows.iter().map(|(_, r)| r.graph.as_str()).collect();
    n += cx
        .execute(
            "INSERT INTO view.sitelink (tenant, url_key, entity_id, host, site_id, title, badges, graph)
             SELECT $1, t.url_key, t.entity_id, t.host, t.site_id, t.title,
                    string_to_array(t.badges, '|'), t.graph
             FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::text[])
                  AS t(entity_id, url_key, host, site_id, title, badges, graph)",
            &[&tenant, &of, &keys, &hosts, &sites, &titles, &badges, &graphs],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(n)
}

/// The rows that statements sent together changed, or what went wrong with them, from all
/// of their errors ([`crate::common::cause`]).
fn total(sent: [Result<u64, String>; 5]) -> Result<u64, String> {
    if sent.iter().any(Result::is_err) {
        return Err(crate::common::cause(sent.map(Result::err)));
    }
    Ok(sent.into_iter().flatten().sum())
}

/// One mirrored entity's shared rows, computed from its own state alone
/// ([`EntityProjection::apply_block`]).
struct SharedRows {
    id: String,
    page_id: i64,
    first_seen: std::time::SystemTime,
    core: Arc<RowCore>,
}

/// The part of [`SharedRows`] that the entity's state and graph determine, the record's
/// header aside: what a bootstrap load computes ahead, where the record is prepared
/// ([`crate::common::warm`]; 0013 A74).
pub(crate) struct RowCore {
    /// The graph it was resolved in.
    pub(crate) graph: String,
    type_name: String,
    kind: &'static str,
    blob: Option<Vec<u8>>,
    size: i32,
    /// `(kind, lang, ordinal, text)`.
    terms: Vec<(i16, String, i16, String)>,
    /// `(property, value key, graph, statement ID)`; the key is text only in the
    /// insert's array (0129 §2).
    identifiers: Vec<(String, ValueKey, String, String)>,
    /// Its `view.sitelink` rows.
    sitelinks: Vec<crate::sitelinks::Row>,
    /// `(target, roles)`: its `view.entity_ref` rows ([`crate::refs::rows`]).
    refs: Vec<(String, i16)>,
}

impl RowCore {
    /// The rows of an entity that is its graph's one contribution, resolved as
    /// [`EntityProjection::resolve_subject`] resolves such an entity: no corrections.
    /// `given` is the entity's canonical JSON, when the caller has already built it.
    fn of(graph: &str, entity: &Entity, given: Option<&str>) -> Result<Self, String> {
        // An unkeyed subject only ([`Self::ahead`]), so no item was mapped onto it.
        let contributions = [Contribution {
            graph: graph.to_string(),
            entity: entity.clone(),
            upstream_id: None,
        }];
        let resolved =
            resolve(&contributions, &BTreeMap::new()).ok_or("one contribution resolves")?;
        let json = resolved.canonical_json();
        let same = match given {
            Some(given) => {
                debug_assert_eq!(given, entity.to_canonical_json());
                json == given
            }
            None => resolved.equals_given(&json, &contributions[0].entity),
        };
        let (kind, blob) = if same {
            ("source", None)
        } else {
            ("materialized", Some(json.as_bytes().to_vec()))
        };
        Ok(Self {
            graph: graph.to_string(),
            type_name: resolved.entity.entity_type.name().to_string(),
            kind,
            blob,
            size: i32::try_from(json.len()).unwrap_or(i32::MAX),
            terms: term_rows(&resolved.entity)
                .into_iter()
                .map(|(k, l, o, x)| (k, l.to_string(), o, x.to_string()))
                .collect(),
            identifiers: identifier_rows(&resolved)
                .into_iter()
                .map(|((p, key, g), sid)| (p.to_string(), key, g.to_string(), sid.to_string()))
                .collect(),
            sitelinks: crate::sitelinks::rows(&resolved.entity, &contributions),
            refs: crate::refs::rows(&resolved.entity),
        })
    }

    /// The rows [`EntityProjection::apply_block`] may write for `op` in `graph`, computed
    /// ahead: for a mirror's `put` of an unkeyed subject, whether or not the block later
    /// finds the subject held elsewhere (it then resolves it the full way).
    pub(crate) fn ahead(graph: &str, op: &Operation, json: Option<&str>) -> Option<Self> {
        match op {
            Operation::Put { id, entity, .. }
                if graph.starts_with("mirror/") && id.form() != IdForm::Keyed =>
            {
                Self::of(graph, entity, json).ok()
            }
            _ => None,
        }
    }
}

/// The shared rows of entities each held by one mirror record and nothing else, resolved
/// as [`EntityProjection::resolve_subject`] resolves such an entity: the record's state its
/// one contribution, no corrections, the page ID its header's, `first_seen` its append time
/// (the entity source's `synced_at`). Rows computed ahead ([`RowCore`]) are used as they
/// are; the rest are spread over worker threads for a large block.
fn shared_rows(
    graph: &str,
    fast: Vec<(&Record, Arc<Operation>)>,
) -> Result<Vec<SharedRows>, String> {
    let one = |(record, op, core): (&Record, Arc<Operation>, Option<Arc<RowCore>>)| {
        let h = record.header();
        let (id, entity) = put(&op);
        let page_id = h
            .page_id
            .ok_or_else(|| format!("no record for `{id}` carries a page ID (0013 §6)"))?;
        let core = match core {
            Some(core) => core,
            None => Arc::new(RowCore::of(graph, entity, None)?),
        };
        Ok(SharedRows {
            id: id.as_str().to_string(),
            page_id: i64::try_from(page_id).map_err(|e| e.to_string())?,
            first_seen: time_of(h.appended_at),
            core,
        })
    };
    // Rows computed ahead (0013 A74) are taken as they are; the rest are computed here.
    let fast: Vec<_> = fast
        .into_iter()
        .map(|(r, op)| {
            let core = crate::common::warmed_rows(r, graph);
            (r, op, core)
        })
        .collect();
    let todo = fast.iter().filter(|(_, _, c)| c.is_none()).count();
    if todo < 64 {
        return fast.into_iter().map(one).collect();
    }
    crate::common::par_map(fast, one).into_iter().collect()
}

/// The subject and state of a `put`, which [`EntityProjection::apply_block`] has
/// checked every operation it passes on is.
fn put(op: &Operation) -> (&EntityId, &Entity) {
    match op {
        Operation::Put { id, entity, .. } => (id, entity),
        _ => unreachable!("apply_block passes on only puts"),
    }
}

/// Writes [`SharedRows`] for a block: one upsert of `view.entity`, and the terms (in the
/// instance's term languages, as [`EntityProjection::write_terms`] writes shared rows) and
/// identifiers replaced with one delete and one insert each.
async fn write_shared_rows(cx: &PgCx, rows: &[SharedRows]) -> Result<u64, String> {
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let types: Vec<&str> = rows.iter().map(|r| r.core.type_name.as_str()).collect();
    let pages: Vec<i64> = rows.iter().map(|r| r.page_id).collect();
    let first: Vec<std::time::SystemTime> = rows.iter().map(|r| r.first_seen).collect();
    let kinds: Vec<&str> = rows.iter().map(|r| r.core.kind).collect();
    let blobs: Vec<Option<&[u8]>> = rows.iter().map(|r| r.core.blob.as_deref()).collect();
    let sizes: Vec<i32> = rows.iter().map(|r| r.core.size).collect();
    let mut n = cx
        .execute(
            "INSERT INTO view.entity (tenant, id, type, page_id, surrogate, cluster_id, canonical_id, retention,
                                      first_seen, local_offset, local_revid, resolved_version, generation,
                                      resolved_kind, resolved, resolved_size, deleted)
             SELECT '', t.id, t.type, t.page_id, NULL, NULL, t.id, NULL, t.first_seen, NULL, NULL,
                    nextval('view.resolved_version_seq'), 0, t.kind, t.resolved, t.size, false
             FROM unnest($1::text[], $2::text[], $3::bigint[], $4::timestamptz[], $5::text[], $6::bytea[], $7::int[])
                  AS t(id, type, page_id, first_seen, kind, resolved, size)
             ON CONFLICT (tenant, id) DO UPDATE SET
               type = EXCLUDED.type, page_id = EXCLUDED.page_id, surrogate = EXCLUDED.surrogate,
               retention = EXCLUDED.retention, first_seen = LEAST(view.entity.first_seen, EXCLUDED.first_seen),
               local_offset = EXCLUDED.local_offset, local_revid = EXCLUDED.local_revid,
               resolved_version = EXCLUDED.resolved_version,
               resolved_kind = EXCLUDED.resolved_kind, resolved = EXCLUDED.resolved, resolved_size = EXCLUDED.resolved_size",
            &[&ids, &types, &pages, &first, &kinds, &blobs, &sizes],
        )
        .await
        .map_err(|e| sql(&e))?;
    for statement in [
        "DELETE FROM view.term WHERE tenant = '' AND entity_id = ANY($1)",
        "DELETE FROM view.identifier WHERE tenant = '' AND entity_id = ANY($1)",
    ] {
        n += cx.execute(statement, &[&ids]).await.map_err(|e| sql(&e))?;
    }
    let (mut te, mut tk, mut tl, mut to, mut tx) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut ie, mut ip, mut iv, mut ig, mut is) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for r in rows {
        for (kind, lang, ordinal, text) in &r.core.terms {
            te.push(r.id.as_str());
            tk.push(*kind);
            tl.push(lang.as_str());
            to.push(*ordinal);
            tx.push(text.as_str());
        }
        for (property, key, graph, sid) in &r.core.identifiers {
            ie.push(r.id.as_str());
            ip.push(property.as_str());
            iv.push(key.as_str());
            ig.push(graph.as_str());
            is.push(sid.as_str());
        }
    }
    if !te.is_empty() {
        n += cx
            .execute(
                &format!(
                    "WITH {SHARED_TERM_LANGUAGES}
                     INSERT INTO view.term (tenant, entity_id, kind, lang, ordinal, text)
                     SELECT '', t.entity_id, t.kind, t.lang, t.ordinal, t.text
                     FROM unnest($1::text[], $2::smallint[], $3::text[], $4::smallint[], $5::text[])
                          AS t(entity_id, kind, lang, ordinal, text)
                     WHERE t.lang IN (SELECT lang FROM shared_term_languages)"
                ),
                &[&te, &tk, &tl, &to, &tx],
            )
            .await
            .map_err(|e| sql(&e))?;
    }
    if !ie.is_empty() {
        n += cx
            .execute(
                "INSERT INTO view.identifier (tenant, property, value_key, entity_id, graph, statement_id)
                 SELECT '', t.property, t.value_key, t.entity_id, t.graph, t.statement_id
                 FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[])
                      AS t(entity_id, property, value_key, graph, statement_id)",
                &[&ie, &ip, &iv, &ig, &is],
            )
            .await
            .map_err(|e| sql(&e))?;
    }
    let refs: Vec<(&str, &str, i16)> = rows
        .iter()
        .flat_map(|r| {
            r.core
                .refs
                .iter()
                .map(|(t, roles)| (r.id.as_str(), t.as_str(), *roles))
        })
        .collect();
    n += crate::refs::write(cx, "", &ids, &refs).await?;
    let links = sitelinks_under(rows.iter().map(|r| (r.id.as_str(), &r.core.sitelinks)));
    n += write_sitelinks(cx, "", &ids, &links).await?;
    crate::rdf_work::queue(cx, "", &ids).await?;
    Ok(n)
}

/// An entity's `view.term` rows before the language test of [`SHARED_TERM_LANGUAGES`]:
/// `(kind, lang, ordinal, text)`, kind 1 a label, 2 a description, 3 an alias. What an index
/// cannot take is not in them (03 §4.3): a label's or an alias's row holds the start of it, and
/// a code no language has, or an alias past the last ordinal, has none.
fn term_rows(e: &Entity) -> Vec<(i16, &str, i16, &str)> {
    const LANG_BYTES: usize = 100;
    let mut out = Vec::new();
    for (lang, text) in &e.labels {
        out.push((1, lang.as_str(), 0, text.as_str()));
    }
    for (lang, text) in &e.descriptions {
        out.push((2, lang.as_str(), 0, text.as_str()));
    }
    for (lang, values) in &e.aliases {
        for (i, v) in values.iter().enumerate() {
            let Ok(ordinal) = i16::try_from(i) else { break };
            out.push((3, lang.as_str(), ordinal, v.as_str()));
        }
    }
    out.retain(|row| row.1.len() <= LANG_BYTES && indexable(&[e.id.as_str(), row.1]));
    for row in out.iter_mut().filter(|row| row.0 != 2) {
        row.3 = term_start(row.3);
    }
    out
}

/// What a label's or an alias's row holds of its text: all of it, or the start of one that
/// `term_prefix` could not hold (03 §4.3). Text that is searched for is cut the same.
pub(crate) fn term_start(text: &str) -> &str {
    // The index holds the text in lower case, which can be half as long again.
    &text[..text.floor_char_boundary(1_500)]
}

/// A resolved state's `view.identifier` rows: `(property, value key, graph)` to the
/// statement ID, the value keyed by the resolver bound to its property where one is
/// ([`crate::resolvers::bound`]; 06 §3.1). The same `(property, value, graph)` asserted twice keeps the
/// later statement's ID. A value that the index cannot hold beside its property and its entity
/// has no row: nothing is found by it.
fn identifier_rows(resolved: &Resolved) -> BTreeMap<(&str, ValueKey, &str), &str> {
    let mut rows = BTreeMap::new();
    for (s, prov) in resolved.entity.all_statements().zip(&resolved.statements) {
        let (Some(DataType::ExternalId), SnakKind::Value(v @ DataValue::String(_)), Some(sid)) =
            (s.mainsnak.datatype.as_ref(), &s.mainsnak.kind, &s.id)
        else {
            continue;
        };
        let key = value_key(
            v,
            Some(&DataType::ExternalId),
            &s.mainsnak.property,
            crate::resolvers::bound(),
        );
        let property = s.mainsnak.property.as_str();
        if !indexable(&[property, key.as_str(), resolved.entity.id.as_str()]) {
            continue;
        }
        for graph in &prov.graphs {
            rows.insert((property, key.clone(), graph.as_str()), sid.as_str());
        }
    }
    rows
}

/// Whether `later` leaves the rows it leaves one record at a time when the subject is
/// resolved after `earlier`, the records of the same key before it, and after it, with
/// nothing in between ([`Projection::repeats_in_block`]; 0013 A89).
fn repeats(earlier: &[&Record], later: &Record) -> bool {
    let whole = |op: &Operation| {
        matches!(
            op,
            Operation::Create { .. }
                | Operation::Adopt {
                    entity: Some(_),
                    redirect: None,
                    ..
                }
        )
    };
    let local = |op: &Operation| entity_subject(op).is_some_and(|id| id.form() == IdForm::Local);
    let at = later.header().appended_at;
    let Ok(Some(last)) = operation(later) else {
        return false;
    };
    if !local(&last) || !(whole(&last) || matches!(*last, Operation::Add { .. })) {
        return false;
    }
    earlier.iter().enumerate().all(|(i, record)| {
        record.header().appended_at == at
            && matches!(operation(record), Ok(Some(op))
                if local(&op)
                    && (whole(&op) || (i > 0 && matches!(*op, Operation::Add { .. }))))
    })
}

impl<B: Backend<Cx = PgCx>> Projection<B> for EntityProjection {
    fn name(&self) -> &'static str {
        "entity"
    }

    fn step(&self) -> Step {
        Step::Resolution
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == PAYLOAD_CHANGESET
    }

    /// The projection recomputes its subject's rows from the entity sources and the
    /// graph state, which in a block already stand at the key's last record (0013 A89).
    /// The rows come out as they do one record at a time all the same, but for
    /// `first_seen`, which follows the key's history rather than its state: the earliest
    /// time its records carry; and `resolved_version`, drawn once for the key rather than
    /// once a record, which only needs to be new (0119 A2). So a key repeats only where
    /// neither can differ: a local entity, every record of it in the block appended at
    /// one time, the first a whole state (a `create`, or an `adopt` with a state), so
    /// that the entity is there from the first record on, and the rest whole states or
    /// `add`s, which leave it there.
    fn repeats_in_block(&self, earlier: &[&Record], later: &Record) -> bool {
        repeats(earlier, later)
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let mut fanout = Vec::new();
            let n = self.apply_one(cx, record, &mut fanout).await?;
            Ok(Applied {
                rows: usize::try_from(n).unwrap_or(0),
                fanout,
            })
        })
    }

    fn apply_many<'a>(
        &'a self,
        cx: &'a mut PgCx,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move { self.apply_block(cx, records).await })
    }

    fn fanout<'a>(
        &'a self,
        cx: &'a mut PgCx,
        tenant: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<usize, String>> {
        Box::pin(async move {
            if key == crate::inverse::RECONCILE_KEY {
                let n = crate::inverse::reconcile(self, cx, tenant).await?;
                return Ok(usize::try_from(n).unwrap_or(0));
            }
            // A key an erasure queued before it composed in its own unit of work (0126
            // A4) names its entity after a prefix.
            let id = EntityId::parse(crate::erasure::queued_entity(key).unwrap_or(key))
                .map_err(|e| e.to_string())?;
            let n = self.resolve_subject_at(cx, tenant, &id, None, true).await?
                + self.resolve_members(cx, tenant, &id, None).await?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            // A tenant partition resets the tenant's rows; a shared one the shared rows.
            crate::refs::reset(cx, &info.tenant).await?;
            crate::inverse::reset(cx, &info.tenant).await?;
            for statement in [
                "DELETE FROM view.term WHERE tenant = $1",
                "DELETE FROM view.sitelink WHERE tenant = $1",
                "DELETE FROM view.identifier WHERE tenant = $1",
                "DELETE FROM view.entity WHERE tenant = $1",
            ] {
                cx.execute(statement, &[&info.tenant])
                    .await
                    .map_err(|e| sql(&e))?;
            }
            Ok(())
        })
    }
}

/// Bumps the generation of a tenant's entities, named by ID or by page: the statement
/// behind [`crate::generation::bump`], written here because this module owns `view.entity`
/// (22 §1.2 rule 13).
///
/// # Errors
///
/// The database's.
pub(crate) async fn bump_generation(
    cx: &PgCx,
    tenant: &str,
    entities: &[String],
    pages: &[i64],
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.entity SET generation = generation + 1
          WHERE tenant = $1 AND (id = ANY($2) OR page_id = ANY($3))",
        &[&tenant, &entities, &pages],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Bumps the generation of every entity on `tenant` that uses `property`: the statement
/// behind [`crate::generation::bump_users_of`].
///
/// # Errors
///
/// The database's.
pub(crate) async fn bump_users_of(cx: &PgCx, tenant: &str, property: &str) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.entity e SET generation = e.generation + 1
          WHERE e.tenant = $1
            AND e.id IN (SELECT r.source_id FROM view.entity_ref r
                          WHERE r.tenant IN ($1, '') AND r.target_id = $2)",
        &[&tenant, &property],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Marks an entity deleted or not, for the moderation projection (09 §4).
///
/// # Errors
///
/// The database's.
pub(crate) async fn set_deleted(
    cx: &PgCx,
    tenant: &str,
    id: &str,
    deleted: bool,
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.entity SET deleted = $3 WHERE tenant = $1 AND id = $2",
        &[&tenant, &id, &deleted],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Sets when an entity was first seen to the earliest of its change sets that are left,
/// before an erasure composes it again. The row's `first_seen` only ever moves back, so an
/// erased change set's time would stay where a rebuild, which reads that one as absent
/// (01 §5.3), derives a later one. The change sets are those of the graphs that still hold
/// the entity, the tenant's own and the shared ones it reads.
///
/// # Errors
///
/// The database's.
pub(crate) async fn reset_first_seen(
    cx: &PgCx,
    tenant: &str,
    id: &EntityId,
) -> Result<u64, String> {
    let Some(key) = header_key_for(cx, id).await? else {
        return Ok(0);
    };
    let graphs = cx
        .query(
            "SELECT tenant, graph FROM view.entity_source
              WHERE tenant IN ($1, '') AND entity_id = $2",
            &[&tenant, &id.as_str()],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut first: Option<u64> = None;
    for row in graphs {
        let (owner, graph): (String, String) = (row.get(0), row.get(1));
        let Some(partition) = partition_of(cx, &owner, &graph).await? else {
            continue;
        };
        for (_, record) in scatter_log_postgres::log::read_by_key(cx, partition, &key)
            .await
            .map_err(|e| e.to_string())?
        {
            let h = record.header();
            if h.payload_type == PAYLOAD_CHANGESET && !record.body().content().is_erased() {
                first = Some(first.map_or(h.appended_at, |f| f.min(h.appended_at)));
            }
        }
    }
    cx.execute(
        "UPDATE view.entity SET first_seen = coalesce($3, 'infinity'::timestamptz)
          WHERE tenant = $1 AND id = $2",
        &[&tenant, &id.as_str(), &first.map(time_of)],
    )
    .await
    .map_err(|e| sql(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 03 §4.3: an alias's ordinal is a smallint, and one past the last has no row: two rows
    // of one ordinal would be refused, and composition would stop there.
    #[test]
    fn no_two_aliases_have_one_ordinal() {
        let alias = |n: u32| serde_json::json!({"language": "en", "value": n.to_string()});
        let aliases: Vec<_> = (0..40_000).map(alias).collect();
        let entity = serde_json::json!({"type": "item", "id": "Q1", "aliases": {"en": aliases}});
        let entity = Entity::from_value(entity).unwrap().entity;
        let rows = term_rows(&entity);
        let ordinals: BTreeSet<i16> = rows.iter().map(|r| r.2).collect();
        assert_eq!((rows.len(), ordinals.len()), (32_768, 32_768));
    }
}
