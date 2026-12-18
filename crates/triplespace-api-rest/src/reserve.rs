//! `POST /entities/reserve` (07 §5.4; 0024 A33, A34; 18 §3.2): entity IDs minted now and
//! held for the caller, so that a client can sign a create that names its ID.
//!
//! The body is `{type, count}`: `item` or `property`, and how many, one where `count` is
//! left out. The answer is `{ids, expires}`. It asks what creating an entity of the type
//! asks, and the CSRF token of a session. A reserved ID is used by `action=wbeditentity`
//! with `new={type}` and `id={the ID}`.

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::entity_json::iso8601;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::modules::write;

use crate::acl::{context, ok, refused, write_body};
use crate::entity_route::error;

/// `POST /entities/reserve`.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let fields = match write_body(&app, &ctx, &headers, &body) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let Some(kind) = fields.get("type").and_then(Value::as_str) else {
        return error(
            StatusCode::BAD_REQUEST,
            "badbody",
            "`type` is `item` or `property`",
        );
    };
    let count = match fields.get("count") {
        None | Some(Value::Null) => 1,
        Some(n) => match n.as_u64().and_then(|n| usize::try_from(n).ok()) {
            Some(n) => n,
            None => return error(StatusCode::BAD_REQUEST, "badbody", "`count` is a number"),
        },
    };
    match write::reserve(&ctx, kind, count).await {
        Ok((ids, expires)) => {
            let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
            let micros = expires
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
            ok(&headers, &json!({"ids": ids, "expires": iso8601(micros)}))
        }
        Err(e) => refused(&e),
    }
}
