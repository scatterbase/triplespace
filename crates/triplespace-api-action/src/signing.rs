//! Client signatures on a write (01 §2.4; 07 §5.4; 0015 §1; 0024 §4): the `ts-signature`
//! parameter, the refusals `ts-bad-signature` and `ts-signature-required`, and the
//! tenant's `signing.require_for_bot`.
//!
//! A write may carry `ts-signature`, the JSON `{"key": <key ID>, "alg": "ed25519", "sig":
//! <base64 of 64 bytes>}`, the shape the record route returns a signature in: the
//! caller's own key over `H(0x05 ‖ H(0x03 ‖ content) ‖ H(0x03 ‖ comment))` of the record
//! the write appends. A write that appends several records, as a changed statement's
//! `remove` and `add` are, carries a JSON array with one signature for each, in the order
//! they are appended. The append verifies each against the bytes it is about to write
//! (`scatter_ingest::write`), so the server fills nothing into a signed part: a statement
//! submitted without an ID, or an entity whose ID the server would mint, gives content the
//! client did not sign, and the write is refused rather than stored with a signature over
//! other bytes.
//!
//! A signature grants nothing, and none is required unless the tenant sets
//! `signing.require_for_bot`; a subsidiary's entity write is then refused without one.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use scatter_actors::actor::ActorKind;
use scatter_ingest::IngestError;
use scatter_ingest::write::ClientSignature;
use serde_json::{Value, json};

use crate::api::Ctx;
use crate::response::ApiError;

/// The parameter a write's signatures come in.
pub const PARAM: &str = "ts-signature";

/// `ts-bad-signature`, with the reason.
#[must_use]
pub fn bad(reason: impl std::fmt::Display) -> ApiError {
    ApiError::new(
        "ts-bad-signature",
        format!("The signature was not accepted: {reason}."),
    )
}

/// One signature from its JSON.
fn one(v: &Value) -> Result<ClientSignature, ApiError> {
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let (Some(key), Some(alg), Some(sig)) = (text("key"), text("alg"), text("sig")) else {
        return Err(bad("a signature is `{\"key\", \"alg\", \"sig\"}`"));
    };
    let sig = B64
        .decode(sig.trim())
        .map_err(|_| bad("`sig` is the signature's bytes in base64"))?;
    Ok(ClientSignature {
        key: key.to_string(),
        alg: alg.to_string(),
        sig,
    })
}

/// The signatures in a `ts-signature` value: one object, or an array of them.
///
/// # Errors
///
/// `ts-bad-signature` for a value that is not that.
pub fn parse(value: &str) -> Result<Vec<ClientSignature>, ApiError> {
    match serde_json::from_str::<Value>(value) {
        Ok(Value::Array(a)) if !a.is_empty() => a.iter().map(one).collect(),
        Ok(v @ Value::Object(_)) => Ok(vec![one(&v)?]),
        _ => Err(bad(
            "`ts-signature` is a signature as JSON, or an array of them",
        )),
    }
}

/// The signatures the request submits, none where it has no `ts-signature`.
///
/// # Errors
///
/// As [`parse`].
pub fn submitted(ctx: &Ctx) -> Result<Vec<ClientSignature>, ApiError> {
    match ctx.params.get(PARAM).filter(|v| !v.trim().is_empty()) {
        Some(v) => parse(v),
        None => Ok(Vec::new()),
    }
}

/// The signatures of a write that appends `records` records: one for each, or none. An
/// unsigned write by a subsidiary is refused where the tenant sets
/// `signing.require_for_bot` (07 §5.4).
///
/// # Errors
///
/// `ts-bad-signature` where the count differs; `ts-signature-required`.
pub async fn for_records(ctx: &Ctx, records: usize) -> Result<Vec<ClientSignature>, ApiError> {
    let signatures = submitted(ctx)?;
    if signatures.is_empty() {
        if ctx.caller.identity.kind == Some(ActorKind::Bot) && required(ctx).await? {
            return Err(ApiError::new(
                "ts-signature-required",
                "This wiki requires subsidiary accounts to sign their writes: give \
                 `ts-signature`, made with a signing key registered for this account.",
            ));
        }
        return Ok(signatures);
    }
    if signatures.len() != records {
        return Err(bad(format!(
            "this write appends {records} record(s) and carries {} signature(s); a signature \
             covers one record",
            signatures.len()
        ))
        .with("records", json!(records)));
    }
    Ok(signatures)
}

/// Whether the tenant sets `signing.require_for_bot`.
pub(crate) async fn required(ctx: &Ctx) -> Result<bool, ApiError> {
    let (settings, _) = triplespace_accounts::settings::load(&**ctx.client, Some(&ctx.tenant.slug))
        .await
        .map_err(ApiError::internal)?;
    Ok(settings
        .value("signing.require_for_bot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

/// The refusal of a write whose signature the append did not accept: `ts-bad-signature`,
/// with the parts the signature had to cover under `expected`, in base64, so that a
/// client can compare them with what it signed. `None` for any other error.
#[must_use]
pub fn refusal(e: &IngestError) -> Option<ApiError> {
    let IngestError::BadSignature {
        reason,
        content,
        comment,
    } = e
    else {
        return None;
    };
    let mut error = bad(reason);
    if !content.is_empty() {
        error = error.with(
            "expected",
            json!({
                "content": B64.encode(content),
                "comment": B64.encode(comment),
                "preimage": B64.encode(scatter_log::hash::signature_preimage(content, comment)),
            }),
        );
    }
    Some(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 07 §5.4: one signature or an array of them, in the record route's shape.
    #[test]
    fn a_signature_parameter_parses() {
        let sig = B64.encode([7u8; 64]);
        let one = format!(r#"{{"key":"k","alg":"ed25519","sig":"{sig}"}}"#);
        let parsed = parse(&one).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].key, "k");
        assert_eq!(parsed[0].sig, vec![7u8; 64]);
        assert_eq!(parse(&format!("[{one},{one}]")).unwrap().len(), 2);
        for bad in [
            "",
            "[]",
            "7",
            r#"{"key":"k"}"#,
            r#"{"key":"k","alg":"ed25519","sig":"!"}"#,
        ] {
            assert_eq!(parse(bad).unwrap_err().code, "ts-bad-signature", "{bad}");
        }
    }
}
