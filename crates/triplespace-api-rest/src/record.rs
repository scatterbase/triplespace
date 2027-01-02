//! The record and proof routes (0012 §5; 17 §1.1): one record of a published partition,
//! the checkpoint that first covers it, its inclusion proof, and the proofs of a range of
//! records against one checkpoint with their shared nodes sent once. With them a third
//! party checks that a record is in the log against any checkpoint that covers it
//! without holding the log, which implements 0006 §9.4 (01 §8.4).
//!
//! - `GET /record/{partition}/{offset}`: the record as JSON, its header decoded, each
//!   part with its leaf and, when present, its value, the canonical CBOR in `record` and
//!   the signature of its attestation; `Accept: application/cbor` sends the bytes alone.
//! - `GET /record/{partition}/{offset}/checkpoint`: the earliest checkpoint that covers it,
//!   as the C2SP signed note.
//! - `GET /record/{partition}/{offset}/proof?checkpoint={size}`: the RFC 9162 inclusion
//!   proof against the checkpoint of that size, the latest by default.
//! - `GET /record/proofs?partition=&checkpoint=&from=&to=`: every record of `from..to`
//!   (at most [`MAX_RANGE`]) against one checkpoint: the nodes once, each leaf's path as
//!   positions in them.
//!
//! Only a partition published to the caller is served: the tenant's own, `public`, of no
//! graph hidden from the caller ([`triplespace_rdf::bundle::published`]); any other
//! answers as one that does not exist. A record is shown as an export shows it to the
//! caller (01 §8): parts the caller may not read are their commitments, listed in
//! `withheld`, and a record of a target a confidential restriction hides is its leaf
//! alone, as a compacted record is (0103 A1). Two things an export does not do: a part a
//! `record` ACL hides is given to a reader the hiding leaves it to (09 §6.3; 0126 A63), and
//! the reason class and authority of an `erase` record, its `basis`, to a holder of
//! `ts-viewerasures` (09 §6.6; 0016 A58), though the page it is about is gone. Each such
//! part has the `state` `hidden`, and the answer is private. The bytes alone cannot say
//! that a part is hidden, so `application/cbor` withholds it from that reader too. Where a
//! basis says where the erased thing stood, which nobody is shown, its `value` is without
//! that and `record` has the part's leaf in its place, as the bytes alone do (0016 A59).
//! Partition IDs are 64 random bits, so JSON carries them as decimal strings; hashes and
//! bytes are base64.

use std::collections::BTreeMap;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use scatter_log::body::{ATTESTATION, COMMENT, CONTENT, CORE_PARTS};
use scatter_log::cbor::Value as Cbor;
use scatter_log::record::Record;
use scatter_log_postgres::{checkpoints, ids, log, merkle};
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::auth::bearer;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Keep, TenantWide};
use triplespace_api_action::lease::Conn;
use triplespace_projections::erasure::{self, added_parts};
use triplespace_projections::feed::iso8601;
use triplespace_rdf::bundle::{
    Offsets, PartitionRef, PartitionRow, Reader, Shown, Withhold, published, redact,
};

use crate::entity_route::{error, internal};
use crate::settings::prelude;

/// The most records one `GET /record/proofs` covers.
pub const MAX_RANGE: u64 = 1000;

/// A published partition, resolved for the caller.
struct Opened {
    client: Conn,
    tenant: String,
    reader: Reader,
    row: PartitionRow,
    size: u64,
    credentialed: bool,
}

fn no_record(partition: u64, offset: u64) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "record-not-found",
        format!("no published record {partition}:{offset}"),
    )
}

fn no_partition(partition: u64) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "partition-not-found",
        format!("no published partition {partition}"),
    )
}

/// The tenant, the caller and the partition, if it is published to the caller.
async fn open(
    app: &App,
    origin: &Origin,
    headers: &HeaderMap,
    partition: u64,
) -> Result<Opened, Response> {
    let client = triplespace_api_action::lease::get(app.pool())
        .await
        .map_err(|e| internal(&e))?;
    let (tenant, caller) = prelude(app, &client, origin, headers).await?;
    let credentialed = caller.has_session() || bearer(headers).is_some();
    let Ok(reader) = Reader::new(&**client, &tenant.slug, caller.effective.clone()).await else {
        return Err(no_partition(partition));
    };
    let row = published(
        &**client,
        &tenant.slug,
        &reader,
        PartitionRef::Id(partition),
    )
    .await
    .map_err(|e| internal(&e))?
    .ok_or_else(|| no_partition(partition))?;
    let size = log::head(&**client, partition)
        .await
        .map_err(|e| internal(&e))?
        .size;
    Ok(Opened {
        client,
        tenant: tenant.slug,
        reader,
        row,
        size,
        credentialed,
    })
}

