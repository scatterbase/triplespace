//! The write path (0013 §7; 0015 §1–2): one record-shaped operation becomes one record.
//!
//! The partition is the operation's: a mirror operation goes to the provider's
//! `mirror/{slug}` (an instance partition), a page's statements to the tenant's `pages`,
//! everything else to the tenant's `local`. The key is the subject, or for a keyed entity
//! its surrogate, minted and recorded in the instance `log` the first time (0009 §7). The
//! page ID is the key's, or a fresh one; the revision ID is the tenant's next, or for a
//! mirror record the provider-ranged upstream revision (0015 §2). After the append, the
//! synchronous projections run on the record inside the same unit of work.

use std::collections::BTreeMap;

use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::record::{Record, global_id};
use scatter_log::store::Draft;
use scatter_projection::{Budget, Inline, Pipeline};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{
    Graph, Operation, Problem, can_name_an_entity, deterministic_statement_id_for,
};
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::hash::Hasher;
use scatter_wikibase_model::id::{EntityId, StatementId, Subject};
use scatter_wikibase_model::statement::Statement;

use crate::IngestError;
use crate::store::{IngestStore, Sequence};
use scatter_wikibase_ids::TriplespaceId as _;

/// The change-set payload type.
pub const PAYLOAD_CHANGESET: &str = "scatter:v0/changeset";
/// The surrogate mapping payload type (0009 §7; payloads.md §3.4).
pub const PAYLOAD_KEYED_SURROGATE: &str = "scatter:v0/keyed-surrogate";

/// Who is responsible for a record (payloads.md §2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attestation {
    /// The actor key, `local:42`; ignored when `hidden`.
    pub actor: String,
    /// The job whose run writes the record.
    pub job: Option<u64>,
    /// Change tags.
    pub tags: Vec<String>,
    /// The actor is unknown because the source hid it: the part names no actor and
    /// carries the `hidden` marker instead (0007 §5; 0035 A14).
    pub hidden: bool,
    /// Values the appending transaction minted, which the client neither submitted nor
    /// signed over: a thread's title and talk page IDs (14 §1.5). Emitted after the
    /// common fields, in order.
    pub minted: Vec<(String, MintedValue)>,
}

/// A value the appending transaction minted into an attestation map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MintedValue {
    /// A text, such as a title.
    Text(String),
    /// An ID, such as a page ID.
    Id(u64),
    /// A list of IDs, in order.
    Ids(Vec<u64>),
}

impl MintedValue {
    fn to_value(&self) -> Value {
        match self {
            MintedValue::Text(t) => Value::text(t),
            MintedValue::Id(n) => Value::Int(i128::from(*n)),
            MintedValue::Ids(ns) => {
                Value::Array(ns.iter().map(|n| Value::Int(i128::from(*n))).collect())
            }
        }
    }
}

impl Attestation {
    /// An interactive edit by an actor.
    #[must_use]
    pub fn by(actor: &str) -> Self {
        Self {
            actor: actor.to_string(),
            job: None,
            tags: Vec::new(),
            hidden: false,
            minted: Vec::new(),
        }
    }

    /// The same attestation with another actor, or none and the `hidden` marker.
    #[must_use]
    pub fn as_actor(&self, actor: Option<&str>) -> Self {
        Self {
            actor: actor.unwrap_or_default().to_string(),
            hidden: actor.is_none(),
            ..self.clone()
        }
    }

    /// The same attestation under a job.
    #[must_use]
    pub fn with_job(&self, job: Option<u64>) -> Self {
        Self {
            job,
            ..self.clone()
        }
    }

    /// The attestation part's value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut pairs = if self.hidden {
            vec![(Value::text("hidden"), Value::Bool(true))]
        } else {
            vec![(Value::text("actor"), Value::text(&self.actor))]
        };
        if let Some(j) = self.job {
            pairs.push((Value::text("job"), Value::Int(i128::from(j))));
        }
        if !self.tags.is_empty() {
            pairs.push((
                Value::text("tags"),
                Value::Array(self.tags.iter().map(|t| Value::text(t)).collect()),
            ));
        }
        for (k, v) in &self.minted {
            pairs.push((Value::text(k), v.to_value()));
        }
        Value::map(pairs)
    }
}

/// A client signature submitted with a write (01 §2.4; 0015 §1): the actor's own key
/// over the content and comment parts of the one record the write appends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSignature {
    /// The key ID.
    pub key: String,
    /// The algorithm, `ed25519`.
    pub alg: String,
    /// The signature, 64 bytes for `ed25519`.
    pub sig: Vec<u8>,
}

impl ClientSignature {
    /// The attestation's `signature` field: `{key, alg, sig}`.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::map(vec![
            (Value::text("key"), Value::text(&self.key)),
            (Value::text("alg"), Value::text(&self.alg)),
            (Value::text("sig"), Value::Bytes(self.sig.clone())),
        ])
    }
}

/// The two parts of a record a client signature covers (01 §2.4).
#[derive(Debug, Clone, Copy)]
pub struct Parts<'a> {
    /// The content part.
    pub content: &'a Value,
    /// The comment part.
    pub comment: &'a Value,
}

/// Verifies a client signature against the canonical bytes of the parts about to be
/// appended, as `actor`'s own key in force at the time the record takes, `now` being the
/// time asked for ([`IngestStore::time`]; 01 §2.4; 0015 §1): for any record a client
/// composed, an entity write's or a log event's (0122 A18). The caller holds the partition,
/// and then adds the signature's [`ClientSignature::to_value`] to the attestation as
/// `signature`.
///
/// # Errors
///
/// `BadSignature`, naming the bytes the signature had to cover, so that the caller can
/// compare them with what it signed; the store's.
pub async fn verify_client_signature<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    actor: &str,
    signature: &ClientSignature,
    parts: Parts<'_>,
    now: u64,
) -> Result<(), IngestError> {
    let content = scatter_log::cbor::encode(parts.content).map_err(|e| e.to_string())?;
    let comment = scatter_log::cbor::encode(parts.comment).map_err(|e| e.to_string())?;
    let preimage = scatter_log::hash::signature_preimage(&content, &comment);
    match store
        .verify_signature(cx, tenant, actor, signature, &preimage, now)
        .await
    {
        Ok(()) => Ok(()),
        Err(IngestError::BadSignature { reason, .. }) => Err(IngestError::BadSignature {
            reason,
            content,
            comment,
        }),
        Err(e) => Err(e),
    }
}

/// The attestation part of a record a request writes. An unsigned request's is its
/// attestation as it stands. A signed one's is verified first, against the canonical
/// bytes of `content` and `comment`, the parts about to be appended, by the store's
/// [`IngestStore::verify_signature`]; the part then carries the `signature` field. So a
/// signature that reaches the log has been checked against the bytes beside it, and a
/// value the server filled into either part makes the signature fail rather than be
/// stored over bytes the client never saw (01 §2.4).
async fn attestation_part<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    request: &Request,
    content: &Value,
    comment: &Value,
) -> Result<Value, IngestError> {
    // 0015 §1; 0024 §4
    let Some(signature) = &request.signature else {
        return Ok(request.attestation.to_value());
    };
    if request.attestation.hidden || request.attestation.actor.is_empty() {
        return Err(IngestError::bad_signature("a signed write names its actor"));
    }
    verify_client_signature(
        store,
        cx,
        &request.tenant,
        &request.attestation.actor,
        signature,
        Parts { content, comment },
        request.now,
    )
    .await?;
    let Value::Map(mut pairs) = request.attestation.to_value() else {
        return Err(IngestError::Store("an attestation is a map".into()));
    };
    pairs.push((Value::text("signature"), signature.to_value()));
    Ok(Value::map(pairs))
}

