//! The ACL routes (0016 §7; 0023 §8; 0056 §13; 18 §3.2): what `GET`, `PUT` and `DELETE`
//! on `/acl/{kind}/{id}` and `/acl/tenant/{slug}` do, shared by the REST handlers and,
//! later, the CLI. Every write goes through the one ACL writer
//! ([`triplespace_api_ingest::acl`]), which checks the rights, the lock-out of 09 §4.5 and
//! `security.restrictions`.
//!
//! **Targets served.** `page` (by page ID, a reservation included), `namespace` (by
//! number, a namespace that holds pages), `set` (by ID, with [`create_set`],
//! [`add_member`] and [`remove_member`]) and the tenant. Entities wait for their read
//! enforcement (tier 6); `record` and `actor` ACLs are written by `action=revisiondelete`
//! and, later, the block form; graph ACLs are deferred (09 §4.6). Any other kind is
//! `ts-not-supported`.
//!
//! **Absence.** A target the caller may not read answers as one that does not exist
//! (`ts-no-target`, 404), on every method (09 §5.3). A tenant's ACL is not secret: that a
//! tenant is private is the first thing a visitor learns (09 §4.7), so anyone may read it.
//!
//! **What a `PUT` sets.** The body's `restrictions` replace the target's: for each
//! permission, `group` and an optional `expiry` (`infinite` or a timestamp). A `read`
//! restriction set here is confidential (09 §5.2); deletion and hiding are the moderation
//! modules', and a deleted target's ACL is changed only by undeleting it (`ts-deleted`,
//! 409). Fields that are not restrictions, such as a reservation, are kept. An ACL written
//! to the target between a write's reading it and its writing is `editconflict` (409), so
//! that no write lifts a restriction it did not read (0126 A67).

use std::collections::BTreeMap;

use scatter_actors::acl::{
    Acl, ReadDecision, ReadKind, Restriction, Target, read_decision, visibility,
};
use scatter_actors::{GroupRegistry, Timestamp};
use serde_json::{Map, Value, json};

use crate::api::Ctx;
use crate::edit::now_micros;
use crate::modules::moderation::{current, denied, expiry, groups, over, save};
use crate::response::ApiError;
use scatter_wikibase_ids::TriplespaceId as _;
use triplespace_api_ingest::acl::Over;
use triplespace_projections::queries;

/// The refusal for a target that does not exist, or that the caller may not read.
fn no_target(key: &str) -> ApiError {
    ApiError::says("ts-no-target", "ts-apierror-no-target", &[&key])
}

/// A target as the route names it: `{kind}/{id}`.
///
/// # Errors
///
/// `ts-not-supported` for a kind not served here, `badvalue` for a malformed ID.
pub fn target_of(kind: &str, id: &str) -> Result<Target, ApiError> {
    match kind {
        "page" => id
            .parse()
            .map(Target::Page)
            .map_err(|_| ApiError::bad_value("id", id)),
        "namespace" => id
            .parse()
            .map(Target::Namespace)
            .map_err(|_| ApiError::bad_value("id", id)),
        "set" => id
            .parse()
            .map(Target::Set)
            .map_err(|_| ApiError::bad_value("id", id)),
        "entity" => {
            let parsed = crate::modules::entities::parse_id(id)?;
            if parsed.form() == scatter_wikibase_ids::IdForm::Foreign {
                return Err(ApiError::says(
                    "ts-not-supported",
                    "ts-apierror-mirrored-not-restricted",
                    &[],
                ));
            }
            Ok(Target::Entity(parsed.as_str().to_string()))
        }
        "statement" | "property" | "graph" | "record" | "actor" | "blob" => Err(ApiError::says(
            "ts-not-supported",
            "ts-apierror-acl-kind-not-served",
            &[&kind],
        )),
        other => Err(ApiError::bad_value("kind", other)),
    }
}

/// Whether an erasure took the target whole. Its records and the events about it are still
/// there, and a restriction on it, set or lifted now, acts on them (0126 A83).
async fn gone(ctx: &Ctx, what: scatter_actors::acl::SetMember) -> Result<bool, ApiError> {
    triplespace_projections::gone::is_gone(ctx.db(), &ctx.tenant.slug, &what)
        .await
        .map_err(ApiError::internal)
}