/// What a record's answer is about (03 §9.6, §10.5): the record, whose tag a `read` ACL
/// on it and an erasure of it queue, so that hiding or erasing it purges the answers
/// that show it.
fn record_subject(partition: u64, offset: u64) -> http_cache::Subject {
    http_cache::Subject::Record { partition, offset }
}

/// What the answer that shows a record is about: the record, and the page or the entity
/// it was written to. A restriction on that page or entity, or on what encloses it,
/// queues the subject's tag and no record's, so the answer carries it too, and a proxy
/// drops the record's answer with the page's (03 §10.5; 0127 A14). Only an answer that
/// shows the record carries it: one that is the leaf alone says nothing of what the
/// record was written to, in a header as in its body.
async fn subjects_of(
    o: &Opened,
    partition: u64,
    offset: u64,
) -> Result<Vec<http_cache::Subject>, Response> {
    let mut about = vec![record_subject(partition, offset)];
    about.extend(
        triplespace_projections::queries::activity::written_to(
            &**o.client,
            &o.tenant,
            partition,
            offset,
        )
        .await
        .map_err(|e| internal(&e))?,
    );
    Ok(about)
}

fn respond(
    method: &Method,
    headers: &HeaderMap,
    credentialed: bool,
    body: &Value,
    tags: &[http_cache::Subject],
    keep: Keep,
) -> Response {
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        keep.permitted(method, credentialed, false, false),
        tags,
    )
}

/// What part `index` of a record of this type is called: one of the three every record
/// has, or one its type adds, a page's `text` or an erasure's `basis`. `None` for a part of
/// a type this release does not know.
fn part_name(payload_type: &str, index: usize) -> Option<String> {
    match index {
        CONTENT => Some("content".to_owned()),
        COMMENT => Some("comment".to_owned()),
        ATTESTATION => Some("attestation".to_owned()),
        _ => added_parts(payload_type)
            .into_iter()
            .nth(index - CORE_PARTS),
    }
}

/// The record as JSON, its parts named, those withheld listed, and those of `hidden` that
/// it has given as hidden. What no answer shows of it is in neither the parts nor the bytes
/// ([`erasure::unshown`]).
fn record_json(
    partition: u64,
    record: &Record,
    withheld: &[usize],
    hidden: &[usize],
) -> Result<Value, String> {
    let h = record.header();
    let bytes = match erasure::unshown(record)? {
        Some(part) => {
            let mut shown = record.clone();
            shown.body_mut().erase(part).map_err(|e| e.to_string())?;
            shown.encode()
        }
        None => record.encode(),
    };
    let parts: Vec<Value> = record
        .body()
        .parts()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let state = if withheld.contains(&i) {
                "withheld"
            } else if p.is_erased() {
                "erased"
            } else if hidden.contains(&i) {
                "hidden"
            } else {
                "present"
            };
            let value = p
                .value()
                .ok()
                .flatten()
                .and_then(|v| v.to_json().ok())
                .map_or(Value::Null, |v| match h.payload_type.as_str() {
                    erasure::PAYLOAD if i == erasure::basis_part(record.body()) => {
                        erasure::shown_basis(v)
                    }
                    _ => v,
                });
            json!({
                "index": i,
                "name": part_name(&h.payload_type, i),
                "state": state,
                "leaf": B64.encode(p.leaf(u8::try_from(i).unwrap_or(u8::MAX))),
                "value": value,
            })
        })
        .collect();
    let signature = record
        .body()
        .attestation()
        .value()
        .ok()
        .flatten()
        .and_then(|a| a.get("signature").cloned())
        .map_or(Value::Null, |s| {
            json!({
                "key": s.get("key").and_then(Cbor::as_text),
                "alg": s.get("alg").and_then(Cbor::as_text),
                "sig": s.get("sig").and_then(Cbor::as_bytes).map(|b| B64.encode(b)),
            })
        });
    Ok(json!({
        "partition": partition.to_string(),
        "offset": h.offset,
        "leaf": B64.encode(record.leaf()),
        "header": {
            "version": h.version,
            "appended_at": iso8601(h.appended_at),
            "payload_type": h.payload_type,
            "key": h.key,
            "commitment": B64.encode(h.commitment),
            "revid": h.revid,
            "logid": h.logid,
            "page_id": h.page_id,
        },
        "parts": parts,
        "withheld": withheld,
        "record": B64.encode(bytes),
        "signature": signature,
    }))
}

