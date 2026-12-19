//! What a credential registry serves from its uploads (0122 §10; 25 §5.2): an award's
//! signed Open Badges credential, with the award's current status, and a status list.
//!
//! Both are the bytes an issuer signed and uploaded (25 §4.3, §5.1), read back unchanged:
//! the award's `credential` statement names the credential's file, and status list `n`
//! is `File:Credential status {n}.json`. The caller must be able to read the award and
//! the file; anything else, and every request on a tenant that is no registry, is
//! `ts-no-credential`.
//!
//! A stored document is checked before it is served (25 §6; 0122 A12, A19): it is the kind
//! of credential the route serves, its `id` is the route's own IRI, and one of its proofs
//! verifies (`triplespace-credentials`) with a signing key of this tenant that was in
//! force when the proof says it was made and whose account is in `credential-issuer`. A
//! status list is not served either where an older version of its file that passes the
//! same check says it was signed later (`validFrom`): uploading a list signed before a
//! revocation would otherwise undo it. A document that fails is not served, since its
//! bytes are not what a registry vouches for.
//!
//! The achievement, issuer and key documents are built here from the registry's items,
//! settings and signing keys, and are not signed (25 §5.2; 0122 A20).

use axum::body::Bytes;
use scatter_blob::{Key, Scope, Sha256};
use serde_json::Value;
use triplespace_credentials::{Contexts, Registry};
use triplespace_projections::queries;
use triplespace_projections::queries::files::Version;

use crate::api::Ctx;
use crate::response::ApiError;

/// An award's standing, as `Credential-Status` gives it (25 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Neither revoked nor past its expiry.
    Valid,
    /// Past the time its `expires` statement gives.
    Expired,
    /// It has a `revoked` statement.
    Revoked,
}

impl Status {
    /// The header's value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

/// A stored document, as signed.
#[derive(Debug, Clone)]
pub struct Stored {
    /// The bytes.
    pub bytes: Bytes,
    /// Their SHA-256, in hexadecimal.
    pub sha256: String,
}

pub(super) fn missing() -> ApiError {
    ApiError::new("ts-no-credential", "There is no such credential.")
}

/// The tenant's settings the routes read: whether it is a registry, and its role map.
pub(super) async fn settings(
    ctx: &Ctx,
) -> Result<triplespace_accounts::settings::Snapshot, ApiError> {
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let on = settings
        .value("credentials.registry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if on { Ok(settings) } else { Err(missing()) }
}

/// The property a role names, where the tenant has set one.
pub(super) fn role(
    settings: &triplespace_accounts::settings::Snapshot,
    role: &str,
) -> Option<String> {
    settings
        .value(&format!("credentials.property.{role}"))
        .as_ref()
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
}

/// The statements of `property` that stand: every rank but deprecated.
pub(super) fn standing<'a>(entity: &'a Value, property: &str) -> impl Iterator<Item = &'a Value> {
    entity["claims"][property]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["rank"].as_str() != Some("deprecated"))
}

/// A Wikibase time value in µs since the epoch; `None` for one that names no instant,
/// such as a year alone or a year before the epoch.
fn instant(statement: &Value) -> Option<u64> {
    let time = statement["mainsnak"]["datavalue"]["value"]["time"].as_str()?;
    triplespace_projections::feed::parse_timestamp(time.strip_prefix('+')?)
}

/// An award's status from its entity (25 §5.1, §5.2): revoked where a `revoked` statement
/// stands, whatever it holds; else expired where an `expires` statement's time has
/// passed. An expiry that names no instant does not expire the award here: the
/// credential's own `validUntil` is what a verifier checks.
#[must_use]
pub fn status_of(entity: &Value, revoked: Option<&str>, expires: Option<&str>, now: u64) -> Status {
    if revoked.is_some_and(|p| standing(entity, p).next().is_some()) {
        return Status::Revoked;
    }
    let lapsed =
        expires.is_some_and(|p| standing(entity, p).any(|s| instant(s).is_some_and(|t| t <= now)));
    if lapsed {
        Status::Expired
    } else {
        Status::Valid
    }
}

/// The group a registry's issuers are in (25 §4.2).
pub(super) const ISSUERS: &str = "credential-issuer";

/// The award's credential, as its route serves it.
const AWARD: &str = "OpenBadgeCredential";
/// A status list, likewise.
const STATUS_LIST: &str = "BitstringStatusListCredential";