/// A block write appends many records, and a client signature covers one: a signed
/// request is refused there rather than written unsigned.
fn refuse_signed(request: &Request) -> Result<(), IngestError> {
    if request.signature.is_some() {
        return Err(IngestError::bad_signature(
            "a signature covers one record, and this write appends a block",
        ));
    }
    Ok(())
}

/// What a write asks for beyond the operation.
#[derive(Debug, Clone)]
pub struct Request {
    /// The tenant whose write it is.
    pub tenant: String,
    /// Who is responsible.
    pub attestation: Attestation,
    /// The edit summary.
    pub comment: Option<String>,
    /// The offset the editor last saw for the key (0006 §8); a newer record is a conflict.
    pub base_offset: Option<u64>,
    /// The key must have no record in the partition: what a base in a mirror's range
    /// asserts of the local partition (0006 §8, A45). Checked in the unit of work. On a
    /// `create` it also says that the ID was kept for it (07 §5.4), and was not drawn for
    /// this write.
    pub base_absent: bool,
    /// The writer's clock, µs since the epoch: the `appended_at` it asks for
    /// ([`IngestStore::time`]). What must equal the record's time is taken from the record.
    pub now: u64,
    /// The inline fan-out budget.
    pub budget: Budget,
    /// A revision ID the caller supplies in place of the tenant's sequence: an adopted
    /// revision's own, below the floor (0035 §3, A12).
    pub revid: Option<u64>,
    /// A log ID for a record that is also a log event, as a thread `create` or `move` is
    /// (16 §6.1); [`write_raw`] writes it into the header beside the revision ID.
    pub logid: Option<u64>,
    /// The client signature submitted with the write (01 §2.4): [`write_operation`],
    /// [`write_to`] and [`write_raw`] verify it against the record they append and store
    /// it in the attestation part; the block writes refuse a request that carries one.
    /// The records a write appends beside its own, a keyed entity's surrogate mapping
    /// among them, never carry it.
    pub signature: Option<ClientSignature>,
}

impl Request {
    /// A request at `now` by an actor, no base offset, the default budget.
    #[must_use]
    pub fn new(tenant: &str, attestation: Attestation, now: u64) -> Self {
        Self {
            tenant: tenant.to_string(),
            attestation,
            comment: None,
            base_offset: None,
            base_absent: false,
            now,
            budget: Budget::default(),
            revid: None,
            logid: None,
            signature: None,
        }
    }
}

/// What a write produced.
#[derive(Debug, Clone)]
pub struct Written {
    /// The partition written.
    pub partition: u64,
    /// The record.
    pub record: Record,
    /// What the inline projections did.
    pub inline: Inline,
}

impl Written {
    /// The record's offset.
    #[must_use]
    pub fn offset(&self) -> u64 {
        self.record.header().offset
    }
}

/// Where an operation is written: a mirror operation to its provider's mirror, a page's
/// statements to `pages`, everything else to `local`.
pub fn destination(op: &Operation, registry: &Registry) -> Result<Graph, IngestError> {
    if op.is_mirror() {
        let id = op.subject().and_then(|s| s.entity_id().cloned());
        let slug = match id {
            Some(id) if id.form() == IdForm::Foreign => registry
                .by_code(&id.as_str()[..2])
                .map(|p| p.slug.clone())
                .ok_or_else(|| IngestError::UnknownProvider(id.to_string()))?,
            Some(id) if id.form() == IdForm::Keyed => {
                // A source's entity (0078 §2) names its source by its prefix, in the
                // tenant's table of names (`registry`).
                if let Ok(f) = registry.parse_foreign_id(id.as_str())
                    && f.provider().source
                {
                    return Ok(Graph::Source(f.provider().slug.clone()));
                }
                // A key-mapped put names its provider only through `upstream_id`'s
                // owner, which the caller knows; the mirror graph is given by the job.
                return Err(IngestError::Adapter(format!(
                    "a mirror operation on `{id}` needs its graph named by the job (write_to)"
                )));
            }
            other => {
                return Err(IngestError::Adapter(format!(
                    "a mirror operation without a foreign subject: {other:?}"
                )));
            }
        };
        return Ok(Graph::Mirror(slug));
    }
    match op.subject() {
        Some(Subject::Page(_)) => Ok(Graph::Pages),
        _ => Ok(Graph::Local),
    }
}

/// Appends a draft and runs the synchronous projections on the record it became, inside
/// the unit of work: every record the write side produces goes through this, so the
/// `view` tables are current when the unit commits (0013 §7).
pub async fn append_projected<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    partition: u64,
    draft: Draft,
    budget: Budget,
) -> Result<(Record, Inline), IngestError> {
    let (_, record) = store.append_sealed(cx, partition, draft).await?;
    let inline = pipeline.apply_inline(store, cx, &record, budget).await?;
    Ok((record, inline))
}

/// The type and key of an entity whose header key is a surrogate: a keyed one's (0009 §7). A
/// source's entity is in the colon shape but needs no surrogate (0078 §2): its key is
/// its ID, as `WDQ42`'s is; `registry` is the tenant's table of names that says so. An ID
/// whose prefix is no keyed type's and no source's has no numbers to be given one of, and is
/// refused (0009 A20).
fn numbered<'i>(
    id: &'i EntityId,
    registry: &Registry,
) -> Result<Option<(&'i str, &'i str)>, Problem> {
    if id.form() != IdForm::Keyed || registry.parse_foreign_id(id.as_str()).is_ok() {
        return Ok(None);
    }
    can_name_an_entity(id, registry)?;
    Ok(id.keyed_parts())
}

/// The instance's `log`, which holds the surrogate mapping.
async fn instance_log<S: IngestStore>(store: &S, cx: &mut S::Cx) -> Result<u64, IngestError> {
    store
        .partition(cx, "", "log")
        .await?
        .ok_or_else(|| IngestError::NoPartition {
            tenant: String::new(),
            graph: "log".into(),
        })
}

/// Keeps others from numbering a keyed entity until the unit of work ends, where one of
/// `ids` has no surrogate yet. A unit of work that appends before it comes to the entity
/// calls this first: its records are all dated by its first append (03 §2.1), and a number
/// that another recorded in between would be later than what is written under it. One that
/// no entity can have is passed over: the write of it is what says so.
///
/// # Errors
///
/// When the store fails.
pub async fn hold_numbers<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    ids: &[&EntityId],
    registry: &Registry,
) -> Result<(), IngestError> {
    for id in ids {
        if let Ok(Some((keyed_type, key))) = numbered(id, registry)
            && store.surrogate(cx, keyed_type, key).await?.is_none()
        {
            let log = instance_log(store, cx).await?;
            return store.lock_partition(cx, log).await;
        }
    }
    Ok(())
}

