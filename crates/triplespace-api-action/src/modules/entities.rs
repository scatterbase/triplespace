//! `wbgetentities` (wikibase-compat §4.0–4.1; 0009 §4; 0017 §1; 0044 §1): entities by
//! ID, with `props` and `languages`; `missing` for an absent local or foreign ID, an
//! empty entity for a valid keyed ID no graph holds, `invalid-entity-id` for anything
//! that is not an ID; and by the pages they have as sitelinks, with `sites` and `titles`
//! (0026 §7), a page no item has being `missing` under a negative key.

use scatter_keyed::keyed::KeyedRegistry;
use scatter_wikibase_changeset::{NO_ENTITYS_ID, Problem, can_name_an_entity};
use scatter_wikibase_fusion::badges::BadgeRegistry;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value, json};
use triplespace_projections::badges::ClassWalk;

use crate::api::Ctx;
use crate::edit;
use crate::entity_json;
use crate::modules::sitelinks::{Asked, SiteFilter, items_of, rules_read};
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
    let invalid = |why: String| invalid_id(text, &why);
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

/// `invalid-entity-id`: a text that is no ID here, and why.
fn invalid_id(text: &str, why: &str) -> ApiError {
    ApiError::says(
        "invalid-entity-id",
        "wikibase-api-invalid-entity-id",
        &[&text, &why],
    )
}

/// Refuses a write to an ID that no entity can have, before anything is read or written for it
/// (04 §2.1; 18 §1.5; 0009 A20): what every route and module that writes to the entity an ID
/// names asks first. `registry` is the tenant's.
///
/// # Errors
///
/// `invalid-entity-id`, as Wikibase answers for a text that is no ID.
pub fn check_written(
    id: &EntityId,
    registry: &scatter_providers::Registry,
) -> Result<(), ApiError> {
    can_name_an_entity(id, registry)
        .map_err(|p| not_an_entity(&p).unwrap_or_else(|| invalid_id(id.as_str(), &format!("{p}."))))
}

/// The answer to a problem that is an ID no entity can have: for a resolver's title, what the
/// resolver is for and where to look the entity up. `None` for any other problem.
pub(crate) fn not_an_entity(problem: &Problem) -> Option<ApiError> {
    Some(match problem {
        Problem::NotAnEntity(id) => invalid_id(id.as_str(), &format!("{NO_ENTITYS_ID}.")),
        Problem::ResolverTitle { id, resolver } => {
            let key = id.keyed_parts().map_or("", |(_, key)| key);
            let (message, title) = if resolver.binding == "sitelink" {
                ("ts-apierror-entity-id-resolver-sitelink", String::new())
            } else {
                (
                    "ts-apierror-entity-id-resolver",
                    format!("{}:{key}", resolver.namespace),
                )
            };
            ApiError::says(
                "invalid-entity-id",
                message,
                &[&id.as_str(), &resolver.name, &title],
            )
        }
        _ => return None,
    })
}

/// Whether a client may read an entity of this form: a local one, a foreign one of a
/// registered provider, a keyed one.
pub(crate) fn check_form(
    id: &EntityId,
    registry: &scatter_providers::Registry,
) -> Result<(), ApiError> {
    // A colon prefix is a keyed type or one of the tenant's sources (0078 §3); nothing
    // else is an ID.
    if can_name_an_entity(id, registry).is_err() {
        return Err(invalid_id(id.as_str(), &format!("{NO_ENTITYS_ID}.")));
    }
    if id.form() == IdForm::Foreign && registry.parse_foreign_id(id.as_str()).is_err() {
        return Err(invalid_id(id.as_str(), "it names no registered provider."));
    }
    Ok(())
}

