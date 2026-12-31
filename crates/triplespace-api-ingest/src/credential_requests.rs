//! Credential requests (0122 §8, §9, A16; 25 §4.1, §4.3): filing one, refusing one, and
//! reading a registry's requests with the refusals that answer them.
//!
//! A request is a `credential/request` log event in the tenant's `log`, keyed
//! `credential:{n}` with `n` random, attested by the account that filed it. Its `params`
//! hold `act`, the achievement and the ID minted for the award (0122 A17); the rest is
//! under `request`, which no projection
//! reads. It is **refused** once a `credential/refuse` log event under the same key names
//! it as target, **awarded** once an award's `request` statement names it, which the
//! caller looks up among the registry's entities, and **pending** until then.

use scatter_ingest::IngestError;
use scatter_ingest::store::{IngestStore, Sequence};
use scatter_ingest::write::{ClientSignature, Parts, append_projected, verify_client_signature};
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log::store::Draft;
use scatter_log_postgres::log;
use scatter_projection::{Budget, Pipeline};
use serde_json::json;
use tokio_postgres::GenericClient;
use triplespace_projections::PgCx;
use triplespace_projections::common::{PAYLOAD_LOGEVENT, attested, comment, content};

use crate::PgIngest;

/// The right that files a request (0122 §13).
pub const RIGHT: &str = "ts-requestcredential";

/// What every request's key begins with.
pub const PREFIX: &str = "credential:";

/// A new request's identifier (0122 A16): 128 random bits in z-base-32, so that a
/// registry needs no sequence of its own.
///
/// # Errors
///
/// The system's source of randomness failing.
pub fn new_id() -> Result<String, IngestError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| IngestError::Store(format!("random request ID: {e}")))?;
    Ok(scatter_log::registry::zbase32(&bytes))
}

/// The key of the request `id` and of its refusal.
#[must_use]
pub fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

/// A request's log event at `time` (25 §4.1). `award` is the ID minted for an award
/// ([`file_award`]), absent for a revocation, whose award is under `request`. `request` holds the members its `act`
/// needs, which the caller has checked (`triplespace_credentials::issue::Request`).
#[must_use]
pub fn event(
    act: &str,
    achievement: Option<&str>,
    award: Option<&str>,
    request: &serde_json::Value,
    time: u64,
) -> serde_json::Value {
    json!({
        "type": "credential", "action": "request", "time": time, "target": null,
        "params": {"act": act, "achievement": achievement, "award": award},
        "request": request,
    })
}

/// What a request to award asks: the achievement and the members under `request`.
#[derive(Debug, Clone, Copy)]
pub struct AwardAsk<'a> {
    /// The achievement's item ID.
    pub achievement: &'a str,
    /// `holder`, `name`, `name_source` and `expires`.
    pub request: &'a serde_json::Value,
}

/// The refusal of the request at `offset` of `partition` as a log event: its target the
/// request, `params.reason` the code (25 §4.3).
#[must_use]
pub fn refusal_event(partition: u64, offset: u64, code: &str, time: u64) -> serde_json::Value {
    json!({
        "type": "credential", "action": "refuse", "time": time,
        "target": {"kind": "record", "partition": partition, "offset": offset},
        "params": {"reason": code},
    })
}

/// Where a filed request is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filed {
    /// The tenant's `log`.
    pub partition: u64,
    /// The request's offset.
    pub offset: u64,
    /// Its identifier, the key's `n`.
    pub id: String,
}

#[allow(clippy::too_many_arguments)]
async fn append(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    key: &str,
    event: &serde_json::Value,
    actor: &str,
    reason: Option<&str>,
    signature: Option<&ClientSignature>,
    now: u64,
) -> Result<u64, IngestError> {
    let content = Value::from_json(event);
    let comment = reason.map_or(Value::Null, Value::text);
    let mut attestation = vec![(Value::text("actor"), Value::text(actor))];
    if let Some(signature) = signature {
        // Before the signature's key is judged at the time the record takes.
        log::lock_partition(cx.conn(), partition).await?;
        let parts = Parts {
            content: &content,
            comment: &comment,
        };
        verify_client_signature(store, cx, tenant, actor, signature, parts, now).await?;
        attestation.push((Value::text("signature"), signature.to_value()));
    }
    let logid = store.next_id(cx, tenant, &Sequence::Log).await?;
    let draft = Draft {
        appended_at: now,
        payload_type: PAYLOAD_LOGEVENT.into(),
        key: Some(key.to_string()),
        revid: None,
        logid: Some(logid),
        page_id: None,
        body: Body::core(&content, &comment, &Value::map(attestation))
            .map_err(|e| IngestError::Store(format!("body: {e}")))?,
    };
    let (record, _) = append_projected(store, pipeline, cx, partition, draft, Budget::NONE).await?;
    Ok(record.header().offset)
}

