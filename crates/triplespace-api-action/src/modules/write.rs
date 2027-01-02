//! The Wikibase write modules (wikibase-compat §4.0–4.1), each computing the entity as the
//! editor wants it and handing the difference to [`crate::edit`]: `wbeditentity`,
//! `wbcreateclaim`, `wbsetclaim`, `wbremoveclaims`, `wbsetlabel`, `wbsetdescription`,
//! `wbsetaliases`, `wbsetqualifier`, `wbremovequalifiers`, `wbsetreference`,
//! `wbremovereferences`; and, through [`super::sitelinks`], `wbsetsitelink` and
//! `wblinktitles`; and, through [`super::merge`], `wbmergeitems` and `wbcreateredirect`. Every one is POST-only, takes `token`, `summary`, `tags`, `bot`
//! and `baserevid`, and answers with `success: 1` and the new `lastrevid`.

use std::collections::BTreeMap;

use scatter_wikibase_changeset::Operation;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::entity::{Entity, EntityType};
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::{EntityId, StatementId};
use scatter_wikibase_model::json::Form;
use scatter_wikibase_model::statement::{Reference, Snak, SnakGroups, SnakKind, Statement};
use scatter_wikibase_model::value::{DataType, DataValue};
use serde_json::{Map, Value, json};
use triplespace_projections::common::Partitions as _;
use triplespace_projections::common::indexable;
use triplespace_projections::read::Current;

use crate::api::{ActionFuture, Ctx};
use crate::edit::{self, EditMeta};
use crate::entity_json;
use crate::modules::entities::{check_written, parse_id};
use crate::response::{ApiError, ApiResponse};
use scatter_wikibase_ids::TriplespaceId as _;

/// The subject of a write and what it was before.
pub(super) struct Subject {
    pub(super) id: EntityId,
    pub(super) before: Option<Current>,
    /// The state the edit starts from: the resolved state, or an empty entity for a new
    /// or absent one.
    pub(super) base: Entity,
}

pub(crate) fn no_such_entity(id: &str) -> ApiError {
    ApiError::says("no-such-entity", "wikibase-api-no-such-entity", &[&id]).with("id", json!(id))
}

/// Wikibase's refusal of an ID that is an alias where an entity itself is needed: an edit,
/// or a read of its statements alone. It names the entity the ID stands for.
pub(crate) fn unresolved_redirect(from: &str, to: &str) -> ApiError {
    ApiError::says(
        "unresolved-redirect",
        "ts-apierror-unresolved-redirect",
        &[&from, &to],
    )
    .with("redirects", json!({"from": from, "to": to}))
}

/// Loads an existing subject; a valid keyed ID no graph holds starts empty (0009 §4), and so
/// does a source's, of the type its source declares (05 §6.2). An ID that no entity can have
/// is refused (0009 A20), and so is an alias, whose entity the refusal names (0004 A30).
pub(super) async fn existing(ctx: &Ctx, id: EntityId) -> Result<Subject, ApiError> {
    check_written(&id, ctx.registry().await?)?;
    let before = edit::for_edit(ctx, &id).await?;
    // No new name has the character that stands for one that could not be kept (18 §1.9).
    if before.is_none() && id.as_str().contains(char::REPLACEMENT_CHARACTER) {
        return Err(no_such_entity(id.as_str()));
    }
    // An entity the caller may not read does not exist for it (09 §5.3); one it may read
    // is edited under the ACLs along its chain (09 §4.4, §5.5).
    let held = match &before {
        Some(c) => crate::pages::Held::of(c),
        None => crate::pages::Held::read(ctx.db(), &ctx.tenant.slug, id.as_str())
            .await
            .map_err(ApiError::internal)?,
    };
    enforce(ctx, &id, &held, "edit").await?;
    let base = match &before {
        Some(c) => c.resolved.entity.clone(),
        None if id.form() == IdForm::Keyed => Entity::new(
            id.clone(),
            triplespace_projections::entity_sources::type_or_implied(
                ctx.db(),
                &ctx.tenant.slug,
                &id,
            )
            .await
            .map_err(ApiError::internal)?,
        ),
        None => {
            return Err(match super::entities::alias_seen(ctx, &id).await? {
                Some(alias) => unresolved_redirect(id.as_str(), alias.target.as_str()),
                None => no_such_entity(id.as_str()),
            });
        }
    };
    Ok(Subject { id, before, base })
}

/// Checks `permission` for a write to an entity against its chain (09 §4.4; see
/// `moderation::enforce` for pages): an entity absent for the caller is `no-such-entity`,
/// a deleted one likewise outside its group, and a restriction on the permission refuses
/// as a protected page does. A scoped group's right counts within its scope (09 §3.4).
pub(crate) async fn enforce(
    ctx: &Ctx,
    id: &EntityId,
    held: &crate::pages::Held,
    permission: &str,
) -> Result<(), ApiError> {
    use scatter_actors::acl::{ReadDecision, check_on, read_decision};
    let chain = triplespace_projections::acl_read::entity_chain(
        ctx.db(),
        &ctx.tenant.slug,
        id.as_str(),
        held,
    )
    .await
    .map_err(ApiError::internal)?;
    let at = scatter_actors::Timestamp(edit::now_micros());
    let who = &ctx.caller.effective;
    if read_decision(who, &chain, at) != ReadDecision::Readable {
        return Err(no_such_entity(id.as_str()));
    }
    let scope = if who.scoped.is_empty() {
        Vec::new()
    } else {
        triplespace_projections::acl_read::entity_scope(ctx.db(), &ctx.tenant.slug, id.as_str())
            .await
            .map_err(ApiError::internal)?
    };
    check_on(permission, who, &scope, &chain, at)
        .map_err(|e| crate::modules::moderation::denied(&e))
}

/// Whether the caller may create an entity of a type in the local graph: `createpage` and
/// `edit` on the chain a new entity is created under (0016 A54; 09 §4.4).
async fn enforce_new(ctx: &Ctx, entity_type: &EntityType) -> Result<(), ApiError> {
    use scatter_actors::acl::{ReadDecision, Target, check_on, read_decision};
    let ns = match entity_type {
        EntityType::Property => 122,
        _ => 120,
    };
    let chain = triplespace_projections::acl_read::new_entity_chain(
        ctx.db(),
        &ctx.tenant.slug,
        ns,
        "local",
    )
    .await
    .map_err(ApiError::internal)?;
    let at = scatter_actors::Timestamp(edit::now_micros());
    let who = &ctx.caller.effective;
    if read_decision(who, &chain, at) != ReadDecision::Readable {
        return Err(ApiError::permission_denied("createpage"));
    }
    let scope = [Target::Namespace(i64::from(ns))];
    for permission in ["createpage", "edit"] {
        check_on(permission, who, &scope, &chain, at)
            .map_err(|e| crate::modules::moderation::denied(&e))?;
    }
    Ok(())
}

/// The entity a statement GUID names.
pub(crate) fn guid_entity(guid: &str) -> Result<(StatementId, EntityId), ApiError> {
    let sid = StatementId::parse(guid).map_err(|e| invalid_guid(guid, &e))?;
    let id = sid
        .entity_id()
        .ok_or_else(|| invalid_guid(guid, &"it names no entity."))?;
    Ok((sid, id))
}

fn statement_mut<'a>(e: &'a mut Entity, guid: &StatementId) -> Option<&'a mut Statement> {
    e.statements
        .values_mut()
        .flatten()
        .find(|s| s.id.as_ref() == Some(guid))
}

fn no_such_claim(guid: &str) -> ApiError {
    ApiError::says("no-such-claim", "wikibase-api-no-such-claim", &[&guid])
}

/// `no-such-qualifier` or `no-such-reference`: the statement has none with that hash.
fn no_such(what: &str, hash: &str) -> ApiError {
    let key = match what {
        "reference" => "wikibase-api-no-such-reference",
        _ => "ts-apierror-no-such-qualifier",
    };
    ApiError::says(format!("no-such-{what}"), key, &[&hash])
}

