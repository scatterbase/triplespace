//! What a credential registry serves from its uploads (0122 §10; 25 §5.2): an award's
//! signed Open Badges credential, with the award's current status, and a status list.
//!
//! Both are the bytes an issuer signed and uploaded (25 §4.3, §5.1), read back unchanged:
//! the award's `credential` statement names the credential's file, and status list `n`
//! is `File:Credential status {n}.json`. The caller must be able to read the award and
//! the file; anything else, and every request on a tenant that is no registry, is
//! `ts-no-credential`.
//!
//! A stored document is served only as a checked value (0128 §2; 25 §5.4, §6):
//! [`ServedCredential`] or [`ServedStatusList`] of `triplespace-credentials`, which that
//! crate makes only from a document that is the kind of credential the route serves,
//! whose `id` is the route's own IRI, one of whose proofs verifies with a signing key of
//! this tenant that had neither lapsed nor been revoked when the proof says it was made and
//! whose account is in `credential-issuer`, and which, for a credential, names the status
//! entry its award's ID gives and, for a status list, is not older by its `validFrom` than
//! another stored version of its file: uploading a list signed before a revocation would
//! otherwise undo it. This module reads the bytes and the keys' standing and hands them to that check;
//! [`Stored`] is made here from a checked value or from a document the registry builds,
//! and from nothing else. A document that fails is not served, since its bytes are not
//! what a registry vouches for.
//!
//! The achievement, issuer and key documents are built here from the registry's items,
//! settings and signing keys, and are not signed (25 §5.2; 0122 A20).

use axum::body::Bytes;
use scatter_blob::{Key, Scope, Sha256};
use serde_json::Value;
use triplespace_credentials::{Check, Contexts, Registry, ServedCredential, ServedStatusList};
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

/// A document a credential route serves: one an issuer signed, once checked as the
/// document of that route (0128 §2; 25 §5.4), or one the registry builds. Its fields are
/// private and this module is its only maker, so stored bytes reach a response through
/// the check and no other way.
#[derive(Debug, Clone)]
pub struct Stored {
    bytes: Bytes,
    sha256: String,
}

