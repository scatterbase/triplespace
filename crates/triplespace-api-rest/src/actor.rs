//! `GET /actor/{key}`: an account's public profile (0012 §5; 0024 §8; 0122 §4, §6).
//!
//! What anyone who can read the wiki may know of an account: its current name, kind
//! and status, the accounts its holder linked it to (07 §3.1), and the account that
//! operates it or the bots it operates (07 §4). Nothing private is here: no sign-in
//! method, no address, no preference. An account whose name is hidden from the reader
//! (09 §6.3) answers as one that does not exist, since its links would name it.

use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use scatter_actors::LinkTarget;
use scatter_actors::issuer::IssuerRegistry;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::external;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_ingest::links;
use triplespace_projections::queries::{self, actors::Link};
use triplespace_projections::shown::ShownActor;

use crate::entity_route::{error, internal};
use crate::settings::prelude_inside;

/// A public account link as the API shows it: the target, its issuer and the issuer's
/// label, the username and display name the provider last gave, and the account's own
/// page where the issuer has one.
pub(crate) fn link_json(registry: &IssuerRegistry, target: &LinkTarget, row: &Link) -> Value {
    let issuer = registry.by_code(&row.issuer);
    json!({
        "target": target.to_string(),
        "issuer": row.issuer,
        "label": issuer.map_or_else(|| row.issuer.clone(), external::label),
        "username": row.username,
        "name": row.name,
        "url": row.username.as_deref().and_then(|u| {
            issuer.and_then(|i| i.oauth.as_ref()).and_then(|o| o.page_for(u))
        }),
    })
}

/// One of the caller's own accounts in the shape of [`actor_json`] (0128 A8): the caller
/// itself, a subsidiary it operates, or an account its own request has just made. These
/// are told to their holder as the session's identity is, which no viewer decides
/// (09 §9.9).
pub(crate) fn own_actor_json(key: &str, name: Option<&str>) -> Value {
    json!({"key": key, "name": name})
}

/// An actor as the REST API writes one (09 §9.9; 0128 §1): its key and name, or `null`
/// for an actor hidden from the reader.
pub(crate) fn actor_json(actor: &ShownActor) -> Value {
    match actor.key() {
        Some(key) => json!({"key": key, "name": actor.name()}),
        None => Value::Null,
    }
}

fn none(key: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "actor-not-found",
        format!("`{key}` is not an account of this wiki"),
    )
}

/// `GET /actor/{key}`.
#[allow(clippy::too_many_lines)]
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude_inside(&app, &client, &origin, &headers).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if caller.require("read").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading a profile needs the \"read\" right",
        );
    }
    let db: &tokio_postgres::Client = &client;
    // A name or a key, as `/activity?actor=` takes either (18 §3.2). A name whose
    // account is hidden leads nowhere, by the check below. Every answer that there is no
    // such account echoes what was asked, never the key it resolved to, so that a hidden
    // account answers as a name with no account does (0122 A7).
    let asked_for = key.trim().to_owned();
    let viewer =
        match triplespace_api_action::pages::viewer_of(&app, db, &tenant.slug, &caller.effective)
            .await
        {
            Ok(v) => v,
            Err(e) => return internal(&e),
        };
    let key = match viewer.actor_named(db, &asked_for).await {
        Ok(Some(a)) => match a.key() {
            Some(k) => k.to_owned(),
            None => return none(&asked_for),
        },
        Ok(None) => return none(&asked_for),
        Err(e) => return internal(&e),
    };
    let account = match queries::actors::account(db, &tenant.slug, &key).await {
        Ok(Some(a)) => a,
        Ok(None) => return none(&asked_for),
        Err(e) => return internal(&e),
    };
    // The account, its operator and its bots: any of them may be hidden from this reader.
    let bots = match queries::actors::subsidiaries(db, &tenant.slug, &key).await {
        Ok(b) => b,
        Err(e) => return internal(&e),
    };
    let mut asked = vec![key.clone()];
    asked.extend(account.operator.clone());
    asked.extend(bots.iter().map(|(k, _, _)| k.clone()));
    let shown = match viewer.actors(db, &asked).await {
        Ok(s) => s,
        Err(e) => return internal(&e),
    };
    let visible = |k: &str| shown.get(k).filter(|a| !a.is_hidden());
    let held = match links::of(db, &tenant.slug, &key).await {
        Ok(l) => l,
        Err(e) => return internal(&e),
    };
    let registry = IssuerRegistry::default_registry();
    let mut body = json!({
        "key": account.key,
        "name": account.name,
        "kind": account.kind,
        "status": account.status,
        "links": held
            .iter()
            .map(|(target, row)| link_json(registry, target, row))
            .collect::<Vec<_>>(),
    });
    // On a credential registry the profile is the user page (0122 §6; 25 §2.2): the
    // answer says so, and which issuer's link an award requires.
    let settings = match triplespace_accounts::settings::load(db, Some(&tenant.slug)).await {
        Ok((s, _)) => s,
        Err(e) => return internal(&e),
    };
    if settings
        .value("credentials.registry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let required = settings
            .value("credentials.require_link")
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "wikimedia-central".into());
        body["registry"] = json!({
            "required_link": (required != "none").then_some(required),
        });
    }
    if let Some(operator) = account.operator.as_deref().and_then(visible) {
        body["operator"] = actor_json(operator);
    } else if account.kind != "bot" {
        body["subsidiaries"] = bots
            .iter()
            .filter_map(|(k, _, status)| {
                let mut v = actor_json(visible(k)?);
                v["status"] = json!(status);
                Some(v)
            })
            .collect();
    }
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Class::Private,
        &[],
    )
}
