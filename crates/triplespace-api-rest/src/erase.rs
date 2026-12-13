//! `POST /record/{partition}/{offset}/erase` (01 §5.1; 0006 §7, A16): erases parts of one
//! revision of the tenant's `local` or `pages` partition, with `ts-erase`.
//!
//! The body is a JSON object: `reason`, a reason class (`legal`, `privacy`, `upstream`,
//! `operational`); `authority`, the reference to what the erasure answers (a ticket, a
//! notice); `parts`: for an entity's change set any of `content`, `comment` and
//! `attestation`, all three where absent, and for a page revision any of `text`, `comment`
//! and `attestation`, likewise; `comment`, the public reason, which the `erase` record's
//! comment part holds; and with a session, `token`, its CSRF token. The answer names the
//! `erase` record and the parts erased. A page record's `content`, which sets its title
//! and model, is refused (`ts-erase-structural`), and so is the text of a page's latest
//! revision (`ts-erase-current`): the page is drawn from it, and is edited first.

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use scatter_projection::Backend;
use serde_json::{Map, Value, json};
use triplespace_api_action::App;
use triplespace_api_action::auth::Caller;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::tenant;
use triplespace_api_ingest::erasure::{EraseError, erase};
use triplespace_projections::erasure::{Erase, Targets};

use crate::entity_route::{error, internal};
use crate::settings::check_token;

/// The permission an erasure needs (09 §2.2).
pub const RIGHT: &str = "ts-erase";

fn refused(e: &EraseError) -> Response {
    let (status, code) = match e {
        EraseError::Partition => (StatusCode::BAD_REQUEST, "ts-erase-partition"),
        EraseError::NoRecord(_) => (StatusCode::NOT_FOUND, "ts-no-record"),
        EraseError::NotRevision(_) => (StatusCode::BAD_REQUEST, "ts-erase-not-revision"),
        EraseError::CurrentRevision(_) => (StatusCode::CONFLICT, "ts-erase-current"),
        EraseError::Structural(_) => (StatusCode::BAD_REQUEST, "ts-erase-structural"),
        EraseError::Part(_) | EraseError::Empty => (StatusCode::BAD_REQUEST, "ts-erase-part"),
        EraseError::Reason(_) => (StatusCode::BAD_REQUEST, "ts-erase-reason"),
        EraseError::Store(_) => return internal(e),
    };
    error(status, code, e.to_string())
}

/// The `erase` record a body asks for, of the record at `offset`.
fn erase_of(offset: u64, body: &Map<String, Value>) -> Result<Erase, Response> {
    let text = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
    let missing = |name: &str| {
        error(
            StatusCode::BAD_REQUEST,
            "missingparam",
            format!("an erasure needs `{name}`"),
        )
    };
    let parts = match body.get("parts") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(
            a.iter()
                .map(|p| {
                    p.as_str().map(str::to_owned).ok_or_else(|| {
                        error(
                            StatusCode::BAD_REQUEST,
                            "ts-erase-part",
                            "`parts` is a list of part names",
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "ts-erase-part",
                "`parts` is a list of part names",
            ));
        }
    };
    Ok(Erase {
        targets: Targets::Offsets(vec![offset]),
        parts,
        reason: text("reason").ok_or_else(|| missing("reason"))?,
        authority: text("authority").ok_or_else(|| missing("authority"))?,
    })
}

/// `POST /record/{partition}/{offset}/erase`.
pub async fn post(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((partition, offset)): Path<(u64, u64)>,
    body: Bytes,
) -> Response {
    let client = match app.pool().get().await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let tenant = match tenant::resolve(&app, &**client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            );
        }
        Err(e) => return internal(&e),
    };
    let caller = match Caller::resolve(&**client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    drop(client);
    let Some(actor) = caller.identity.actor_key.clone() else {
        return error(
            StatusCode::UNAUTHORIZED,
            "notloggedin",
            "erasing needs an account; log in",
        );
    };
    if !caller.effective.holds(RIGHT) {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "erasing needs `ts-erase`",
        );
    }
    let object: Map<String, Value> = match serde_json::from_slice(&body) {
        Ok(Value::Object(o)) => o,
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "badbody",
                "the body is a JSON object",
            );
        }
    };
    if let Err(r) = check_token(&app, &caller, &headers, &object) {
        return r;
    }
    let request = match erase_of(offset, &object) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let comment = object.get("comment").and_then(Value::as_str);
    let store = app.store();
    let mut cx = match store.begin().await {
        Ok(cx) => cx,
        Err(e) => return internal(&e),
    };
    let erased = match erase(
        store,
        app.pipeline(),
        &mut cx,
        &tenant.slug,
        partition,
        &request,
        comment,
        &actor,
        triplespace_api_action::edit::now_micros(),
    )
    .await
    {
        Ok(e) => e,
        Err(e) => {
            let _ = store.rollback(cx).await;
            return refused(&e);
        }
    };
    if let Err(e) = store.commit(cx).await {
        return internal(&e);
    }
    // Addressing is a step after the commit (03 §6.1): the inbox rows the erasure takes
    // out go now, not at the next write.
    if let Err(e) = app.catch_up_async().await {
        return internal(&e);
    }
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        json!({
            "erase": {"partition": partition.to_string(), "offset": erased.offset},
            "erased": {
                "partition": partition.to_string(),
                "offset": offset,
                "parts": erased.parts,
            },
        })
        .to_string(),
        Class::Private,
        &[],
    )
}