fn wants_cbor(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/cbor"))
}

/// `GET /record/{partition}/{offset}`.
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path((partition, offset)): Path<(u64, u64)>,
) -> Response {
    let o = match open(&app, &origin, &headers, partition).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    if offset >= o.size {
        return no_record(partition, offset);
    }
    let slot = match log::read(&**o.client, partition, offset).await {
        Ok(s) => s,
        Err(e) => return internal(&e),
    };
    let mut withhold = match o
        .reader
        .decide(
            &**o.client,
            &o.tenant,
            &[ids::partition_to_db(partition)],
            Offsets::Range(offset..offset + 1),
        )
        .await
    {
        Ok(w) => w,
        Err(e) => return internal(&e),
    };
    // What is kept from the rest and given to the caller, and said to be hidden: what a
    // hiding leaves to its group (0126 A63), and the basis of an erasure (0016 A58).
    let mut hidden = Vec::new();
    if let Some(Withhold::Parts(parts)) = withhold.get_mut(&(partition, offset))
        && !wants_cbor(&headers)
        && let Some(record) = slot.record()
    {
        hidden = match o.reader.left_parts(&**o.client, &o.tenant, record).await {
            Ok(left) => left,
            Err(e) => return internal(&e),
        };
        parts.retain(|p| !hidden.contains(p));
    }
    let shown = match redact(slot, withhold.get(&(partition, offset))) {
        Ok(s) => s,
        Err(e) => return internal(&e),
    };
    let about = if matches!(shown, Shown::Leaf(_)) {
        vec![record_subject(partition, offset)]
    } else {
        match subjects_of(&o, partition, offset).await {
            Ok(a) => a,
            Err(r) => return r,
        }
    };
    match shown {
        Shown::Leaf(leaf) => {
            if wants_cbor(&headers) {
                return error(
                    StatusCode::NOT_FOUND,
                    "record-leaf-only",
                    format!("only the leaf of {partition}:{offset} is published"),
                );
            }
            let body = json!({
                "partition": partition.to_string(), "offset": offset, "leaf": B64.encode(leaf),
                "header": null, "parts": null, "withheld": null, "record": null, "signature": null,
            });
            respond(
                &method,
                &headers,
                o.credentialed,
                &body,
                &about,
                Keep::About,
            )
        }
        Shown::Record { record, withheld } => {
            if wants_cbor(&headers) {
                // An `ETag` and `304` as every public answer has, and the `Vary` that
                // keeps its JSON form apart from it (03 §10.1).
                let class = Keep::About.permitted(&method, o.credentialed, false, false);
                return http_cache::respond(
                    &headers,
                    StatusCode::OK,
                    "application/cbor",
                    record.encode(),
                    class,
                    &about,
                );
            }
            match record_json(partition, &record, &withheld, &hidden) {
                Ok(body) => respond(
                    &method,
                    &headers,
                    o.credentialed,
                    &body,
                    &about,
                    // An answer that gives its reader a hidden part is that reader's alone.
                    if hidden.is_empty() {
                        Keep::About
                    } else {
                        Keep::Private
                    },
                ),
                Err(e) => internal(&e),
            }
        }
    }
}