/// The header key of a subject: the entity ID, or a keyed entity's surrogate, minted and
/// recorded in the instance `log` when it has none yet. The mapping record is projected
/// inline, so the resolution projection finds the surrogate in the same unit of work.
pub async fn key_for<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    id: &EntityId,
    attestation: &Attestation,
    now: u64,
    registry: &Registry,
) -> Result<String, IngestError> {
    let Some((keyed_type, key)) =
        numbered(id, registry).map_err(|p| IngestError::Invalid(vec![p]))?
    else {
        return Ok(id.as_str().to_string());
    };
    if let Some(n) = store.surrogate(cx, keyed_type, key).await? {
        return Ok(format!("{keyed_type}#{n}"));
    }
    // Asked again once nobody else can be numbering it.
    let log = instance_log(store, cx).await?;
    store.lock_partition(cx, log).await?;
    if let Some(n) = store.surrogate(cx, keyed_type, key).await? {
        return Ok(format!("{keyed_type}#{n}"));
    }
    let n = store
        .next_id(cx, "", &Sequence::Surrogate(keyed_type.to_string()))
        .await?;
    let surrogate = format!("{keyed_type}#{n}");
    let content = serde_json::json!({"keyed_type": keyed_type, "surrogate": n, "key": key});
    let logid = store.next_id(cx, "", &Sequence::Log).await?;
    let draft = Draft {
        appended_at: now,
        payload_type: PAYLOAD_KEYED_SURROGATE.into(),
        key: Some(surrogate.clone()),
        revid: None,
        logid: Some(logid),
        page_id: None,
        body: Body::core(
            &Value::from_json(&content),
            &Value::Null,
            &attestation.to_value(),
        )
        .map_err(|e| e.to_string())?,
    };
    append_projected(store, pipeline, cx, log, draft, Budget::NONE).await?;
    Ok(surrogate)
}

/// Writes one record-shaped operation to the partition [`destination`] names, then runs
/// the synchronous projections on it.
pub async fn write_operation<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    request: &Request,
    op: &Operation,
    registry: &Registry,
) -> Result<Written, IngestError> {
    let graph = destination(op, registry)?;
    write_to(store, pipeline, cx, request, op, &graph, registry).await
}

/// Writes one record-shaped operation to a named graph: the tenant's for `local` and
/// `pages`, the instance's for a mirror.
#[allow(clippy::too_many_lines)]
pub async fn write_to<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    request: &Request,
    op: &Operation,
    graph: &Graph,
    registry: &Registry,
) -> Result<Written, IngestError> {
    if !op.is_record_shape() {
        return Err(IngestError::Adapter(format!(
            "`{}` is not a record shape; resolve it first",
            op.name()
        )));
    }
    let owner = match graph {
        Graph::Mirror(_) => "",
        Graph::Local | Graph::Pages | Graph::Source(_) => request.tenant.as_str(),
    };
    let partition = store
        .partition(cx, owner, &graph.name())
        .await?
        .ok_or_else(|| IngestError::NoPartition {
            tenant: owner.to_string(),
            graph: graph.name(),
        })?;
    let subject = op
        .subject()
        .ok_or_else(|| IngestError::Adapter(format!("`{}` has no subject", op.name())))?;
    // A held key of a mirror or a source is not written (01 §5.4; 0006 A66; 0126 A64). The
    // partition is locked first, so that a takedown is seen here or waits for this write
    // and erases it.
    let mirror = graph.is_mirror();
    if mirror {
        store.lock_partition(cx, partition).await?;
        if let Subject::Entity(id) = &subject
            && !store
                .held(cx, partition, &[id.as_str().to_string()])
                .await?
                .is_empty()
        {
            return Err(IngestError::Held(id.as_str().to_string()));
        }
    }
    let key = match &subject {
        Subject::Entity(id) => {
            key_for(
                store,
                pipeline,
                cx,
                id,
                &request.attestation,
                request.now,
                registry,
            )
            .await?
        }
        Subject::Page(p) => p.to_string(),
    };
    // Locked before the base is checked and any ID is taken (01 §2.5, §7; 0015 A78): a
    // revision ID drawn outside the lock could be appended after a higher one, and two
    // first writes of a key could each give it a page ID.
    if !mirror {
        store.lock_partition(cx, partition).await?;
    }
    // The base check (0006 §8, A45), and an overwrite's base (0002 §8.2, A50).
    let base = match overwrite_base(store, cx, partition, &key, op).await? {
        Some(base) => base,
        None => Base::of(request),
    };
    check_base(store, cx, partition, &key, base).await?;
    // An override is checked by whether its statement is still there (0006 §8, A45).
    if let Operation::Override {
        id: Some(id),
        statement,
        ..
    } = op
    {
        check_override(store, cx, &request.tenant, id, statement).await?;
    }
    // The page ID: a mirrored entity's, from the upstream page ID its content carries;
    // else the key's, the adoption's, or a fresh one (0015 §2, A64; 0035 §4).
    // A provider without page or revision IDs takes this record's offset (0015 A66): the
    // partition's size, since one load of a mirror runs at a time (0011 A37).
    let offset_ids = offset_ids(graph, registry)?;
    let offset = match offset_ids {
        Some(_) => Some(store.partition_size(cx, partition).await?),
        None => None,
    };
    let computed = match &offset_ids {
        Some(ids) if ids.pages => ids.computed(&key).transpose()?,
        _ => None,
    };
    let page_id = if let Some(p) = ranged_page_id(graph, op, registry)? {
        p
    } else {
        let drawn = drawn_number(graph, op, request);
        let (held, floor) = match &drawn {
            Some((t, _)) => {
                store
                    .page_id_and_floor(cx, &request.tenant, &key, t)
                    .await?
            }
            None => (store.page_id_of(cx, &request.tenant, &key).await?, 0),
        };
        let stale = drawn.is_some_and(|(_, n)| n <= floor);
        if stale || held.is_some() && is_local_create(graph, op) {
            return Err(number_taken(store, cx, partition, key).await?);
        }
        match (held, op, &offset_ids, offset) {
            (Some(p), ..) => p,
            (_, Operation::Adopt { source_pageid, .. }, _, _) => *source_pageid,
            (_, _, Some(_), _) if computed.is_some() => computed.unwrap_or_default(),
            (_, _, Some(ids), Some(at)) if ids.pages => page_at_offset(ids.number, at)?,
            _ => crate::store::fresh_page_id(store, cx, owner).await?,
        }
    };
    // The revision ID (0013 §6; 0015 §2).
    let revid = match graph {
        Graph::Mirror(_) | Graph::Source(_) => match upstream_revid(graph, op, registry)? {
            Some(r) => Some(r),
            None => match (&offset_ids, offset) {
                (Some(ids), Some(at)) if ids.revisions => Some(at_offset(ids.number, at)?),
                _ => None,
            },
        },
        Graph::Local | Graph::Pages => match request.revid {
            Some(n) => Some(n),
            None => Some(store.next_id(cx, owner, &Sequence::Revision).await?),
        },
    };
    let (op, content) = content_of(op, &subject)?;
    let comment = request.comment.as_deref().map_or(Value::Null, Value::text);
    let attestation = attestation_part(store, cx, request, &content, &comment).await?;
    let draft = draft_of(
        store,
        request,
        op,
        &content,
        &attestation,
        key,
        page_id,
        revid,
    )?;
    let (record, inline) =
        append_projected(store, pipeline, cx, partition, draft, request.budget).await?;
    Ok(Written {
        partition,
        record,
        inline,
    })
}