/// The REST bases the credential routes are served under (`triplespace_api_rest::BASES`;
/// 18 §1), which a document's IRIs name after the tenant's base, as a proof's key does.
const REST_BASES: [&str; 2] = ["/w/rest.php/triplespace/v0", "/rest.php/triplespace/v0"];

/// The IRIs a route answers to (25 §5.1): `route` of the tenant's registry, under each
/// REST base.
fn route_iris(ctx: &Ctx, route: impl Fn(&Registry<'_>) -> String) -> Vec<String> {
    let tenant = ctx.tenant.public_base.trim_end_matches('/');
    REST_BASES
        .iter()
        .map(|rest| {
            let base = format!("{tenant}{rest}");
            route(&Registry {
                base: &base,
                name: "",
            })
        })
        .collect()
}

/// Whether `doc` is a credential of `kind` whose `id` is one of `ids`, the IRIs of the
/// route that serves it (25 §6; 0122 A19). `Err` says why not.
fn is_document(doc: &Value, kind: &str, ids: &[String]) -> Result<(), String> {
    let is_kind = match doc.get("type") {
        Some(Value::String(one)) => one == kind,
        Some(Value::Array(list)) => list.iter().any(|t| t.as_str() == Some(kind)),
        _ => false,
    };
    if !is_kind {
        return Err(format!("it is not a {kind}"));
    }
    let id = doc.get("id").and_then(Value::as_str);
    if !ids.iter().any(|route| Some(route.as_str()) == id) {
        return Err(format!("its id is not {}", ids.join(" or ")));
    }
    Ok(())
}

/// Checks a stored document (25 §6): a credential of `kind` whose `id` is one of the
/// route's IRIs, `ids`, with a proof an issuer of this tenant made with a key in force at
/// the time the proof gives. `Err` says why not.
async fn check(
    ctx: &Ctx,
    bytes: &[u8],
    kind: &str,
    ids: &[String],
) -> Result<Result<(), String>, ApiError> {
    let Ok(Value::Object(doc)) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(Err("it is not a JSON object".into()));
    };
    if let Err(why) = is_document(&Value::Object(doc.clone()), kind, ids) {
        return Ok(Err(why));
    }
    let proofs = match doc.get("proof") {
        Some(Value::Array(list)) => list.clone(),
        Some(one) => vec![one.clone()],
        None => Vec::new(),
    };
    // One valid proof is enough (25 §5.1): each is tried alone, so that the key that
    // verifies is the one whose standing was checked.
    let mut why = "it has no proof".to_owned();
    for proof in proofs {
        let key = match issuer_key(ctx, &proof).await? {
            Ok(key) => key,
            Err(e) => {
                why = e;
                continue;
            }
        };
        let mut one = doc.clone();
        one.insert("proof".into(), proof);
        match triplespace_credentials::verify(&Value::Object(one), &Contexts::pinned(), |_| {
            Some(key)
        }) {
            Ok(_) => return Ok(Ok(())),
            Err(e) => why = e.to_string(),
        }
    }
    Ok(Err(why))
}

/// The key a proof names, where it is `{tenant base}…/credential/key/{key id}` (25 §5.2),
/// a signing key of this tenant in force at the proof's `created`, and its account is an
/// issuer now. `Err` says why not.
async fn issuer_key(
    ctx: &Ctx,
    proof: &Value,
) -> Result<Result<ed25519_dalek::VerifyingKey, String>, ApiError> {
    let text = |name: &str| proof.get(name).and_then(Value::as_str);
    let key_id = text("verificationMethod")
        .and_then(|m| m.strip_prefix(ctx.tenant.public_base.trim_end_matches('/')))
        .and_then(|rest| rest.rsplit_once("/credential/key/"))
        .map(|(_, id)| id)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()));
    let Some(key_id) = key_id else {
        return Ok(Err("its proof names no key of this registry".into()));
    };
    let tenant = &ctx.tenant.slug;
    let Some((actor, key)) = queries::actors::signing_key(ctx.db(), tenant, key_id).await? else {
        return Ok(Err(format!("no signing key {key_id} is registered")));
    };
    let Some(made) = text("created").and_then(triplespace_projections::feed::parse_timestamp)
    else {
        return Ok(Err("its proof's created is not a time".into()));
    };
    let in_force = made >= key.valid_from
        && key.valid_until.is_none_or(|t| made < t)
        && key.revoked_at.is_none_or(|t| made < t);
    if !in_force {
        return Ok(Err(format!(
            "key {key_id} was not in force when it was signed"
        )));
    }
    let now = i64::try_from(crate::edit::now_micros()).unwrap_or(i64::MAX);
    let issuer = queries::actors::memberships(ctx.db(), tenant, &actor, now)
        .await?
        .iter()
        .any(|(group, _)| group == ISSUERS);
    if !issuer {
        return Ok(Err(format!("key {key_id} is not an issuer's")));
    }
    let public = <[u8; 32]>::try_from(key.public_key.as_slice())
        .ok()
        .and_then(|bytes| ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok());
    Ok(public.ok_or_else(|| format!("key {key_id} is not an Ed25519 key")))
}