/// The ACLs that decide whether the caller may know the target exists and act on it: its
/// chain (09 §4.4). `None` when the target does not exist.
async fn chain_of(ctx: &Ctx, target: &Target) -> Result<Option<Vec<Acl>>, ApiError> {
    let tenant = ctx.tenant.slug.as_str();
    let internal = ApiError::internal;
    Ok(match target {
        Target::Page(id) => {
            let exists = queries::pages::named(ctx.db(), tenant, *id)
                .await?
                .is_some();
            if !exists && !gone(ctx, scatter_actors::acl::SetMember::Page(*id)).await? {
                return Ok(None);
            }
            Some(
                triplespace_projections::acl_read::page_chain(ctx.db(), tenant, *id)
                    .await
                    .map_err(internal)?,
            )
        }
        Target::Entity(id) => {
            // Held by the tenant itself (a mirror's row is the provider's).
            let exists = queries::entities::held_by_tenant(ctx.db(), tenant, id.as_str()).await?
                // One merged into another has its own history still, which its ACL governs.
                || triplespace_projections::identity::retired_to(
                    ctx.db(),
                    tenant,
                    std::slice::from_ref(id),
                )
                .await
                .map_err(internal)?
                .contains_key(id);
            if !exists && !gone(ctx, scatter_actors::acl::SetMember::Entity(id.clone())).await? {
                return Ok(None);
            }
            Some(
                triplespace_projections::acl_read::held_entity_chain(ctx.db(), tenant, id)
                    .await
                    .map_err(internal)?,
            )
        }
        Target::Namespace(n) => {
            let site = crate::pages::Site::load_for(ctx.db(), tenant).await?;
            let holds = i32::try_from(*n)
                .ok()
                .is_some_and(|ns| site.holds_pages(ns));
            if !holds {
                return Ok(None);
            }
            Some(
                triplespace_projections::acl_read::current(
                    ctx.db(),
                    tenant,
                    &[
                        Target::Namespace(*n),
                        Target::Graph("pages".into()),
                        Target::Tenant(tenant.to_string()),
                    ],
                )
                .await
                .map_err(internal)?,
            )
        }
        Target::Set(_) => {
            let chain = triplespace_projections::acl_read::current(
                ctx.db(),
                tenant,
                &[target.clone(), Target::Tenant(tenant.to_string())],
            )
            .await
            .map_err(internal)?;
            // A set exists while its record does.
            chain.iter().any(|a| a.target == *target).then_some(chain)
        }
        Target::Tenant(slug) if *slug == ctx.tenant.slug => Some(
            triplespace_projections::acl_read::current(
                ctx.db(),
                tenant,
                std::slice::from_ref(target),
            )
            .await
            .map_err(internal)?,
        ),
        _ => None,
    })
}

/// The chain, when the caller may know the target: a confidential restriction it does not
/// satisfy makes the target absent, except a tenant's own, which is public (09 §4.7).
async fn known_chain(ctx: &Ctx, target: &Target) -> Result<Vec<Acl>, ApiError> {
    let chain = chain_of(ctx, target)
        .await?
        .ok_or_else(|| no_target(&target.key()))?;
    let at = Timestamp(now_micros());
    let absent = !matches!(target, Target::Tenant(_))
        && read_decision(&ctx.caller.effective, &chain, at) == ReadDecision::Absent;
    if absent {
        return Err(no_target(&target.key()));
    }
    Ok(chain)
}

/// Refuses a write to an entity target whose ID no entity can have (0009 A20).
async fn check_target(ctx: &Ctx, target: &Target) -> Result<(), ApiError> {
    if let Target::Entity(id) = target {
        let id = crate::modules::entities::parse_id(id)?;
        crate::modules::entities::check_written(&id, ctx.registry().await?)?;
    }
    Ok(())
}

/// The JSON of a target's ACL and the visibility its chain resolves to.
fn body(target: &Target, acl: Option<&Acl>, chain: &[Acl]) -> Value {
    let v = visibility(chain, Timestamp(now_micros()));
    json!({
        "target": target.key(),
        "acl": acl,
        "visibility": {
            "public": v.is_public(),
            "groups": v.groups,
        },
    })
}