async fn log_of(store: &PgIngest, cx: &mut PgCx, tenant: &str) -> Result<u64, IngestError> {
    store
        .partition(cx, tenant, "log")
        .await?
        .ok_or_else(|| IngestError::Store(format!("no `log` partition for `{tenant}`")))
}

/// Files `event` (see [`event()`]) in `tenant`'s `log` as `actor`, in the caller's unit of
/// work, projected inline, under a new identifier.
///
/// # Errors
///
/// The store's or a projection's, or a tenant without a `log` partition.
#[allow(clippy::too_many_arguments)]
pub async fn file(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    event: &serde_json::Value,
    actor: &str,
    reason: Option<&str>,
    now: u64,
) -> Result<Filed, IngestError> {
    let partition = log_of(store, cx, tenant).await?;
    let id = new_id()?;
    let offset = append(
        store,
        pipeline,
        cx,
        tenant,
        partition,
        &key(&id),
        event,
        actor,
        reason,
        None,
        now,
    )
    .await?;
    Ok(Filed {
        partition,
        offset,
        id,
    })
}

/// Files a request to award (25 §4.1; 0122 A17): the award's item ID is minted here, from
/// the tenant's ordinary sequence, and written into the request, so that every issuer
/// carries the request out under one ID and uploads one file. A request that is refused
/// leaves the number unused.
///
/// # Errors
///
/// As [`file()`].
#[allow(clippy::too_many_arguments)]
pub async fn file_award(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    ask: AwardAsk<'_>,
    actor: &str,
    reason: Option<&str>,
    now: u64,
) -> Result<(Filed, String), IngestError> {
    let n = store
        .next_id(cx, tenant, &Sequence::Entity("item".to_owned()))
        .await?;
    let award = format!("Q{n}");
    let event = event(
        "award",
        Some(ask.achievement),
        Some(&award),
        ask.request,
        now,
    );
    let filed = file(store, pipeline, cx, tenant, &event, actor, reason, now).await?;
    Ok((filed, award))
}

/// A refusal as its issuer composed it (25 §4.3).
#[derive(Debug, Clone, Copy)]
pub struct Refusing<'a> {
    /// The reason's code.
    pub code: &'a str,
    /// The event's `time`: the issuer's, where it signs, since it signs the event.
    pub time: u64,
    /// The comment.
    pub why: Option<&'a str>,
    /// The issuer's signature over the event [`refusal_event`] gives and the comment.
    pub signature: Option<&'a ClientSignature>,
}

/// Refuses the request `id`, at `offset`, as the issuer `actor`. The refusal is appended
/// only while the request is the newest record under its key, so a second refusal of one
/// request appends nothing (25 §4.3): `false` says it was answered already. A signature
/// is verified against the bytes appended, which are the issuer's: the server fills
/// nothing into them (0122 A18).
///
/// # Errors
///
/// `BadSignature`; the store's or a projection's; a tenant without a `log` partition.
#[allow(clippy::too_many_arguments)]
pub async fn refuse(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    id: &str,
    offset: u64,
    refusal: Refusing<'_>,
    actor: &str,
    now: u64,
) -> Result<bool, IngestError> {
    let partition = log_of(store, cx, tenant).await?;
    let key = key(id);
    match store.latest_for_key(cx, partition, &key).await? {
        Some((newest, _)) if newest == offset => {}
        _ => return Ok(false),
    }
    let event = refusal_event(partition, offset, refusal.code, refusal.time);
    append(
        store,
        pipeline,
        cx,
        tenant,
        partition,
        &key,
        &event,
        actor,
        refusal.why,
        refusal.signature,
        now,
    )
    .await?;
    Ok(true)
}

/// A refusal: its code and its comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `params.reason`.
    pub code: String,
    /// The refusal's comment.
    pub why: Option<String>,
}

/// A request as the log holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Where it is.
    pub filed: Filed,
    /// Who filed it, absent when erased or hidden.
    pub actor: Option<String>,
    /// When, in microseconds since the epoch: the event's own time.
    pub time: u64,
    /// Its public reason.
    pub reason: Option<String>,
    /// `params`: `act` and the achievement.
    pub params: serde_json::Value,
    /// `request`: the rest.
    pub request: serde_json::Value,
    /// The refusal that answers it, if one does.
    pub refusal: Option<Refusal>,
}