/// The current bytes of the file `title` names, and that version, where the caller may
/// read it, it is a JSON document and it passes [`check`] as a credential of `kind`
/// whose `id` is one of `ids`.
async fn stored(
    ctx: &mut Ctx,
    title: &str,
    kind: &str,
    ids: &[String],
) -> Result<(Stored, Version), ApiError> {
    let (_, version) = super::imageinfo::readable_current(ctx, title)
        .await
        .map_err(|e| if e.code == "internal" { e } else { missing() })?
        .ok_or_else(missing)?;
    if version.mime.as_deref() != Some("application/json") {
        return Err(missing());
    }
    let sha256 = version.sha256.clone().ok_or_else(missing)?;
    let hash = Sha256::parse_hex(&sha256).map_err(ApiError::internal)?;
    let blobs = ctx.app.blobs().ok_or_else(missing)?;
    let scope = Scope::tenant(&ctx.tenant.slug).map_err(ApiError::internal)?;
    let bytes = blobs
        .get(&Key::sha256(scope, hash))
        .await
        .map_err(ApiError::internal)?;
    if let Err(why) = check(ctx, &bytes, kind, ids).await? {
        eprintln!(
            "credential: {}: {title} is not served: {why}",
            ctx.tenant.slug
        );
        return Err(missing());
    }
    Ok((Stored { bytes, sha256 }, version))
}

/// A status list's `validFrom`, in µs since the epoch.
fn valid_from(bytes: &[u8]) -> Option<u64> {
    let doc = serde_json::from_slice::<Value>(bytes).ok()?;
    triplespace_projections::feed::parse_timestamp(doc.get("validFrom")?.as_str()?)
}

/// Why the current version of a status list's file is older than one already stored
/// (25 §6; 0122 A19): an older version of the file that passes [`check`] and was signed
/// later, by its `validFrom`. `None` where there is none. Only versions that claim a
/// later `validFrom` are verified, so a list re-signed in order costs no proof check.
async fn rolled_back(
    ctx: &Ctx,
    current: &Version,
    bytes: &[u8],
    ids: &[String],
) -> Result<Option<String>, ApiError> {
    let Some(newest) = valid_from(bytes) else {
        return Ok(Some("its validFrom is not a time".into()));
    };
    let versions = queries::files::versions(ctx.db(), &ctx.tenant.slug, current.page_id).await?;
    let blobs = ctx.app.blobs().ok_or_else(missing)?;
    let scope = Scope::tenant(&ctx.tenant.slug).map_err(ApiError::internal)?;
    let mut seen = std::collections::HashSet::new();
    seen.extend(current.sha256.clone());
    for older in &versions {
        if (older.partition, older.offset) == (current.partition, current.offset) {
            continue;
        }
        // An erased version names no bytes, and one whose bytes are gone shows nothing.
        let Some(sha256) = &older.sha256 else {
            continue;
        };
        if !seen.insert(sha256.clone()) {
            continue;
        }
        let Ok(hash) = Sha256::parse_hex(sha256) else {
            continue;
        };
        let Ok(old) = blobs.get(&Key::sha256(scope.clone(), hash)).await else {
            continue;
        };
        if valid_from(&old).is_none_or(|t| t <= newest) {
            continue;
        }
        if check(ctx, &old, STATUS_LIST, ids).await?.is_ok() {
            return Ok(Some(format!(
                "an older version of it, {sha256}, was signed later"
            )));
        }
    }
    Ok(None)
}