/// Whether an operation replaces an entity wholesale: an `add` with `overwrite`, which a
/// `create-or-add` that matched becomes (0002 §8.2).
#[must_use]
pub fn is_overwrite(op: &Operation) -> bool {
    matches!(
        op,
        Operation::Add {
            overwrite: true,
            ..
        }
    )
}

/// What a write asserts about its key's records in the partition (0006 §8).
#[derive(Debug, Clone, Copy)]
struct Base {
    /// No record newer than this offset.
    offset: Option<u64>,
    /// No record at all.
    absent: bool,
}

impl Base {
    fn of(request: &Request) -> Self {
        Self {
            offset: request.base_offset,
            absent: request.base_absent,
        }
    }
}

/// The base check of a write to a key (01 §7; implements 0006 §8 (A71)), inside the unit of
/// work, whose lock on the partition the caller has taken, so that no record appended
/// after the check and before the write goes unseen. A newer record than the base, or with
/// `absent` any record, is a conflict. Without a base there is nothing to check.
async fn check_base<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    partition: u64,
    key: &str,
    base: Base,
) -> Result<(), IngestError> {
    if base.offset.is_none() && !base.absent {
        return Ok(());
    }
    let Some((latest, _)) = store.latest_for_key(cx, partition, key).await? else {
        return Ok(());
    };
    match base.offset {
        Some(offset) if latest > offset => Err(IngestError::Conflict {
            key: key.to_string(),
            base: offset,
            latest,
        }),
        None if base.absent => Err(IngestError::Conflict {
            key: key.to_string(),
            base: 0,
            latest,
        }),
        _ => Ok(()),
    }
}

/// Whether an operation makes a local entity, whose number the caller drew before it took
/// the partition's lock.
fn is_local_create(graph: &Graph, op: &Operation) -> bool {
    *graph == Graph::Local && matches!(op, Operation::Create { .. })
}

/// The type and the number of an entity that a local `create` makes, where the number was
/// drawn for this write: it is the source's if an adoption has raised the floors past it
/// since ([`IngestStore::entity_floor`]). One under an ID that was kept for it
/// ([`Request::base_absent`]) is not among them: an adoption sees what is kept.
fn drawn_number(graph: &Graph, op: &Operation, request: &Request) -> Option<(String, u64)> {
    if !is_local_create(graph, op) || request.base_absent {
        return None;
    }
    let Some(Subject::Entity(id)) = op.subject() else {
        return None;
    };
    Some((id.implied_entity_type()?.to_owned(), id.numeric_id()?))
}

/// The refusal of a local `create` whose number is the source's: an adoption began between
/// the drawing of the number and this write, and raised the sequence past it, whether or not
/// it has written the source's entity yet (0035 §4, A20). The next one drawn is free.
async fn number_taken<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    partition: u64,
    key: String,
) -> Result<IngestError, IngestError> {
    let latest = store
        .latest_for_key(cx, partition, &key)
        .await?
        .map_or(0, |(latest, _)| latest);
    Ok(IngestError::Conflict {
        key,
        base: 0,
        latest,
    })
}

/// The base an `overwrite` is checked with (0002 §8.2, A51): its `baserevid`, which it
/// must carry, decoded as 01 §2.5 does. A revision in a mirror's range asserts that the
/// entity has no local record, as any such base does (0006 §8); one in the local range
/// names the local record it replaces. `None` for any other operation.
async fn overwrite_base<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    partition: u64,
    key: &str,
    op: &Operation,
) -> Result<Option<Base>, IngestError> {
    let Operation::Add {
        overwrite: true,
        baserevid,
        ..
    } = op
    else {
        return Ok(None);
    };
    let Some(revid) = *baserevid else {
        return Err(IngestError::Invalid(vec![Problem::OverwriteNeedsBase]));
    };
    // Local revision IDs are below 2^40; a provider's range is above (18 §1.3).
    if revid >> 40 != 0 {
        return Ok(Some(Base {
            offset: None,
            absent: true,
        }));
    }
    let offset = store
        .offset_of_revid(cx, partition, key, revid)
        .await?
        .ok_or(IngestError::Invalid(vec![Problem::NoSuchRevision(revid)]))?;
    Ok(Some(Base {
        offset: Some(offset),
        absent: false,
    }))
}

/// The check of an `override` (0006 §8, A45): the statement it names must still be held
/// by a graph of its entity, mirrored or projected, whatever revision that graph is at.
async fn check_override<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    id: &EntityId,
    statement: &StatementId,
) -> Result<(), IngestError> {
    if store
        .projected_statement(cx, tenant, id, statement.as_str())
        .await?
    {
        return Ok(());
    }
    for (graph, offset) in store.sources_of(cx, tenant, id).await? {
        let owner = if graph.starts_with("mirror/") {
            ""
        } else {
            tenant
        };
        let Some(partition) = store.partition(cx, owner, &graph).await? else {
            continue;
        };
        if let Some(held) = crate::sync::operation_at(store, cx, partition, offset).await?
            && held.statements().any(|s| s.id.as_ref() == Some(statement))
        {
            return Ok(());
        }
    }
    Err(IngestError::Invalid(vec![Problem::NoSuchStatement(
        statement.clone(),
    )]))
}

/// A block entry's subject, key, the page ID it brings for a key that has none, and
/// whether that page ID is derived from its content (0015 A64).
type Keyed = (Option<Subject>, Option<String>, Option<u64>, bool);

/// The page ID of a mirror or source record whose content carries the upstream page ID:
/// the provider's range at that page ID, with no lookup and no allocation (0015 §2, A64).
/// `None` for a keyed subject, whose key outlives any one upstream page, and for an
/// operation that carries no upstream page ID: those take the key's page ID as before.
fn ranged_page_id(
    graph: &Graph,
    op: &Operation,
    registry: &Registry,
) -> Result<Option<u64>, IngestError> {
    let (Graph::Mirror(slug) | Graph::Source(slug)) = graph else {
        return Ok(None);
    };
    if let Some(Subject::Entity(id)) = op.subject()
        && id.form() == IdForm::Keyed
    {
        return Ok(None);
    }
    let pageid = match op {
        Operation::Put { upstream, .. } | Operation::Tombstone { upstream, .. } => upstream.pageid,
        Operation::Redirect {
            upstream: Some(u), ..
        } => u.pageid,
        _ => None,
    };
    let Some(n) = pageid else {
        return Ok(None);
    };
    let provider = registry
        .by_slug(slug)
        .ok_or_else(|| IngestError::UnknownProvider(slug.clone()))?;
    // A provider that publishes no page IDs takes offsets, never a page ID a record
    // happens to carry, so that the two never share its range (0015 A66).
    if !provider.page_ids {
        return Ok(None);
    }
    global_id(u64::from(provider.number), n)
        .map(Some)
        .ok_or_else(|| IngestError::Adapter(format!("upstream page ID {n} is out of range")))
}

/// What of a mirror or source record's IDs comes from its offset (0015 A50, A66): those of
/// a provider that publishes no page IDs, or no revision IDs, which take
/// `number << 40 | offset` instead. `None` for any other graph or provider.
#[derive(Debug, Clone)]
struct OffsetIds {
    number: u64,
    /// The provider's code, which a key starts with (`OA` in `OAW42`).
    code: String,
    /// Its types, whose `page_id_slot` computes a key's page ID from its numeric upstream
    /// ID instead of an offset (0015 A69).
    types: Vec<scatter_providers::EntityType>,
    /// A new key's page ID is its first record's offset.
    pages: bool,
    /// Every record's revision ID is its offset.
    revisions: bool,
}

