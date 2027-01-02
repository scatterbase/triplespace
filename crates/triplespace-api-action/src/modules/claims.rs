//! `wbgetclaims` (mediawiki-compat §4; 18 §2.3; 0012 A104): the statements of one entity,
//! or the one a GUID names, as `wbgetentities` serves them, filtered by property and rank.

use scatter_wikibase_model::id::{EntityId, StatementId};
use serde_json::{Map, Value, json};
use triplespace_projections::common::Partitions as _;

use crate::api::Ctx;
use crate::entity_json::canonical_in;
use crate::modules::entities::{check_form, entity_json_tagged, parse_id};
use crate::modules::write::{guid_entity, no_such_entity, unresolved_redirect};
use crate::response::{ApiError, ApiResponse};

/// What a request asks of the entity's statements.
struct Filter {
    /// The one statement asked for: Wikibase applies no other filter to it. Compared by
    /// its UUID, since a cluster's statements are served under the member asked for (04
    /// §4.12).
    claim: Option<StatementId>,
    /// The property asked for and its exact matches, any of which names it (18 §1.4).
    properties: Option<Vec<String>>,
    rank: Option<String>,
    references: bool,
}

impl Filter {
    /// Whether a served statement of `property` is asked for.
    fn keeps(&self, property: &str, statement: &Value) -> bool {
        if let Some(claim) = &self.claim {
            return statement
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| StatementId::parse(s).ok())
                .is_some_and(|s| s.uuid() == claim.uuid());
        }
        self.properties
            .as_ref()
            .is_none_or(|ps| ps.iter().any(|p| p == property))
            && self
                .rank
                .as_ref()
                .is_none_or(|r| statement.get("rank").and_then(Value::as_str) == Some(r))
    }

    /// The statements of a served entity's `claims` that are asked for.
    fn apply(&self, claims: Option<&Value>) -> Map<String, Value> {
        let mut out = Map::new();
        for (property, group) in claims.and_then(Value::as_object).into_iter().flatten() {
            let kept: Vec<Value> = group
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| self.keeps(property, s))
                .cloned()
                .map(|mut s| {
                    if !self.references
                        && let Some(s) = s.as_object_mut()
                    {
                        s.remove("references");
                    }
                    s
                })
                .collect();
            if !kept.is_empty() {
                out.insert(property.clone(), Value::Array(kept));
            }
        }
        out
    }
}

/// An ID and its exact matches on the tenant (04 §4), each of which names the same thing.
async fn names_of(ctx: &Ctx, id: &EntityId) -> Result<Vec<String>, ApiError> {
    let own = id.as_str().to_string();
    let mut matches = ctx
        .reader()
        .exact_matches(&ctx.tenant.slug, std::slice::from_ref(&own))
        .await
        .map_err(ApiError::internal)?;
    let mut names = matches.remove(&own).unwrap_or_default();
    names.push(own);
    Ok(names)
}

/// The property `id` stands for: itself, unless it is one a redirect retired, whose
/// statements are served under its target (04 §4.10).
pub(super) async fn now_of(ctx: &Ctx, id: &EntityId) -> Result<EntityId, ApiError> {
    let asked = [id.as_str().to_string()];
    let found = ctx
        .reader()
        .retired_properties(&ctx.tenant.slug, &asked)
        .await
        .map_err(ApiError::internal)?;
    Ok(found
        .get(id.as_str())
        .and_then(|to| EntityId::parse(to).ok())
        .unwrap_or_else(|| id.clone()))
}

/// An ID as a client wrote it, in the form the tenant's entities are stored under.
async fn named(ctx: &Ctx, text: &str) -> Result<EntityId, ApiError> {
    let id = parse_id(text)?;
    let registry = ctx.registry().await?;
    check_form(&id, registry)?;
    Ok(canonical_in(id, registry))
}

/// Runs `wbgetclaims`.
pub async fn wbgetclaims(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    let rank = ctx.params.get("rank").map(str::to_string);
    if let Some(r) = &rank
        && !matches!(r.as_str(), "deprecated" | "normal" | "preferred")
    {
        return Err(ApiError::bad_value("rank", r));
    }
    let claim = match ctx.params.get("claim") {
        Some(guid) => {
            let (claim, owner) = guid_entity(guid)?;
            Some((claim, named(ctx, owner.as_str()).await?))
        }
        None => None,
    };
    let entity = match ctx.params.get("entity") {
        Some(e) => Some(named(ctx, e).await?),
        None => None,
    };
    let Some(id) = entity.or_else(|| claim.as_ref().map(|(_, owner)| owner.clone())) else {
        return Err(ApiError::says(
            "param-missing",
            "wikibase-api-param-missing",
            &[],
        ));
    };
    let property = match ctx.params.get("property") {
        Some(p) => Some(named(ctx, p).await?),
        None => None,
    };

    let (served, tags) = entity_json_tagged(ctx, &id, id.as_str()).await?;
    if served.get("missing").is_some() {
        return Err(no_such_entity(id.as_str()));
    }
    if let Some(to) = served.pointer("/redirects/to").and_then(Value::as_str) {
        return Err(unresolved_redirect(id.as_str(), to));
    }
    // Only of an entity the caller may read: which IDs are its exact matches says what
    // cluster it is in.
    if let Some((_, owner)) = &claim
        && *owner != id
        && !names_of(ctx, &id)
            .await?
            .iter()
            .any(|n| n == owner.as_str())
    {
        return Err(ApiError::says(
            "param-illegal",
            "ts-apierror-claim-of-another-entity",
            &[],
        ));
    }
    let filter = Filter {
        claim: claim.map(|(claim, _)| claim),
        properties: match &property {
            Some(p) => Some(names_of(ctx, &now_of(ctx, p).await?).await?),
            None => None,
        },
        rank,
        references: ctx.params.get("props").is_none()
            || ctx.params.list("props").iter().any(|p| p == "references"),
    };
    ctx.subjects
        .push(crate::http_cache::Subject::Entity(id.as_str().to_owned()));
    ctx.subjects.extend(tags);
    // What cluster the property asked for is in decides what the filter keeps.
    ctx.subjects
        .extend(property.map(|p| crate::http_cache::Subject::Entity(p.as_str().to_owned())));
    Ok(ApiResponse::ok(json!({
        "claims": filter.apply(served.get("claims")),
    })))
}