/// `GET /credential/{id}`: the award's stored credential and its status.
///
/// # Errors
///
/// `ts-no-credential` where the tenant is no registry, `id` names no item the caller may
/// read, the item has no `credential` statement, or its file cannot be read; the store's.
pub async fn award(ctx: &mut Ctx, id: &str) -> Result<(Stored, Status), ApiError> {
    ctx.caller.require("read").map_err(|_| missing())?;
    let settings = settings(ctx).await?;
    let local = id
        .strip_prefix('Q')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !local {
        return Err(missing());
    }
    let entity_id = super::entities::parse_id(id).map_err(|_| missing())?;
    let entity = super::entities::entity_json(ctx, &entity_id, id).await?;
    if entity.get("missing").is_some() {
        return Err(missing());
    }
    let property = role(&settings, "credential").ok_or_else(missing)?;
    let file = standing(&entity, &property)
        .find_map(|s| s["mainsnak"]["datavalue"]["value"].as_str())
        .ok_or_else(missing)?
        .to_owned();
    let status = status_of(
        &entity,
        role(&settings, "revoked").as_deref(),
        role(&settings, "expires").as_deref(),
        crate::edit::now_micros(),
    );
    let routes = route_iris(ctx, |r| r.credential(id));
    let (credential, _) = stored(ctx, &file, AWARD, &routes).await?;
    Ok((credential, status))
}

/// A document the registry builds, as [`Stored`]: its bytes and their SHA-256.
fn built(doc: &Value) -> Stored {
    let bytes = Bytes::from(doc.to_string());
    let sha256 = Sha256::of(&bytes).hex();
    Stored { bytes, sha256 }
}

/// The registry as its documents name it: the tenant's base and `site.name`, or its
/// slug where it has none.
fn name_of(ctx: &Ctx, settings: &triplespace_accounts::settings::Snapshot) -> String {
    settings
        .value("site.name")
        .as_ref()
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .map_or_else(|| ctx.tenant.slug.clone(), str::to_owned)
}

/// The base of the registry's documents (25 §5.1): the address its credential routes
/// are served at, so that every IRI a document carries, its own `id`, its issuer, its
/// key, its achievement and its status list, is one a verifier can fetch.
pub(super) fn base_of(ctx: &Ctx) -> String {
    format!(
        "{}{}",
        ctx.tenant.public_base.trim_end_matches('/'),
        REST_BASES[0]
    )
}

/// A signing key as a `Multikey` document (25 §5.2), `None` where it is no Ed25519 key.
fn method(
    registry: &triplespace_credentials::badge::Registry<'_>,
    key: &queries::actors::SigningKey,
) -> Option<Value> {
    let public = <[u8; 32]>::try_from(key.public_key.as_slice())
        .ok()
        .and_then(|bytes| ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok())?;
    let revoked = key.revoked_at.map(triplespace_projections::feed::iso8601);
    Some(triplespace_credentials::multibase::multikey(
        &registry.key(&key.key_id),
        &registry.issuer(),
        &public,
        revoked.as_deref(),
    ))
}

/// `GET /credential/issuer`: the registry's issuer profile, with the verification
/// method of every key of an issuer that is in force now (25 §5.2).
///
/// # Errors
///
/// `ts-no-credential` where the tenant is no registry; the store's.
pub async fn issuer(ctx: &mut Ctx) -> Result<Stored, ApiError> {
    ctx.caller.require("read").map_err(|_| missing())?;
    let settings = settings(ctx).await?;
    let name = name_of(ctx, &settings);
    let base = base_of(ctx);
    let registry = triplespace_credentials::badge::Registry {
        base: &base,
        name: &name,
    };
    let now = crate::edit::now_micros();
    let tenant = &ctx.tenant.slug;
    let members = queries::actors::members(
        ctx.db(),
        tenant,
        ISSUERS,
        i64::try_from(now).unwrap_or(i64::MAX),
    )
    .await?;
    let mut methods = Vec::new();
    for actor in members {
        for key in queries::actors::signing_keys(ctx.db(), tenant, &actor).await? {
            let in_force = now >= key.valid_from
                && key.valid_until.is_none_or(|t| now < t)
                && key.revoked_at.is_none();
            if in_force && let Some(m) = method(&registry, &key) {
                methods.push(m);
            }
        }
    }
    let profile = triplespace_credentials::badge::issuer_profile(&registry, methods);
    Ok(built(&triplespace_credentials::badge::at_site(
        profile,
        &ctx.tenant.public_base,
    )))
}