impl Stored {
    /// The bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Their SHA-256, in hexadecimal.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

pub(super) fn missing() -> ApiError {
    ApiError::says("ts-no-credential", "ts-apierror-no-credential", &[])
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

/// The REST bases the credential routes are served under (`triplespace_api_rest::BASES`;
/// 18 §1), which a document's IRIs name after the tenant's base, as a proof's key does.
const REST_BASES: [&str; 2] = ["/w/rest.php/triplespace/v0", "/rest.php/triplespace/v0"];

/// The bases a document of this tenant's registry may name (25 §5.1): the tenant's, under
/// each REST base.
fn bases(ctx: &Ctx) -> Vec<String> {
    let tenant = ctx.tenant.public_base.trim_end_matches('/');
    REST_BASES
        .iter()
        .map(|rest| format!("{tenant}{rest}"))
        .collect()
}

/// What the store says of the signing keys a document's proofs name: each key with
/// whether its account is an issuer now, and `None` for an ID no key is registered under.
type Keys = std::collections::HashMap<String, Option<(queries::actors::SigningKey, bool)>>;

/// Reads [`Keys`] for the proofs of `documents` (25 §6).
async fn keys_of(
    ctx: &Ctx,
    documents: &[&[u8]],
    registries: &[Registry<'_>],
) -> Result<Keys, ApiError> {
    let tenant = &ctx.tenant.slug;
    let now = i64::try_from(crate::edit::now_micros()).unwrap_or(i64::MAX);
    let mut keys = Keys::new();
    for document in documents {
        for id in triplespace_credentials::proof_key_ids(document, registries) {
            if keys.contains_key(&id) {
                continue;
            }
            // A proof names its key as text, which `triplespace-credentials` keeps; text
            // that is no key ID is no key's (22 §1.2 rule 14; 0129 §2).
            let registered = match scatter_actors::KeyId::parse(&id) {
                Ok(key) => queries::actors::signing_key(ctx.db(), tenant, &key).await?,
                Err(_) => None,
            };
            let found = match registered {
                Some((actor, key)) => {
                    let issuer = queries::actors::memberships(ctx.db(), tenant, &actor, now)
                        .await?
                        .iter()
                        .any(|(group, _)| group == ISSUERS);
                    Some((key, issuer))
                }
                None => None,
            };
            keys.insert(id, found);
        }
    }
    Ok(keys)
}

/// The public key of signing key `key_id`, where it is a key of this tenant that had neither
/// lapsed nor been revoked at `created`, the time a proof gives, and its account is an
/// issuer now (25 §6): otherwise anyone who may upload could replace a status list with one
/// signed by a key of their own. `Err` says why not.
///
/// When the key was registered is not asked: a key is in force from its record on, which
/// the log dates and may date after the clock that `created` was read from (0013 A137;
/// 0122 A22).
fn standing_key(
    keys: &Keys,
    key_id: &str,
    created: &str,
) -> Result<ed25519_dalek::VerifyingKey, String> {
    let Some(Some((key, issuer))) = keys.get(key_id) else {
        return Err(format!("no signing key {key_id} is registered"));
    };
    let Some(made) = triplespace_projections::feed::parse_timestamp(created) else {
        return Err("its proof's created is not a time".into());
    };
    let in_force =
        key.valid_until.is_none_or(|t| made < t) && key.revoked_at.is_none_or(|t| made < t);
    if !in_force {
        return Err(format!("key {key_id} was not in force when it was signed"));
    }
    if !issuer {
        return Err(format!("key {key_id} is not an issuer's"));
    }
    <[u8; 32]>::try_from(key.public_key.as_slice())
        .ok()
        .and_then(|bytes| ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok())
        .ok_or_else(|| format!("key {key_id} is not an Ed25519 key"))
}

/// The bytes of one version of a file, by their SHA-256.
async fn bytes_of(ctx: &Ctx, sha256: &str) -> Result<Bytes, ApiError> {
    let hash = Sha256::parse_hex(sha256).map_err(ApiError::internal)?;
    let blobs = ctx.app.blobs().ok_or_else(missing)?;
    let scope = Scope::tenant(&ctx.tenant.slug).map_err(ApiError::internal)?;
    blobs
        .get(&Key::sha256(scope, hash))
        .await
        .map_err(ApiError::internal)
}

/// The current bytes of the file `title` names, not yet checked, with their SHA-256 and
/// that version, where the caller may read the file and it is a JSON document.
async fn unchecked(ctx: &mut Ctx, title: &str) -> Result<(Bytes, String, Version), ApiError> {
    let (_, version) = super::imageinfo::readable_current(ctx, title)
        .await
        .map_err(|e| if e.code == "internal" { e } else { missing() })?
        .ok_or_else(missing)?;
    if version.mime.as_deref() != Some("application/json") {
        return Err(missing());
    }
    let sha256 = version.sha256.clone().ok_or_else(missing)?;
    let bytes = bytes_of(ctx, &sha256).await?;
    Ok((bytes, sha256, version))
}

/// A document that failed its check, answered as a missing one (25 §5.2), with the reason
/// in the server's log.
fn not_served(ctx: &Ctx, title: &str, why: &triplespace_credentials::Refused) -> ApiError {
    eprintln!(
        "credential: {}: {title} is not served: {why}",
        ctx.tenant.slug
    );
    missing()
}

/// The credential of award `id`, from the file `title` names (25 §5.4).
// implements 0128 §2 (A2)
async fn served_credential(ctx: &mut Ctx, id: &str, title: &str) -> Result<Stored, ApiError> {
    let (bytes, sha256, _) = unchecked(ctx, title).await?;
    let bases = bases(ctx);
    let registries: Vec<Registry<'_>> = bases
        .iter()
        .map(|base| Registry { base, name: "" })
        .collect();
    let keys = keys_of(ctx, &[&bytes], &registries).await?;
    let contexts = Contexts::pinned();
    let check = Check {
        registries: &registries,
        contexts: &contexts,
        key_of: &|key_id, created| standing_key(&keys, key_id, created),
        time_of: &triplespace_projections::feed::parse_timestamp,
    };
    let served = ServedCredential::check(id, bytes.to_vec(), &check)
        .map_err(|why| not_served(ctx, title, &why))?;
    Ok(Stored {
        bytes: Bytes::from(served.into_bytes()),
        sha256,
    })
}

/// Status list `number`, from the file `title` names, held against the file's other
/// stored versions (25 §5.4).
async fn served_status_list(ctx: &mut Ctx, number: u64, title: &str) -> Result<Stored, ApiError> {
    let (bytes, sha256, current) = unchecked(ctx, title).await?;
    let versions = queries::files::versions(ctx.db(), &ctx.tenant.slug, current.page_id).await?;
    let mut seen = std::collections::HashSet::new();
    seen.insert(sha256.clone());
    let mut others = Vec::new();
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
        if let Ok(old) = bytes_of(ctx, sha256).await {
            others.push(old);
        }
    }
    let bases = bases(ctx);
    let registries: Vec<Registry<'_>> = bases
        .iter()
        .map(|base| Registry { base, name: "" })
        .collect();
    let mut documents: Vec<&[u8]> = vec![&bytes];
    documents.extend(others.iter().map(|b| &b[..]));
    let keys = keys_of(ctx, &documents, &registries).await?;
    let contexts = Contexts::pinned();
    let check = Check {
        registries: &registries,
        contexts: &contexts,
        key_of: &|key_id, created| standing_key(&keys, key_id, created),
        time_of: &triplespace_projections::feed::parse_timestamp,
    };
    let served = ServedStatusList::check(
        number,
        bytes.to_vec(),
        others.iter().map(|b| &b[..]),
        &check,
    )
    .map_err(|why| not_served(ctx, title, &why))?;
    Ok(Stored {
        bytes: Bytes::from(served.into_bytes()),
        sha256,
    })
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
    let entity = super::entities::entity_json_itself(ctx, &entity_id).await?;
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
    let credential = served_credential(ctx, id, &file).await?;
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
        &registry.key(key.key_id.as_str()),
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
            // A key is in force from its record on, which may be dated after this server's
            // clock (0013 A136).
            let in_force = key.valid_until.is_none_or(|t| now < t) && key.revoked_at.is_none();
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
    // The path's text is a key ID or it names nothing (22 §1.2 rule 14; 0129 §2).
    let key_id = scatter_actors::KeyId::parse(key_id).map_err(|_| missing())?;
    let tenant = &ctx.tenant.slug;
    let (actor, key) = queries::actors::signing_key(ctx.db(), tenant, &key_id)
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
    let entity = super::entities::entity_json_itself(ctx, &entity_id).await?;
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
    let title = format!("Credential status {n}.json");
    served_status_list(ctx, u64::from(number), &title).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn time(t: &str) -> Value {
        json!({"rank": "normal", "mainsnak": {"snaktype": "value",
            "datavalue": {"type": "time", "value": {"time": t}}}})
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