fn offset_ids(graph: &Graph, registry: &Registry) -> Result<Option<OffsetIds>, IngestError> {
    let (Graph::Mirror(slug) | Graph::Source(slug)) = graph else {
        return Ok(None);
    };
    let provider = registry
        .by_slug(slug)
        .ok_or_else(|| IngestError::UnknownProvider(slug.clone()))?;
    let ids = OffsetIds {
        number: u64::from(provider.number),
        code: provider.code.clone(),
        types: provider.types.clone(),
        pages: !provider.page_ids,
        revisions: !provider.revision_ids,
    };
    Ok((ids.pages || ids.revisions).then_some(ids))
}

impl OffsetIds {
    /// A new key's page ID computed from its upstream number, where its type has a slot
    /// (0015 A69): `None` where it takes an offset.
    fn computed(&self, key: &str) -> Option<Result<u64, IngestError>> {
        let rest = key.strip_prefix(self.code.as_str())?;
        let mut chars = rest.chars();
        let code = chars.next()?;
        let t = self.types.iter().find(|t| t.code == code)?;
        Some(match t.computed_page(chars.as_str())? {
            Ok(n) => at_offset(self.number, n),
            Err(_) => Err(IngestError::Adapter(format!(
                "`{key}`: its number does not fit its type's page slot (0015 A69)"
            ))),
        })
    }
}

/// `number << 40 | offset`, an ID in a provider's range from a record's offset.
fn at_offset(number: u64, offset: u64) -> Result<u64, IngestError> {
    global_id(number, offset).ok_or_else(|| {
        IngestError::Adapter(format!("offset {offset} is out of a provider's range"))
    })
}

/// `number << 40 | offset` as a key's page ID: the offset must stay below the computed
/// half of the range, 2^39, so that it never gives a page a slotted type computes (01 §2.5;
/// 0015 A69, A75). A revision ID from an offset has the whole 40 bits.
fn page_at_offset(number: u64, offset: u64) -> Result<u64, IngestError> {
    if offset >= scatter_providers::COMPUTED_PAGE {
        return Err(IngestError::Adapter(format!(
            "offset {offset} is past the page IDs offsets may take (2^39)"
        )));
    }
    at_offset(number, offset)
}

/// The revision ID of a mirror or source record: the provider's range, at the upstream
/// revision the operation carries (0013 §6; 0015 §2).
fn upstream_revid(
    graph: &Graph,
    op: &Operation,
    registry: &Registry,
) -> Result<Option<u64>, IngestError> {
    let (Graph::Mirror(slug) | Graph::Source(slug)) = graph else {
        return Ok(None);
    };
    let provider = registry
        .by_slug(slug)
        .ok_or_else(|| IngestError::UnknownProvider(slug.clone()))?;
    let upstream = match op {
        Operation::Put { upstream, .. } | Operation::Tombstone { upstream, .. } => upstream.revid,
        Operation::Redirect {
            upstream: Some(u), ..
        } => u.revid,
        _ => None,
    };
    upstream
        .map(|n| {
            global_id(u64::from(provider.number), n).ok_or_else(|| {
                IngestError::Adapter(format!("upstream revision {n} is out of range"))
            })
        })
        .transpose()
}

/// An operation as its record holds it, and the content part's value. Local statements
/// without a GUID get one here, as Wikibase assigns them on save; deterministic, so the
/// same statement re-added gets the same ID (0002 §8.4).
fn content_of(op: &Operation, subject: &Subject) -> Result<(Operation, Value), IngestError> {
    let op = with_statement_ids(op, subject);
    let content = serde_json::to_value(&op).map_err(|e| e.to_string())?;
    Ok((op, Value::from_json_owned(content)))
}

/// The draft of a change-set record, its key, page ID and revision ID settled, the
/// operation handed to the store's projections once encoded ([`IngestStore::encoded`]).
/// `attestation` is the attestation part's value: [`attestation_part`]'s for a write of
/// one record, the request's own in a block.
#[allow(clippy::too_many_arguments)]
fn draft_of<S: IngestStore>(
    store: &S,
    request: &Request,
    op: Operation,
    content: &Value,
    attestation: &Value,
    key: String,
    page_id: u64,
    revid: Option<u64>,
) -> Result<Draft, IngestError> {
    let comment = request.comment.as_deref().map_or(Value::Null, Value::text);
    let draft = Draft {
        appended_at: request.now,
        payload_type: PAYLOAD_CHANGESET.into(),
        key: Some(key),
        revid,
        logid: None,
        page_id: Some(page_id),
        body: Body::core(content, &comment, attestation).map_err(|e| e.to_string())?,
    };
    store.encoded(&draft.body, op);
    Ok(draft)
}

/// Whether an entity is its own header key, as a block's subjects are ([`write_block`]):
/// any entity but a keyed one, whose key is its surrogate (0009 §7); a source's entity
/// is in the colon shape but is a foreign entity (0078 §2), and its own key.
fn is_own_key(id: &EntityId, registry: &Registry) -> bool {
    id.form() != IdForm::Keyed || registry.parse_foreign_id(id.as_str()).is_ok()
}

/// Whether an operation can be one of a block's ([`write_block`]): a record shape whose
/// subject is an entity that is its own key.
#[must_use]
pub fn is_block_operation(op: &Operation, registry: &Registry) -> bool {
    op.is_record_shape()
        && matches!(op.subject(), Some(Subject::Entity(id)) if is_own_key(&id, registry))
}

/// Writes a sync unit's operations to a mirror or source graph as one block (0013 A76):
/// what [`write_to`] writes for each, in order, with the lookups made once for the block,
/// the records appended together ([`IngestStore::append_many`]) and the synchronous
/// projections run over the block ([`Pipeline::apply_inline_many`]). Each operation's
/// subject is an entity that is its own key, no two the same, and the request carries no
/// base offset: a unit that is not so is written operation by operation. It is
/// [`write_many`] with one request for the block and those conditions asked of it.
///
/// # Errors
///
/// When an operation is not of that kind, a lookup or the append fails, or a projection
/// fails.
#[allow(clippy::too_many_arguments)]
pub async fn write_block<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    request: &Request,
    partition: u64,
    ops: &[Operation],
    graph: &Graph,
    registry: &Registry,
) -> Result<Vec<Record>, IngestError> {
    if !matches!(graph, Graph::Mirror(_) | Graph::Source(_)) {
        return Err(IngestError::Adapter(
            "a sync's block is written to a mirror or source graph".into(),
        ));
    }
    refuse_signed(request)?;
    let mut keys = std::collections::BTreeSet::new();
    for op in ops {
        match op.subject() {
            Some(Subject::Entity(id)) if op.is_record_shape() && is_own_key(&id, registry) => {
                if !keys.insert(id) {
                    return Err(IngestError::Adapter("a block names a subject twice".into()));
                }
            }
            _ => {
                return Err(IngestError::Adapter(format!(
                    "`{}` in a block needs an entity that is its own key",
                    op.name()
                )));
            }
        }
    }
    let entries: Vec<BlockEntry<'_>> = ops
        .iter()
        .map(|op| BlockEntry {
            request,
            payload: BlockPayload::Operation(op),
        })
        .collect();
    write_many(
        store,
        pipeline,
        cx,
        partition,
        graph,
        &entries,
        request.budget,
        registry,
    )
    .await
}