/// `GET /record/{partition}/{offset}/checkpoint`.
pub async fn checkpoint(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path((partition, offset)): Path<(u64, u64)>,
) -> Response {
    let o = match open(&app, &origin, &headers, partition).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    if offset >= o.size {
        return no_record(partition, offset);
    }
    if o.row.integrity != "logged" {
        return error(
            StatusCode::NOT_FOUND,
            "no-checkpoints",
            format!(
                "partition {partition} is `{}`: its segments have manifests, not checkpoints",
                o.row.integrity
            ),
        );
    }
    match checkpoints::covering(&**o.client, partition, offset).await {
        Ok(Some(c)) => http_cache::respond(
            &headers,
            StatusCode::OK,
            "text/plain; charset=utf-8",
            c.to_text(),
            Keep::Tenant(TenantWide::Log).permitted(&method, o.credentialed, false, false),
            &[],
        ),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not-checkpointed",
            format!("no checkpoint covers {partition}:{offset} yet"),
        ),
        Err(e) => internal(&e),
    }
}

/// The checkpoint `size` names, or the latest, of a `logged` partition.
async fn signed(o: &Opened, size: Option<&String>) -> Result<(u64, String), Response> {
    let partition = o.row.partition;
    if o.row.integrity != "logged" {
        return Err(error(
            StatusCode::NOT_FOUND,
            "no-checkpoints",
            format!("partition {partition} has no checkpoints"),
        ));
    }
    let found = match size {
        None => checkpoints::latest(&**o.client, partition).await,
        Some(s) => {
            let Ok(want) = s.parse::<u64>() else {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "invalid-checkpoint",
                    "checkpoint is a tree size",
                ));
            };
            checkpoints::of_size(&**o.client, partition, want).await
        }
    };
    found
        .map_err(|e| internal(&e))?
        .map(|c| (c.checkpoint.size, c.to_text()))
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "checkpoint-not-found",
                format!("partition {partition} has no such checkpoint"),
            )
        })
}

/// `GET /record/{partition}/{offset}/proof?checkpoint={size}`.
pub async fn proof(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path((partition, offset)): Path<(u64, u64)>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let o = match open(&app, &origin, &headers, partition).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    if offset >= o.size {
        return no_record(partition, offset);
    }
    let (size, note) = match signed(&o, q.get("checkpoint")).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if offset >= size {
        return error(
            StatusCode::CONFLICT,
            "not-in-checkpoint",
            format!("{partition}:{offset} is past the checkpoint of size {size}"),
        );
    }
    let path = match merkle::inclusion_proof(&**o.client, partition, offset, size).await {
        Ok(p) => p,
        Err(e) => return internal(&e),
    };
    let body = json!({
        "leaf_index": offset,
        "tree_size": size,
        "audit_path": path.iter().map(|h| B64.encode(h)).collect::<Vec<_>>(),
        "checkpoint": note,
    });
    let class = Keep::Tenant(TenantWide::Log).permitted(&method, o.credentialed, false, false);
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        class,
        &[],
    )
}

/// `GET /record/proofs?partition=&checkpoint=&from=&to=`.
pub async fn proofs(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let number = |k: &str| q.get(k).and_then(|s| s.parse::<u64>().ok());
    let (Some(partition), Some(from), Some(to)) =
        (number("partition"), number("from"), number("to"))
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid-range",
            "partition, from and to are required, as numbers",
        );
    };
    if from >= to || to - from > MAX_RANGE {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid-range",
            format!("from must be below to, and the range at most {MAX_RANGE} records"),
        );
    }
    let o = match open(&app, &origin, &headers, partition).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let (size, note) = match signed(&o, q.get("checkpoint")).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if to > size {
        return error(
            StatusCode::CONFLICT,
            "not-in-checkpoint",
            format!("the range runs past the checkpoint of size {size}"),
        );
    }
    let (nodes, paths) = match merkle::range_proof(&**o.client, partition, from, to, size).await {
        Ok(x) => x,
        Err(e) => return internal(&e),
    };
    let body = json!({
        "tree_size": size,
        "checkpoint": note,
        "nodes": nodes.iter().map(|(level, index, hash)| json!({
            "level": level, "index": index, "hash": B64.encode(hash),
        })).collect::<Vec<_>>(),
        "proofs": paths.iter().zip(from..to).map(|(path, i)| json!({
            "leaf_index": i, "path": path,
        })).collect::<Vec<_>>(),
    });
    let class = Keep::Tenant(TenantWide::Log).permitted(&method, o.credentialed, false, false);
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        class,
        &[],
    )
}