/// `GET /credential/key/{key id}`: one verification method of an issuer of this
/// registry, revoked or not, so that a proof's `verificationMethod` resolves and what a
/// key signed before it was revoked still verifies (25 §5.2).
///
/// # Errors
///
/// `ts-no-credential` where the tenant is no registry, or the key is none, is not an
/// issuer's, or is not an Ed25519 key; the store's.
pub async fn key(ctx: &mut Ctx, key_id: &str) -> Result<Stored, ApiError> {
    ctx.caller.require("read").map_err(|_| missing())?;
    let settings = settings(ctx).await?;
    if key_id.is_empty() || !key_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(missing());
    }
    let tenant = &ctx.tenant.slug;
    let (actor, key) = queries::actors::signing_key(ctx.db(), tenant, key_id)
        .await?
        .ok_or_else(missing)?;
    let now = i64::try_from(crate::edit::now_micros()).unwrap_or(i64::MAX);
    let issuer = queries::actors::memberships(ctx.db(), tenant, &actor, now)
        .await?
        .iter()
        .any(|(group, _)| group == ISSUERS);
    if !issuer {
        return Err(missing());
    }
    let name = name_of(ctx, &settings);
    let base = base_of(ctx);
    let registry = triplespace_credentials::badge::Registry {
        base: &base,
        name: &name,
    };
    method(&registry, &key)
        .as_ref()
        .map(built)
        .ok_or_else(missing)
}

/// An achievement from its item (25 §3): the label and description in `language`, and
/// the `criteria` statement's address. `None` for an item with a `recipient` statement,
/// which is an award, and for one with no label in the language.
#[must_use]
pub fn achievement_of(
    entity: &Value,
    language: &str,
    recipient: Option<&str>,
    criteria: Option<&str>,
) -> Option<triplespace_credentials::badge::Achievement> {
    if recipient.is_some_and(|p| standing(entity, p).next().is_some()) {
        return None;
    }
    let text = |part: &str| entity[part][language]["value"].as_str();
    Some(triplespace_credentials::badge::Achievement {
        item: entity["id"].as_str()?.to_owned(),
        name: text("labels")?.to_owned(),
        description: text("descriptions").unwrap_or_default().to_owned(),
        criteria: criteria.and_then(|p| {
            standing(entity, p)
                .find_map(|s| s["mainsnak"]["datavalue"]["value"].as_str())
                .map(str::to_owned)
        }),
    })
}

/// `GET /credential/achievement/{id}`: the achievement as an Open Badges `Achievement`,
/// built from the item in the registry's content language, unsigned (25 §5.2).
///
/// # Errors
///
/// `ts-no-credential` where the tenant is no registry, `id` names no local item the
/// caller may read, the item is an award, or it has no label in the content language;
/// the store's.
pub async fn achievement(ctx: &mut Ctx, id: &str) -> Result<Stored, ApiError> {
    ctx.caller.require("read").map_err(|_| missing())?;
    let settings = settings(ctx).await?;
    let local = id
        .strip_prefix('Q')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !local {
        return Err(missing());
    }
    let entity_id = super::entities::parse_id(id).map_err(|_| missing())?;
    let entity = super::entities::entity_json(ctx, &entity_id, id).await?;
    if entity.get("missing").is_some() {
        return Err(missing());
    }
    let language = settings
        .value("site.language")
        .as_ref()
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .map_or_else(|| "en".to_owned(), str::to_owned);
    let found = achievement_of(
        &entity,
        &language,
        role(&settings, "recipient").as_deref(),
        role(&settings, "criteria").as_deref(),
    )
    .ok_or_else(missing)?;
    let name = name_of(ctx, &settings);
    let base = base_of(ctx);
    let registry = triplespace_credentials::badge::Registry {
        base: &base,
        name: &name,
    };
    Ok(built(&triplespace_credentials::badge::achievement(
        &registry, &found,
    )))
}

