//! `view.sitelink` (03 §4.3; 0026 §6, A11): an entity's sitelinks by the normalized URL each
//! names, written with its terms and identifiers when it is composed, and the lookup of the
//! entity that has a page.
//!
//! A URL belongs to one item (06 §4.2). A local write keeps to that ([`holders`] is what it
//! asks), but a sync brings what its upstream holds, in the order it arrives, so two
//! entities can hold one URL for a time. Composition never fails on it: both rows stand, and
//! which entity has the page is decided at the read, the local graph's link first and then
//! the provider order (06 §4.5). The answer therefore does not depend on which was composed
//! first, and an entity whose link lost has the page again when the other lets go of it.

use std::collections::BTreeMap;

use scatter_normalize::ValueKey;
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::{SiteRegistry, host_and_path};
use scatter_wikibase_resolve::Contribution;

use crate::acl_read::Hidden;
use crate::common::Partitions;
use crate::entities::EntityProjection;

/// The longest key the table holds, in bytes: an index entry must fit in a third of a
/// Postgres page. A longer URL has no row, and a local write of one is refused.
pub const MAX_KEY: usize = 2_000;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// One row, short of the tenant and the entity it is written under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The normalized URL (0129 §2).
    pub key: ValueKey,
    /// Its host.
    pub host: String,
    /// The host's alias, where it has one.
    pub site_id: Option<String>,
    /// The title as the link has it.
    pub title: String,
    /// Badge item IDs.
    pub badges: Vec<String>,
    /// The graph the link is from.
    pub graph: String,
}

/// An entity's rows, from its resolved state and the contributions it was resolved from. A
/// link that names no URL (a site ID nobody registered, with no `url`) has none, and of two
/// links that name one URL the earlier graph's is kept.
#[must_use]
pub fn rows(entity: &Entity, contributions: &[Contribution]) -> Vec<Row> {
    let sites = SiteRegistry::default_registry();
    let mut found: BTreeMap<ValueKey, (usize, Row)> = BTreeMap::new();
    for (site, link) in &entity.sitelinks {
        let Some(key) = sites
            .sitelink_key(link)
            .filter(|k| k.as_str().len() <= MAX_KEY)
        else {
            continue;
        };
        // The first graph that says anything of a site wins it (05 §1.5).
        let Some((order, from)) = contributions
            .iter()
            .enumerate()
            .find(|(_, c)| c.entity.sitelinks.contains_key(site))
        else {
            continue;
        };
        let host = host_and_path(crate::resolvers::bare_key(&key))
            .0
            .to_string();
        let row = Row {
            site_id: sites.by_host(&host).map(|s| s.id.clone()),
            key: key.clone(),
            host,
            title: link.title.clone(),
            badges: link.badges.iter().map(|b| b.as_str().to_string()).collect(),
            graph: from.graph.clone(),
        };
        match found.get(&key) {
            Some((held, _)) if *held <= order => {}
            _ => {
                found.insert(key, (order, row));
            }
        }
    }
    found.into_values().map(|(_, r)| r).collect()
}

/// An entity that holds a URL as a sitelink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The entity whose link it is.
    pub entity_id: String,
    /// What the viewer is told holds it: the canonical member of the entity's cluster, or
    /// the entity where the viewer may not read that; `None` where they may read neither.
    pub shown: Option<String>,
    /// Whether the link is the tenant's own, not a mirror's or a source's.
    pub local: bool,
}

