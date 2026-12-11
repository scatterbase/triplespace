//! `wbgetentities` (wikibase-compat §4.0–4.1; 0009 §4; 0017 §1; 0044 §1): entities by
//! ID, with `props` and `languages`; `missing` for an absent local or foreign ID, an
//! empty entity for a valid keyed ID no graph holds, `invalid-entity-id` for anything
//! that is not an ID. `titles` with `sites` is not served (no sitelinks in the milestone).

use scatter_keyed::keyed::KeyedRegistry;
use scatter_wikibase_fusion::badges::BadgeRegistry;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value, json};
use triplespace_projections::badges::ClassWalk;

use crate::api::Ctx;
use crate::edit;
use crate::entity_json;
use crate::response::{ApiError, ApiResponse};
use scatter_wikibase_ids::TriplespaceId as _;
use triplespace_projections::read;

/// Parses and normalizes an ID as a client wrote it: `q6` → `Q6`, `QQQ6` → `Q6`
/// (0044 §1), `Item:Q6` → `Q6`, `domain:Example.ORG` → `domain:example.org`.
pub fn parse_id(text: &str) -> Result<EntityId, ApiError> {
    let t = text.trim();
    // A prefixed title stands for its ID.
    let t = if let Some(rest) = t
        .strip_prefix("Item:")
        .or_else(|| t.strip_prefix("Property:"))
    {
        rest.to_string()
    } else if let Some(rest) = t.strip_prefix("Domain:") {
        format!("domain:{rest}")
    } else if let Some(rest) = t.strip_prefix("Keyword:") {
        format!("keyword:{rest}")
    } else if let Some(rest) = t.strip_prefix("Notation:") {
        format!("notation:{rest}")
    } else if let Some(rest) = t.strip_prefix("Remote:") {
        format!("remote:{rest}")
    } else {
        t.to_string()
    };
    let invalid = |why: String| {
        ApiError::new(
            "invalid-entity-id",
            format!("Invalid entity ID \"{text}\": {why}"),
        )
    };
    if let Some((kt, key)) = t.split_once(':')
        && let Some(def) = KeyedRegistry::default_registry().by_name(kt)
    {
        let key = def.normalize(key).map_err(|e| invalid(e.to_string()))?;
        return EntityId::parse(&format!("{kt}:{key}")).map_err(|e| invalid(e.to_string()));
    }
    // `QQQ6` is the tenant-relative form of `Q6` (0044 §1); `q6` is `Q6`.
    let t = t.strip_prefix("QQ").map_or(t.as_str(), |r| r);
    let mut upper = String::with_capacity(t.len());
    for (i, c) in t.chars().enumerate() {
        upper.push(if i == 0 { c.to_ascii_uppercase() } else { c });
    }
    EntityId::parse(&upper).map_err(|e| invalid(e.to_string()))
}

/// Whether a client may read an entity of this form: a local one, a foreign one of a
/// registered provider, a keyed one.
pub(crate) fn check_form(
    id: &EntityId,
    registry: &scatter_providers::Registry,
) -> Result<(), ApiError> {
    // A colon prefix is a keyed type or one of the tenant's sources (0078 §3); nothing
    // else is an ID.
    if id.form() == IdForm::Keyed
        && let Some((prefix, _)) = id.keyed_parts()
        && KeyedRegistry::default_registry().by_name(prefix).is_none()
        && registry.parse_foreign_id(id.as_str()).is_err()
    {
        return Err(ApiError::new(
            "invalid-entity-id",
            format!("\"{}\" names no keyed type or entity source.", id.as_str()),
        ));
    }
    if id.form() == IdForm::Foreign && registry.parse_foreign_id(id.as_str()).is_err() {
        return Err(ApiError::new(
            "invalid-entity-id",
            format!("\"{}\" names no registered provider.", id.as_str()),
        ));
    }
    Ok(())
}

/// The served JSON of one entity, or `missing`. A key-mapped provider's own item ID
/// (`XDQ9`) is an alias of the keyed entity it was written under (05 §4.1): the answer is
/// that entity, under its own ID, with Wikibase's `redirects: {from, to}` beside it.
pub async fn entity_json(ctx: &Ctx, id: &EntityId, as_given: &str) -> Result<Value, ApiError> {
    Ok(entity_json_tagged(ctx, id, as_given).await?.0)
}

