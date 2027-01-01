//! An entity as `wbgetentities` and `Special:EntityData` serve it (wikibase-compat §3.1;
//! 0009 §4–5; 0017 §1): the Wikibase form with `pageid`, `ns`, `title`, `lastrevid` and
//! `modified`, a Domain's derived `mul` label, and the `props` and `languages` filters.

use std::collections::BTreeMap;

use scatter_providers::Registry;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_ids::TriplespaceId as _;
use scatter_wikibase_model::entity::{Entity, EntityType, PageInfo};
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::SnakKind;
use scatter_wikibase_model::value::DataValue;
use serde_json::{Map, Value, json};
use triplespace_projections::read::Current;

/// The namespace number and prefixed title of an entity (namespaces.toml; 0017 §1). A
/// source's entity (`mhc:Q1`, 0078 §2) is in the namespace of its entity type, as a
/// foreign one is: `Item:mhc:Q1`.
#[must_use]
pub fn title_of(id: &EntityId, entity_type: &EntityType) -> (i64, String) {
    if let Some((t, key)) = id.keyed_parts() {
        match t {
            "domain" => return (210, format!("Domain:{key}")),
            "keyword" => return (212, format!("Keyword:{key}")),
            "notation" => return (216, format!("Notation:{key}")),
            "remote" => return (314, format!("Remote:{key}")),
            _ => {}
        }
    }
    match entity_type {
        EntityType::Property => (122, format!("Property:{}", id.as_str())),
        _ => (120, format!("Item:{}", id.as_str())),
    }
}

pub use triplespace_projections::read::iso8601;

/// The map between value IRIs and stored IDs on the tenant at `base` (0004 A20): the
/// registry's templates, and the tenant's `{base}/entity/` for its own IDs.
#[must_use]
pub fn value_iris(
    registry: &Registry,
    base: &str,
) -> std::sync::Arc<scatter_wikibase_ids::value_iri::ValueIris> {
    std::sync::Arc::new(scatter_wikibase_ids::value_iri::ValueIris::new(
        registry,
        Some(&format!("{}/entity/", base.trim_end_matches('/'))),
    ))
}

/// The hasher for an entity's snak and reference hashes on the tenant at `base`: the
/// provider's for a foreign ID, the local one otherwise, expanding value IRIs as they are
/// served (0004 A20).
#[must_use]
pub fn hasher_for(id: &EntityId, registry: &Registry, base: &str) -> Hasher {
    let hasher = if id.form() != IdForm::Local
        && let Ok(f) = registry.parse_foreign_id(id.as_str())
    {
        scatter_wikibase_ids::hasher_for(f.provider())
    } else {
        Hasher::local()
    };
    hasher.with_iris(value_iris(registry, base))
}

/// Adds a keyed entity's derived label and alias (0009 §5); now in the projections, so
/// that `Special:EntityData` and the dumps serve the same terms.
pub use triplespace_projections::read::add_derived_terms;

/// The served JSON of a present entity on the tenant at `base`.
#[must_use]
pub fn present(current: &Current, registry: &Registry, base: &str) -> Value {
    present_preferring(current, registry, base, &BTreeMap::new())
}

/// [`present`], with each entity value `rewrite` names given in the form it maps it to
/// (04 §4.12), and, for a member of a cluster that is not its canonical member, the
/// cluster's canonical member in `canonical`.
#[must_use]
pub fn present_preferring(
    current: &Current,
    registry: &Registry,
    base: &str,
    rewrite: &BTreeMap<String, String>,
) -> Value {
    present_composed(&Composed::of(current), registry, base, rewrite)
}

/// What an entity's served JSON is built from, and what L1 keeps of an entity under its
/// `e:` key (03 §12.1): the resolved entity in source form, with its derived terms, the
/// page fields, the cluster's canonical member, and how it is held, which decides who may
/// read it. Who may read it and the rewrite to the consumer's preferred form are worked
/// out on every read, so one entry serves every reader (0119 A5).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Composed {
    /// The resolved entity, in source form, its derived terms added.
    pub entity: Entity,
    /// The page ID.
    pub page_id: u64,
    /// The latest revision ID.
    pub lastrevid: Option<u64>,
    /// When it last changed, µs since the epoch ([`Current::modified`]).
    pub modified: u64,
    /// The canonical member of its cluster, where it is in one (04 §4).
    pub canonical: Option<String>,
    /// How it is held: what its `read` chain is worked out from (09 §9.2).
    pub held: crate::pages::Held,
}

