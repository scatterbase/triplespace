//! `GET /entity/{id}/referrers` (0012 §5; 17; 03 §4.3): the entities that refer to an
//! entity, with where they refer to it, from `view.entity_ref`. Its first reader is the
//! "Links here" of an entity page, `Special:WhatLinksHere` (19 §1.3).
//!
//! ```json
//! { "id": "Q5",
//!   "referrers": [ {"id": "Q42", "title": "Item:Q42", "type": "item",
//!                   "roles": ["mainsnak", "qualifier"]} ],
//!   "continue": "Q42" }
//! ```
//!
//! - **A referrer is an entity whose resolved statements name the entity** (03 §4.3): as a
//!   snak's property, as an entity value, or as a quantity's unit, a coordinate's globe or
//!   a time's calendar model. `roles` says where: `mainsnak`, `qualifier`, `reference`, in
//!   that order, each at most once.
//! - **Over the cluster** (04 §4.4): an entity is referred to by whoever refers to any member
//!   of its identity cluster, since rows are in source form; the members themselves are not
//!   listed. A referrer that names two members is listed once, with the roles of both.
//! - **The tenant's rows and the shared rows together**, less a shared row whose source the
//!   tenant overlays (03 §4.3): the tenant's own row for that source says what it refers to.
//! - **What the caller may read** (09 §5.3): a referrer that is deleted, under a `read`
//!   restriction the caller does not satisfy, in a hidden namespace, or served by a hidden
//!   graph is left out, as search leaves it out. An entity the caller may not read is `404`,
//!   as every `/entity/{id}/…` route answers (0056 §5).
//! - **Paged in ID order**, the order of the table's key: `limit`, 50 by default and
//!   [`MAX_LIMIT`] at most, and `continue`, the last ID of the page before, which the answer
//!   gives while there are more. Labels are not in the answer: a reader asks `GET /labels`
//!   for a page of them at once.
//! - The per-property forms 17 describes (`property=`, and the counts per property without
//!   it) are not served: a row holds no property (0012 A100).

use std::collections::BTreeMap;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use scatter_wikibase_model::entity::EntityType;
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::auth::Caller;
use triplespace_api_action::entity_json::title_of;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::modules::search::graph_filter;
use triplespace_projections::acl_read::{self, Hidden};
use triplespace_projections::refs::{MAIN, QUALIFIER, REFERENCE};

use crate::entity_route::{self, error, internal};

/// Referrers to a page when `limit` is not given.
pub const DEFAULT_LIMIT: i64 = 50;

/// The most referrers a page holds. Each is a `Cache-Tag` of a public answer, and a
/// hundred keep the header within what proxies take.
pub const MAX_LIMIT: i64 = 100;

/// One referrer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer {
    /// Its ID, in source form.
    pub id: String,
    /// Its entity type.
    pub entity_type: String,
    /// Where it refers: the bits of [`MAIN`], [`QUALIFIER`] and [`REFERENCE`].
    pub roles: i16,
}

/// The names of a role mask, in their order.
#[must_use]
pub fn role_names(roles: i16) -> Vec<&'static str> {
    [
        (MAIN, "mainsnak"),
        (QUALIFIER, "qualifier"),
        (REFERENCE, "reference"),
    ]
    .into_iter()
    .filter(|(bit, _)| roles & bit != 0)
    .map(|(_, name)| name)
    .collect()
}

/// The entities after `after` that refer to any of `targets` on `tenant`, in ID order, at
/// most `limit`, less the targets themselves and what `hidden` hides.
///
/// Each `(tenant, target)` pair is read in index order up to `limit`, and the pages merged,
/// so a target referred to by every entity costs a page and not a sort of all its rows.
///
/// # Errors
///
/// The database's.
pub async fn referrers(
    db: &tokio_postgres::Client,
    tenant: &str,
    hidden: &Hidden,
    targets: &[String],
    after: &str,
    limit: i64,
) -> Result<Vec<Referrer>, tokio_postgres::Error> {
    if hidden.every_entity() || targets.is_empty() {
        return Ok(Vec::new());
    }
    let graph = graph_filter("r.source_id", "$7");
    let rows = db
        .query(
            &format!(
                "SELECT s.source_id, bit_or(s.roles)::smallint, min(s.type)
                 FROM unnest($2::text[]) AS t(target)
                 CROSS JOIN (SELECT DISTINCT x FROM unnest(ARRAY[$1, '']) AS u(x)) AS ten(slug)
                 CROSS JOIN LATERAL (
                   SELECT r.source_id, r.roles, e.type
                   FROM view.entity_ref r
                   JOIN LATERAL (
                     SELECT x.type, x.deleted FROM view.entity x
                     WHERE x.id = r.source_id AND x.tenant IN ($1, '')
                     ORDER BY (x.tenant = $1) DESC LIMIT 1) e ON true
                   WHERE r.tenant = ten.slug AND r.target_id = t.target AND r.source_id > $3
                     AND NOT (r.source_id = ANY($2))
                     AND (r.tenant = $1 OR NOT EXISTS (
                       SELECT 1 FROM view.entity o WHERE o.tenant = $1 AND o.id = r.source_id))
                     AND NOT e.deleted
                     AND NOT (r.source_id = ANY($5)) AND NOT (e.type = ANY($6)) AND {graph}
                   ORDER BY r.source_id
                   LIMIT $4) s
                 GROUP BY s.source_id
                 ORDER BY s.source_id
                 LIMIT $4"
            ),
            &[
                &tenant,
                &targets,
                &after,
                &limit,
                &hidden.entity_ids(),
                &hidden.entity_types(),
                &hidden.graph_list(),
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Referrer {
            id: r.get(0),
            roles: r.get(1),
            entity_type: r.get(2),
        })
        .collect())
}

