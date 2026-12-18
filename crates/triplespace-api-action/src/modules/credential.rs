//! What a credential registry serves from its uploads (0122 §10; 25 §5.2): an award's
//! signed Open Badges credential, with the award's current status, and a status list.
//!
//! Both are the bytes an issuer signed and uploaded (25 §4.3, §5.1), read back unchanged:
//! the award's `credential` statement names the credential's file, and status list `n`
//! is `File:Credential status {n}.json`. The caller must be able to read the award and
//! the file; anything else, and every request on a tenant that is no registry, is
//! `ts-no-credential`.
//!
//! Not built yet: the check of a stored credential's proof before it is served, which
//! needs `triplespace-credentials` (25 §6), and the achievement, issuer and key documents.

use axum::body::Bytes;
use scatter_blob::{Key, Scope, Sha256};
use serde_json::Value;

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

fn missing() -> ApiError {
    ApiError::new("ts-no-credential", "There is no such credential.")
}

/// The tenant's settings the routes read: whether it is a registry, and its role map.
async fn settings(ctx: &Ctx) -> Result<triplespace_accounts::settings::Snapshot, ApiError> {
    let (settings, _) =
        triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug)).await?;
    let on = settings
        .value("credentials.registry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if on { Ok(settings) } else { Err(missing()) }
}

/// The property a role names, where the tenant has set one.
fn role(settings: &triplespace_accounts::settings::Snapshot, role: &str) -> Option<String> {
    settings
        .value(&format!("credentials.property.{role}"))
        .as_ref()
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
}

/// The statements of `property` that stand: every rank but deprecated.
fn standing<'a>(entity: &'a Value, property: &str) -> impl Iterator<Item = &'a Value> {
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

/// The current bytes of the file `title` names, where the caller may read it and it is a
/// JSON document.
async fn stored(ctx: &mut Ctx, title: &str) -> Result<Stored, ApiError> {
    let (_, version) = super::imageinfo::readable_current(ctx, title)
        .await
        .map_err(|e| if e.code == "internal" { e } else { missing() })?
        .ok_or_else(missing)?;
    if version.mime.as_deref() != Some("application/json") {
        return Err(missing());
    }
    let sha256 = version.sha256.ok_or_else(missing)?;
    let hash = Sha256::parse_hex(&sha256).map_err(ApiError::internal)?;
    let blobs = ctx.app.blobs().ok_or_else(missing)?;
    let scope = Scope::tenant(&ctx.tenant.slug).map_err(ApiError::internal)?;
    let bytes = blobs
        .get(&Key::sha256(scope, hash))
        .await
        .map_err(ApiError::internal)?;
    Ok(Stored { bytes, sha256 })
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
    Ok((stored(ctx, &file).await?, status))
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
    let canonical = n.parse::<u32>().is_ok_and(|v| v.to_string() == n);
    if !canonical {
        return Err(missing());
    }
    stored(ctx, &format!("Credential status {n}.json")).await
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
