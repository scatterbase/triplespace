//! A subsidiary's signing keys (07 §5.4; 0024 §4; 0015 §1): registering one, changing its
//! validity, revoking it, and verifying a write's client signature against them. The one
//! writer of `scatter:v0/key` records, which `/account/subsidiaries/{name}/signing-keys`
//! calls.
//!
//! A key is its records in the tenant's `actors` partition, keyed by the subsidiary and
//! attested by its operator; the instance sees the public half only. Registering appends
//! the key's first record, a registration of a key the subsidiary already holds replaces
//! its validity, and revoking appends a record with `revoked`, after which the key
//! verifies nothing new and its row keeps the public key, so that what it signed before
//! stays checkable. Each record is a log event, `key/register`, `key/rotate` or
//! `key/revoke` (16 §2.3). A subsidiary may hold several current keys, which is how one
//! is rotated: register the new one, move the signer to it, revoke the old one.
//!
//! A key signs for one actor (01 §2.4; 0024 A32). Registering a key another actor of the
//! tenant has registered, revoked or not, is refused, and a signature verifies only for the
//! actor that registered its key first, so that a write one actor signed cannot be
//! replayed as another's by registering the same public key.
//!
//! What a key's records say at a time is what was true of it then (01 §2.4; 0024 A38): a
//! signed write holds its key until it commits, and a change to the key waits for it and
//! is dated after it, so that no record in the log is dated later than the revocation of
//! the key that signed it, and `verify` can tell one that should not be there. Both are
//! dated by the log (0013 A136), whose times do not go back, and not by the clocks of the
//! servers they were made on.

use scatter_actors::key::ActorKey;
use scatter_actors::signing::{
    ED25519, KeyId, KeyRecord, PublicKey, SigningError, verify_submitted,
};
use scatter_actors::time::Timestamp;
use scatter_ingest::IngestError;
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_ingest::write::{ClientSignature, append_projected};
use scatter_log_postgres::{PgClient, log};
use scatter_projection::{Budget, Pipeline};
use triplespace_projections::PgCx;
use triplespace_projections::actors::payload;
use triplespace_projections::queries::actors::{SigningKey, signing_key_owner, signing_keys};

use crate::PgIngest;
use crate::accounts::{draft, store_error};
use crate::subsidiaries::{Subsidiary, SubsidiaryError};
use crate::tenant_requests::now_micros;

/// The most signing keys a subsidiary may hold current at once: enough to rotate one and
/// to run a few signers with a key each (25 §4.2), and a bound on what a write's
/// verification reads.
pub const MAX_CURRENT: usize = 8;

/// Why a signing-key write was refused.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The subsidiary, or the store.
    #[error(transparent)]
    Subsidiary(#[from] SubsidiaryError),
    /// The public key is not 32 bytes that are an Ed25519 key, or the validity is not a
    /// time after its start: `ts-bad-key`.
    #[error("{0}")]
    Invalid(String),
    /// The subsidiary holds [`MAX_CURRENT`] current keys: `ts-signing-key-limit`.
    #[error("a subsidiary holds at most {0} signing keys at once; revoke one first")]
    Limit(usize),
    /// The subsidiary holds no such key: `ts-no-signing-key`.
    #[error("the subsidiary holds no signing key `{0}`")]
    NotFound(String),
    /// The key is revoked, and a revoked key is not registered again:
    /// `ts-signing-key-revoked`.
    #[error("signing key `{0}` is revoked; a revoked key cannot be registered again")]
    Revoked(String),
    /// Another account registered the key, and a key signs for one account:
    /// `ts-signing-key-taken`.
    #[error("signing key `{0}` is registered to another account; a key signs for one account")]
    Taken(String),
}

fn failed(e: impl std::fmt::Display) -> KeyError {
    KeyError::Subsidiary(SubsidiaryError::Create(store_error(e)))
}

/// The actor's keys as key records, the form `scatter-actors` verifies against.
fn records(keys: &[SigningKey]) -> Vec<KeyRecord> {
    keys.iter()
        .filter_map(|k| {
            Some(KeyRecord {
                key_id: k.key_id.to_string(),
                alg: k.alg.clone(),
                public_key: PublicKey(<[u8; 32]>::try_from(k.public_key.as_slice()).ok()?),
                valid_from: Timestamp(k.valid_from),
                valid_until: k.valid_until.map(Timestamp),
                revoked: k.revoked_at.is_some(),
            })
        })
        .collect()
}