/// `GET`: the target's ACL and its visibility.
///
/// # Errors
///
/// `ts-no-target` for a target that does not exist or that the caller may not read.
pub async fn read(ctx: &Ctx, target: &Target) -> Result<Value, ApiError> {
    ctx.caller.require("read")?;
    let chain = known_chain(ctx, target).await?;
    let acl = current(ctx, target).await?;
    Ok(body(target, acl.as_ref(), &chain))
}

/// Whether each group is one the tenant has: a registry default, a configured group, or
/// one with members (a group only ACLs name needs no record; 09 §4.2). A misspelt name is
/// caught.
///
/// # Errors
///
/// `ts-unknown-group` for the first name that is none of these.
pub(crate) async fn known_groups(ctx: &Ctx, names: &[String]) -> Result<(), ApiError> {
    let registry = triplespace_accounts::groups::registry(ctx.db(), &ctx.tenant.slug).await?;
    let configured = queries::actors::groups_among(ctx.db(), &ctx.tenant.slug, names).await?;
    for n in names {
        if registry.by_name(n).is_none() && !configured.contains(n) {
            return Err(ApiError::says(
                "ts-unknown-group",
                "ts-apierror-unknown-group",
                &[&n],
            ));
        }
    }
    Ok(())
}

/// The restrictions a `PUT` body names.
fn restrictions_of(body: &Map<String, Value>) -> Result<BTreeMap<String, Restriction>, ApiError> {
    let registry = GroupRegistry::default_registry();
    let Some(Value::Object(r)) = body.get("restrictions") else {
        return Err(ApiError::says(
            "badbody",
            "ts-apierror-restrictions-not-object",
            &[],
        ));
    };
    let mut out = BTreeMap::new();
    for (permission, v) in r {
        if !registry.is_permission(permission) {
            return Err(ApiError::bad_value("restrictions", permission));
        }
        let group = v
            .get("group")
            .and_then(Value::as_str)
            .filter(|g| !g.is_empty())
            .ok_or_else(|| {
                ApiError::says(
                    "badbody",
                    "ts-apierror-restriction-needs-group",
                    &[&permission],
                )
            })?;
        let expires = match v.get("expiry").and_then(Value::as_str) {
            Some(text) => expiry(text)?,
            None => None,
        };
        out.insert(permission.clone(), Restriction::to_group(group, expires));
    }
    Ok(out)
}

/// The caller's own permission to change the target's ACL, checked on its chain as the
/// moderation modules check theirs (09 §4.4); the writer checks the right and the lock-out.
async fn check_chain(ctx: &Ctx, target: &Target, chain: &[Acl]) -> Result<(), ApiError> {
    let right = target.protecting_right();
    let scope = crate::modules::moderation::enclosing(ctx, target, None).await?;
    scatter_actors::acl::check_on(
        right,
        &ctx.caller.effective,
        &scope,
        chain,
        Timestamp(now_micros()),
    )
    .map_err(|e| denied(&e))
}

