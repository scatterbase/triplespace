//! `GET /credential/{id}` and `GET /credential/status/{n}` (0122 §10, §12; 25 §5.2): a
//! credential registry's signed documents, read from its uploads by
//! [`triplespace_api_action::modules::credential`]; this is the HTTP around it.
//!
//! The body is the bytes an issuer signed. A credential's `ETag` covers its status as
//! well as its bytes, since revoking changes the answer and not the file, and every
//! answer is revalidated (`no-cache`), so a revocation shows on the next read.

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::modules::credential::{self, Status, Stored};

use crate::acl::{context, refused};

/// The media type of a verifiable credential in the 2.0 data model.
const VC: &str = "application/vc+ld+json";

/// `?status=1`.
#[derive(Deserialize)]
pub struct Asked {
    status: Option<String>,
}

fn respond(
    request: &HeaderMap,
    ctx_public: bool,
    doc: &Stored,
    status: Option<Status>,
    wrap: bool,
) -> Response {
    let etag = match (status, wrap) {
        (Some(s), true) => format!("\"{}-{}-json\"", doc.sha256, s.as_str()),
        (Some(s), false) => format!("\"{}-{}\"", doc.sha256, s.as_str()),
        (None, _) => format!("\"{}\"", doc.sha256),
    };
    let mut out = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        out.insert(header::ETAG, v);
    }
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if ctx_public {
            "public, no-cache"
        } else {
            "private, no-cache"
        }),
    );
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // A verifier's page on another origin reads these.
    out.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    out.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Credential-Status, ETag"),
    );
    if let Some(s) = status {
        out.insert("credential-status", HeaderValue::from_static(s.as_str()));
    }
    let matches = request
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if matches {
        return (StatusCode::NOT_MODIFIED, out).into_response();
    }
    if let (Some(s), true) = (status, wrap) {
        // Stored only after a strict parse as JSON (12 §3.1), so this parses.
        let credential: Value = serde_json::from_slice(&doc.bytes).unwrap_or(Value::Null);
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        let body = json!({"status": s.as_str(), "credential": credential}).to_string();
        return (StatusCode::OK, out, body).into_response();
    }
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(VC));
    (StatusCode::OK, out, doc.bytes.clone()).into_response()
}

/// `GET /credential/{id}`.
pub async fn award(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(asked): Query<Asked>,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let public = ctx.caller.identity.actor_key.is_none();
    match credential::award(&mut ctx, &id).await {
        Ok((doc, status)) => respond(
            &headers,
            public,
            &doc,
            Some(status),
            asked.status.as_deref() == Some("1"),
        ),
        Err(e) => refused(&e),
    }
}

/// `GET /credential/status/{n}`.
pub async fn status_list(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(n): Path<String>,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let public = ctx.caller.identity.actor_key.is_none();
    match credential::status_list(&mut ctx, &n).await {
        Ok(doc) => respond(&headers, public, &doc, None, false),
        Err(e) => refused(&e),
    }
}