impl Composed {
    /// What is served of an entity as read.
    #[must_use]
    pub fn of(current: &Current) -> Self {
        let mut entity = current.resolved.entity.clone();
        add_derived_terms(&mut entity);
        Self {
            entity,
            page_id: current.page_id,
            lastrevid: current.lastrevid,
            modified: current.modified,
            canonical: current.cluster.as_ref().map(|m| m.canonical.clone()),
            held: crate::pages::Held::of(current),
        }
    }
}

/// The served JSON of a composed entity, as [`present_preferring`] builds it.
#[must_use]
pub fn present_composed(
    composed: &Composed,
    registry: &Registry,
    base: &str,
    rewrite: &BTreeMap<String, String>,
) -> Value {
    let mut entity = composed.entity.clone();
    let (ns, title) = title_of(&entity.id, &entity.entity_type);
    let page = PageInfo {
        pageid: Some(composed.page_id),
        ns: Some(ns),
        title: Some(title),
        lastrevid: composed.lastrevid,
        modified: Some(iso8601(composed.modified)),
    };
    rewrite_values(&mut entity, rewrite);
    // Every sitelink carries its URL, stored with one or not (06 §4.3).
    for link in entity.sitelinks.values_mut() {
        *link = crate::modules::sitelinks::served(link);
    }
    let text = entity.to_wikibase_json(&hasher_for(&entity.id, registry, base), Some(&page));
    let mut v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if let Some(canonical) = &composed.canonical
        && canonical != entity.id.as_str()
    {
        v["canonical"] = json!(canonical);
    }
    v
}

/// The entity a value's `unit`, `globe` or `calendarmodel` names, where it is stored as an
/// entity ID (04 §4.7): not `"1"`, and not an IRI no template matched.
fn value_iri_id(value: &DataValue) -> Option<&str> {
    let field = match value {
        DataValue::Quantity(q) => &q.unit,
        DataValue::GlobeCoordinate(g) => &g.globe,
        DataValue::Time(t) => &t.calendarmodel,
        _ => return None,
    };
    (!field.contains('/') && EntityId::parse(field).is_ok_and(|id| id.as_str() == field))
        .then_some(field.as_str())
}

