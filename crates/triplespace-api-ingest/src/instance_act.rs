//! An operator's written act on a tenant (08 §8.1, §8.3, §8.4): the act's authority
//! record, an `instance/act` log event in the instance `log` naming the tenant and the
//! command, with the public reason in its comment; and the records the act writes, each
//! attested by the instance, signed by the instance key and citing that authority, as a
//! provision the tenant may change (`binding: false`).
//!
//! The writer files the authority with [`file()`] and opens the act on its unit of work
//! ([`InstanceAct::open`]); every record appended in it after that whose attestation
//! names the operator and no authority is attested by the instance
//! ([`InstanceAct::attest`]), so the shared write paths need not know they are part of
//! one (0040 A10, A11). The act ends with the unit of work.
//!
//! **Every record the instance key signs is written under [`hold_key`]** (01 §4.3; 0006
//! A70): the unit of work locks the instance `config` and checks, from the log, that the
//! key is still the current one, so that a process that outlived a rotation is refused
//! rather than signing with the key it started with. [`file()`] does it for its act.

use ed25519_dalek::SigningKey;
use scatter_ingest::write::append_projected;
use scatter_ingest::{IngestError, IngestStore as _, Sequence};
use scatter_integrity::attest::{Authority, instance_attestation};
use scatter_integrity::keys::KeyChain;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::store::Draft;
use scatter_log_postgres::PgClient;
use scatter_projection::{Budget, Pipeline};
use triplespace_projections::PgCx;
use triplespace_projections::common::PAYLOAD_LOGEVENT;

use crate::PgIngest;

/// The log type and action of an instance act's authority record.
pub const AUTHORITY_TYPE: &str = "instance";
/// See [`AUTHORITY_TYPE`].
pub const AUTHORITY_ACTION: &str = "act";

/// The key chain of a `config` partition, read from the log and verified (01 §4.3).
///
/// # Errors
///
/// The store's, or a chain that does not verify.
pub async fn key_chain<C: PgClient>(client: &C, partition: u64) -> Result<KeyChain, IngestError> {
    let records = scatter_log_postgres::reads::by_key_prefix(client, partition, "key:").await?;
    KeyChain::from_records(records.iter().map(|(_, r, _)| r))
        .map_err(|e| IngestError::Store(e.to_string()))
}

/// Checks that `key` is the instance's current key: the last its chain in the instance
/// `config` names. It reads the log, not `view`, which a rotation is projected into only
/// after it commits. Without [`hold_key`]'s lock the answer may be old by the time a
/// record is signed: for a check before work, never in place of that one.
///
/// # Errors
///
/// `ts-instance-key-rotated` for any other key; the store's, or a chain that does not
/// verify.
pub async fn check_key<C: PgClient>(client: &C, key: &SigningKey) -> Result<(), IngestError> {
    let public = key.verifying_key().to_bytes();
    let chain = key_chain(client, CONFIG_PARTITION).await?;
    match chain.current() {
        Some(current) if current.public_key() == Some(public) => Ok(()),
        current => Err(IngestError::Store(format!(
            "ts-instance-key-rotated: the key this process signs with, `{}`, is not the \
             instance's current key, `{}`; start it again with TRIPLESPACE_KEY_FILE naming \
             the current key's file (01 §4.3)",
            scatter_log::registry::key_id(&public),
            current.map_or("none", |k| k.entry.key_id.as_str()),
        ))),
    }
}

/// Holds `key` as the instance's current key until the unit of work ends: locks the
/// instance `config`, as a rotation does, then checks the key ([`check_key`]). A rotation
/// has either committed, and the key it replaced is refused here, or waits for the records
/// signed in this unit of work. Called before anything else is locked or written, so that
/// a rotation, which locks the instance `config` and then every tenant's, never meets it
/// half-way.
///
/// # Errors
///
/// As [`check_key`].
pub async fn hold_key<C: PgClient>(client: &C, key: &SigningKey) -> Result<(), IngestError> {
    scatter_log_postgres::log::lock_partition(client, CONFIG_PARTITION).await?;
    check_key(client, key).await
}

/// An open instance act: the key that signs it, the operator it is attributed to, and
/// its authority record.
#[derive(Clone)]
pub struct InstanceAct {
    key: SigningKey,
    operator: String,
    authority: Authority,
}

impl std::fmt::Debug for InstanceAct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceAct")
            .field("operator", &self.operator)
            .field("authority", &self.authority)
            .finish_non_exhaustive()
    }
}

impl InstanceAct {
    /// An act by `operator`, `instance:{farm code}`, signed by `key`, on `authority`.
    #[must_use]
    pub fn new(key: SigningKey, operator: &str, authority: Authority) -> Self {
        Self {
            key,
            operator: operator.to_string(),
            authority,
        }
    }

    /// Its authority record.
    #[must_use]
    pub fn authority(&self) -> &Authority {
        &self.authority
    }

    /// Opens the act on `cx`: every draft appended in it after this is attested as part of
    /// the act ([`Self::attest`]), until the unit of work ends.
    pub fn open(self, cx: &mut PgCx) {
        cx.act_as(Some(std::sync::Arc::new(move |draft| {
            self.attest(draft).map_err(|e| e.to_string())
        })));
    }

