//! `GET /nuke/preview` and `POST /nuke` (0047 §7, §11; 18 §3.2; 21 §4.1): what an
//! account, with its subsidiaries, or a change tag did on the tenant inside a window,
//! grouped by kind with what would be left alone marked; and the job that deletes, rolls
//! back and hides the selection, queued for the runner. Both need the `nuke` right.
//!
//! `target` is a user name or an actor key; `from` and `until` are timestamps; `pattern`
//! is a `LIKE` pattern and `namespace` a number. `POST /nuke` takes the same fields in
//! its body with `select` (the candidates' IDs, all of them where absent), `reason`, and,
//! above `nuke.confirm_threshold` candidates, `confirm`: the target's name typed again.
//! `deletetalk` takes the talk page of a deleted page or entity with it, and
//! `hide_summaries` hides the edit summaries of the target's records under the selection,
//! which needs `deleterevision` as well.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};
use triplespace_api_action::App;
use triplespace_api_action::activity::actor_key_of;
use triplespace_api_action::api::Ctx;
use triplespace_api_action::edit::now_micros;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::pages::Site;
use triplespace_api_ingest::authority::Authority;
use triplespace_api_ingest::jobs::{self, Kind, Submission};
use triplespace_api_ingest::nuke::{Candidate, NukeRequest, candidates};
use triplespace_projections::feed::parse_timestamp;
use triplespace_projections::read::iso8601;

use crate::entity_route::{error, internal};

/// `nuke.confirm_threshold`'s default (23 §3.2).
const CONFIRM_THRESHOLD: u64 = 500;

fn ok(headers: &HeaderMap, body: &Value) -> Response {
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Class::Private,
        &[],
    )
}

#[allow(clippy::unnecessary_box_returns)] // every caller returns it boxed
fn bad(code: &str, message: impl Into<String>) -> Box<Response> {
    Box::new(error(StatusCode::BAD_REQUEST, code, message))
}

/// The request a set of fields describes, and the target's name as it was given.
async fn request_of(
    ctx: &Ctx,
    field: impl Fn(&str) -> Option<String>,
) -> Result<(NukeRequest, String), Box<Response>> {
    let text = |name: &str| {
        field(name)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let (target, tag) = (text("target"), text("tag"));
    let named = match (&target, &tag) {
        (Some(t), None) | (None, Some(t)) => t.clone(),
        _ => {
            return Err(bad(
                "nuke-target",
                "name an account with `target` or a change tag with `tag`, one of them",
            ));
        }
    };
    let target = match target {
        Some(name) => Some(
            actor_key_of(ctx, &name)
                .await
                .map_err(|e| Box::new(internal(&e)))?
                .ok_or_else(|| {
                    Box::new(error(
                        StatusCode::NOT_FOUND,
                        "nosuchuser",
                        format!("there is no user by the name \"{name}\""),
                    ))
                })?,
        ),
        None => None,
    };
    let time = |name: &str| -> Result<Option<u64>, Box<Response>> {
        match text(name) {
            None => Ok(None),
            Some(s) => parse_timestamp(&s)
                .map(Some)
                .ok_or_else(|| bad("badtimestamp", format!("`{name}` is not a timestamp"))),
        }
    };
    let namespace = match text("namespace") {
        None => None,
        Some(s) => Some(
            s.parse::<i32>()
                .map_err(|_| bad("badnamespace", "`namespace` is a namespace number"))?,
        ),
    };
    let subsidiaries = !matches!(text("subsidiaries").as_deref(), Some("0" | "false" | "no"));
    Ok((
        NukeRequest {
            target,
            tag,
            subsidiaries,
            from: time("from")?,
            until: time("until")?,
            pattern: text("pattern"),
            namespace,
            select: None,
            reason: None,
            deletetalk: false,
            hide_summaries: false,
        },
        named,
    ))
}

/// The tenant's `nuke.confirm_threshold`.
async fn threshold(ctx: &Ctx) -> Result<u64, Box<Response>> {
    let (settings, _) = triplespace_accounts::settings::load(ctx.db(), Some(&ctx.tenant.slug))
        .await
        .map_err(|e| Box::new(internal(&e)))?;
    Ok(settings
        .value("nuke.confirm_threshold")
        .and_then(|v| v.as_u64())
        .unwrap_or(CONFIRM_THRESHOLD))
}

/// A candidate as the routes show it: its title with the namespace's name.
fn shown(site: &Site, c: &Candidate) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    if let (Some(ns), true) = (c.ns, c.id.starts_with("page:")) {
        v["title"] = json!(site.prefixed(ns, &c.title));
    }
    v
}

fn need_nuke(ctx: &Ctx) -> Result<(), Box<Response>> {
    if ctx.caller.require("nuke").is_err() {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "Nuke needs the \"nuke\" right",
        )));
    }
    Ok(())
}