/// [`entity_json()`], with the cache tags of the entities its values name, whose clusters
/// decide how they are served (04 §4.12).
pub async fn entity_json_tagged(
    ctx: &Ctx,
    id: &EntityId,
    as_given: &str,
) -> Result<(Value, Vec<String>), ApiError> {
    let registry = ctx.registry().await?;
    check_form(id, registry)?;
    // A source ID in the tenant's table of names, canonicalized (0078 §2).
    let id = &entity_json::canonical_in(id.clone(), registry);
    let missing = || json!({"id": as_given, "missing": ""});
    // An entity under a restriction the caller does not satisfy is absent, and a deleted
    // one is missing to those outside its group (09 §5.3, §6.2); a private tenant's
    // entities are absent for everyone outside it (09 §4.7).
    match edit::current_read(ctx, id).await? {
        Some(current) => {
            // Every graph that contributes to what is served decides (09 §9.2): the
            // view is fused from all of them.
            let held = crate::pages::Held::of(&current);
            if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
                return Ok((missing(), Vec::new()));
            }
            let (rewrite, tags) = preferred(ctx, id, &current).await?;
            Ok((
                entity_json::present_preferring(&current, registry, &ctx.tenant.base, &rewrite),
                tags,
            ))
        }
        None if id.form() == IdForm::Keyed && !entity_json::is_source_id(id, registry) => {
            // No graph holds it: its namespace, its sets and the tenant decide.
            let held = crate::pages::Held::default();
            if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
                return Ok((missing(), Vec::new()));
            }
            let projected = triplespace_projections::inverse::onto_absent_keyed(
                &ctx.client,
                &ctx.tenant.slug,
                id,
            )
            .await
            .map_err(ApiError::internal)?;
            Ok((entity_json::empty_keyed_with(id, projected), Vec::new()))
        }
        None => {
            let alias = read::mapped_alias(&ctx.reader(), registry, &ctx.tenant.slug, id)
                .await
                .map_err(ApiError::internal)?;
            if let Some(target) = alias
                && let Some(current) = edit::current_read(ctx, &target).await?
            {
                let held = crate::pages::Held::of(&current);
                if !crate::pages::entity_readable(ctx, target.as_str(), &held).await? {
                    return Ok((missing(), Vec::new()));
                }
                let mut v = entity_json::present(&current, registry, &ctx.tenant.base);
                v["redirects"] = json!({"from": as_given, "to": target.as_str()});
                return Ok((v, Vec::new()));
            }
            // Read and not held: queued for its mirror, which the answer does not wait for
            // (0070 §2.1, A13).
            triplespace_api_ingest::shallow::queue_read(ctx.db(), registry, &ctx.tenant.slug, id)
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            Ok((missing(), Vec::new()))
        }
    }
}

/// How the entity values of `current` are served (04 §4.12; 18 §1.6), with the response
/// tagged by the entities they name.
async fn preferred(
    ctx: &Ctx,
    id: &EntityId,
    current: &read::Current,
) -> Result<(std::collections::BTreeMap<String, String>, Vec<String>), ApiError> {
    let prefer = ctx.params.list("prefer");
    let (map, tags) = entity_json::preferred_map(
        &ctx.reader(),
        &ctx.tenant.slug,
        id,
        &current.resolved.entity,
        &prefer,
    )
    .await
    .map_err(ApiError::internal)?;
    Ok((map, tags))
}