/// `limit`: [`DEFAULT_LIMIT`] when absent; an error text when it is not 1 to [`MAX_LIMIT`].
fn limit_of(q: &BTreeMap<String, String>) -> Result<i64, String> {
    match q.get("limit") {
        None => Ok(DEFAULT_LIMIT),
        Some(v) => v
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| format!("limit must be 1 to {MAX_LIMIT}")),
    }
}

/// The JSON of one referrer.
fn referrer_json(r: &Referrer) -> Value {
    let title = EntityId::parse(&r.id).map_or_else(
        |_| r.id.clone(),
        |id| title_of(&id, &EntityType::parse(&r.entity_type)).1,
    );
    json!({
        "id": r.id,
        "title": title,
        "type": r.entity_type,
        "roles": role_names(r.roles),
    })
}

/// The handler.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path(id_text): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let limit = match limit_of(&q) {
        Ok(n) => n,
        Err(e) => return error(StatusCode::BAD_REQUEST, "bad-parameter", e),
    };
    let after = q.get("continue").cloned().unwrap_or_default();
    let pooled = match app.pool().get().await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let client: &tokio_postgres::Client = &pooled;
    let r = match entity_route::resolve(&app, client, &origin, &headers, &id_text).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let slug = r.tenant.slug.clone();
    let caller = match Caller::resolve(client, &slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    let at = scatter_actors::Timestamp(triplespace_api_action::edit::now_micros());
    let hidden = match acl_read::hidden(client, &slug, &caller.effective, at).await {
        Ok(h) => h,
        Err(e) => return internal(&e),
    };
    let mut targets = vec![r.id.as_str().to_string()];
    match triplespace_projections::identity::members(client, &slug, r.id.as_str()).await {
        Ok(m) => targets.extend(m),
        Err(e) => return internal(&e),
    }
    // One more than a page, to know whether there is a next.
    let found = match referrers(client, &slug, &hidden, &targets, &after, limit + 1).await {
        Ok(f) => f,
        Err(e) => return internal(&triplespace_projections::common::describe(&e)),
    };
    let more = found.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    let page = &found[..found
        .len()
        .min(usize::try_from(limit).unwrap_or(usize::MAX))];
    let mut body = json!({
        "id": r.id.as_str(),
        "referrers": page.iter().map(referrer_json).collect::<Vec<_>>(),
    });
    if more && let Some(last) = page.last() {
        body["continue"] = json!(last.id);
    }
    // The answer is about the entity and about each referrer listed: hiding or erasing
    // either purges it (03 §9.6).
    let tags: Vec<String> = std::iter::once(r.id.as_str())
        .chain(page.iter().map(|p| p.id.as_str()))
        .map(|id| format!("entity:{id}"))
        .collect();
    let class = Class::Public.permitted(&method, r.credentialed, false, false);
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        class,
        &tags,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0012 §5 (A100): the roles are named in their order, each once.
    #[test]
    fn roles_are_named_in_order() {
        assert_eq!(role_names(MAIN), ["mainsnak"]);
        assert_eq!(
            role_names(REFERENCE | MAIN | QUALIFIER),
            ["mainsnak", "qualifier", "reference"]
        );
        assert!(role_names(0).is_empty());
    }

    #[test]
    fn limit_is_bounded() {
        let q = |v: &str| BTreeMap::from([("limit".to_string(), v.to_string())]);
        assert_eq!(limit_of(&BTreeMap::new()), Ok(DEFAULT_LIMIT));
        assert_eq!(limit_of(&q("7")), Ok(7));
        assert!(limit_of(&q("0")).is_err());
        assert!(limit_of(&q("101")).is_err());
        assert!(limit_of(&q("x")).is_err());
    }

    #[test]
    fn a_referrer_carries_its_title() {
        let r = Referrer {
            id: "P31".into(),
            entity_type: "property".into(),
            roles: QUALIFIER,
        };
        let v = referrer_json(&r);
        assert_eq!(v["title"], "Property:P31");
        assert_eq!(v["roles"], json!(["qualifier"]));
    }

    #[test]
    fn the_contract_names_the_route() {
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/api/triplespace-v0.openapi.json"
        ))
        .unwrap();
        let get = &doc["paths"]["/entity/{id}/referrers"]["get"];
        assert_eq!(get["operationId"], "getEntityReferrers");
        let names: Vec<&str> = get["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(names, ["id", "limit", "continue"]);
        assert_eq!(
            get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Referrers"
        );
    }
}