/// The most records [`write_many`] writes one at a time rather than as a block
/// (0013 A91): on an import of pages of so many revisions each, a block took as long as
/// writing them singly at five, longer below and less above.
pub const SMALL_BLOCK: usize = 4;

/// What one record of a block ([`write_many`]) is made from.
#[derive(Debug, Clone, Copy)]
pub enum BlockPayload<'a> {
    /// A record-shaped operation, as [`write_to`] takes.
    Operation(&'a Operation),
    /// A record whose payload the caller encoded, as [`write_raw`] takes.
    Raw(&'a RawRecord),
}

/// One record of a block ([`write_many`]): its payload, and the request that says who is
/// responsible for it, its comment and the revision ID it brings, if any. Each record has
/// its own, since an adoption or an import attributes every revision to its author.
#[derive(Debug, Clone, Copy)]
pub struct BlockEntry<'a> {
    /// The record's request. Its tenant is the block's; it carries no base offset.
    pub request: &'a Request,
    /// The record's payload.
    pub payload: BlockPayload<'a>,
}

/// One entry of a block with its key and IDs settled.
struct Settled<'a> {
    entry: BlockEntry<'a>,
    subject: Option<Subject>,
    key: String,
    page_id: u64,
    revid: Option<u64>,
}

/// Writes a block of records to one partition (0013 A87): what [`write_to`] writes for
/// each operation and [`write_raw`] for each caller-encoded record, in order, at
/// consecutive offsets, with the same keys, page IDs and revision IDs, the lookups and
/// the sequences taken once for the block, the records appended together
/// ([`IngestStore::append_many`]) and the synchronous projections run over blocks
/// ([`Pipeline::apply_inline_many`]).
///
/// `graph` is the partition's: a mirror or source graph, whose records carry their
/// upstream revision, or the tenant's `local` or `pages`, whose records carry the
/// revision ID their request brings or the tenant's next. A key gets the page ID it
/// has; one with none gets what its first record brings (an adoption's source page ID,
/// a raw record's) or the next of the sequence, in record order, and keeps it for the
/// rest of the block. A keyed entity's surrogate is looked up, or minted, before the
/// block is written ([`key_for`]).
///
/// A key may come more than once. The records are appended together all the same, and
/// the projections run over the block's stretches, one after another
/// ([`Pipeline::apply_inline_stretches`]; 0013 A89): a projection applied over a block
/// sees what the earlier projections wrote for the whole block, which for two records
/// of one key is not what it sees one record at a time, so a stretch ends before a
/// record whose key it holds unless every projection says the key may repeat.
///
/// A block makes no base-offset check (0006 §8): a write that has one is an
/// interactive one, written by itself.
///
/// No more than [`SMALL_BLOCK`] records are written one at a time, by [`write_to`] and
/// [`write_raw`], which write the same records.
///
/// # Errors
///
/// When the entries are not of one tenant, one carries a base offset or does not belong
/// to the graph, a lookup or the append fails, or a projection fails.
#[allow(clippy::too_many_arguments)]
pub async fn write_many<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    partition: u64,
    graph: &Graph,
    entries: &[BlockEntry<'_>],
    budget: Budget,
    registry: &Registry,
) -> Result<Vec<Record>, IngestError> {
    write_entries(
        store,
        pipeline,
        cx,
        partition,
        graph,
        entries,
        budget,
        Some(registry),
    )
    .await
}

/// [`write_many`] for a block of caller-encoded records alone, each with its request: a
/// job that writes no operations, an import's, has no table of providers to give, and
/// such records need none.
///
/// # Errors
///
/// As [`write_many`].
pub async fn write_raw_many<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    partition: u64,
    graph: &Graph,
    records: &[(Request, RawRecord)],
    budget: Budget,
) -> Result<Vec<Record>, IngestError> {
    let entries: Vec<BlockEntry<'_>> = records
        .iter()
        .map(|(request, raw)| BlockEntry {
            request,
            payload: BlockPayload::Raw(raw),
        })
        .collect();
    write_entries(
        store, pipeline, cx, partition, graph, &entries, budget, None,
    )
    .await
}