/// `GET /credential/status/{n}`: status list `n`, the newest version an issuer signed.
///
/// # Errors
///
/// `ts-no-credential` where the tenant is no registry, `n` is not a list number, or the
/// list's file cannot be read; the store's.
pub async fn status_list(ctx: &mut Ctx, n: &str) -> Result<Stored, ApiError> {
    ctx.caller.require("read").map_err(|_| missing())?;
    settings(ctx).await?;
    // A number as an issuer writes it: decimal, with no sign and no leading zero.
    let Some(number) = n.parse::<u32>().ok().filter(|v| v.to_string() == n) else {
        return Err(missing());
    };
    let routes = route_iris(ctx, |r| r.status_list(u64::from(number)));
    let title = format!("Credential status {n}.json");
    let (list, version) = stored(ctx, &title, STATUS_LIST, &routes).await?;
    if let Some(why) = rolled_back(ctx, &version, &list.bytes, &routes).await? {
        eprintln!(
            "credential: {}: {title} is not served: {why}",
            ctx.tenant.slug
        );
        return Err(missing());
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn time(t: &str) -> Value {
        json!({"rank": "normal", "mainsnak": {"snaktype": "value",
            "datavalue": {"type": "time", "value": {"time": t}}}})
    }

    // 0122 A19; 25 §6: a document is served only as the kind its route serves, and only
    // by the route its own `id` names, so one award's file is no other award's.
    #[test]
    fn a_document_is_served_only_by_its_own_route() {
        let base = "https://registry.example/w/rest.php/triplespace/v0/";
        let registry = Registry { base, name: "" };
        let route = registry.credential("Q7");
        assert_eq!(
            route,
            "https://registry.example/w/rest.php/triplespace/v0/credential/Q7"
        );
        let routes = [
            route.clone(),
            "https://registry.example/rest.php/triplespace/v0/credential/Q7".to_owned(),
        ];
        let doc = |id: &str, kind: &str| json!({"id": id, "type": ["VerifiableCredential", kind]});
        assert_eq!(is_document(&doc(&route, AWARD), AWARD, &routes), Ok(()));
        assert_eq!(is_document(&doc(&routes[1], AWARD), AWARD, &routes), Ok(()));
        let other = registry.credential("Q8");
        assert!(is_document(&doc(&other, AWARD), AWARD, &routes).is_err());
        assert!(is_document(&json!({"type": AWARD}), AWARD, &routes).is_err());
        assert!(is_document(&doc(&route, STATUS_LIST), AWARD, &routes).is_err());
        let list = [registry.status_list(0)];
        assert_eq!(
            is_document(&doc(&list[0], STATUS_LIST), STATUS_LIST, &list),
            Ok(())
        );
        let list_1 = registry.status_list(1);
        assert!(is_document(&doc(&list_1, STATUS_LIST), STATUS_LIST, &list).is_err());
    }

    // 0122 §10; 25 §5.2: an award's status is read from its statements.
    #[test]
    fn status_reads_the_award() {
        let now = triplespace_projections::feed::parse_timestamp("2026-12-17T00:00:00Z").unwrap();
        let award = |claims: Value| json!({"id": "Q7", "claims": claims});
        let of = |e: &Value| status_of(e, Some("P6"), Some("P5"), now);
        assert_eq!(of(&award(json!({}))), Status::Valid);
        assert_eq!(
            of(&award(json!({"P5": [time("+2027-01-01T00:00:00Z")]}))),
            Status::Valid
        );
        assert_eq!(
            of(&award(json!({"P5": [time("+2026-01-01T00:00:00Z")]}))),
            Status::Expired
        );
        // Revocation wins over expiry, and a deprecated statement does not stand.
        assert_eq!(
            of(&award(json!({
                "P5": [time("+2026-01-01T00:00:00Z")],
                "P6": [time("+2026-06-01T00:00:00Z")],
            }))),
            Status::Revoked
        );
        let mut withdrawn = time("+2026-06-01T00:00:00Z");
        withdrawn["rank"] = json!("deprecated");
        assert_eq!(of(&award(json!({"P6": [withdrawn]}))), Status::Valid);
        // A year alone names no instant.
        assert_eq!(
            of(&award(json!({"P5": [time("+2020-00-00T00:00:00Z")]}))),
            Status::Valid
        );
        // With no role set, nothing is read.
        assert_eq!(
            status_of(
                &award(json!({"P6": [time("+2026-06-01T00:00:00Z")]})),
                None,
                None,
                now
            ),
            Status::Valid
        );
    }
}