/// The entities that hold each of `keys` as a sitelink in the tenant's resolved view, the
/// one that has the page first (06 §4.5): the local graph's link, then the mirrors' in
/// provider order, then the lowest ID. A shared row stands only where the tenant has not
/// overlaid its entity (03 §7), and a deleted entity holds nothing. An entity `hidden`
/// hides is there with nothing `shown`, since a write must not give its page to another: a
/// reader is told of none. A key nothing holds is not in the answer.
///
/// # Errors
///
/// The database's.
pub async fn holders<C: Partitions>(
    client: &C,
    order: &EntityProjection,
    tenant: &str,
    hidden: &Hidden,
    keys: &[ValueKey],
) -> Result<BTreeMap<ValueKey, Vec<Holder>>, String> {
    let mut found: BTreeMap<ValueKey, Vec<(String, Holder)>> = BTreeMap::new();
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let asked: Vec<&str> = keys.iter().map(ValueKey::as_str).collect();
    let rows = client
        .query(
            &format!(
                "SELECT s.url_key, s.entity_id, s.graph, r.id
                 FROM view.sitelink s
                 JOIN view.entity e ON e.tenant = s.tenant AND e.id = s.entity_id AND NOT e.deleted
                 LEFT JOIN LATERAL (
                   SELECT x.id FROM view.entity x
                   WHERE {member} AND x.tenant IN ($1, '') AND x.id IN (e.canonical_id, e.id)
                     AND {named}
                   ORDER BY (x.id = e.canonical_id) DESC, (x.tenant = $1) DESC
                   LIMIT 1) r ON true
                 WHERE s.tenant IN ($1, '') AND s.url_key = ANY($2)
                   AND (s.tenant = $1 OR NOT EXISTS (
                     SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = s.entity_id))",
                member = crate::queries::entities::readable("e", "$3", "$4", "$5"),
                named = crate::queries::entities::readable("x", "$3", "$4", "$5"),
            ),
            &[
                &tenant,
                &asked,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    for r in &rows {
        let Some(key) = crate::resolvers::stored_key(r.get(0)) else {
            continue;
        };
        let holder = Holder {
            entity_id: r.get(1),
            shown: r
                .get::<_, Option<String>>(3)
                .filter(|_| !hidden.every_entity()),
            local: r.get::<_, &str>(2) == "local",
        };
        found.entry(key).or_default().push((r.get(2), holder));
    }
    let mut out = BTreeMap::new();
    for (key, mut held) in found {
        if held.len() > 1 {
            let first = EntityId::parse(&held[0].1.entity_id).map_err(|e| e.to_string())?;
            let graphs = order.graph_order(client, tenant, &first).await?;
            held.sort_by_key(|(graph, h)| {
                (
                    graph != "local",
                    graphs.rank(graph),
                    h.entity_id.len(),
                    h.entity_id.clone(),
                )
            });
        }
        out.insert(key, held.into_iter().map(|(_, h)| h).collect());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(graph: &str, links: &serde_json::Value) -> Contribution {
        let entity = Entity::from_value(json!({"type": "item", "id": "Q1", "labels": {},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": links}))
        .unwrap()
        .entity;
        Contribution {
            graph: graph.into(),
            entity,
            upstream_id: None,
        }
    }

    /// 03 §4.3; 0026 §6 (A11): a row per link that names a URL, under the graph that gave
    /// it; none for a site ID without an alias or a URL past the index's reach, and one for
    /// two links that name one URL.
    #[test]
    fn a_link_is_a_row_of_the_url_it_names() {
        let local = of(
            "local",
            &json!({
                "enwiki": {"site": "enwiki", "title": "Douglas Adams", "badges": ["Q7"]},
                "museum.example": {"site": "museum.example", "title": "/object/7", "badges": []},
                "nosuchwiki": {"site": "nosuchwiki", "title": "X", "badges": []},
                "long.example": {"site": "long.example", "title": format!("/{}", "x".repeat(3000)), "badges": []},
            }),
        );
        let mirror = of(
            "mirror/wikidata",
            &json!({
                "enwiki": {"site": "enwiki", "title": "Other", "badges": []},
                "en.wikipedia.org": {"site": "en.wikipedia.org", "title": "/wiki/Douglas_Adams", "badges": []},
                "dewiki": {"site": "dewiki", "title": "Douglas Adams", "badges": []},
            }),
        );
        let both = [local, mirror];
        let resolved = scatter_wikibase_resolve::resolve(&both, &BTreeMap::new()).unwrap();
        let got: Vec<(String, String, Option<String>, String)> = rows(&resolved.entity, &both)
            .into_iter()
            .map(|r| {
                (
                    crate::resolvers::bare_key(&r.key).to_string(),
                    r.host,
                    r.site_id,
                    r.graph,
                )
            })
            .collect();
        let row = |u: &str, h: &str, s: Option<&str>, g: &str| {
            (
                u.to_string(),
                h.to_string(),
                s.map(String::from),
                g.to_string(),
            )
        };
        assert_eq!(
            got,
            [
                row(
                    "https://de.wikipedia.org/wiki/Douglas_Adams",
                    "de.wikipedia.org",
                    Some("dewiki"),
                    "mirror/wikidata"
                ),
                row(
                    "https://en.wikipedia.org/wiki/Douglas_Adams",
                    "en.wikipedia.org",
                    Some("enwiki"),
                    "local"
                ),
                row(
                    "https://museum.example/object/7",
                    "museum.example",
                    None,
                    "local"
                ),
            ]
        );
    }
}