/// [`write_many`]; `registry` is the table of providers, which an operation's key and
/// upstream revision are read with and a caller-encoded record does without.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn write_entries<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    partition: u64,
    graph: &Graph,
    entries: &[BlockEntry<'_>],
    budget: Budget,
    registry: Option<&Registry>,
) -> Result<Vec<Record>, IngestError> {
    let providers = || {
        registry.ok_or_else(|| {
            IngestError::Adapter("an operation in a block of caller-encoded records".into())
        })
    };
    let Some(first) = entries.first() else {
        return Ok(Vec::new());
    };
    for entry in entries {
        refuse_signed(entry.request)?;
    }
    let tenant = first.request.tenant.as_str();
    let upstream = matches!(graph, Graph::Mirror(_) | Graph::Source(_));
    // A few records are written one at a time (0013 A91): what a block saves on each
    // record it spends again on itself (the lookups for the block, two `COPY`s), and
    // comes out ahead only past a handful.
    if entries.len() <= SMALL_BLOCK {
        let mut records = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.request.tenant != tenant {
                return Err(IngestError::Adapter(
                    "a block's records are one tenant's".into(),
                ));
            }
            if entry.request.base_offset.is_some() || entry.request.base_absent {
                return Err(IngestError::Adapter(
                    "a block's records carry no base offset".into(),
                ));
            }
            let mut request = entry.request.clone();
            request.budget = budget;
            let written = match entry.payload {
                BlockPayload::Operation(op) => {
                    write_to(store, pipeline, cx, &request, op, graph, providers()?).await?
                }
                BlockPayload::Raw(raw) => {
                    if upstream || raw.graph != graph.name() {
                        return Err(IngestError::Adapter(format!(
                            "a `{}` record of `{}` in a block of `{}`",
                            raw.payload_type,
                            raw.graph,
                            graph.name()
                        )));
                    }
                    write_raw(store, pipeline, cx, &request, raw.clone()).await?
                }
            };
            records.push(written.record);
        }
        return Ok(records);
    }
    let owner = match graph {
        Graph::Mirror(_) => "",
        Graph::Local | Graph::Pages | Graph::Source(_) => tenant,
    };
    let graph_name = graph.name();

    // Each entry's subject and key, the page ID it brings for a key that has none, and
    // whether that page ID is the record's own, derived from its content (0015 A64).
    let mut keyed: Vec<Keyed> = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.request.tenant != tenant {
            return Err(IngestError::Adapter(
                "a block's records are one tenant's".into(),
            ));
        }
        if entry.request.base_offset.is_some() || entry.request.base_absent {
            return Err(IngestError::Adapter(
                "a block's records carry no base offset".into(),
            ));
        }
        match entry.payload {
            BlockPayload::Operation(op) => {
                if is_overwrite(op) {
                    return Err(IngestError::Adapter(
                        "an `overwrite` is written alone, with its base check (0002 §8.2)".into(),
                    ));
                }
                if !op.is_record_shape() {
                    return Err(IngestError::Adapter(format!(
                        "`{}` is not a record shape; resolve it first",
                        op.name()
                    )));
                }
                let subject = op.subject().ok_or_else(|| {
                    IngestError::Adapter(format!("`{}` has no subject", op.name()))
                })?;
                let key = match &subject {
                    Subject::Entity(id) => {
                        key_for(
                            store,
                            pipeline,
                            cx,
                            id,
                            &entry.request.attestation,
                            entry.request.now,
                            providers()?,
                        )
                        .await?
                    }
                    Subject::Page(p) => p.to_string(),
                };
                let ranged = ranged_page_id(graph, op, providers()?)?;
                let brings = match op {
                    Operation::Adopt { source_pageid, .. } => Some(*source_pageid),
                    _ => ranged,
                };
                keyed.push((Some(subject), Some(key), brings, ranged.is_some()));
            }
            BlockPayload::Raw(raw) => {
                if upstream || raw.graph != graph_name {
                    return Err(IngestError::Adapter(format!(
                        "a `{}` record of `{}` in a block of `{graph_name}`",
                        raw.payload_type, raw.graph
                    )));
                }
                keyed.push((None, raw.key.clone(), raw.page_id, false));
            }
        }
    }

    // Locked before any ID is taken, as [`write_to`] does (0015 A78), so that the block's
    // IDs follow those of every record before it.
    store.lock_partition(cx, partition).await?;
    // Page IDs (0015 §2; 0035 §4): the key's; else what its first record in the block
    // brings; else the next ones, in record order, as one write at a time takes them.
    // A record whose page ID is derived from its content asks for nothing.
    let mut distinct: Vec<String> = keyed
        .iter()
        .filter(|(_, _, _, derived)| !derived)
        .filter_map(|(_, k, _, _)| k.clone())
        .collect();
    distinct.sort();
    distinct.dedup();
    let mut page_ids = store.page_ids_of(cx, tenant, &distinct).await?;
    let mut floors: BTreeMap<String, u64> = BTreeMap::new();
    for (entry, (_, key, _, _)) in entries.iter().zip(&keyed) {
        let (BlockPayload::Operation(op), Some(key)) = (entry.payload, key) else {
            continue;
        };
        let stale = match drawn_number(graph, op, entry.request) {
            Some((t, n)) => {
                if !floors.contains_key(&t) {
                    let floor = store.entity_floor(cx, tenant, &t).await?;
                    floors.insert(t.clone(), floor);
                }
                n <= floors[&t]
            }
            None => false,
        };
        if stale || is_local_create(graph, op) && page_ids.contains_key(key) {
            return Err(number_taken(store, cx, partition, key.clone()).await?);
        }
    }
    // A provider without page or revision IDs takes each record's offset: the block is
    // appended from the partition's size, in order (0015 A66).
    let offset_ids = match (upstream, registry) {
        (true, Some(r)) => offset_ids(graph, r)?,
        _ => None,
    };
    let base = match offset_ids {
        Some(_) => store.partition_size(cx, partition).await?,
        None => 0,
    };
    let mut fresh = 0usize;
    {
        let mut first_seen = std::collections::BTreeSet::new();
        for (_, key, brings, derived) in &keyed {
            if *derived {
                // Its key has its page ID from here on, as the key's would be.
                if let Some(k) = key {
                    first_seen.insert(k.as_str());
                }
                continue;
            }
            let new = match key {
                Some(k) => !page_ids.contains_key(k) && first_seen.insert(k.as_str()),
                None => true,
            };
            if new && brings.is_none() && !offset_ids.as_ref().is_some_and(|ids| ids.pages) {
                fresh += 1;
            }
        }
    }
    let mut fresh = if fresh == 0 {
        Vec::new()
    } else {
        crate::store::fresh_page_ids(store, cx, owner, fresh).await?
    }
    .into_iter();
    // Revision IDs (0013 §6; 0015 §2): a tenant record's own, or the tenant's next.
    let minted = if upstream {
        0
    } else {
        entries.iter().filter(|e| e.request.revid.is_none()).count()
    };
    // A mirror has no revision sequence to ask, even for none.
    let mut revids = if minted == 0 {
        Vec::new()
    } else {
        store
            .next_ids(cx, owner, &Sequence::Revision, minted)
            .await?
    }
    .into_iter();
    let mut settled = Vec::with_capacity(entries.len());
    for (i, (entry, (subject, key, brings, derived))) in entries.iter().zip(keyed).enumerate() {
        let at = base + i as u64;
        let computed = match (&offset_ids, &key) {
            (Some(ids), Some(k)) if ids.pages => ids.computed(k).transpose()?,
            _ => None,
        };
        let mut next_page = || {
            if let Some(c) = computed {
                return Ok(c);
            }
            brings.map_or_else(
                || match &offset_ids {
                    Some(ids) if ids.pages => page_at_offset(ids.number, at),
                    _ => fresh
                        .next()
                        .ok_or_else(|| IngestError::Store("a page ID for each new key".into())),
                },
                Ok,
            )
        };
        let (key, page_id) = if let (Some(key), true, Some(p)) = (&key, derived, brings) {
            // A later record of the key without one in its content keeps it.
            page_ids.insert(key.clone(), p);
            (key.clone(), p)
        } else if let Some(key) = key {
            let page_id = if let Some(&p) = page_ids.get(&key) {
                p
            } else {
                let p = next_page()?;
                page_ids.insert(key.clone(), p);
                p
            };
            (key, page_id)
        } else {
            // A record with no key is keyed by the page ID it mints (10 §3.1).
            let p = next_page()?;
            (p.to_string(), p)
        };
        let revid = match (entry.payload, upstream) {
            (BlockPayload::Operation(op), true) => match upstream_revid(graph, op, providers()?)? {
                Some(r) => Some(r),
                None => match &offset_ids {
                    Some(ids) if ids.revisions => Some(at_offset(ids.number, at)?),
                    _ => None,
                },
            },
            _ => Some(match entry.request.revid {
                Some(n) => n,
                None => revids
                    .next()
                    .ok_or_else(|| IngestError::Store("a revision ID for each record".into()))?,
            }),
        };
        settled.push(Settled {
            entry: *entry,
            subject,
            key,
            page_id,
            revid,
        });
    }

    // Encoding and hashing each record is its own work: on every core.
    let drafts = scatter_projection::par_map(settled, |s| {
        let draft = match (s.entry.payload, &s.subject) {
            (BlockPayload::Operation(op), Some(subject)) => {
                let (op, content) = content_of(op, subject)?;
                draft_of(
                    store,
                    s.entry.request,
                    op,
                    &content,
                    &s.entry.request.attestation.to_value(),
                    s.key,
                    s.page_id,
                    s.revid,
                )?
            }
            (BlockPayload::Raw(raw), _) => raw_draft(
                s.entry.request,
                raw,
                &s.entry.request.attestation.to_value(),
                s.key,
                s.page_id,
                s.revid
                    .ok_or_else(|| IngestError::Store("a raw record has a revision ID".into()))?,
            )?,
            (BlockPayload::Operation(op), None) => {
                return Err(IngestError::Adapter(format!(
                    "`{}` has no subject",
                    op.name()
                )));
            }
        };
        let commitment = draft.body.commitment();
        Ok::<_, IngestError>((draft, commitment))
    })
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let records = store.append_many(cx, partition, drafts).await?;
    pipeline
        .apply_inline_stretches(store, cx, &records, budget)
        .await?;
    Ok(records)
}