/// The served JSON of one entity, or `missing`. An alias, which is an ID merged into another
/// (04 §4.1) or a key-mapped provider's own item ID (`XDQ9`; 05 §4.1), is answered with the
/// entity it stands for, under that one's own ID, with Wikibase's `redirects: {from, to}`
/// beside it.
pub async fn entity_json(ctx: &Ctx, id: &EntityId, as_given: &str) -> Result<Value, ApiError> {
    Ok(entity_json_tagged(ctx, id, as_given).await?.0)
}

/// A served entity read back, without the `redirects` beside it where it was asked for by an
/// alias, which is no part of an entity.
pub(crate) fn read_back(
    mut served: Value,
) -> Result<scatter_wikibase_model::entity::ParsedEntity, String> {
    if let Some(fields) = served.as_object_mut() {
        fields.remove("redirects");
    }
    scatter_wikibase_model::entity::Entity::from_value(served).map_err(|e| e.to_string())
}

/// [`entity_json()`] of the entity `id` itself: `missing` for an alias, for what is said of
/// one ID and not of the entity it was merged into.
pub async fn entity_json_itself(ctx: &Ctx, id: &EntityId) -> Result<Value, ApiError> {
    let v = entity_json(ctx, id, id.as_str()).await?;
    Ok(if v.get("redirects").is_some() {
        json!({"id": id.as_str(), "missing": ""})
    } else {
        v
    })
}

/// What `id`, an ID no graph holds on the tenant, is an alias of, where the caller may read
/// both it and the entity it stands for.
pub(crate) async fn alias_seen(ctx: &Ctx, id: &EntityId) -> Result<Option<read::Alias>, ApiError> {
    let registry = ctx.registry().await?;
    let Some(alias) = read::alias(&ctx.reader(), registry, &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)?
    else {
        return Ok(None);
    };
    let Some(target) = edit::current_read(ctx, &alias.target).await? else {
        return Ok(None);
    };
    let held = crate::pages::Held::of(&target);
    Ok((alias_readable(ctx, id, &alias.through).await?
        && crate::pages::entity_readable(ctx, alias.target.as_str(), &held).await?)
        .then_some(alias))
}