    /// `draft` as part of this act: where its attestation names the operator and no
    /// authority, the instance attestation over its content and comment (08 §8.3), with
    /// the job and any other fields of the attestation kept; any other draft as it is.
    ///
    /// # Errors
    ///
    /// If the draft's parts do not read or the body cannot be rebuilt.
    pub fn attest(&self, draft: Draft) -> Result<Draft, IngestError> {
        let bad = |e: &dyn std::fmt::Display| IngestError::Store(format!("instance act: {e}"));
        let Some(Value::Map(pairs)) = draft.body.attestation().exact().map_err(|e| bad(&e))? else {
            return Ok(draft);
        };
        let field = |name: &str| pairs.iter().find(|(k, _)| k.as_text() == Some(name));
        let names_operator = field("actor").and_then(|(_, v)| v.as_text()) == Some(&self.operator);
        if !names_operator || field("authority").is_some() {
            return Ok(draft);
        }
        let content = draft
            .body
            .content()
            .exact()
            .map_err(|e| bad(&e))?
            .unwrap_or(Value::Null);
        let comment = draft
            .body
            .comment()
            .exact()
            .map_err(|e| bad(&e))?
            .unwrap_or(Value::Null);
        let job = field("job").and_then(|(_, v)| v.as_u64());
        let Value::Map(mut signed) = instance_attestation(
            &self.key,
            &self.operator,
            &self.authority,
            job,
            false,
            &content,
            &comment,
        )
        .map_err(|e| bad(&e))?
        else {
            return Err(bad(&"the instance attestation is not a map"));
        };
        // Tags and minted values stay; the signature covers content and comment only.
        for (k, v) in &pairs {
            if !signed.iter().any(|(s, _)| s == k) {
                signed.push((k.clone(), v.clone()));
            }
        }
        let mut body = Body::core(&content, &comment, &Value::Map(signed)).map_err(|e| bad(&e))?;
        for part in draft.body.parts().iter().skip(3) {
            body.push(part.clone()).map_err(|e| bad(&e))?;
        }
        Ok(Draft { body, ..draft })
    }
}

/// Takes the partitions [`file()`] writes to, the instance `config` and `log`, for a unit of
/// work that has a tenant's partitions to lock before the act's record dates it (03 §9.10):
/// the instance's come before any tenant's.
///
/// # Errors
///
/// The store's, or [`IngestError::Store`] when the instance has no `log`.
pub async fn lock(store: &PgIngest, cx: &mut PgCx) -> Result<(), IngestError> {
    let log = instance_log(store, cx).await?;
    for partition in [CONFIG_PARTITION, log] {
        scatter_log_postgres::log::lock_partition(&*cx, partition).await?;
    }
    Ok(())
}

async fn instance_log(store: &PgIngest, cx: &mut PgCx) -> Result<u64, IngestError> {
    store
        .partition(cx, "", "log")
        .await?
        .ok_or_else(|| IngestError::Store("the instance has no `log` partition".into()))
}

/// Files the authority record of an operator's act on `tenant`: an `instance/act` log
/// event in the instance `log`, attested by `operator`, its params the tenant and
/// `command`, and the public reason its comment (08 §8.4; 0040 A10, A11). Returns the act,
/// for [`InstanceAct::open`]. An empty `tenant` is an act on every tenant it writes to.
/// `key` is held as the current one for the rest of the unit of work ([`hold_key`]).
///
/// # Errors
///
/// The store's or a projection's, [`hold_key`]'s, or [`IngestError::Store`] when the
/// instance has no `log`.
#[allow(clippy::too_many_arguments)]
pub async fn file(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    key: &SigningKey,
    operator: &str,
    tenant: &str,
    command: &str,
    reason: &str,
    now: u64,
) -> Result<InstanceAct, IngestError> {
    hold_key(&*cx, key).await?;
    let partition = instance_log(store, cx).await?;
    let logid = store.next_id(cx, "", &Sequence::Log).await?;
    let event = serde_json::json!({
        "type": AUTHORITY_TYPE, "action": AUTHORITY_ACTION, "time": now,
        "params": {"tenant": tenant, "command": command},
    });
    let draft = Draft {
        appended_at: now,
        payload_type: PAYLOAD_LOGEVENT.into(),
        key: Some(if tenant.is_empty() {
            "act".to_string()
        } else {
            format!("act:{tenant}")
        }),
        revid: None,
        logid: Some(logid),
        page_id: None,
        body: Body::core(
            &Value::from_json(&event),
            &if reason.is_empty() {
                Value::Null
            } else {
                Value::text(reason)
            },
            &Value::map(vec![(Value::text("actor"), Value::text(operator))]),
        )
        .map_err(|e| IngestError::Store(format!("body: {e}")))?,
    };
    let (record, _) = append_projected(store, pipeline, cx, partition, draft, Budget::NONE).await?;
    Ok(InstanceAct::new(
        key.clone(),
        operator,
        Authority {
            partition,
            offset: record.header().offset,
            leaf: record.header().leaf(),
        },
    ))
}