/// Holds a tenant's signing key until the caller's unit of work ends: `shared` for a write
/// it signs, and alone for a change to it, which so waits for every write that read the key
/// as it was and is dated after them (0024 A38). The lock orders the change; it is not what
/// keeps a key to one account: the unique index of `view.signing_key` on
/// `(tenant, key_id)` states that (22 §1.2 rule 13; 0129 §1, A5).
async fn hold_key<C: PgClient>(
    client: &C,
    tenant: &str,
    key_id: &KeyId,
    shared: bool,
) -> Result<(), String> {
    let lock = if shared {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))"
    } else {
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))"
    };
    client
        .execute(
            lock,
            &[&format!("ts-signing-key\u{1f}{tenant}\u{1f}{key_id}")],
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Verifies a write's client signature (01 §2.4): the key must be one `actor` holds on
/// `tenant`, not revoked and valid at the time the write's records take ([`log::time`]),
/// `asked` being the one the write asks for, and the signature must verify over
/// `preimage`. The caller is inside the write's unit of work, which holds the key until it
/// ends, and holds the partition it writes.
///
/// # Errors
///
/// [`IngestError::BadSignature`] with the reason; the store's.
pub async fn verify<C: PgClient>(
    client: &C,
    tenant: &str,
    actor: &str,
    signature: &ClientSignature,
    preimage: &scatter_log::hash::Hash,
    asked: u64,
) -> Result<(), IngestError> {
    if signature.alg != ED25519 {
        return Err(IngestError::bad_signature(
            SigningError::Algorithm(signature.alg.clone()).to_string(),
        ));
    }
    let Ok(sig) = <[u8; 64]>::try_from(signature.sig.as_slice()) else {
        return Err(IngestError::bad_signature(
            "an ed25519 signature is 64 bytes",
        ));
    };
    // The signature's `key` is text as submitted; text that is no key ID names no key
    // (22 §1.2 rule 14; 0129 §2), which is refused as an unknown one is.
    let Ok(key) = KeyId::parse(&signature.key) else {
        return Err(IngestError::bad_signature(
            SigningError::NoKey(signature.key.clone()).to_string(),
        ));
    };
    hold_key(client, tenant, &key, true)
        .await
        .map_err(IngestError::Store)?;
    // After the lock, so after whatever changed the key.
    let at = log::time(client, asked).await?;
    let keys = signing_keys(client, tenant, actor)
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    // A key signs for the one actor that owns it (01 §2.4; 0024 A32), and the table holds
    // one row per key (0129 §1, A5): where this actor has none, the key is another's or
    // nobody's, and the refusal says which.
    if !keys.iter().any(|k| k.key_id == key)
        && signing_key_owner(client, tenant, &key)
            .await
            .map_err(|e| IngestError::Store(e.to_string()))?
            .is_some()
    {
        return Err(IngestError::bad_signature(format!(
            "signing key `{key}` signs for another account"
        )));
    }
    verify_submitted(&records(&keys), &key, preimage, &sig, Timestamp(at))
        .map_err(|e| IngestError::bad_signature(e.to_string()))
}

/// Holds the tenant's `actors` partition, which it returns, and then the key alone, with the
/// time a change to the key is given, after whatever the key signed (0024 A38). In that
/// order, since a signed write holds its partition while it waits for its key: were the key
/// held here while this waited for `actors`, an adoption that holds `actors` and waits for
/// the signed write's partition would close a circle (03 §9.10).
async fn hold_to_change(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    key_id: &KeyId,
    asked: u64,
) -> Result<(u64, u64), KeyError> {
    let actors = store
        .partition(cx, tenant, "actors")
        .await
        .map_err(failed)?
        .ok_or_else(|| failed(format!("`{tenant}` has no actors partition")))?;
    log::lock_partition(cx.conn(), actors)
        .await
        .map_err(failed)?;
    hold_key(cx.conn(), tenant, key_id, false)
        .await
        .map_err(failed)?;
    let asked = asked.max(now_micros());
    let at = log::time(cx.conn(), asked).await.map_err(failed)?;
    Ok((actors, at))
}

/// Appends a key record for the subsidiary to the `actors` partition, attested by its
/// operator, as a log event.
#[allow(clippy::too_many_arguments)]
async fn append(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actors: u64,
    sub: &Subsidiary,
    record: &KeyRecord,
    operator: &str,
    comment: &str,
    now: u64,
) -> Result<(), KeyError> {
    let key = ActorKey::parse(&sub.actor_key).map_err(failed)?;
    // The public key is a CBOR byte string in the record (payloads-actors.md), which a
    // trip through JSON would turn into an array of numbers.
    let content = scatter_log::cbor::to_value(record).map_err(failed)?;
    let mut d = draft(
        payload::KEY,
        &key.to_string(),
        &serde_json::Value::Null,
        comment,
        operator,
        now,
    )
    .map_err(failed)?;
    d.body = scatter_log::body::Body::core(
        &content,
        &scatter_log::cbor::Value::text(comment),
        &scatter_log::cbor::Value::map(vec![(
            scatter_log::cbor::Value::text("actor"),
            scatter_log::cbor::Value::text(operator),
        )]),
    )
    .map_err(failed)?;
    d.logid = Some(
        store
            .next_id(cx, tenant, &Sequence::Log)
            .await
            .map_err(failed)?,
    );
    append_projected(store, pipeline, cx, actors, d, Budget::NONE)
        .await
        .map_err(failed)?;
    Ok(())
}

/// Registers `public_key` as a signing key of the operator's subsidiary `sub`, valid from
/// the time of the record and until `valid_until` where one is given, in the caller's unit
/// of work, and returns the record. Registering a key the subsidiary already holds current
/// replaces its expiry and nothing else.
///
/// # Errors
///
/// A [`KeyError`]; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn register(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    operator: &str,
    sub: &Subsidiary,
    public_key: &[u8],
    valid_until: Option<u64>,
    now: u64,
) -> Result<KeyRecord, KeyError> {
    if sub.status == scatter_actors::actor::ActorStatus::Retired.name() {
        return Err(SubsidiaryError::Retired.into());
    }
    let public = <[u8; 32]>::try_from(public_key)
        .map(PublicKey)
        .map_err(|_| KeyError::Invalid("an Ed25519 public key is 32 bytes".into()))?;
    if valid_until.is_some_and(|u| u <= now) {
        return Err(KeyError::Invalid(
            "`valid_until` is a time after now".into(),
        ));
    }
    let id = scatter_actors::signing::key_id(&public);
    // One key, one actor (01 §2.4; 0024 A32), which the table's unique index states
    // (0129 §1, A5); the read below is what answers `ts-signing-key-taken`. Dated after the
    // lock, so after whatever the key signed under the validity this may change.
    let (actors, now) = hold_to_change(store, cx, tenant, &id, now).await?;
    if signing_key_owner(cx.conn(), tenant, &id)
        .await
        .map_err(failed)?
        .is_some_and(|owner| owner != sub.actor_key)
    {
        return Err(KeyError::Taken(id.to_string()));
    }
    let held = signing_keys(cx.conn(), tenant, &sub.actor_key)
        .await
        .map_err(failed)?;
    let existing = held.iter().find(|k| k.key_id == id);
    if existing.is_some_and(|k| k.revoked_at.is_some()) {
        return Err(KeyError::Revoked(id.to_string()));
    }
    let current = held.iter().filter(|k| k.revoked_at.is_none()).count();
    if existing.is_none() && current >= MAX_CURRENT {
        return Err(KeyError::Limit(MAX_CURRENT));
    }
    // A key keeps the start of its validity when its expiry changes, so that what it
    // signed since stays inside its window.
    let valid_from = existing.map_or(now, |k| k.valid_from);
    let record = KeyRecord::register(public, Timestamp(valid_from), valid_until.map(Timestamp))
        .map_err(|e| KeyError::Invalid(e.to_string()))?;
    let comment = if existing.is_some() {
        "signing key validity changed"
    } else {
        "signing key registered"
    };
    append(
        store, pipeline, cx, tenant, actors, sub, &record, operator, comment, now,
    )
    .await?;
    Ok(record)
}

/// Revokes the signing key `key_id` of the operator's subsidiary `sub` in the caller's
/// unit of work. Revoking a key that is already revoked appends nothing.
///
/// # Errors
///
/// A [`KeyError`]; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn revoke(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    operator: &str,
    sub: &Subsidiary,
    key_id: &KeyId,
    now: u64,
) -> Result<(), KeyError> {
    // Dated after the lock, so after whatever the key signed (0024 A38).
    let (actors, now) = hold_to_change(store, cx, tenant, key_id, now).await?;
    let held = signing_keys(cx.conn(), tenant, &sub.actor_key)
        .await
        .map_err(failed)?;
    let Some(key) = held.iter().find(|k| k.key_id == *key_id) else {
        return Err(KeyError::NotFound(key_id.to_string()));
    };
    if key.revoked_at.is_some() {
        return Ok(());
    }
    let record = records(std::slice::from_ref(key))
        .first()
        .map(KeyRecord::revoke)
        .ok_or_else(|| failed("a stored signing key is 32 bytes"))?;
    append(
        store,
        pipeline,
        cx,
        tenant,
        actors,
        sub,
        &record,
        operator,
        "signing key revoked",
        now,
    )
    .await
}