/// Whether the caller may know of an alias: its own ACLs stand, whatever it was merged into,
/// and so do those of each ID it leads through.
async fn alias_readable(ctx: &Ctx, id: &EntityId, through: &[EntityId]) -> Result<bool, ApiError> {
    for id in [id].into_iter().chain(through) {
        let held = crate::pages::Held::read(ctx.db(), &ctx.tenant.slug, id.as_str())
            .await
            .map_err(ApiError::internal)?;
        if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// [`entity_json()`], with the cache tags of the entities its values name, whose clusters
/// decide how they are served (04 §4.12), and of those an alias leads to.
pub async fn entity_json_tagged(
    ctx: &Ctx,
    id: &EntityId,
    as_given: &str,
) -> Result<(Value, Vec<crate::http_cache::Subject>), ApiError> {
    let (v, tags, _) = entity_json_drawn(ctx, id, as_given).await?;
    Ok((v, tags))
}

/// [`entity_json_tagged()`], with what the body was drawn from beyond the entity's version
/// where it is served whole, by the ID it is served under, for its version `ETag`
/// ([`crate::version_etag`]).
pub async fn entity_json_drawn(
    ctx: &Ctx,
    id: &EntityId,
    as_given: &str,
) -> Result<
    (
        Value,
        Vec<crate::http_cache::Subject>,
        Option<(String, crate::version_etag::Drawn)>,
    ),
    ApiError,
> {
    let registry = ctx.registry().await?;
    check_form(id, registry)?;
    // A source ID in the tenant's table of names, canonicalized (0078 §2).
    let id = &entity_json::canonical_in(id.clone(), registry);
    let missing = || json!({"id": as_given, "missing": ""});
    // An entity under a restriction the caller does not satisfy is absent, and a deleted
    // one is missing to those outside its group (09 §5.3, §6.2); a private tenant's
    // entities are absent for everyone outside it (09 §4.7).
    // The composition comes from L1 where it holds it (03 §12.1); who may read it and how
    // its values are served are decided here on every read.
    match crate::entity_cache::composed(ctx, id).await? {
        Some(composed) => {
            // Every graph that contributes to what is served decides (09 §9.2): the
            // view is fused from all of them.
            let held = composed.held.clone();
            if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
                return Ok((missing(), Vec::new(), None));
            }
            let (rewrite, tags) = preferred(ctx, id, &composed.entity).await?;
            let drawn = crate::version_etag::Drawn {
                values: entity_json::value_ids(&composed.entity),
                held,
            };
            Ok((
                entity_json::present_composed(&composed, registry, &ctx.tenant.base, &rewrite),
                tags,
                Some((id.as_str().to_string(), drawn)),
            ))
        }
        None if id.form() == IdForm::Keyed && !entity_json::is_source_id(id, registry) => {
            // No graph holds it: its namespace, its sets and the tenant decide.
            let held = crate::pages::Held::default();
            if !crate::pages::entity_readable(ctx, id.as_str(), &held).await? {
                return Ok((missing(), Vec::new(), None));
            }
            let projected = triplespace_projections::inverse::onto_absent_keyed(
                &ctx.client,
                &ctx.tenant.slug,
                id,
            )
            .await
            .map_err(ApiError::internal)?;
            Ok((
                entity_json::empty_keyed_with(id, projected),
                Vec::new(),
                None,
            ))
        }
        None => {
            // 04 §4.1, §4.12 (0004 A30)
            let alias = read::alias(&ctx.reader(), registry, &ctx.tenant.slug, id)
                .await
                .map_err(ApiError::internal)?;
            if let Some(read::Alias { through, target }) = alias {
                if !alias_readable(ctx, id, &through).await? {
                    return Ok((missing(), Vec::new(), None));
                }
                let (mut v, mut tags, _) =
                    Box::pin(entity_json_drawn(ctx, &target, target.as_str())).await?;
                // One the caller may not read is not named, in a tag either.
                if v.get("missing").is_some() {
                    return Ok((missing(), Vec::new(), None));
                }
                // The answer is the target's, and is what it is for as long as each of the
                // IDs the alias leads through stands for the next.
                tags.extend(
                    through
                        .iter()
                        .chain([&target])
                        .map(|i| crate::http_cache::Subject::Entity(i.as_str().to_owned())),
                );
                v["redirects"] = json!({"from": as_given, "to": target.as_str()});
                return Ok((v, tags, None));
            }
            // Read and not held: queued for its mirror, which the answer does not wait for
            // (0070 §2.1, A13).
            triplespace_api_ingest::shallow::queue_read(ctx.db(), registry, &ctx.tenant.slug, id)
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
            Ok((missing(), Vec::new(), None))
        }
    }
}

/// How the entity values of `current` are served (04 §4.12; 18 §1.6), with the response
/// tagged by the entities they name.
async fn preferred(
    ctx: &Ctx,
    id: &EntityId,
    entity: &scatter_wikibase_model::entity::Entity,
) -> Result<
    (
        std::collections::BTreeMap<String, String>,
        Vec<crate::http_cache::Subject>,
    ),
    ApiError,
> {
    let prefer = ctx.params.list("prefer");
    let (map, tags) =
        entity_json::preferred_map(&ctx.reader(), &ctx.tenant.slug, id, entity, &prefer)
            .await
            .map_err(ApiError::internal)?;
    Ok((map, tags))
}

/// The version `ETag`'s plan for `wbgetentities` (03 §9.3; 0014 A40): `None` where the
/// client holds the answer, whose `ETag` is then set and which is not built; else the
/// plan, `None` within where the answer is tagged by its body. Badges draw on entities
/// beyond those asked, so an answer with `ts-badges` is.
#[allow(clippy::option_option)]
async fn version_plan(
    ctx: &mut Ctx,
    ids: &[String],
    props: &[String],
) -> Result<Option<Option<crate::version_etag::Plan>>, ApiError> {
    if props.iter().any(|p| p == "ts-badges") {
        return Ok(Some(None));
    }
    let plan = crate::version_etag::Plan::entities(ctx, ids).await?;
    if let Some(plan) = &plan
        && let Some(held) = ctx.if_none_match.clone()
        && let Some(tag) = plan.before(ctx).await?
        && crate::http_cache::names(&held, &tag)
    {
        ctx.version_etag = Some(tag);
        return Ok(None);
    }
    Ok(Some(plan))
}

/// What a `wbgetentities` request asks for.
struct Wanted {
    /// The entities: those `ids` names, then those that have the pages asked for.
    ids: Vec<String>,
    /// The pages no entity the caller may read has.
    missing: Vec<Asked>,
    /// A title `normalize` changed: as given, and as asked for.
    normalized: Option<(String, String)>,
}

/// `toomanyvalues`, for a parameter that takes 50.
pub(super) fn too_many(name: &str) -> ApiError {
    ApiError::says(
        "toomanyvalues",
        "paramvalidator-toomanyvalues",
        &[&name, &50],
    )
    .with("parameter", json!(name))
    .with("limit", json!(50))
}

/// The `ids` of a `wbgetentities` request, and the pages its `sites` and `titles` pair up
/// (mediawiki-compat §4), each at most 50.
async fn wanted(ctx: &Ctx) -> Result<Wanted, ApiError> {
    let [ids, sites, titles] = ["ids", "sites", "titles"].map(|n| (n, ctx.params.list(n)));
    for (name, list) in [&ids, &sites, &titles] {
        if list.len() > 50 {
            return Err(too_many(name));
        }
    }
    let (mut ids, sites, titles) = (ids.1, sites.1, titles.1);
    if ids.is_empty() && (sites.is_empty() || titles.is_empty()) {
        return Err(ApiError::says(
            "param-missing",
            "wikibase-api-illegal-ids-or-sites-titles-selector",
            &[],
        ));
    }
    let mut out = Wanted {
        ids: Vec::new(),
        missing: Vec::new(),
        normalized: None,
    };
    if !sites.is_empty() && !titles.is_empty() {
        let pairs = sites.len().max(titles.len());
        if sites.len() != titles.len() && sites.len() != 1 && titles.len() != 1 {
            return Err(ApiError::says(
                "params-illegal",
                "ts-apierror-sites-and-titles-uneven",
                &[],
            ));
        }
        let normalize = ctx.params.flag("normalize");
        if normalize && pairs > 1 {
            return Err(ApiError::says(
                "params-illegal",
                "ts-apierror-normalize-needs-one-page",
                &[],
            ));
        }
        let rules = rules_read(ctx).await?;
        let mut asked = Vec::with_capacity(pairs);
        for (site, title) in sites.iter().cycle().zip(titles.iter().cycle()).take(pairs) {
            let mut a = Asked::new(&rules, "sites", site, title)?;
            if normalize {
                a = a.normalized();
                if a.title != *title {
                    out.normalized = Some((title.clone(), a.title.clone()));
                }
            }
            asked.push(a);
        }
        for (a, id) in asked.iter().zip(items_of(ctx, &asked).await?) {
            match id {
                Some(id) => ids.push(id.to_string()),
                None => out.missing.push(a.clone()),
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    out.ids = ids;
    Ok(out)
}

/// Triplespace's: the visibility of each restricted local entity served, for the site's
/// Restricted pill (19 §1.3); empty where every entity is public.
async fn restricted(
    ctx: &Ctx,
    entries: &[(String, Value)],
) -> Result<serde_json::Map<String, Value>, ApiError> {
    let mut visibility = serde_json::Map::new();
    for (key, v) in entries {
        // An alias is as its target is, whose state it is answered with.
        let Some(served) = v.get("id").and_then(Value::as_str) else {
            continue;
        };
        if v.get("missing").is_some() || (served != key && v.get("redirects").is_none()) {
            continue;
        }
        let Ok(id) = parse_id(served) else { continue };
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
    Ok(visibility)
}

/// Runs `wbgetentities`.
pub async fn wbgetentities(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.require("read")?;
    let Wanted {
        ids,
        missing,
        normalized,
    } = wanted(ctx).await?;
    let props = ctx.params.list("props");
    let languages = ctx.params.list("languages");
    let sites = SiteFilter::of(ctx).await?;
    // With `no`, a redirect is answered as a deleted entity is.
    let follow = match ctx.params.get("redirects") {
        None | Some("yes") => true,
        Some("no") => false,
        Some(other) => return Err(ApiError::bad_value("redirects", other)),
    };
    // Another item can come to have a page without a change to the one that had it, so no
    // purge reaches an answer that a page chose: no shared cache keeps one.
    if ctx.params.get("titles").is_some() {
        ctx.cache_class = crate::http_cache::Keep::Private;
    }
    // A page no item has gives the answer no version: it is tagged by its body.
    let plan = if missing.is_empty() {
        version_plan(ctx, &ids, &props).await?
    } else {
        Some(None)
    };
    let Some(plan) = plan else {
        // Answered `304` by the same test (`http_cache::respond_tagged`): never sent.
        return Ok(ApiResponse::ok(json!({"success": 1})));
    };
    let mut drawn = std::collections::BTreeMap::new();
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
        let (mut v, tags, from) = entity_json_drawn(ctx, &id, &given).await?;
        if let Some((served, d)) = from {
            drawn.insert(served, d);
        }
        ctx.subjects
            .push(crate::http_cache::Subject::Entity(id.as_str().to_owned()));
        ctx.subjects.extend(tags);
        if !follow && v.get("redirects").is_some() {
            v = json!({"id": given, "missing": ""});
        }
        if v.get("missing").is_none() {
            if let Some(walk) = walk.as_mut()
                && let Some((key, found)) = class_badges(ctx, walk, &v, &id).await?
            {
                badges.insert(key, found);
            }
            entity_json::filter(&mut v, &props, &languages);
            sites.apply(&mut v);
        }
        // Keyed by the canonical ID, as Wikibase keys by the normalized one; a redirect by
        // its own, as Wikibase keys what was asked for, which is how WikibaseIntegrator
        // finds it. 0004 §1 (A33)
        let key = if v.get("missing").is_some() || v.get("redirects").is_some() {
            given
        } else {
            v.get("id")
                .and_then(Value::as_str)
                .map_or_else(|| id.as_str().to_string(), str::to_string)
        };
        entries.push((key, v));
    }
    let visibility = restricted(ctx, &entries).await?;
    for (n, page) in missing.into_iter().enumerate() {
        entries.push((
            format!("-{}", n + 1),
            json!({"site": page.site, "title": page.title, "missing": ""}),
        ));
    }
    let mut out = json!({
        "entities": entity_json::entities_object(entries),
        "success": 1,
    });
    if let Some((from, to)) = normalized {
        out["normalized"] = json!({"n": {"from": from, "to": to}});
    }
    if !visibility.is_empty() {
        out["ts-visibility"] = Value::Object(visibility);
    }
    if !badges.is_empty() {
        out["ts-badges"] = Value::Object(badges);
    }
    if let Some(plan) = &plan {
        ctx.version_etag = Some(plan.after(ctx, drawn).await?);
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
    let Ok(parsed) = read_back(served.clone()) else {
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
    // Under the key its entity is under.
    let alias = served.pointer("/redirects/from");
    let key = alias
        .or_else(|| served.get("id"))
        .and_then(Value::as_str)
        .unwrap_or(id.as_str())
        .to_string();
    Ok(Some((
        key,
        Value::Array(found.iter().map(|b| json!(b.as_str())).collect()),
    )))
}