/// [`append_projected`] for a block: drafts appended at consecutive offsets, each with its
/// body's commitment ([`IngestStore::append_many`]), and the synchronous projections run
/// over the block at once ([`Pipeline::apply_inline_many`]). What both a bootstrap load
/// (0013 §9) and a sync's unit ([`write_block`]; A76) write a block with.
///
/// # Errors
///
/// When the append or a projection fails.
pub async fn append_projected_many<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    partition: u64,
    drafts: Vec<(Draft, scatter_log::hash::Hash)>,
    budget: Budget,
) -> Result<Vec<Record>, IngestError> {
    let records = store.append_many(cx, partition, drafts).await?;
    pipeline
        .apply_inline_many(store, cx, &records, budget)
        .await?;
    Ok(records)
}

/// A record whose payload the caller encodes: one this crate does not model, such as a
/// document page's (`scatter:v0/page`, 10 §3.2), whose crate the write side does not
/// depend on (22 §2.1).
#[derive(Debug, Clone)]
pub struct RawRecord {
    /// The tenant graph it goes to: `pages`.
    pub graph: String,
    /// The payload type.
    pub payload_type: String,
    /// The header key. `None` mints a page ID and keys the record by it, as a page's
    /// `create` does (10 §3.1).
    pub key: Option<String>,
    /// The page ID a key gets when it has none yet: an adopted page's source page ID
    /// (0035 A13). `None` takes the tenant's next.
    pub page_id: Option<u64>,
    /// The content part.
    pub content: Value,
    /// The parts after the three standard ones, in order.
    pub extra: Vec<Value>,
}

/// The draft of a caller-encoded record, its key, page ID and revision ID settled.
fn raw_draft(
    request: &Request,
    raw: &RawRecord,
    attestation: &Value,
    key: String,
    page_id: u64,
    revid: u64,
) -> Result<Draft, IngestError> {
    let comment = request.comment.as_deref().map_or(Value::Null, Value::text);
    let mut body = Body::core(&raw.content, &comment, attestation).map_err(|e| e.to_string())?;
    for part in &raw.extra {
        body.push(scatter_log::body::Part::of(part).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    }
    Ok(Draft {
        appended_at: request.now,
        payload_type: raw.payload_type.clone(),
        key: Some(key),
        revid: Some(revid),
        logid: request.logid,
        page_id: Some(page_id),
        body,
    })
}

/// Writes a caller-encoded record to a tenant graph with the base-offset check, the
/// page ID and the revision ID of [`write_to`], then runs the synchronous projections.
pub async fn write_raw<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    request: &Request,
    raw: RawRecord,
) -> Result<Written, IngestError> {
    let owner = request.tenant.as_str();
    let partition = store
        .partition(cx, owner, &raw.graph)
        .await?
        .ok_or_else(|| IngestError::NoPartition {
            tenant: owner.to_string(),
            graph: raw.graph.clone(),
        })?;
    // Before the base is checked and any ID is taken, as [`write_to`] does (0015 A78).
    store.lock_partition(cx, partition).await?;
    let (key, page_id) = if let Some(key) = raw.key.clone() {
        check_base(store, cx, partition, &key, Base::of(request)).await?;
        // An erasure moves no key's newest record (0006 A39), so the base check cannot see
        // that the page was erased while this waited for the lock: written, the record
        // would put back the text the erasure took, or move a page that is gone (0006 A71).
        if let Some(latest) = store.erased_whole(cx, partition, &key).await? {
            return Err(IngestError::Conflict {
                key,
                base: request.base_offset.unwrap_or(latest),
                latest,
            });
        }
        let page_id = match store.page_id_of(cx, owner, &key).await? {
            Some(p) => p,
            None => match raw.page_id {
                Some(p) => p,
                None => crate::store::fresh_page_id(store, cx, owner).await?,
            },
        };
        (key, page_id)
    } else {
        let page_id = match raw.page_id {
            Some(p) => p,
            None => crate::store::fresh_page_id(store, cx, owner).await?,
        };
        (page_id.to_string(), page_id)
    };
    let revid = match request.revid {
        Some(n) => n,
        None => store.next_id(cx, owner, &Sequence::Revision).await?,
    };
    let comment = request.comment.as_deref().map_or(Value::Null, Value::text);
    let attestation = attestation_part(store, cx, request, &raw.content, &comment).await?;
    let draft = raw_draft(request, &raw, &attestation, key, page_id, revid)?;
    let (record, inline) =
        append_projected(store, pipeline, cx, partition, draft, request.budget).await?;
    Ok(Written {
        partition,
        record,
        inline,
    })
}

/// The operation with every statement it carries given an ID under `subject`, where it
/// had none. Mirror operations are returned as they are: their adapter owns the IDs.
#[must_use]
pub fn with_statement_ids(op: &Operation, subject: &Subject) -> Operation {
    let hasher = Hasher::local();
    let mut op = op.clone();
    let fill = |statements: &mut Vec<Statement>, subject: &Subject| {
        for s in statements {
            if s.id.is_none() {
                s.id = Some(deterministic_statement_id_for(subject, s, &hasher));
            }
        }
    };
    match &mut op {
        Operation::Create { entity, .. }
        | Operation::Adopt {
            entity: Some(entity),
            ..
        } => {
            for group in entity.statements.values_mut() {
                fill(group, subject);
            }
        }
        Operation::Add { claims, entity, .. } => {
            for group in claims.values_mut() {
                fill(group, subject);
            }
            if let Some(e) = entity {
                for group in e.statements.values_mut() {
                    fill(group, subject);
                }
            }
        }
        _ => {}
    }
    op
}

/// The ID a freshly minted local entity of a type gets: the type letter and the next
/// number of the tenant's sequence for the type (0013 §6).
pub async fn mint_entity_id<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    entity_type: &str,
) -> Result<EntityId, IngestError> {
    let letter = match entity_type {
        "item" => 'Q',
        "property" => 'P',
        "lexeme" => 'L',
        other => return Err(IngestError::NoIdFor(other.to_string())),
    };
    let n = store
        .next_id(cx, tenant, &Sequence::Entity(entity_type.to_string()))
        .await?;
    EntityId::parse(&format!("{letter}{n}")).map_err(|e| IngestError::Store(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 01 §2.5; 0015 A75: a page ID from an offset stays below the computed half.
    #[test]
    fn offsets_stay_below_computed_pages() {
        let last = scatter_providers::COMPUTED_PAGE - 1;
        assert_eq!(page_at_offset(3, last).unwrap(), (3 << 40) | last);
        assert!(page_at_offset(3, last + 1).is_err());
        // A revision ID from an offset may use all 40 bits.
        assert!(at_offset(3, last + 1).is_ok());
    }

    /// 01 §2.5; 0015 A76: the writer forms ranged IDs with `global_id`, whose provider
    /// bound is the registry's, so no ID it forms reaches 2^53.
    #[test]
    fn the_writer_bounds_providers_as_the_registry_does() {
        let max = u64::from(scatter_providers::MAX_PROVIDER_NUMBER);
        assert_eq!(scatter_log::record::MAX_PROVIDER, max);
        assert_eq!(
            u64::from(scatter_providers::INSTANCE_PAGE_RANGE),
            max,
            "the instance's page range is the last number"
        );
        assert!(at_offset(max + 1, 0).is_err());
    }
}