/// Runs `wbgetentities`.
pub async fn wbgetentities(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    let ids = ctx.params.list("ids");
    if ids.is_empty() {
        if ctx.params.get("titles").is_some() {
            return Err(ApiError::new(
                "param-missing",
                "Lookup by sites and titles is not served; use ids.",
            ));
        }
        return Err(ApiError::new(
            "param-missing",
            "Either provide the item \"ids\" or pairs of \"sites\" and \"titles\" for corresponding pages.",
        ));
    }
    if ids.len() > 50 {
        return Err(ApiError::new(
            "toomanyvalues",
            "Too many values supplied for parameter \"ids\". The limit is 50.",
        )
        .with("parameter", json!("ids"))
        .with("limit", json!(50)));
    }
    let props = ctx.params.list("props");
    let languages = ctx.params.list("languages");
    ctx.caller.require("read")?;
    let mut entries = Vec::new();
    // Triplespace's: the `class` badges of each entity served, when `props` asks for
    // `ts-badges` (0114 §2, A1), read before `props` filters the claims away.
    let mut badges = serde_json::Map::new();
    let badge_registry = if props.iter().any(|p| p == "ts-badges") {
        Some(tenant_badges(ctx).await?)
    } else {
        None
    };
    let mut walk = match &badge_registry {
        Some(b) => Some(
            ClassWalk::new(&ctx.client, &ctx.tenant.slug, ctx.registry().await?, b)
                .await
                .map_err(ApiError::internal)?,
        ),
        None => None,
    };
    for given in ids {
        let id = parse_id(&given)?;
        let (mut v, tags) = entity_json_tagged(ctx, &id, &given).await?;
        ctx.cache_tags.push(format!("entity:{}", id.as_str()));
        ctx.cache_tags.extend(tags);
        if v.get("missing").is_none() {
            if let Some(walk) = walk.as_mut()
                && let Some((key, found)) = class_badges(ctx, walk, &v, &id).await?
            {
                badges.insert(key, found);
            }
            entity_json::filter(&mut v, &props, &languages);
        }
        // Keyed by the canonical ID, as Wikibase keys by the normalized one; a redirect
        // by its target's, as Wikibase keys a redirected entity.
        let key = if v.get("missing").is_some() {
            given
        } else {
            v.get("id")
                .and_then(Value::as_str)
                .map_or_else(|| id.as_str().to_string(), str::to_string)
        };
        entries.push((key, v));
    }
    // Triplespace's: the visibility of each restricted local entity served, for the
    // site's Restricted pill (19 §1.3); absent where every entity is public.
    let mut visibility = serde_json::Map::new();
    for (key, v) in &entries {
        if v.get("missing").is_some() || !v.get("id").is_some_and(|i| i == key) {
            continue;
        }
        let Ok(id) = parse_id(key) else { continue };
        if id.form() == IdForm::Foreign {
            continue;
        }
        let chain = triplespace_projections::acl_read::held_entity_chain(
            &ctx.reader(),
            &ctx.tenant.slug,
            id.as_str(),
        )
        .await
        .map_err(ApiError::internal)?;
        if let Some(vis) = crate::pages::visibility_of(&chain) {
            visibility.insert(key.clone(), vis);
        }
    }
    let mut out = json!({
        "entities": entity_json::entities_object(entries),
        "success": 1,
    });
    if !visibility.is_empty() {
        out["ts-visibility"] = Value::Object(visibility);
    }
    if !badges.is_empty() {
        out["ts-badges"] = Value::Object(badges);
    }
    Ok(ApiResponse::ok(out))
}

/// The tenant's badge registry; the instance's where `badges.local` does not read.
async fn tenant_badges(ctx: &Ctx) -> Result<BadgeRegistry, ApiError> {
    Ok(
        triplespace_projections::badges::registry(&ctx.client, &ctx.tenant.slug)
            .await
            .map_err(ApiError::internal)?
            .unwrap_or_else(|_| BadgeRegistry::default_registry().clone()),
    )
}

/// The `class` badges of one served entity, keyed as the response keys it: `None` where
/// it carries none (0114 §2, A1).
async fn class_badges(
    ctx: &Ctx,
    walk: &mut ClassWalk<'_>,
    served: &Value,
    id: &EntityId,
) -> Result<Option<(String, Value)>, ApiError> {
    let Ok(parsed) = scatter_wikibase_model::entity::Entity::from_value(served.clone()) else {
        return Ok(None);
    };
    let found = walk
        .badges(
            &ctx.client,
            ctx.app.order(),
            &ctx.tenant.slug,
            &parsed.entity,
        )
        .await
        .map_err(ApiError::internal)?;
    if found.is_empty() {
        return Ok(None);
    }
    let key = served
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(id.as_str())
        .to_string();
    Ok(Some((
        key,
        Value::Array(found.iter().map(|b| json!(b.as_str())).collect()),
    )))
}