/// `invalid-guid`: a statement ID that is none, and why.
fn invalid_guid(guid: &str, why: &dyn std::fmt::Display) -> ApiError {
    ApiError::says("invalid-guid", "wikibase-api-invalid-guid", &[&guid, why])
}

/// `invalid-snak`, and why.
fn invalid_snak(why: &str) -> ApiError {
    ApiError::says("invalid-snak", "wikibase-api-invalid-snak", &[&why])
}

/// `invalid-claim`, and why.
fn invalid_claim(why: &str) -> ApiError {
    ApiError::says("invalid-claim", "ts-apierror-invalid-claim", &[&why])
}

/// `invalid-json`, and why.
fn invalid_json(why: &str) -> ApiError {
    ApiError::says("invalid-json", "wikibase-api-invalid-json", &[&why])
}

/// `not-recognized`, and what.
fn not_recognized(what: &str) -> ApiError {
    ApiError::says("not-recognized", "wikibase-api-not-recognized", &[&what])
}

/// The hasher for an entity's own hashes.
fn hasher(ctx: &Ctx, id: &EntityId) -> Hasher {
    entity_json::hasher_for(id, ctx.app.registry(), &ctx.tenant.base)
}

/// Saves `after` for the subject and reloads it.
async fn save(
    ctx: &Ctx,
    subject: &Subject,
    after: &Entity,
    meta: &EditMeta,
) -> Result<(Option<u64>, Option<Current>), ApiError> {
    save_with(ctx, subject, after, meta, Vec::new()).await
}

/// The key schemes of the properties whose keyed values `entity` holds (04 §3.9; 0110 A7),
/// each parsed by its keyed type: what a property's own `key-scheme` statements say it
/// takes. Empty where the tenant binds no property to the role.
async fn key_schemes_for(
    ctx: &Ctx,
    entity: &Entity,
    scheme_properties: &[EntityId],
) -> Result<BTreeMap<EntityId, Vec<scatter_keyed::keyed::KeyScheme>>, ApiError> {
    let keyed = scatter_keyed::KeyedRegistry::default_registry();
    let mut out = BTreeMap::new();
    if scheme_properties.is_empty() {
        return Ok(out);
    }
    for statement in entity.statements.values().flatten() {
        for snak in statement.snaks() {
            let SnakKind::Value(DataValue::EntityId(v)) = &snak.kind else {
                continue;
            };
            let wanted = snak
                .datatype
                .as_ref()
                .and_then(|d| keyed.by_data_type(d.id()))
                .or_else(|| keyed.by_name(&v.entity_type));
            let Some(wanted) = wanted.filter(|w| w.has_schemes()) else {
                continue;
            };
            if out.contains_key(&snak.property) {
                continue;
            }
            let schemes = match edit::current(ctx, &snak.property).await? {
                Some(c) => triplespace_projections::roles::key_schemes_of(
                    &c.resolved.entity,
                    scheme_properties,
                )
                .iter()
                .filter_map(|s| wanted.scheme(s).ok())
                .collect(),
                None => Vec::new(),
            };
            out.insert(snak.property.clone(), schemes);
        }
    }
    Ok(out)
}

/// The scheme statements of a property being saved, checked and written in their
/// canonical form (04 §3.9; 0110 A13): a statement with a `key-scheme` property holds a
/// scheme of the property's own keyed data type, or is refused with
/// `ts-key-scheme-invalid`.
fn canonical_scheme_statements(
    entity: &mut Entity,
    scheme_properties: &[EntityId],
) -> Result<(), ApiError> {
    if entity.entity_type != EntityType::Property {
        return Ok(());
    }
    let keyed = scatter_keyed::KeyedRegistry::default_registry();
    let keyed_type = entity
        .datatype
        .as_ref()
        .and_then(|d| keyed.by_data_type(d.id()))
        .filter(|k| k.has_schemes());
    let id = entity.id.clone();
    for p in scheme_properties {
        for statement in entity.statements.get_mut(p).into_iter().flatten() {
            let SnakKind::Value(DataValue::String(value)) = &mut statement.mainsnak.kind else {
                continue;
            };
            let refuse = |why: String| {
                ApiError::says(
                    "ts-key-scheme-invalid",
                    "ts-apierror-key-scheme-invalid",
                    &[&value, &id, &why],
                )
            };
            let Some(keyed_type) = keyed_type else {
                return Err(refuse(
                    "its data type has no key schemes; a notation or a remote property has".into(),
                ));
            };
            let scheme = keyed_type
                .scheme(value)
                .map_err(|e| refuse(e.to_string()))?
                .scheme;
            if scheme != *value {
                *value = scheme;
                // The hash a client sent is of the snak as it wrote it.
                statement.mainsnak.hash = None;
            }
        }
    }
    Ok(())
}