/// `PUT`: replaces the target's restrictions.
///
/// # Errors
///
/// `ts-no-target`, `ts-deleted` (409), `badbody`, `ts-unknown-group`, and the writer's
/// refusals (`permissiondenied`, `ts-locked-out`, `ts-policy`).
pub async fn write(
    ctx: &Ctx,
    target: Target,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    ctx.caller.require("read")?;
    check_target(ctx, &target).await?;
    let chain = known_chain(ctx, &target).await?;
    check_chain(ctx, &target, &chain).await?;
    let restrictions = restrictions_of(body)?;
    if restrictions.is_empty() {
        return Err(ApiError::says(
            "badbody",
            "ts-apierror-restrictions-empty",
            &[],
        ));
    }
    let names: Vec<String> = restrictions
        .values()
        .filter_map(|r| r.group.clone())
        .collect();
    known_groups(ctx, &names).await?;
    let existing = current(ctx, &target).await?;
    if existing
        .as_ref()
        .is_some_and(|a| a.read_kind == Some(ReadKind::Moderation))
    {
        return Err(ApiError::says(
            "ts-deleted",
            "ts-apierror-acl-target-deleted-change",
            &[],
        ));
    }
    let read = over(existing.as_ref());
    let mut acl = existing.unwrap_or_else(|| Acl::protect(target.clone(), &[], "", None));
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        if !matches!(target, Target::Set(_)) {
            return Err(ApiError::says(
                "badbody",
                "ts-apierror-only-sets-have-names",
                &[],
            ));
        }
        acl.name = Some(name.to_string());
    }
    acl.read_kind = restrictions
        .contains_key(scatter_actors::acl::READ)
        .then_some(ReadKind::Confidential);
    acl.restrictions = restrictions;
    // `talk`: a page's or an entity's confidential restriction takes its talk page and the
    // threads there (09 §4.4).
    match body.get("talk").and_then(Value::as_bool) {
        Some(t) => {
            if t && !matches!(target, Target::Page(_) | Target::Entity(_)) {
                return Err(ApiError::says(
                    "badbody",
                    "ts-apierror-only-pages-have-talk",
                    &[],
                ));
            }
            acl.talk = t && acl.read_kind == Some(ReadKind::Confidential);
        }
        None if acl.read_kind != Some(ReadKind::Confidential) => acl.talk = false,
        None => {}
    }
    acl.validate()
        .map_err(|e| ApiError::says("badbody", "ts-apierror-invalid-acl", &[&e]))?;
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (_, suppress_group) = groups(ctx).await?;
    let (logid, _) = save(
        ctx,
        target.clone(),
        Some(acl.clone()),
        read,
        reason,
        &suppress_group,
        None,
    )
    .await?;
    let chain = chain_of(ctx, &target).await?.unwrap_or_default();
    let mut out = body_of_write(&target, Some(&acl), &chain);
    out["logid"] = json!(logid);
    Ok(out)
}

/// `DELETE`: retires the target's ACL.
///
/// # Errors
///
/// As [`write()`]; `ts-no-acl` when there is none.
pub async fn retire(ctx: &Ctx, target: Target, reason: &str) -> Result<Value, ApiError> {
    ctx.caller.require("read")?;
    check_target(ctx, &target).await?;
    let chain = known_chain(ctx, &target).await?;
    check_chain(ctx, &target, &chain).await?;
    let existing = current(ctx, &target).await?;
    match &existing {
        None => {
            return Err(ApiError::says(
                "ts-no-acl",
                "ts-apierror-no-acl",
                &[&target.key()],
            ));
        }
        Some(a) if a.read_kind == Some(ReadKind::Moderation) => {
            return Err(ApiError::says(
                "ts-deleted",
                "ts-apierror-acl-target-deleted",
                &[],
            ));
        }
        Some(_) => {}
    }
    let (_, suppress_group) = groups(ctx).await?;
    let read = over(existing.as_ref());
    let (logid, _) = save(
        ctx,
        target.clone(),
        None,
        read,
        reason,
        &suppress_group,
        None,
    )
    .await?;
    let chain = chain_of(ctx, &target).await?.unwrap_or_default();
    let mut out = body_of_write(&target, None, &chain);
    out["logid"] = json!(logid);
    Ok(out)
}

fn body_of_write(target: &Target, acl: Option<&Acl>, chain: &[Acl]) -> Value {
    body(target, acl, chain)
}

/// A set member as a request names it: `{kind: "page", id}` or `{kind: "entity", id}`.
fn member_of(kind: &str, id: &str) -> Result<scatter_actors::acl::SetMember, ApiError> {
    match kind {
        "page" => id
            .parse()
            .map(scatter_actors::acl::SetMember::Page)
            .map_err(|_| ApiError::bad_value("id", id)),
        "entity" => {
            let parsed = crate::modules::entities::parse_id(id)?;
            Ok(scatter_actors::acl::SetMember::Entity(
                parsed.as_str().to_string(),
            ))
        }
        other => Err(ApiError::bad_value("kind", other)),
    }
}