/// The entity IDs an entity's statements name, as properties, as values, and as the unit,
/// globe or calendar model of a value: main snaks, qualifiers and references.
#[must_use]
pub fn value_ids(entity: &Entity) -> Vec<String> {
    let mut out: Vec<String> = entity
        .all_statements()
        .flat_map(scatter_wikibase_model::statement::Statement::snaks)
        .flat_map(|snak| {
            let value = match &snak.kind {
                SnakKind::Value(DataValue::EntityId(v)) => Some(v.id.as_str().to_string()),
                SnakKind::Value(v) => value_iri_id(v).map(str::to_string),
                _ => None,
            };
            std::iter::once(snak.property.as_str().to_string()).chain(value)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Rewrites each property, entity value and unit, globe or calendar model `map` names
/// (04 §4.12): a statement, a qualifier
/// or a reference snak whose property is rewritten moves to that property's group, after
/// the group's own. Stored IDs are not changed; the rewrite is of what is served.
pub fn rewrite_values(entity: &mut Entity, map: &BTreeMap<String, String>) {
    if map.is_empty() {
        return;
    }
    let to = |id: &EntityId| {
        map.get(id.as_str())
            .and_then(|t| EntityId::parse(t).ok())
            .unwrap_or_else(|| id.clone())
    };
    let regroup = |groups: &mut scatter_wikibase_model::statement::SnakGroups| {
        let old = std::mem::take(groups);
        for (property, snaks) in old {
            groups.entry(to(&property)).or_default().extend(snaks);
        }
    };
    for statement in entity.statements.values_mut().flatten() {
        regroup(&mut statement.qualifiers);
        for reference in &mut statement.references {
            let touched = reference.snaks.values().flatten().any(|snak| {
                map.contains_key(snak.property.as_str())
                    || match &snak.kind {
                        SnakKind::Value(DataValue::EntityId(v)) => map.contains_key(v.id.as_str()),
                        SnakKind::Value(v) => value_iri_id(v).is_some_and(|i| map.contains_key(i)),
                        _ => false,
                    }
            });
            regroup(&mut reference.snaks);
            if touched {
                reference.hash = None;
            }
        }
        for snak in statement.snaks_mut() {
            let property = to(&snak.property);
            let mut changed = property != snak.property;
            snak.property = property;
            match &mut snak.kind {
                SnakKind::Value(DataValue::EntityId(v)) => {
                    let value = to(&v.id);
                    changed |= value != v.id;
                    v.id = value;
                }
                // The unit of a quantity, the globe of a coordinate and the calendar
                // model of a time are entity IDs as stored, and rewritten as one (04 §4.7).
                SnakKind::Value(v) => {
                    if let Some(new) = value_iri_id(v).and_then(|i| map.get(i)).cloned() {
                        scatter_wikibase_model::iris::map_value_iris(v, |_| {
                            std::borrow::Cow::Owned(new.clone())
                        });
                        changed = true;
                    }
                }
                _ => {}
            }
            if changed {
                // The hash upstream gave is of the stored snak.
                snak.hash = None;
            }
        }
    }
    let old = std::mem::take(&mut entity.statements);
    for (property, statements) in old {
        entity
            .statements
            .entry(to(&property))
            .or_default()
            .extend(statements);
    }
}

/// At most this many value entities tag a response: a cluster formed or dissolved around
/// one of them purges it, since it changes how the value is served (0004 A27).
pub const VALUE_TAG_LIMIT: usize = 200;

/// The rewrite of an entity's values for a request on `tenant` (04 §4.12; 18 §1.6), and
/// the cache tags of the entities they name. `prefer` is the request's namespace order;
/// without one, the namespace of the ID asked for.
///
/// # Errors
///
/// The database's.
pub async fn preferred_map<C: triplespace_projections::common::Partitions>(
    client: &C,
    tenant: &str,
    id: &EntityId,
    entity: &Entity,
    prefer: &[String],
) -> Result<(BTreeMap<String, String>, Vec<crate::http_cache::Subject>), String> {
    let ids = value_ids(entity);
    let tags = ids
        .iter()
        .take(VALUE_TAG_LIMIT)
        .map(|v| crate::http_cache::Subject::Entity(v.clone()))
        .collect();
    if ids.is_empty() {
        return Ok((BTreeMap::new(), tags));
    }
    let matches = client.exact_matches(tenant, &ids).await?;
    if matches.is_empty() {
        return Ok((BTreeMap::new(), tags));
    }
    let own;
    let prefer = if prefer.is_empty() {
        own = [triplespace_projections::identity::namespace(id.as_str())];
        &own[..]
    } else {
        prefer
    };
    Ok((preferred_forms(prefer, &matches), tags))
}

/// A `prefer` parameter's namespaces: `|` or `,` between them.
#[must_use]
pub fn prefer_list(text: Option<&str>) -> Vec<String> {
    text.unwrap_or_default()
        .split(['|', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Which form of each value to serve, under the namespace order `prefer` (04 §4.12): the
/// first namespace in the order that the value or one of its exact matches belongs to;
/// the value as stored where the order names neither. `matches` maps a value to its
/// cluster's other members.
#[must_use]
pub fn preferred_forms(
    prefer: &[String],
    matches: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (id, others) in matches {
        let rank = |candidate: &str| {
            let ns = triplespace_projections::identity::namespace(candidate);
            prefer.iter().position(|p| p.eq_ignore_ascii_case(&ns))
        };
        let best = std::iter::once(id)
            .chain(others)
            .filter_map(|c| rank(c).map(|r| (r, c)))
            .min_by_key(|(r, _)| *r);
        if let Some((_, to)) = best
            && to != id
        {
            out.insert(id.clone(), to.clone());
        }
    }
    out
}

/// The entity as it is served, with its derived terms, and its page information: what
/// [`present`] writes as JSON and `Special:EntityData` renders as RDF.
#[must_use]
pub fn served(current: &Current) -> (Entity, PageInfo) {
    let mut entity = current.resolved.entity.clone();
    add_derived_terms(&mut entity);
    let (ns, title) = title_of(&entity.id, &entity.entity_type);
    let page = PageInfo {
        pageid: Some(current.page_id),
        ns: Some(ns),
        title: Some(title),
        lastrevid: current.lastrevid,
        modified: Some(iso8601(current.modified)),
    };
    (entity, page)
}

/// The statements of the resolved view named as their upstream names them (0002 A43),
/// each with the entity its upstream names it after (0002 A44).
#[must_use]
pub fn upstream_statements(
    current: &Current,
    registry: &Registry,
) -> std::collections::BTreeMap<scatter_wikibase_model::StatementId, scatter_providers::UpstreamRef>
{
    current.upstream_statements(registry)
}

/// The ID as the tenant's table of names canonicalizes it (0078 §2): a source ID's rest
/// in its type's grammar (`opencredit:q8` → `opencredit:Q8`); any other ID unchanged.
#[must_use]
pub fn canonical_in(id: EntityId, registry: &Registry) -> EntityId {
    if id.form() == IdForm::Keyed
        && let Ok(f) = registry.parse_foreign_id(id.as_str())
        && let Ok(c) = EntityId::parse(&f.to_string())
    {
        return c;
    }
    id
}

/// Whether the ID is an entity source's (0078 §2) in this table of names.
#[must_use]
pub fn is_source_id(id: &EntityId, registry: &Registry) -> bool {
    id.form() == IdForm::Keyed
        && registry
            .parse_foreign_id(id.as_str())
            .is_ok_and(|f| f.provider().source)
}

/// The served JSON of a valid keyed ID no graph holds (0009 §4): its derived label and
/// nothing else.
#[must_use]
pub fn empty_keyed(id: &EntityId) -> Value {
    empty_keyed_with(id, None)
}

/// The served JSON of a valid keyed ID no graph holds, with the statements the tenant's
/// own statements project onto it (06 §7.2; 0116 §2): a keyed entity
/// is present once it carries one, although nothing was asserted about it.
#[must_use]
pub fn empty_keyed_with(id: &EntityId, projected: Option<Entity>) -> Value {
    let t = id.keyed_parts().map_or("domain", |(t, _)| t);
    let mut entity = Entity::new(id.clone(), EntityType::parse(t));
    if let Some(p) = projected {
        entity.statements = p.statements;
    }
    add_derived_terms(&mut entity);
    let (ns, title) = title_of(&entity.id, &entity.entity_type);
    let mut v: Value = serde_json::from_str(&entity.to_wikibase_json(&Hasher::local(), None))
        .unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        m.insert("ns".into(), json!(ns));
        m.insert("title".into(), json!(title));
    }
    v
}

/// Keeps only the requested `props` and `languages` (compat §4.1). `info` keeps the page
/// fields; `type` and `id` always stay.
pub fn filter(value: &mut Value, props: &[String], languages: &[String]) {
    let Value::Object(m) = value else { return };
    if !props.is_empty() {
        let keep = |k: &str| match k {
            "type" | "id" | "redirects" => true,
            "pageid" | "ns" | "title" | "lastrevid" | "modified" | "missing" => {
                props.iter().any(|p| p == "info")
            }
            "claims" => props.iter().any(|p| p == "claims"),
            "datatype" => props.iter().any(|p| p == "datatype"),
            // `sitelinks/urls` asks for the URLs, which every link has here.
            "sitelinks" => props
                .iter()
                .any(|p| p == "sitelinks" || p == "sitelinks/urls"),
            other => props.iter().any(|p| p == other),
        };
        m.retain(|k, _| keep(k));
    }
    if !languages.is_empty() {
        for key in ["labels", "descriptions", "aliases"] {
            if let Some(Value::Object(terms)) = m.get_mut(key) {
                terms.retain(|lang, _| languages.iter().any(|l| l == lang));
            }
        }
    }
}

/// The `entities` object of a response, keyed by the ID as given.
#[must_use]
pub fn entities_object(entries: Vec<(String, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in entries {
        m.insert(k, v);
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use triplespace_projections::acl_read::Former;

    /// Which statements are named as their upstream names them (0002 A43): a statement only
    /// a mirror asserts is; one the local graph also asserts, one the local graph alone
    /// asserts, and a mirrored one under a local rank override are the instance's.
    #[test]
    fn upstream_statements_are_the_mirror_only_and_uncorrected() {
        use scatter_wikibase_model::{Rank, StatementId};
        use scatter_wikibase_resolve::{Contribution, Correction, resolve};
        use std::collections::BTreeMap;

        let statement = |guid: &str, value: &str| {
            json!({"mainsnak": {"snaktype": "value", "property": "WDP1", "datatype": "string",
                "datavalue": {"value": value, "type": "string"}},
                "type": "statement", "rank": "normal", "id": guid})
        };
        let entity = |claims: Vec<Value>| {
            Entity::from_value(json!({"type": "item", "id": "WDQ42", "claims": {"WDP1": claims}}))
                .unwrap()
                .entity
        };
        let only_mirror = "WDQ42$00000000-0000-0000-0000-000000000001";
        let fused_mirror = "WDQ42$00000000-0000-0000-0000-000000000002";
        let fused_local = "WDQ42$00000000-0000-0000-0000-000000000003";
        let only_local = "WDQ42$00000000-0000-0000-0000-000000000004";
        let corrected = "WDQ42$00000000-0000-0000-0000-000000000005";
        let contributions = vec![
            Contribution {
                graph: "local".into(),
                entity: entity(vec![
                    statement(fused_local, "both"),
                    statement(only_local, "ours"),
                ]),
                upstream_id: None,
            },
            Contribution {
                graph: "mirror/wikidata".into(),
                entity: entity(vec![
                    statement(only_mirror, "theirs"),
                    statement(fused_mirror, "both"),
                    statement(corrected, "ranked here"),
                ]),
                upstream_id: None,
            },
        ];
        let corrections: BTreeMap<StatementId, Correction> = BTreeMap::from([(
            StatementId::parse(corrected).unwrap(),
            Correction::Rank(Rank::Preferred),
        )]);
        let current = Current {
            pages: BTreeMap::new(),
            resolved: resolve(&contributions, &corrections).unwrap(),
            contributions,
            corrections,
            page_id: 1,
            lastrevid: None,
            modified: 0,
            local_offset: None,
            local_revid: None,
            cluster: None,
            former: Former::default(),
        };
        let upstream = upstream_statements(&current, Registry::default_registry());
        let named: Vec<&str> = upstream.keys().map(StatementId::as_str).collect();
        assert_eq!(named, vec![only_mirror]);
        // Named after its own subject, Wikidata's Q42.
        assert_eq!(
            upstream.values().next().unwrap(),
            &scatter_providers::UpstreamRef::of(
                &Registry::default_registry()
                    .parse_foreign_id("WDQ42")
                    .unwrap()
            )
        );
    }

    /// A key-mapped provider's statement is stored under the keyed subject, so its upstream
    /// is the item the graph's record was mapped from (0002 A44); a keyed subject no item
    /// was mapped onto has no upstream to name it by and is left out.
    #[test]
    fn key_mapped_statements_are_named_after_the_item_mapped_onto_the_subject() {
        use scatter_providers::UpstreamRef;
        use scatter_wikibase_model::StatementId;
        use scatter_wikibase_resolve::{Contribution, resolve};
        use std::collections::BTreeMap;

        let mapped = "domain:wikipedia.org$00000000-0000-0000-0000-0000000000B2";
        let bare = "domain:example.net$00000000-0000-0000-0000-0000000000C1";
        let keyed = |id: &str, guid: &str| {
            Entity::from_value(json!({"type": "domain", "id": id, "claims": {"XDP8": [
                {"mainsnak": {"snaktype": "value", "property": "XDP8", "datatype": "string",
                    "datavalue": {"value": "x", "type": "string"}},
                "type": "statement", "rank": "normal", "id": guid}]}}))
            .unwrap()
            .entity
        };
        let current = |contributions: Vec<Contribution>| Current {
            pages: BTreeMap::new(),
            resolved: resolve(&contributions, &BTreeMap::new()).unwrap(),
            contributions,
            corrections: BTreeMap::new(),
            page_id: 1,
            lastrevid: None,
            modified: 0,
            local_offset: None,
            local_revid: None,
            cluster: None,
            former: Former::default(),
        };
        let registry = Registry::default_registry();
        let upstream = upstream_statements(
            &current(vec![Contribution {
                graph: "mirror/internetdomains".into(),
                entity: keyed("domain:wikipedia.org", mapped),
                upstream_id: Some("Q11".into()),
            }]),
            registry,
        );
        assert_eq!(
            upstream.get(&StatementId::parse(mapped).unwrap()),
            Some(&UpstreamRef::mapped(registry.by_code("XD").unwrap(), "Q11").unwrap())
        );
        let none = upstream_statements(
            &current(vec![Contribution {
                graph: "mirror/internetdomains".into(),
                entity: keyed("domain:example.net", bare),
                upstream_id: None,
            }]),
            registry,
        );
        assert!(none.is_empty(), "{none:?}");
    }

    #[test]
    fn times_and_titles() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_790_000_000_000_000), "2026-09-21T14:13:20Z");
        let q = EntityId::parse("Q6").unwrap();
        assert_eq!(title_of(&q, &EntityType::Item), (120, "Item:Q6".into()));
        let d = EntityId::parse("domain:xn--bcher-kva.example").unwrap();
        assert_eq!(
            title_of(&d, &EntityType::Domain),
            (210, "Domain:xn--bcher-kva.example".into())
        );
        let v = empty_keyed(&d);
        assert_eq!(v["labels"]["mul"]["value"], "bücher.example");
        assert_eq!(v["aliases"]["mul"][0]["value"], "xn--bcher-kva.example");
        assert_eq!(v["title"], "Domain:xn--bcher-kva.example");
        assert!(v.get("pageid").is_none());
    }

    #[test]
    fn filters() {
        let mut v = json!({"type": "item", "id": "Q6", "pageid": 1, "lastrevid": 2,
            "labels": {"en": {"language": "en", "value": "a"}, "de": {"language": "de", "value": "b"}},
            "claims": {}});
        filter(&mut v, &["labels".into()], &["de".into()]);
        assert_eq!(
            v,
            json!({"type": "item", "id": "Q6", "labels": {"de": {"language": "de", "value": "b"}}})
        );
    }

    // 04 §4.12 (0004 A26): a value in a cluster is served in the first namespace of the
    // order that it or an exact match belongs to, else as stored; a member that is not
    // canonical names its cluster's canonical member.
    #[test]
    fn values_are_served_in_the_preferred_form() {
        use scatter_wikibase_resolve::{Contribution, resolve};
        let matches = BTreeMap::from([
            (
                "WDQ5".to_string(),
                vec!["Q9".to_string(), "OAW5".to_string()],
            ),
            ("WDQ7".to_string(), vec!["OAW7".to_string()]),
        ]);
        let local = preferred_forms(&["local".into()], &matches);
        assert_eq!(local, BTreeMap::from([("WDQ5".into(), "Q9".into())]));
        let oa_first = preferred_forms(&["oa".into(), "local".into()], &matches);
        assert_eq!(
            oa_first,
            BTreeMap::from([
                ("WDQ5".into(), "OAW5".into()),
                ("WDQ7".into(), "OAW7".into())
            ])
        );
        assert!(
            preferred_forms(&["wd".into()], &matches).is_empty(),
            "already in form"
        );

        let entity = Entity::from_value(json!({"type": "item", "id": "WDQ42", "claims": {"WDP31": [
            {"mainsnak": {"snaktype": "value", "property": "WDP31", "datatype": "wikibase-item",
              "datavalue": {"value": {"entity-type": "item", "id": "WDQ5"}, "type": "wikibase-entityid"}},
             "type": "statement", "rank": "normal", "id": "WDQ42$00000000-0000-0000-0000-000000000001"}]}}))
        .unwrap()
        .entity;
        assert_eq!(value_ids(&entity), ["WDP31", "WDQ5"]);
        let contributions = vec![Contribution {
            graph: "mirror/wikidata".into(),
            entity,
            upstream_id: None,
        }];
        let current = Current {
            pages: BTreeMap::new(),
            resolved: resolve(&contributions, &BTreeMap::new()).unwrap(),
            contributions,
            corrections: BTreeMap::new(),
            page_id: 1,
            lastrevid: None,
            modified: 0,
            local_offset: None,
            local_revid: None,
            cluster: Some(triplespace_projections::identity::Membership {
                cluster_id: 1,
                canonical: "Q42".into(),
                members: vec!["Q42".into(), "WDQ42".into()],
            }),
            former: Former::default(),
        };
        let v = present_preferring(
            &current,
            Registry::default_registry(),
            "https://example.org",
            &local,
        );
        assert_eq!(v["canonical"], "Q42");
        assert_eq!(
            v["claims"]["WDP31"][0]["mainsnak"]["datavalue"]["value"]["id"],
            "Q9"
        );
        // A property in a cluster moves its statements to the preferred member's group.
        let with_property = BTreeMap::from([("WDP31".to_string(), "P1".to_string())]);
        let v = present_preferring(
            &current,
            Registry::default_registry(),
            "https://example.org",
            &with_property,
        );
        assert!(v["claims"].get("WDP31").is_none(), "{v}");
        assert_eq!(v["claims"]["P1"][0]["mainsnak"]["property"], "P1");
    }

    // 04 §4.7, §4.12 (0004 §7, A29): the unit of a quantity, the globe of a coordinate and
    // the calendar model of a time are entity IDs as stored, rewritten as entity values are
    // and expanded to the IRI of the form served; `"1"` is left alone.
    #[test]
    fn units_globes_and_calendar_models_are_rewritten() {
        let snak = |property: &str, datatype: &str, value: Value, kind: &str| {
            json!({"mainsnak": {"snaktype": "value", "property": property, "datatype": datatype,
                "datavalue": {"value": value, "type": kind}}, "type": "statement", "rank": "normal"})
        };
        let mut entity = Entity::from_value(json!({"type": "item", "id": "Q1", "claims": {
            "P1": [snak("P1", "quantity", json!({"amount": "+3", "unit": "WDQ11573"}), "quantity"),
                   snak("P1", "quantity", json!({"amount": "+4", "unit": "1"}), "quantity")],
            "P2": [snak("P2", "globe-coordinate", json!({"latitude": 1.0, "longitude": 2.0,
                "altitude": null, "precision": 0.1, "globe": "WDQ2"}), "globecoordinate")],
            "P3": [snak("P3", "time", json!({"time": "+2019-03-04T00:00:00Z", "timezone": 0,
                "before": 0, "after": 0, "precision": 11, "calendarmodel": "WDQ1985727"}), "time")]}}))
        .unwrap()
        .entity;
        assert_eq!(
            value_ids(&entity),
            ["P1", "P2", "P3", "WDQ11573", "WDQ1985727", "WDQ2"]
        );
        let map = BTreeMap::from([
            ("WDQ11573".to_string(), "Q7".to_string()),
            ("WDQ2".to_string(), "Q8".to_string()),
            ("WDQ1985727".to_string(), "Q9".to_string()),
        ]);
        rewrite_values(&mut entity, &map);
        let text = entity.to_wikibase_json(
            &hasher_for(
                &entity.id,
                Registry::default_registry(),
                "https://example.org",
            ),
            None,
        );
        let v: Value = serde_json::from_str(&text).unwrap();
        let value = |p: &str, i: usize| v["claims"][p][i]["mainsnak"]["datavalue"]["value"].clone();
        assert_eq!(value("P1", 0)["unit"], "https://example.org/entity/Q7");
        assert_eq!(value("P1", 1)["unit"], "1");
        assert_eq!(value("P2", 0)["globe"], "https://example.org/entity/Q8");
        assert_eq!(
            value("P3", 0)["calendarmodel"],
            "https://example.org/entity/Q9"
        );
    }
}