/// What one record under a request key is.
enum Read {
    Request(Box<Entry>),
    Refusal(u64, Refusal),
}

fn read(partition: u64, offset: u64, record: &Record) -> Result<Option<Read>, String> {
    if record.header().payload_type != PAYLOAD_LOGEVENT {
        return Ok(None);
    }
    let Some(event) = content(record)?
        .map(|v| v.to_json().map_err(|e| e.to_string()))
        .transpose()?
    else {
        return Ok(None);
    };
    let text = |k: &str| event.get(k).and_then(serde_json::Value::as_str);
    if text("type") != Some("credential") {
        return Ok(None);
    }
    Ok(match text("action") {
        Some("request") => {
            let id = record
                .header()
                .key
                .as_deref()
                .and_then(|k| k.strip_prefix(PREFIX))
                .unwrap_or_default()
                .to_string();
            Some(Read::Request(Box::new(Entry {
                filed: Filed {
                    partition,
                    offset,
                    id,
                },
                actor: attested(record).actor,
                time: event
                    .get("time")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                reason: comment(record),
                params: event.get("params").cloned().unwrap_or_default(),
                request: event.get("request").cloned().unwrap_or_default(),
                refusal: None,
            })))
        }
        Some("refuse") => event
            .get("target")
            .and_then(|t| t.get("offset"))
            .and_then(serde_json::Value::as_u64)
            .map(|target| {
                Read::Refusal(
                    target,
                    Refusal {
                        code: event
                            .get("params")
                            .and_then(|p| p.get("reason"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        why: comment(record),
                    },
                )
            }),
        _ => None,
    })
}

/// Every request of `tenant`, oldest first, each with the refusal that answers it. Read
/// from the log, so that it is current however far the projections are behind. Whether
/// an award carries a request out is for the caller to look up (the module's notes).
///
/// # Errors
///
/// The database's, or an undecodable record.
pub async fn list<C: GenericClient>(client: &C, tenant: &str) -> Result<Vec<Entry>, String> {
    let Some(partition) =
        scatter_log_postgres::registry::find(client.client(), Some(tenant), "log")
            .await
            .map_err(|e| e.to_string())?
            .map(|r| r.partition)
    else {
        return Ok(Vec::new());
    };
    let rows = scatter_log_postgres::reads::by_key_prefix(client.client(), partition, PREFIX)
        .await
        .map_err(|e| e.to_string())?;
    let mut entries: Vec<Entry> = Vec::new();
    let mut refusals = Vec::new();
    for (offset, record, _) in rows {
        match read(partition, offset, &record)? {
            Some(Read::Request(entry)) => entries.push(*entry),
            Some(Read::Refusal(target, refusal)) => refusals.push((target, refusal)),
            None => {}
        }
    }
    for (target, refusal) in refusals {
        if let Some(e) = entries.iter_mut().find(|e| e.filed.offset == target)
            && e.refusal.is_none()
        {
            e.refusal = Some(refusal);
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0122 §8, A16; 25 §4.1: `params` hold `act` and the achievement and `request` the
    // rest; the key's `n` is random, 128 bits in z-base-32.
    #[test]
    fn a_request_is_an_event_under_a_random_key() {
        let request =
            json!({"holder": "Jane Doe", "name": "Jane Q. Doe", "name_source": "linkedin"});
        let e = event("award", Some("Q12"), Some("Q1234"), &request, 7);
        assert_eq!(
            (e["type"].as_str(), e["action"].as_str()),
            (Some("credential"), Some("request"))
        );
        assert_eq!(
            e["params"],
            json!({"act": "award", "achievement": "Q12", "award": "Q1234"})
        );
        assert_eq!(e["request"], request);
        assert!(e["params"].get("holder").is_none());

        let (a, b) = (new_id().unwrap(), new_id().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.len(), 26);
        assert_eq!(key(&a), format!("credential:{a}"));
    }

    // 0122 §9; 25 §4.3: a refusal's target is the request and its reason a code.
    #[test]
    fn a_refusal_names_its_request() {
        let e = refusal_event(9, 41, "ts-credential-name", 8);
        assert_eq!(e["action"], "refuse");
        assert_eq!(
            e["target"],
            json!({"kind": "record", "partition": 9, "offset": 41})
        );
        assert_eq!(e["params"]["reason"], "ts-credential-name");
    }
}