/// A set member as a request names it, with an entity's page ID read as the entity (09
/// §4.7): an entity's page is not in `view.page`, so the page ID `prop=info` gives for
/// `Item:Q5` names the entity, as `pageids=` reads it (18 §2.3). Members are IDs, so the
/// set records the entity's.
async fn resolve_member(
    ctx: &Ctx,
    kind: &str,
    id: &str,
) -> Result<scatter_actors::acl::SetMember, ApiError> {
    let member = member_of(kind, id)?;
    let scatter_actors::acl::SetMember::Page(page) = member else {
        return Ok(member);
    };
    Ok(
        match queries::entities::own_id_of_page(ctx.db(), &ctx.tenant.slug, page).await? {
            Some(id) => member_of("entity", &id)?,
            None => member,
        },
    )
}

/// A member the caller may add or remove: a page that exists and that the caller may
/// read; one it may not read answers as missing (09 §5.3). Adding one needs `protect` on
/// the member's own chain as well as on the set (0016 A55; 09 §3.2): joining a restricted
/// set restricts the member, and a group scoped within the set would otherwise gain its
/// permissions on any page it could read by adding it.
async fn check_member(
    ctx: &Ctx,
    m: &scatter_actors::acl::SetMember,
    adding: bool,
) -> Result<(), ApiError> {
    let target = match m {
        scatter_actors::acl::SetMember::Page(p) => Target::Page(*p),
        scatter_actors::acl::SetMember::Entity(e) => Target::Entity(e.clone()),
    };
    check_target(ctx, &target).await?;
    let chain = known_chain(ctx, &target).await?;
    if adding {
        check_chain(ctx, &target, &chain).await?;
    }
    Ok(())
}

async fn members_of(
    ctx: &Ctx,
    body: &Map<String, Value>,
) -> Result<Vec<scatter_actors::acl::SetMember>, ApiError> {
    let Some(list) = body.get("members") else {
        return Ok(Vec::new());
    };
    let Value::Array(list) = list else {
        return Err(ApiError::says(
            "badbody",
            "ts-apierror-members-not-list",
            &[],
        ));
    };
    let mut out = Vec::with_capacity(list.len());
    for m in list {
        let kind = m.get("kind").and_then(Value::as_str).unwrap_or_default();
        let id = match m.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        out.push(resolve_member(ctx, kind, &id).await?);
    }
    Ok(out)
}

/// `POST /acl/set`: creates a set with a `name`, `restrictions` and `members`, under an
/// ID from the page-ID sequence (09 §4.7). The answer carries the ID.
///
/// # Errors
///
/// As [`write()`], and `ts-no-target` for a member the caller may not read.
pub async fn create_set(ctx: &Ctx, body: &Map<String, Value>) -> Result<Value, ApiError> {
    ctx.caller.require("read")?;
    let tenant_chain = known_chain(ctx, &Target::Tenant(ctx.tenant.slug.clone())).await?;
    check_chain(ctx, &Target::Set(0), &tenant_chain).await?;
    let restrictions = restrictions_of(body)?;
    if restrictions.is_empty() {
        return Err(ApiError::says(
            "badbody",
            "ts-apierror-set-restricts-nothing",
            &[],
        ));
    }
    let names: Vec<String> = restrictions
        .values()
        .filter_map(|r| r.group.clone())
        .collect();
    known_groups(ctx, &names).await?;
    let members = members_of(ctx, body).await?;
    for m in &members {
        check_member(ctx, m, true).await?;
    }
    let mut acl = Acl::protect(Target::Set(0), &[], "", None);
    acl.read_kind = restrictions
        .contains_key(scatter_actors::acl::READ)
        .then_some(ReadKind::Confidential);
    acl.restrictions = restrictions;
    acl.name = body.get("name").and_then(Value::as_str).map(str::to_owned);
    acl.members = members;
    acl.validate()
        .map_err(|e| ApiError::says("badbody", "ts-apierror-invalid-acl", &[&e]))?;
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (_, suppress_group) = groups(ctx).await?;
    let (logid, target) = save(
        ctx,
        Target::Set(0),
        Some(acl),
        Over::Any,
        reason,
        &suppress_group,
        None,
    )
    .await?;
    let acl = current(ctx, &target).await?;
    let chain = chain_of(ctx, &target).await?.unwrap_or_default();
    let mut out = body_of_write(&target, acl.as_ref(), &chain);
    out["logid"] = json!(logid);
    if let Target::Set(id) = target {
        out["id"] = json!(id);
    }
    Ok(out)
}