async fn preview_of(ctx: &Ctx, q: &BTreeMap<String, String>) -> Result<Value, Box<Response>> {
    need_nuke(ctx)?;
    let (request, named) = request_of(ctx, |name| q.get(name).cloned()).await?;
    let now = now_micros();
    let (found, actors) = candidates(
        ctx.db(),
        &ctx.tenant.slug,
        &request,
        &ctx.caller.effective,
        now,
    )
    .await
    .map_err(|e| Box::new(internal(&e)))?;
    let site = Site::load(ctx)
        .await
        .map_err(|e| Box::new(crate::acl::refused(&e)))?;
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for c in &found {
        let group = serde_json::to_value(c.group)
            .ok()
            .and_then(|g| g.as_str().map(str::to_string))
            .unwrap_or_default();
        *counts.entry(group).or_default() += 1;
    }
    let actionable = found.iter().filter(|c| c.left.is_none()).count();
    let mut out = json!({
        "named": named,
        "subsidiaries": request.subsidiaries,
        "actors": actors,
        "confirm_threshold": threshold(ctx).await?,
        "counts": counts,
        "actionable": actionable,
        "candidates": found.iter().map(|c| shown(&site, c)).collect::<Vec<_>>(),
    });
    if let Some(t) = &request.target {
        out["target"] = json!(t);
    }
    if let Some(t) = &request.tag {
        out["tag"] = json!(t);
    }
    for (name, at) in [("from", request.from), ("until", request.until)] {
        if let Some(at) = at {
            out[name] = json!(iso8601(at));
        }
    }
    Ok(out)
}

/// `GET /nuke/preview`: the candidates, grouped.
pub async fn preview(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let ctx = match crate::acl::context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match preview_of(&ctx, &q).await {
        Ok(v) => ok(&headers, &v),
        Err(r) => *r,
    }
}

async fn start(app: &App, ctx: &Ctx, object: &Map<String, Value>) -> Result<Value, Box<Response>> {
    need_nuke(ctx)?;
    let Some(actor) = ctx.caller.identity.actor_key.clone() else {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "notloggedin",
            "an account is needed",
        )));
    };
    let field = |name: &str| match object.get(name) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    };
    let (mut request, named) = request_of(ctx, field).await?;
    request.reason = object
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    request.select = match object.get("select") {
        None | Some(Value::Null) => None,
        Some(Value::Array(ids)) => Some(
            ids.iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| bad("badselect", "`select` is a list of candidate IDs"))?,
        ),
        Some(_) => return Err(bad("badselect", "`select` is a list of candidate IDs")),
    };
    let flag = |name: &str| {
        matches!(object.get(name), Some(Value::Bool(true)))
            || matches!(field(name).as_deref(), Some("1" | "true" | "yes"))
    };
    request.deletetalk = flag("deletetalk");
    request.hide_summaries = flag("hide_summaries");
    if request.hide_summaries && ctx.caller.require("deleterevision").is_err() {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "hiding edit summaries needs the \"deleterevision\" right",
        )));
    }
    // How much the job would act on, as things stand: nothing is queued for nothing, and
    // a large job asks for the target's name again (0047 §7 step 2).
    let (found, _) = candidates(
        ctx.db(),
        &ctx.tenant.slug,
        &request,
        &ctx.caller.effective,
        now_micros(),
    )
    .await
    .map_err(|e| Box::new(internal(&e)))?;
    let chosen = found
        .iter()
        .filter(|c| c.left.is_none())
        .filter(|c| request.select.as_ref().is_none_or(|s| s.contains(&c.id)))
        .count();
    if chosen == 0 {
        return Err(bad("nuke-nothing", "nothing of the selection can be nuked"));
    }
    let limit = threshold(ctx).await?;
    if u64::try_from(chosen).unwrap_or(u64::MAX) > limit
        && object.get("confirm").and_then(Value::as_str).map(str::trim) != Some(named.as_str())
    {
        return Err(Box::new(error(
            StatusCode::CONFLICT,
            "nuke-confirm",
            format!(
                "more than {limit} items would be nuked: repeat the target's name, \"{named}\", in `confirm`"
            ),
        )));
    }
    let params = serde_json::to_value(&request).map_err(|e| Box::new(internal(&e)))?;
    let job = jobs::submit(
        app.store(),
        &Submission {
            tenant: ctx.tenant.slug.clone(),
            kind: Kind::Nuke,
            params,
            payload: None,
            actor,
            authority: Authority::of(&ctx.caller.narrowing, "nuke"),
        },
    )
    .await
    .map_err(|e| Box::new(internal(&e)))?;
    Ok(json!({
        "job": job,
        "status": "queued",
        "candidates": chosen,
        "links": {"page": format!("/wiki/Special:Jobs/{job}")},
    }))
}

/// `POST /nuke`: starts the job; returns its ID.
pub async fn post(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ctx = match crate::acl::context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let object = match crate::acl::write_body(&app, &ctx, &headers, &body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    match start(&app, &ctx, &object).await {
        Ok(v) => ok(&headers, &v),
        Err(r) => *r,
    }
}
