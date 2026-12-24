//! Credential requests, at the foot (0122 §8, §9, A18; 25 §4.1, §4.3), and
//! `GET /credential/{id}` and `GET /credential/status/{n}` (0122 §10, §12; 25 §5.2): a
//! credential registry's signed documents, read from its uploads by
//! [`triplespace_api_action::modules::credential`]; this is the HTTP around it.
//!
//! The body is the bytes an issuer signed. A credential's `ETag` covers its status as
//! well as its bytes, since revoking changes the answer and not the file, and every
//! answer is revalidated (`no-cache`), so a revocation shows on the next read.

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::modules::credential::{self, Status, Stored};
use triplespace_api_action::modules::credential_requests;
use triplespace_api_action::response::ApiError;

use crate::acl::{context, refused};
use crate::settings::check_token;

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
    respond_as(request, ctx_public, doc, status, wrap, VC)
}

/// As [`respond`], with the media type of the bytes.
fn respond_as(
    request: &HeaderMap,
    ctx_public: bool,
    doc: &Stored,
    status: Option<Status>,
    wrap: bool,
    media: &'static str,
) -> Response {
    let etag = match (status, wrap) {
        (Some(s), true) => format!("\"{}-{}-json\"", doc.sha256(), s.as_str()),
        (Some(s), false) => format!("\"{}-{}\"", doc.sha256(), s.as_str()),
        (None, _) => format!("\"{}\"", doc.sha256()),
    };
    let mut out = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        out.insert(header::ETAG, v);
    }
    // Anyone may keep a public credential, and revalidates it each time, since its
    // status may change at any moment.
    {
        use triplespace_api_action::http_cache::{CachePolicy, open_get, tenant, write};
        let policy = ctx_public
            .then(open_get)
            .flatten()
            .map_or_else(CachePolicy::private, |proof| {
                CachePolicy::revalidated(proof, &tenant())
            });
        write(&policy, &mut out);
    }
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
        let credential: Value = serde_json::from_slice(doc.bytes()).unwrap_or(Value::Null);
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        let body = json!({"status": s.as_str(), "credential": credential}).to_string();
        return (StatusCode::OK, out, body).into_response();
    }
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static(media));
    (StatusCode::OK, out, doc.bytes().clone()).into_response()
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

/// The media type of a document the registry builds and does not sign.
const LD: &str = "application/ld+json";

/// `GET /credential/issuer` (25 §5.2).
pub async fn issuer(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let public = ctx.caller.identity.actor_key.is_none();
    match credential::issuer(&mut ctx).await {
        Ok(doc) => respond_as(&headers, public, &doc, None, false, LD),
        Err(e) => refused(&e),
    }
}

/// `GET /credential/key/{key id}` (25 §5.2).
pub async fn key(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let public = ctx.caller.identity.actor_key.is_none();
    match credential::key(&mut ctx, &id).await {
        Ok(doc) => respond_as(&headers, public, &doc, None, false, LD),
        Err(e) => refused(&e),
    }
}

/// `GET /credential/achievement/{id}` (25 §5.2).
pub async fn achievement(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let public = ctx.caller.identity.actor_key.is_none();
    match credential::achievement(&mut ctx, &id).await {
        Ok(doc) => respond_as(&headers, public, &doc, None, false, LD),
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

fn private_json(status: StatusCode, body: &Value) -> Response {
    triplespace_api_action::http_cache::no_store((
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body.to_string(),
    ))
}

/// A request route's refusal: `401` for a caller with no account, else as [`refused`].
fn request_refused(e: &ApiError) -> Response {
    if e.code == "notloggedin" {
        return crate::entity_route::error(StatusCode::UNAUTHORIZED, &e.code, e.info.clone());
    }
    refused(e)
}

fn object(body: &Bytes) -> Result<Map<String, Value>, Response> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(crate::entity_route::error(
            StatusCode::BAD_REQUEST,
            "badbody",
            "the body is a JSON object",
        )),
    }
}

/// `POST /credential/requests` with `{act: "award", achievement, holder, name,
/// name_source, expires?, reason?, token}` or `{act: "revoke", award,
/// revocation_reason, reason?, token}`: files a credential request as the caller and
/// answers `202` with it, `pending` (0122 §8, A18; 25 §4.1). The site's form,
/// `Special:AwardCredential`, is not built.
pub async fn file_request(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let body = match object(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(r) = check_token(&app, &ctx.caller, &headers, &body) {
        return r;
    }
    match credential_requests::file(&mut ctx, &body).await {
        Ok(v) => private_json(StatusCode::ACCEPTED, &v),
        Err(e) => request_refused(&e),
    }
}

/// `GET /credential/requests`: the registry's requests, newest first, each with its
/// state, for those who file them; and for an issuer, each pending one with the facts
/// its checks need (25 §4.3). Never cached: the facts are private.
pub async fn requests(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match credential_requests::list(&mut ctx).await {
        Ok(v) => private_json(StatusCode::OK, &v),
        Err(e) => request_refused(&e),
    }
}

/// `POST /credential/requests/{id}/refusal` with `{reason, comment?, token}`: an
/// issuer's refusal (25 §4.3). `{refused: false}` says the request was answered already.
pub async fn refuse_request(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let body = match object(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(r) = check_token(&app, &ctx.caller, &headers, &body) {
        return r;
    }
    match credential_requests::refuse(&mut ctx, &id, &body).await {
        Ok(v) => private_json(StatusCode::OK, &v),
        Err(e) => request_refused(&e),
    }
}