/// Writes every keyed entity value in its canonical form, and refuses one that is no key
/// of its type (0009 A18; 0110 §1): a client may write `Domain:Example.ORG` or
/// `remote:WIKIMEDIA:enwiki-P12`, and what is stored is the one ID the key has. A value is
/// keyed where its property's data type is a keyed type's, or where it says so itself.
///
/// Where the property takes key schemes (04 §3.9; 0110 A7), a value in none of them is
/// refused with `ts-key-scheme`. Where it takes exactly one, a value that is not a key as
/// written is read as the rest of a key of that scheme (0110 A13): `remote:148809` under
/// `wikimedia:enwiki-p` is `remote:wikimedia:enwiki-p148809`.
async fn canonical_keyed_values(ctx: &Ctx, entity: &mut Entity) -> Result<(), ApiError> {
    let keyed = scatter_keyed::KeyedRegistry::default_registry();
    let scheme_properties = triplespace_projections::roles::bound(
        ctx.db(),
        &ctx.tenant.slug,
        triplespace_projections::roles::KEY_SCHEME,
    )
    .await
    .map_err(ApiError::internal)?;
    canonical_scheme_statements(entity, &scheme_properties)?;
    let schemes = key_schemes_for(ctx, entity, &scheme_properties).await?;
    let refuse = |property: &EntityId, id: &EntityId, why: String| {
        invalid_snak(&format!("`{id}` is not a value `{property}` takes: {why}"))
    };
    for statement in entity.statements.values_mut().flatten() {
        let mut touched = false;
        for snak in statement.snaks_mut() {
            let SnakKind::Value(DataValue::EntityId(v)) = &mut snak.kind else {
                continue;
            };
            let wanted = snak
                .datatype
                .as_ref()
                .and_then(|d| keyed.by_data_type(d.id()))
                .or_else(|| keyed.by_name(&v.entity_type));
            let Some(wanted) = wanted else { continue };
            let takes = schemes.get(&snak.property).map_or(&[][..], Vec::as_slice);
            let as_written = keyed
                .parse_id(v.id.as_str())
                .map_err(|e| e.to_string())
                .and_then(|k| {
                    if k.keyed_type().name == wanted.name && v.entity_type == wanted.name {
                        Ok(k)
                    } else {
                        Err(format!("it is not a {} key", wanted.name))
                    }
                });
            let key = match (as_written, takes) {
                (Ok(k), _) => k,
                // The property's one scheme stands before what was written.
                (Err(why), [only]) if v.entity_type == wanted.name => {
                    let written = v.id.as_str();
                    let rest = written
                        .get(..wanted.id_prefix.len())
                        .filter(|p| p.eq_ignore_ascii_case(&wanted.id_prefix))
                        .map_or(written, |_| &written[wanted.id_prefix.len()..]);
                    keyed
                        .parse_id(&format!("{}{}{rest}", wanted.id_prefix, only.prefix))
                        .ok()
                        .filter(|k| k.keyed_type().name == wanted.name)
                        .ok_or_else(|| refuse(&snak.property, &v.id, why))?
                }
                (Err(why), _) => return Err(refuse(&snak.property, &v.id, why)),
            };
            if !takes.is_empty() && !takes.iter().any(|s| wanted.in_scheme(key.key(), &s.scheme)) {
                return Err(ApiError::says(
                    "ts-key-scheme",
                    "ts-apierror-key-scheme",
                    &[
                        &key,
                        &snak.property,
                        &takes
                            .iter()
                            .map(|s| s.scheme.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ],
                ));
            }
            if key.to_string() != v.id.as_str() {
                v.id = EntityId::parse(&key.to_string())
                    .map_err(|e| refuse(&snak.property, &v.id, e.to_string()))?;
                // The hash a client sent is of the snak as it wrote it.
                snak.hash = None;
                touched = true;
            }
        }
        if touched {
            for reference in &mut statement.references {
                reference.hash = None;
            }
        }
    }
    Ok(())
}

/// [`save`], with `extra` operations written after the edit's in the same change set: a
/// new item's `same-as` (05 §6.6).
pub(super) async fn save_with(
    ctx: &Ctx,
    subject: &Subject,
    after: &Entity,
    meta: &EditMeta,
    extra: Vec<Operation>,
) -> Result<(Option<u64>, Option<Current>), ApiError> {
    if after.id != subject.id {
        return Err(ApiError::says(
            "invalid-entity-id",
            "ts-apierror-entity-id-changed",
            &[],
        ));
    }
    // Value IRIs in the stored form (0004 A20) before the edit is compared with what is
    // stored: a client writes `unit`, `globe` and `calendarmodel` as IRIs.
    let mut stored = after.clone();
    entity_json::value_iris(ctx.registry().await?, &ctx.tenant.base).store_entity(&mut stored);
    to_standing_properties(ctx, &mut stored).await?;
    property_datatypes(ctx, &mut stored).await?;
    canonical_keyed_values(ctx, &mut stored).await?;
    // A write to a statement projected onto the entity goes to its source (06 §7.6).
    let overrides =
        edit::guard_derived(ctx, &subject.id, subject.before.as_ref(), &mut stored).await?;
    super::sitelinks::settle(ctx, subject, &mut stored, &extra).await?;
    let after = &stored;
    // A mirror's statement is corrected or replaced, never rewritten (18 §2.5).
    if let Some(before) = &subject.before {
        edit::guard_foreign(before, after)?;
    }
    let mut ops = match &subject.before {
        Some(c) => edit::operations(Some(c), after),
        None if subject.id.form() == IdForm::Keyed => {
            // A Domain exists because its key is valid (0009 §4, §10): the first local
            // assertion is an `add`, never a `create`.
            let empty = Entity::new(subject.id.clone(), subject.base.entity_type.clone());
            edit::operations_from(&empty, &[], after)
        }
        None => edit::operations(None, after),
    };
    ops.extend(overrides);
    ops.extend(extra);
    let saved = edit::commit(ctx, &ops, meta, subject.before.as_ref()).await?;
    // The write is committed; the watch follows it (16 §4.3).
    if let Some(actor) = ctx.caller.identity.actor_key.clone() {
        let auto = if subject.before.is_none() {
            crate::watching::Auto::Create
        } else {
            crate::watching::Auto::Edit
        };
        let target = (
            triplespace_accounts::watch::kind::ENTITY,
            subject.id.to_string(),
        );
        crate::watching::after_write(ctx, &actor, &target, auto).await?;
    }
    let now = edit::current(ctx, &subject.id).await?;
    let lastrevid = saved
        .lastrevid
        .or_else(|| now.as_ref().and_then(|c| c.lastrevid));
    Ok((lastrevid, now))
}

/// `{"entity": {…}, "success": 1}` with the full entity.
fn entity_response(
    ctx: &Ctx,
    current: Option<&Current>,
    lastrevid: Option<u64>,
    changed: bool,
) -> ApiResponse {
    let mut entity = current.map_or(Value::Null, |c| {
        entity_json::present(c, ctx.app.registry(), &ctx.tenant.base)
    });
    if let Value::Object(m) = &mut entity {
        if let Some(r) = lastrevid {
            m.insert("lastrevid".into(), json!(r));
        }
        if !changed {
            m.insert("nochange".into(), json!(true));
        }
        for k in ["pageid", "ns", "title", "modified"] {
            m.remove(k);
        }
    }
    ApiResponse::ok(json!({"entity": entity, "success": 1}))
}

/// `{"pageinfo": {"lastrevid": N}, "success": 1}` plus extra fields.
fn pageinfo_response(lastrevid: Option<u64>, extra: Map<String, Value>) -> ApiResponse {
    let mut body = Map::new();
    body.insert("pageinfo".into(), json!({"lastrevid": lastrevid}));
    body.insert("success".into(), json!(1));
    for (k, v) in extra {
        body.insert(k, v);
    }
    ApiResponse::ok(Value::Object(body))
}

/// The Wikibase JSON of one statement, as a response carries it.
fn statement_value(ctx: &Ctx, entity: &Entity, guid: &StatementId) -> Value {
    let v: Value = serde_json::from_str(&entity.to_wikibase_json(&hasher(ctx, &entity.id), None))
        .unwrap_or(Value::Null);
    v.get("claims")
        .and_then(Value::as_object)
        .and_then(|groups| {
            groups
                .values()
                .filter_map(Value::as_array)
                .flatten()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(guid.as_str()))
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// A module's future, built in a frame that is gone before the future is polled. In a debug
/// build [`run`]'s own frame would else hold a place for every module's, 300 kB of them, as
/// `run_action`'s did (`docs/testing/gotchas.md`).
fn made<'a, F>(module: impl FnOnce() -> F) -> ActionFuture<'a>
where
    F: Future<Output = Result<ApiResponse, ApiError>> + Send + 'a,
{
    Box::pin(module())
}

/// What every write of an entity asks before it is read, its CSRF token apart: the `edit`
/// right, a tenant the caller may read, and the parameters all writes share, which are the
/// answer.
pub(super) async fn allowed(ctx: &Ctx) -> Result<EditMeta, ApiError> {
    ctx.caller.require("edit")?;
    // Nobody outside a private tenant writes to it (09 §4.7).
    if crate::pages::private_to(ctx).await? {
        return Err(ApiError::says(
            "permissiondenied",
            "ts-apierror-private-wiki",
            &[],
        ));
    }
    let meta = EditMeta::from_params(ctx)?;
    // Wikibase's `watchlist`, checked before anything is written (16 §4.3).
    if let Some(w) = ctx.params.get("watchlist")
        && !matches!(w, "watch" | "unwatch" | "preferences" | "nochange")
    {
        return Err(ApiError::bad_value("watchlist", w));
    }
    if let Some(e) = ctx.params.get("watchlistexpiry") {
        super::moderation::expiry(e)?;
    }
    Ok(meta)
}

/// Dispatches a write module.
pub async fn run(ctx: &mut Ctx, action: &str) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    let meta = allowed(ctx).await?;
    match action {
        "wbeditentity" => made(|| wbeditentity(ctx, &meta)).await,
        "wbcreateclaim" => made(|| wbcreateclaim(ctx, &meta)).await,
        "wbsetclaim" => made(|| wbsetclaim(ctx, &meta)).await,
        "wbremoveclaims" => made(|| wbremoveclaims(ctx, &meta)).await,
        "wbsetlabel" => made(|| set_term(ctx, &meta, "labels")).await,
        "wbsetdescription" => made(|| set_term(ctx, &meta, "descriptions")).await,
        "wbsetaliases" => made(|| wbsetaliases(ctx, &meta)).await,
        "wbsetclaimvalue" => made(|| wbsetclaimvalue(ctx, &meta)).await,
        "wbsetqualifier" => made(|| wbsetqualifier(ctx, &meta)).await,
        "wbremovequalifiers" => made(|| wbremovequalifiers(ctx, &meta)).await,
        "wbsetreference" => made(|| wbsetreference(ctx, &meta)).await,
        "wbremovereferences" => made(|| wbremovereferences(ctx, &meta)).await,
        "wbsetsitelink" => made(|| super::sitelinks::wbsetsitelink(ctx, &meta)).await,
        "wblinktitles" => made(|| super::sitelinks::wblinktitles(ctx, &meta)).await,
        "wbmergeitems" => made(|| super::merge::wbmergeitems(ctx, &meta)).await,
        "wbcreateredirect" => made(|| super::merge::wbcreateredirect(ctx, &meta)).await,
        other => Err(ApiError::bad_value("action", other)),
    }
}

/// The ID `id` names beside `new`: a numbered ID of the type being created.
fn reserved_id(id: &str, entity_type: &EntityType) -> Result<EntityId, ApiError> {
    let parsed = parse_id(id)?;
    let letter = match entity_type {
        EntityType::Property => 'P',
        _ => 'Q',
    };
    let numbered = id
        .strip_prefix(letter)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !numbered {
        return Err(ApiError::says(
            "param-illegal",
            "ts-apierror-reserved-id-form",
            &[&letter],
        ));
    }
    Ok(parsed)
}

/// Reserves `count` IDs of `entity_type` for the caller (07 §5.4; 0024 A33, A34): what
/// `POST /entities/reserve` answers. It asks what creating an entity of the type asks,
/// since a reservation is the first half of one. Answers the IDs and when they lapse.
pub async fn reserve(
    ctx: &Ctx,
    kind: &str,
    count: usize,
) -> Result<(Vec<EntityId>, std::time::SystemTime), ApiError> {
    use triplespace_api_ingest::reservations::{self, ReservationError};
    let entity_type = match kind {
        "item" => EntityType::Item,
        "property" => EntityType::Property,
        other => return Err(ApiError::bad_value("type", other)),
    };
    let actor = ctx
        .caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(|| ApiError::permission_denied("createpage"))?;
    ctx.caller.require("createpage")?;
    if entity_type == EntityType::Property {
        ctx.caller.require("property-create")?;
    }
    enforce_new(ctx, &entity_type).await?;
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let ttl = settings
        .value("signing.reservation_ttl")
        .as_ref()
        .and_then(Value::as_str)
        .and_then(triplespace_accounts::settings::value::duration_seconds)
        .filter(|s| *s > 0.0)
        .map_or(DEFAULT_RESERVATION_TTL, std::time::Duration::from_secs_f64);
    let now = std::time::SystemTime::now();
    let ids = reservations::reserve(
        ctx.app.store(),
        &ctx.tenant.slug,
        &actor,
        kind,
        count,
        now,
        ttl,
    )
    .await
    .map_err(|e| match e {
        ReservationError::Count => ApiError::says(
            "ts-reservation-count",
            "ts-apierror-reservation-count",
            &[&e],
        ),
        ReservationError::TooMany(_) => ApiError::says(
            "ts-too-many-reservations",
            "ts-apierror-too-many-reservations",
            &[&e],
        ),
        ReservationError::Type(_) | ReservationError::Store(_) => ApiError::internal(e),
    })?;
    Ok((ids, now + ttl))
}

/// `signing.reservation_ttl` where nothing sets it: the registry's 48 hours.
const DEFAULT_RESERVATION_TTL: std::time::Duration = std::time::Duration::from_hours(48);

/// A subject that does not exist yet, of a type the caller may create: under `reserved`,
/// an ID they hold, or a newly minted one.
pub(super) async fn new_subject(
    ctx: &Ctx,
    entity_type: EntityType,
    reserved: Option<EntityId>,
) -> Result<Subject, ApiError> {
    // A new entity asks `createpage` as well as the `edit` every write asks: taking
    // `createpage` from a group stops its members creating entities too (0016 A54).
    ctx.caller.require("createpage")?;
    // Wikibase's right for a new property (0016 §2), which `Special:NewProperty`
    // also asks for.
    if entity_type == EntityType::Property {
        ctx.caller.require("property-create")?;
    }
    // A new entity is created inside its namespace, the local graph and the tenant,
    // whose ACLs may restrict it (09 §4.4). It is checked there before an ID is
    // minted, so a refused create takes none.
    enforce_new(ctx, &entity_type).await?;
    let id = if let Some(id) = reserved {
        // Refused here before anything is built; the write gives the reservation up
        // in its own unit of work, which is what decides (`edit::commit`).
        let actor = ctx.caller.identity.actor_key.as_deref().unwrap_or_default();
        let held = triplespace_api_ingest::reservations::holds(
            ctx.db(),
            &ctx.tenant.slug,
            actor,
            &id,
            std::time::SystemTime::now(),
        )
        .await
        .map_err(ApiError::internal)?;
        if !held {
            if !super::credential_requests::reserves(ctx, id.as_str()).await? {
                return Err(edit::not_reserved(&id));
            }
            // 0122 A20; 25 §4.3: another issuer has carried the request out. The
            // award stands as it is, and this issuer is told so by name.
            let there = super::entities::entity_json(ctx, &id, id.as_str()).await?;
            if there.get("missing").is_none() {
                return Err(super::credential_requests::awarded(id.as_str()));
            }
        }
        id
    } else {
        let mut cx = scatter_projection::Backend::begin(ctx.app.store()).await?;
        let id = scatter_ingest::write::mint_entity_id(
            ctx.app.store(),
            &mut cx,
            &ctx.tenant.slug,
            entity_type.name(),
        )
        .await
        .map_err(ApiError::internal)?;
        scatter_projection::Backend::commit(ctx.app.store(), cx).await?;
        id
    };
    let mut base = Entity::new(id.clone(), entity_type);
    if base.entity_type == EntityType::Property {
        base.datatype = Some(DataType::String);
    }
    Ok(Subject {
        id,
        before: None,
        base,
    })
}

/// The subject named by `id`, by `site` and `title`, or made for `new`.
pub(super) async fn subject_from_id_or_new(ctx: &Ctx) -> Result<(Subject, bool), ApiError> {
    if let Some(kind) = ctx.params.get("new") {
        let entity_type = match kind {
            "item" => EntityType::Item,
            "property" => EntityType::Property,
            other => return Err(ApiError::bad_value("new", other)),
        };
        // `id` with `new` names an ID the caller reserved (07 §5.4; 0024 A34).
        let reserved = ctx
            .params
            .get("id")
            .map(|id| reserved_id(id, &entity_type))
            .transpose()?;
        return Ok((new_subject(ctx, entity_type, reserved).await?, true));
    }
    let id = match (
        ctx.params.get("id"),
        ctx.params.get("site"),
        ctx.params.get("title"),
    ) {
        (Some(id), None, None) => parse_id(id)?,
        (None, Some(site), Some(title)) => super::sitelinks::subject_of(ctx, site, title).await?,
        _ => {
            return Err(ApiError::says(
                "param-illegal",
                "wikibase-api-illegal-id-or-site-page-selector",
                &[],
            ));
        }
    };
    Ok((existing(ctx, id).await?, false))
}

/// `wbeditentity`.
async fn wbeditentity(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let data: Value = ctx
        .params
        .json("data", ctx.params.required("data")?)
        .map_err(|e| invalid_json(&format!("The \"data\" parameter is not valid JSON: {e}")))?;
    let Value::Object(data) = data else {
        return Err(not_recognized(
            "The \"data\" parameter must be a JSON object.",
        ));
    };
    check_badges(ctx, &badges_named(&data)?).await?;
    let reading = match data.get("sitelinks") {
        Some(links) => super::sitelinks::Reading::of_data(ctx, links).await?,
        None => super::sitelinks::Reading::default(),
    };
    let (subject, is_new) = subject_from_id_or_new(ctx).await?;
    let h = hasher(ctx, &subject.id);
    let mut current: Value = if ctx.params.flag("clear") || is_new {
        let mut e = Entity::new(subject.id.clone(), subject.base.entity_type.clone());
        e.datatype.clone_from(&subject.base.datatype);
        e.to_value(Form::Wikibase(&h))
    } else {
        subject.base.to_value(Form::Wikibase(&h))
    };
    merge_edit_data(&mut current, &data, &subject.id, &reading)?;
    let after = Entity::from_value(current)
        .map_err(|e| invalid_json(&format!("The edited entity is not valid: {e}")))?
        .entity;
    let extra = same_as_new(ctx, &subject, is_new)
        .await?
        .into_iter()
        .collect();
    let (lastrevid, now) = save_with(ctx, &subject, &after, meta, extra).await?;
    let changed = subject
        .before
        .as_ref()
        .is_none_or(|b| b.lastrevid != lastrevid);
    Ok(entity_response(ctx, now.as_ref(), lastrevid, changed))
}

/// `ts-sameas={id}` on `new=item` (05 §6.6): the new item is linked, in the same change
/// set, by a tier-1 `same-as` to a foreign or source item the tenant can name, so that
/// "Create an item for this" on `MHC:Q1` mints `Q500` as the same thing. The new item is
/// the link's key, since a local member outranks every provider's and source's.
async fn same_as_new(
    ctx: &Ctx,
    subject: &Subject,
    is_new: bool,
) -> Result<Option<Operation>, ApiError> {
    let Some(raw) = ctx.params.get("ts-sameas").filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    if !is_new || subject.base.entity_type != EntityType::Item {
        return Err(ApiError::says(
            "param-illegal",
            "ts-apierror-sameas-needs-new",
            &[],
        ));
    }
    let registry = ctx.registry().await?;
    let other = registry
        .parse_foreign_id(raw.trim())
        .ok()
        .filter(|f| f.entity_type().entity_type == "item")
        .and_then(|f| EntityId::parse(&f.to_string()).ok())
        // A link to an ID that no index can hold would link nothing (03 §4.3).
        .filter(|id| indexable(&[id.as_str()]))
        .ok_or_else(|| {
            ApiError::says("ts-sameas-invalid", "ts-apierror-sameas-invalid", &[&raw])
        })?;
    let mut op = Operation::SameAs {
        id: None,
        ids: vec![subject.id.clone(), other],
    };
    op.complete(&scatter_wikibase_changeset::ProviderOrder::default());
    Ok(Some(op))
}

/// Refuses a sitelink whose `badges` name an item that is not a `stored` badge of the
/// tenant's badge registry, as Wikibase refuses an item not in `badgeItems` (06 §4.1;
/// implements 0114 §5 (A1)).
pub(super) async fn check_badges(ctx: &Ctx, named: &[EntityId]) -> Result<(), ApiError> {
    if named.is_empty() {
        return Ok(());
    }
    let registry = triplespace_projections::badges::registry(&ctx.client, &ctx.tenant.slug)
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::says("ts-badges-local", "ts-apierror-badges-local", &[&e]))?;
    let allowed = registry.stored();
    match named.iter().find(|b| !allowed.contains(b)) {
        Some(badge) => Err(not_badge(badge.as_str())),
        None => Ok(()),
    }
}

fn not_badge(badge: &str) -> ApiError {
    ApiError::says("not-badge", "wikibase-api-not-badge", &[&badge])
}

/// The badges the `sitelinks` of `wbeditentity`'s `data` name, removed links aside.
fn badges_named(data: &Map<String, Value>) -> Result<Vec<EntityId>, ApiError> {
    data.get("sitelinks")
        .map(term_items)
        .unwrap_or_default()
        .iter()
        .filter(|l| !is_remove(l))
        .filter_map(|l| l.get("badges").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .map(|b| EntityId::parse(b).map_err(|_| not_badge(b)))
        .collect()
}

fn is_remove(v: &Value) -> bool {
    v.get("remove").is_some()
}

/// Merges `wbeditentity`'s `data` into the current Wikibase JSON (compat §4.1).
#[allow(clippy::too_many_lines)]
fn merge_edit_data(
    current: &mut Value,
    data: &Map<String, Value>,
    id: &EntityId,
    reading: &super::sitelinks::Reading,
) -> Result<(), ApiError> {
    let Value::Object(cur) = current else {
        return Err(ApiError::internal("entity JSON is not an object"));
    };
    for (key, value) in data {
        match key.as_str() {
            "labels" | "descriptions" => {
                let terms = cur.entry(key.clone()).or_insert_with(|| json!({}));
                let Value::Object(terms) = terms else {
                    continue;
                };
                for item in term_items(value) {
                    let Some(lang) = item.get("language").and_then(Value::as_str) else {
                        return Err(not_recognized(&format!("A {key} entry has no language.")));
                    };
                    if is_remove(&item) || item.get("value").and_then(Value::as_str) == Some("") {
                        terms.remove(lang);
                    } else {
                        terms.insert(lang.to_string(), item.clone());
                    }
                }
            }
            "aliases" => {
                let groups = cur.entry("aliases").or_insert_with(|| json!({}));
                let Value::Object(groups) = groups else {
                    continue;
                };
                // Grouped by language: a list without add/remove flags replaces the
                // language's aliases; flagged entries add or remove one.
                let mut by_lang: std::collections::BTreeMap<String, Vec<Value>> =
                    std::collections::BTreeMap::new();
                for item in term_items(value) {
                    let Some(lang) = item.get("language").and_then(Value::as_str) else {
                        continue;
                    };
                    by_lang.entry(lang.to_string()).or_default().push(item);
                }
                for (lang, items) in by_lang {
                    let flagged = items.iter().any(|i| i.get("add").is_some() || is_remove(i));
                    if !flagged {
                        let list: Vec<Value> = items
                            .into_iter()
                            .filter(|i| {
                                i.get("value")
                                    .and_then(Value::as_str)
                                    .is_some_and(|v| !v.is_empty())
                            })
                            .collect();
                        if list.is_empty() {
                            groups.remove(&lang);
                        } else {
                            groups.insert(lang, Value::Array(list));
                        }
                        continue;
                    }
                    let mut list: Vec<Value> = groups
                        .get(&lang)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for i in items {
                        let v = i
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if is_remove(&i) {
                            list.retain(|x| x.get("value").and_then(Value::as_str) != Some(&v));
                        } else if !list
                            .iter()
                            .any(|x| x.get("value").and_then(Value::as_str) == Some(&v))
                        {
                            list.push(json!({"language": lang, "value": v}));
                        }
                    }
                    if list.is_empty() {
                        groups.remove(&lang);
                    } else {
                        groups.insert(lang, Value::Array(list));
                    }
                }
            }
            "claims" => {
                let claims = cur.entry("claims").or_insert_with(|| json!({}));
                let Value::Object(claims) = claims else {
                    continue;
                };
                let items: Vec<Value> = match value {
                    Value::Array(a) => a.clone(),
                    Value::Object(o) => o
                        .values()
                        .filter_map(Value::as_array)
                        .flatten()
                        .cloned()
                        .collect(),
                    _ => {
                        return Err(not_recognized("\"claims\" must be an array or an object."));
                    }
                };
                for claim in items {
                    let guid = claim.get("id").and_then(Value::as_str).map(str::to_string);
                    // Where the statement stood, so a changed one keeps its place in its
                    // group, as Wikibase keeps it.
                    let mut place: Option<(String, usize)> = None;
                    if let Some(g) = &guid {
                        for (p, group) in claims.iter_mut() {
                            if let Value::Array(a) = group
                                && let Some(i) = a
                                    .iter()
                                    .position(|s| s.get("id").and_then(Value::as_str) == Some(g))
                            {
                                a.remove(i);
                                place = Some((p.clone(), i));
                            }
                        }
                    }
                    if is_remove(&claim) {
                        continue;
                    }
                    let Some(property) =
                        claim.pointer("/mainsnak/property").and_then(Value::as_str)
                    else {
                        return Err(invalid_claim("A claim has no main snak property."));
                    };
                    let mut claim = claim.clone();
                    if guid.is_none()
                        && let Value::Object(m) = &mut claim
                    {
                        m.remove("id");
                    }
                    if let Value::Object(m) = &mut claim {
                        m.entry("type").or_insert(json!("statement"));
                        m.entry("rank").or_insert(json!("normal"));
                    }
                    let group = claims
                        .entry(property.to_string())
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .ok_or_else(|| ApiError::internal("claims group is not an array"))?;
                    match place {
                        Some((p, i)) if p == property && i <= group.len() => {
                            group.insert(i, claim);
                        }
                        _ => group.push(claim),
                    }
                }
                claims.retain(|_, g| g.as_array().is_some_and(|a| !a.is_empty()));
            }
            "sitelinks" => {
                let links = cur.entry("sitelinks").or_insert_with(|| json!({}));
                if let Value::Object(links) = links {
                    super::sitelinks::merge(links, value, reading)?;
                }
            }
            "datatype" => {
                cur.insert("datatype".into(), value.clone());
            }
            "id" => {
                if value.as_str() != Some(id.as_str()) {
                    return Err(ApiError::says(
                        "param-invalid",
                        "wikibase-api-param-invalid",
                        &[],
                    ));
                }
            }
            "type" | "pageid" | "ns" | "title" | "lastrevid" | "modified" => {}
            other => {
                return Err(not_recognized(&format!(
                    "Unknown key in \"data\": {other}."
                )));
            }
        }
    }
    Ok(())
}

/// Term-like entries as a flat list: an object keyed by language or site, or an array.
fn term_items(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(a) => a.clone(),
        Value::Object(o) => o
            .iter()
            .flat_map(|(_, v)| match v {
                Value::Array(a) => a.clone(),
                other => vec![other.clone()],
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A snak from `snaktype`, `property` and `value` (compat §4.1): `value` is the JSON of
/// the datavalue's `value`; its type follows the property's data type.
async fn snak_from_params(
    ctx: &Ctx,
    snaktype: &str,
    property: &str,
    value: Option<&str>,
) -> Result<Snak, ApiError> {
    let property = super::claims::now_of(ctx, &parse_id(property)?).await?;
    let datatype = property_datatype(ctx, &property).await?;
    let kind = match snaktype {
        "value" => {
            let text = value.ok_or_else(|| ApiError::missing_param("value"))?;
            let v: Value = ctx
                .params
                .json("value", text)
                .map_err(|e| invalid_snak(&format!("\"value\" is not valid JSON: {e}")))?;
            let vt = datatype
                .as_ref()
                .and_then(DataType::value_type)
                .map_or("string", |t| t.name());
            let dv: DataValue = serde_json::from_value(json!({"value": v, "type": vt}))
                .map_err(|e| invalid_snak(&format!("The value does not fit {vt}: {e}")))?;
            SnakKind::Value(dv)
        }
        "somevalue" => SnakKind::SomeValue,
        "novalue" => SnakKind::NoValue,
        other => return Err(ApiError::bad_value("snaktype", other)),
    };
    Ok(Snak {
        property,
        kind,
        datatype,
        hash: None,
    })
}

/// A property's data type, from its current state.
async fn property_datatype(ctx: &Ctx, property: &EntityId) -> Result<Option<DataType>, ApiError> {
    Ok(edit::current(ctx, property)
        .await?
        .and_then(|c| c.resolved.entity.datatype))
}

/// Puts what an edit says with a property a redirect retired under the one it stands for,
/// as what is stored is served (04 §4.10): a client that still names the old one, or sends
/// back a statement it read before the redirect, writes what it meant.
async fn to_standing_properties(ctx: &Ctx, entity: &mut Entity) -> Result<(), ApiError> {
    let named: Vec<String> = triplespace_projections::identity::predicates(entity)
        .into_iter()
        .collect();
    let retired = ctx
        .reader()
        .retired_properties(&ctx.tenant.slug, &named)
        .await
        .map_err(ApiError::internal)?;
    triplespace_projections::identity::rename_predicates(entity, &retired);
    Ok(())
}

/// Gives each snak that names no data type its property's (18 §2.5; 0084 A3), as
/// Wikibase derives it: the clients leave `datatype` out of what they send, and
/// what reads a stored snak by its type (`view.identifier`, inference, the RDF) would
/// otherwise pass it over. A snak whose property has no state keeps none; one that names
/// a type keeps it, for the type check to judge. The Wikibase hashes the diff compares
/// leave the data type out, so a statement echoed back without one is not changed by this.
async fn property_datatypes(ctx: &Ctx, entity: &mut Entity) -> Result<(), ApiError> {
    let wanted: std::collections::BTreeSet<EntityId> = entity
        .all_statements()
        .flat_map(Statement::snaks)
        .filter(|s| s.datatype.is_none())
        .map(|s| s.property.clone())
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let mut types = std::collections::BTreeMap::new();
    for property in wanted {
        if let Some(t) = property_datatype(ctx, &property).await? {
            types.insert(property, t);
        }
    }
    for statement in entity.statements.values_mut().flatten() {
        for snak in statement.snaks_mut() {
            if snak.datatype.is_none() {
                snak.datatype = types.get(&snak.property).cloned();
            }
        }
    }
    Ok(())
}

/// `wbcreateclaim`.
async fn wbcreateclaim(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let id = parse_id(ctx.params.required("entity")?)?;
    let subject = existing(ctx, id).await?;
    let snak = snak_from_params(
        ctx,
        ctx.params.required("snaktype")?,
        ctx.params.required("property")?,
        ctx.params.get("value"),
    )
    .await?;
    let mut after = subject.base.clone();
    let property = snak.property.clone();
    let mut statement = Statement::new(snak);
    // A GUID now, so the response can name the statement (the write path would give the
    // same deterministic one).
    statement.id = Some(scatter_wikibase_changeset::deterministic_statement_id(
        &subject.id,
        &statement,
        &hasher(ctx, &subject.id),
    ));
    let guid = statement.id.clone().expect("set above");
    // The statement the entity already has that says the same (0002 §8.5: the same main
    // snak and qualifiers), if any: the new one merges onto it.
    let key = |s: &Statement| {
        scatter_wikibase_fusion::key::statement_key(
            s,
            scatter_wikibase_fusion::key::Bound::embedded(),
        )
    };
    let wanted = key(&statement);
    let existing = subject
        .base
        .statements
        .get(&property)
        .into_iter()
        .flatten()
        .find(|s| key(s) == wanted)
        .and_then(|s| s.id.clone());
    let revid_before = subject.before.as_ref().and_then(|c| c.lastrevid);
    after
        .statements
        .entry(property)
        .or_default()
        .push(statement);
    let (lastrevid, now) = save(ctx, &subject, &after, meta).await?;
    // Where it merged and nothing was written, the claim is the one that was there,
    // under its own GUID, and the response warns that it was, naming it in place of
    // the write path's general reason. (A statement only a mirror
    // asserted is written to the local graph, and is the new claim.)
    let repeated = existing.filter(|_| lastrevid == revid_before);
    let shown = repeated.as_ref().unwrap_or(&guid);
    let mut extra = Map::new();
    extra.insert(
        "claim".into(),
        now.as_ref().map_or(Value::Null, |c| {
            statement_value(ctx, &c.resolved.entity, shown)
        }),
    );
    if let Some(existing) = repeated {
        ctx.unchanged(format!(
            "The entity already has this statement, as {existing}."
        ));
    }
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbsetclaim`.
async fn wbsetclaim(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let claim: Value = ctx
        .params
        .json("claim", ctx.params.required("claim")?)
        .map_err(|e| invalid_claim(&format!("\"claim\" is not valid JSON: {e}")))?;
    let guid_text = claim
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_claim("\"claim\" needs an \"id\"."))?
        .to_string();
    let (guid, id) = guid_entity(&guid_text)?;
    let subject = existing(ctx, id).await?;
    let mut statement: Statement = serde_json::from_value(claim)
        .map_err(|e| invalid_claim(&format!("\"claim\" is not a statement: {e}")))?;
    statement.id = Some(guid.clone());
    let mut after = subject.base.clone();
    let property = statement.mainsnak.property.clone();
    let index = ctx
        .params
        .get("index")
        .and_then(|i| i.parse::<usize>().ok());
    let mut replaced = false;
    for group in after.statements.values_mut() {
        if let Some(pos) = group.iter().position(|s| s.id.as_ref() == Some(&guid)) {
            group[pos] = statement.clone();
            replaced = true;
        }
    }
    if !replaced {
        let group = after.statements.entry(property).or_default();
        match index {
            Some(i) if i < group.len() => group.insert(i, statement),
            _ => group.push(statement),
        }
    }
    let (lastrevid, now) = save(ctx, &subject, &after, meta).await?;
    let mut extra = Map::new();
    extra.insert(
        "claim".into(),
        now.as_ref().map_or(Value::Null, |c| {
            statement_value(ctx, &c.resolved.entity, &guid)
        }),
    );
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbremoveclaims`.
async fn wbremoveclaims(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let guids = ctx.params.list("claim");
    if guids.is_empty() {
        return Err(ApiError::missing_param("claim"));
    }
    let parsed: Vec<(StatementId, EntityId)> = guids
        .iter()
        .map(|g| guid_entity(g))
        .collect::<Result<_, _>>()?;
    let id = parsed[0].1.clone();
    if parsed.iter().any(|(_, e)| *e != id) {
        return Err(ApiError::says(
            "invalid-guid",
            "ts-apierror-claims-of-several-entities",
            &[],
        ));
    }
    let subject = existing(ctx, id).await?;
    let mut after = subject.base.clone();
    for (guid, _) in &parsed {
        if statement_mut(&mut after, guid).is_none() {
            return Err(no_such_claim(guid.as_str()));
        }
        for group in after.statements.values_mut() {
            group.retain(|s| s.id.as_ref() != Some(guid));
        }
    }
    after.statements.retain(|_, g| !g.is_empty());
    let (lastrevid, _) = save(ctx, &subject, &after, meta).await?;
    let mut extra = Map::new();
    extra.insert("claims".into(), json!(guids));
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbsetlabel` / `wbsetdescription`.
async fn set_term(ctx: &Ctx, meta: &EditMeta, which: &str) -> Result<ApiResponse, ApiError> {
    let language = ctx.params.required("language")?.to_string();
    let value = ctx.params.get("value").unwrap_or_default().to_string();
    let (subject, _) = subject_from_id_or_new(ctx).await?;
    if which == "labels" && subject.id.form() == IdForm::Keyed {
        return Err(ApiError::says(
            "derived-label",
            "ts-apierror-derived-label",
            &[],
        ));
    }
    let mut after = subject.base.clone();
    let terms = if which == "labels" {
        &mut after.labels
    } else {
        &mut after.descriptions
    };
    if value.is_empty() {
        terms.remove(&language);
    } else {
        terms.insert(language.clone(), value.clone());
    }
    let (lastrevid, _) = save(ctx, &subject, &after, meta).await?;
    let mut entity = json!({"id": subject.id.as_str(), "type": after.entity_type.name()});
    if let Some(r) = lastrevid {
        entity["lastrevid"] = json!(r);
    }
    entity[which] = if value.is_empty() {
        json!({language.clone(): {"language": language, "removed": ""}})
    } else {
        json!({language.clone(): {"language": language, "value": value}})
    };
    Ok(ApiResponse::ok(json!({"entity": entity, "success": 1})))
}

/// `wbsetaliases`.
async fn wbsetaliases(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let language = ctx.params.required("language")?.to_string();
    let (subject, _) = subject_from_id_or_new(ctx).await?;
    let mut after = subject.base.clone();
    let list = after.aliases.entry(language.clone()).or_default();
    if let Some(set) = ctx.params.get("set") {
        *list = set
            .split('|')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    for a in ctx.params.list("add") {
        if !list.contains(&a) {
            list.push(a);
        }
    }
    for r in ctx.params.list("remove") {
        list.retain(|x| *x != r);
    }
    if list.is_empty() {
        after.aliases.remove(&language);
    }
    let aliases_now: Vec<String> = after.aliases.get(&language).cloned().unwrap_or_default();
    let (lastrevid, _) = save(ctx, &subject, &after, meta).await?;
    let mut entity = json!({"id": subject.id.as_str(), "type": after.entity_type.name()});
    if let Some(r) = lastrevid {
        entity["lastrevid"] = json!(r);
    }
    entity["aliases"] = json!({language.clone(): aliases_now.iter().map(|a| json!({"language": language, "value": a})).collect::<Vec<_>>()});
    Ok(ApiResponse::ok(json!({"entity": entity, "success": 1})))
}

/// `wbsetqualifier`.
async fn wbsetqualifier(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (guid, id) = guid_entity(ctx.params.required("claim")?)?;
    let subject = existing(ctx, id).await?;
    let h = hasher(ctx, &subject.id);
    let mut after = subject.base.clone();
    let s = statement_mut(&mut after, &guid).ok_or_else(|| no_such_claim(guid.as_str()))?;
    // With `snakhash` the qualifier is changed where it stands, and `property` and
    // `snaktype` are what it had unless given; without, a new one is added.
    let old = match ctx.params.get("snakhash") {
        Some(hash) => Some(
            s.qualifiers
                .values()
                .flatten()
                .find(|q| h.snak(q) == hash)
                .cloned()
                .ok_or_else(|| no_such("qualifier", hash))?,
        ),
        None => None,
    };
    let property = match (ctx.params.get("property"), &old) {
        (Some(p), _) => p.to_string(),
        (None, Some(q)) => q.property.to_string(),
        (None, None) => return Err(ApiError::missing_param("property")),
    };
    let snaktype = ctx
        .params
        .get("snaktype")
        .or(old.as_ref().map(|q| q.kind.snaktype()))
        .unwrap_or("value");
    let snak = snak_from_params(ctx, snaktype, &property, ctx.params.get("value")).await?;
    let s = statement_mut(&mut after, &guid).ok_or_else(|| no_such_claim(guid.as_str()))?;
    let place = old.as_ref().and_then(|q| {
        let group = s.qualifiers.get_mut(&q.property)?;
        let at = group.iter().position(|x| h.snak(x) == h.snak(q))?;
        Some((q.property.clone(), at))
    });
    match place {
        Some((was, at)) if was == snak.property => {
            if let Some(group) = s.qualifiers.get_mut(&was) {
                group[at] = snak;
            }
        }
        Some((was, at)) => {
            if let Some(group) = s.qualifiers.get_mut(&was) {
                group.remove(at);
            }
            s.qualifiers.retain(|_, g| !g.is_empty());
            s.qualifiers
                .entry(snak.property.clone())
                .or_default()
                .push(snak);
        }
        None => s
            .qualifiers
            .entry(snak.property.clone())
            .or_default()
            .push(snak),
    }
    let (lastrevid, now) = save(ctx, &subject, &after, meta).await?;
    let mut extra = Map::new();
    extra.insert(
        "claim".into(),
        now.as_ref().map_or(Value::Null, |c| {
            statement_value(ctx, &c.resolved.entity, &guid)
        }),
    );
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbsetclaimvalue`: the main snak of a statement, named by `claim`, takes `snaktype` and
/// `value`; its property, rank, qualifiers and references are kept (mediawiki-compat.md,
/// `wbsetclaimvalue`).
async fn wbsetclaimvalue(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (guid, id) = guid_entity(ctx.params.required("claim")?)?;
    let subject = existing(ctx, id).await?;
    let mut after = subject.base.clone();
    let property = statement_mut(&mut after, &guid)
        .ok_or_else(|| no_such_claim(guid.as_str()))?
        .mainsnak
        .property
        .to_string();
    let snak = snak_from_params(
        ctx,
        ctx.params.required("snaktype")?,
        &property,
        ctx.params.get("value"),
    )
    .await?;
    statement_mut(&mut after, &guid)
        .ok_or_else(|| no_such_claim(guid.as_str()))?
        .mainsnak = snak;
    let (lastrevid, now) = save(ctx, &subject, &after, meta).await?;
    let mut extra = Map::new();
    extra.insert(
        "claim".into(),
        now.as_ref().map_or(Value::Null, |c| {
            statement_value(ctx, &c.resolved.entity, &guid)
        }),
    );
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbremovequalifiers`.
async fn wbremovequalifiers(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (guid, id) = guid_entity(ctx.params.required("claim")?)?;
    let hashes = ctx.params.list("qualifiers");
    if hashes.is_empty() {
        return Err(ApiError::missing_param("qualifiers"));
    }
    let subject = existing(ctx, id).await?;
    let h = hasher(ctx, &subject.id);
    let mut after = subject.base.clone();
    let s = statement_mut(&mut after, &guid).ok_or_else(|| no_such_claim(guid.as_str()))?;
    for hash in &hashes {
        if !s.qualifiers.values().flatten().any(|q| &h.snak(q) == hash) {
            return Err(no_such("qualifier", hash));
        }
    }
    for group in s.qualifiers.values_mut() {
        group.retain(|q| !hashes.contains(&h.snak(q)));
    }
    s.qualifiers.retain(|_, g| !g.is_empty());
    let (lastrevid, _) = save(ctx, &subject, &after, meta).await?;
    Ok(pageinfo_response(lastrevid, Map::new()))
}

/// `wbsetreference`.
async fn wbsetreference(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (guid, id) = guid_entity(ctx.params.required("statement")?)?;
    let snaks: Value = ctx
        .params
        .json("snaks", ctx.params.required("snaks")?)
        .map_err(|e| invalid_snak(&format!("\"snaks\" is not valid JSON: {e}")))?;
    let mut groups = SnakGroups::new();
    let order: Vec<String> = ctx
        .params
        .get("snaks-order")
        .and_then(|o| ctx.params.json::<Vec<String>>("snaks-order", o).ok())
        .unwrap_or_default();
    let snak_map: Map<String, Value> = match snaks {
        Value::Object(o) => o,
        Value::Array(a) => {
            let mut m = Map::new();
            for s in a {
                let p = s
                    .get("property")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(v) = m.entry(p).or_insert_with(|| json!([])).as_array_mut() {
                    v.push(s.clone());
                }
            }
            m
        }
        _ => {
            return Err(invalid_snak("\"snaks\" must be an object or an array."));
        }
    };
    let keys: Vec<String> = if order.is_empty() {
        snak_map.keys().cloned().collect()
    } else {
        order
    };
    for p in keys {
        let Some(list) = snak_map.get(&p) else {
            continue;
        };
        let parsed: Vec<Snak> = serde_json::from_value(list.clone())
            .map_err(|e| invalid_snak(&format!("snaks of {p}: {e}")))?;
        groups.entry(parse_id(&p)?).or_default().extend(parsed);
    }
    let reference = Reference {
        snaks: groups,
        hash: None,
    };
    let subject = existing(ctx, id).await?;
    let h = hasher(ctx, &subject.id);
    let mut after = subject.base.clone();
    let s = statement_mut(&mut after, &guid).ok_or_else(|| no_such_claim(guid.as_str()))?;
    let new_hash = h.reference(&reference);
    if let Some(old) = ctx.params.get("reference") {
        match s.references.iter().position(|r| h.reference(r) == old) {
            Some(pos) => s.references[pos] = reference,
            None => {
                return Err(no_such("reference", old));
            }
        }
    } else if !s.references.iter().any(|r| h.reference(r) == new_hash) {
        let index = ctx
            .params
            .get("index")
            .and_then(|i| i.parse::<usize>().ok());
        match index {
            Some(i) if i < s.references.len() => s.references.insert(i, reference),
            _ => s.references.push(reference),
        }
    }
    let (lastrevid, now) = save(ctx, &subject, &after, meta).await?;
    let mut extra = Map::new();
    let statement = now.as_ref().map_or(Value::Null, |c| {
        statement_value(ctx, &c.resolved.entity, &guid)
    });
    let reference = statement
        .get("references")
        .and_then(Value::as_array)
        .and_then(|refs| {
            refs.iter()
                .find(|r| r.get("hash").and_then(Value::as_str) == Some(&new_hash))
        })
        .cloned()
        .unwrap_or(Value::Null);
    extra.insert("reference".into(), reference);
    Ok(pageinfo_response(lastrevid, extra))
}

/// `wbremovereferences`.
async fn wbremovereferences(ctx: &Ctx, meta: &EditMeta) -> Result<ApiResponse, ApiError> {
    let (guid, id) = guid_entity(ctx.params.required("statement")?)?;
    let hashes = ctx.params.list("references");
    if hashes.is_empty() {
        return Err(ApiError::missing_param("references"));
    }
    let subject = existing(ctx, id).await?;
    let h = hasher(ctx, &subject.id);
    let mut after = subject.base.clone();
    let s = statement_mut(&mut after, &guid).ok_or_else(|| no_such_claim(guid.as_str()))?;
    for hash in &hashes {
        if !s.references.iter().any(|r| &h.reference(r) == hash) {
            return Err(no_such("reference", hash));
        }
    }
    s.references.retain(|r| !hashes.contains(&h.reference(r)));
    let (lastrevid, _) = save(ctx, &subject, &after, meta).await?;
    Ok(pageinfo_response(lastrevid, Map::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(id: &str, p: &str, v: &str) -> Value {
        json!({"id": id, "type": "statement", "rank": "normal",
            "mainsnak": {"snaktype": "value", "property": p, "datatype": "string",
                "datavalue": {"type": "string", "value": v}}})
    }

    fn ids(v: &Value, p: &str) -> Vec<String> {
        v["claims"][p]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                format!(
                    "{}={}",
                    s["id"].as_str().unwrap_or("new"),
                    s["mainsnak"]["datavalue"]["value"].as_str().unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn a_changed_statement_keeps_its_place() {
        let id = EntityId::parse("Q6").unwrap();
        let mut cur = json!({"claims": {"P1": [st("Q6$a", "P1", "a"), st("Q6$b", "P1", "b"), st("Q6$c", "P1", "c")]}});
        let data = json!({"claims": [st("Q6$a", "P1", "A")]});
        merge_edit_data(
            &mut cur,
            data.as_object().unwrap(),
            &id,
            &super::super::sitelinks::Reading::default(),
        )
        .unwrap();
        assert_eq!(ids(&cur, "P1"), vec!["Q6$a=A", "Q6$b=b", "Q6$c=c"]);
        // Removed, changed and added in one edit.
        let data = json!({"claims": [{"id": "Q6$b", "remove": ""}, st("Q6$c", "P1", "C"),
            {"mainsnak": {"snaktype": "value", "property": "P1", "datatype": "string",
                "datavalue": {"type": "string", "value": "d"}}}]});
        merge_edit_data(
            &mut cur,
            data.as_object().unwrap(),
            &id,
            &super::super::sitelinks::Reading::default(),
        )
        .unwrap();
        assert_eq!(ids(&cur, "P1"), vec!["Q6$a=A", "Q6$c=C", "new=d"]);
        // A statement moved to another property goes to the end of that group.
        let data = json!({"claims": [st("Q6$a", "P2", "moved")]});
        merge_edit_data(
            &mut cur,
            data.as_object().unwrap(),
            &id,
            &super::super::sitelinks::Reading::default(),
        )
        .unwrap();
        assert_eq!(ids(&cur, "P2"), vec!["Q6$a=moved"]);
        assert_eq!(ids(&cur, "P1"), vec!["Q6$c=C", "new=d"]);
    }
}