/// Adds or removes one member of a set: a new version of the set's record, which needs
/// `protect` and membership in a confidential set's group, as any change to it does.
async fn change_member(
    ctx: &Ctx,
    set: u64,
    member: scatter_actors::acl::SetMember,
    add: bool,
    reason: &str,
) -> Result<Value, ApiError> {
    ctx.caller.require("read")?;
    let target = Target::Set(set);
    let chain = known_chain(ctx, &target).await?;
    check_chain(ctx, &target, &chain).await?;
    check_member(ctx, &member, add).await?;
    let mut acl = current(ctx, &target)
        .await?
        .ok_or_else(|| no_target(&target.key()))?;
    let read = over(Some(&acl));
    let present = acl.members.contains(&member);
    match (add, present) {
        (true, true) => {
            return Err(ApiError::says(
                "ts-already-member",
                "ts-apierror-already-member",
                &[],
            ));
        }
        (false, false) => {
            return Err(ApiError::says(
                "ts-no-target",
                "ts-apierror-not-member",
                &[],
            ));
        }
        (true, false) => acl.members.push(member),
        (false, true) => acl.members.retain(|m| *m != member),
    }
    let (_, suppress_group) = groups(ctx).await?;
    let (logid, _) = save(
        ctx,
        target.clone(),
        Some(acl.clone()),
        read,
        reason,
        &suppress_group,
        None,
    )
    .await?;
    let chain = chain_of(ctx, &target).await?.unwrap_or_default();
    let mut out = body_of_write(&target, Some(&acl), &chain);
    out["logid"] = json!(logid);
    Ok(out)
}

/// `POST /acl/set/{id}/members`: adds `{kind, id}`.
///
/// # Errors
///
/// As [`write()`]; `ts-already-member`.
pub async fn add_member(ctx: &Ctx, set: u64, body: &Map<String, Value>) -> Result<Value, ApiError> {
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or_default();
    let id = match body.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => {
            return Err(ApiError::says(
                "badbody",
                "ts-apierror-member-incomplete",
                &[],
            ));
        }
    };
    let member = resolve_member(ctx, kind, &id).await?;
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    change_member(ctx, set, member, true, reason).await
}

/// `DELETE /acl/set/{id}/members/{kind}/{member}`.
///
/// # Errors
///
/// As [`write()`]; `ts-no-target` for a member the set does not hold.
pub async fn remove_member(
    ctx: &Ctx,
    set: u64,
    kind: &str,
    id: &str,
    reason: &str,
) -> Result<Value, ApiError> {
    let member = resolve_member(ctx, kind, id).await?;
    change_member(ctx, set, member, false, reason).await
}

/// The empty-group report (09 §4.5; 0056 A18): for a holder of `userrights`, each group
/// that a confidential restriction in force names and that has no current member, with the
/// number of restrictions naming it and no titles, so that an orphaned group is found
/// before anyone needs it. Implicit groups (`user` and the like) always have members and
/// are left out. `Special:ProtectedPages` shows it.
///
/// # Errors
///
/// `permissiondenied` without `userrights`.
pub async fn empty_groups(ctx: &Ctx) -> Result<Value, ApiError> {
    ctx.caller.require("userrights")?;
    let now = i64::try_from(now_micros()).unwrap_or(i64::MAX);
    let rows =
        queries::registry::memberless_reading_groups(ctx.db(), &ctx.tenant.slug, now).await?;
    let registry = triplespace_accounts::groups::registry(ctx.db(), &ctx.tenant.slug).await?;
    let groups: Vec<Value> = rows
        .into_iter()
        .filter(|(g, _)| registry.by_name(g).is_none_or(|d| d.implicit.is_none()))
        .map(|(g, n)| json!({"group": g, "restrictions": n}))
        .collect();
    Ok(json!({"groups": groups}))
}
