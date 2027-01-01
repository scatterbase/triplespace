//! An item's sitelinks one at a time, and what is linked (18 §3.2; 0026 §7).
//!
//! - `GET`, `PUT` and `DELETE /entity/{id}/sitelinks/{host}`: an item's link to a host,
//!   which is named as itself or by a site alias, the wiki's own among them. `PUT` takes
//!   `{title | url, badges}` and replaces the link whole, but for a mirror's badges; the writes are `wbsetsitelink`'s
//!   ([`triplespace_api_action::modules::sitelinks`]), with its refusals.
//! - `GET /sitelinks?host=`: the links to a host and, with `parents=1`, to every host beneath
//!   it, paged in the order of the hosts and then of the items.
//! - `GET /sitelinks/resolve?url=`: the item that has a page.
//!
//! ```json
//! { "id": "Q42",
//!   "sitelink": {"host": "en.wikipedia.org", "site": "enwiki", "title": "Douglas Adams",
//!                "url": "https://en.wikipedia.org/wiki/Douglas_Adams", "badges": []} }
//! ```
//!
//! A link is as the entity's JSON has it, with its host and always its URL. A write also
//! answers `lastrevid` and, where it joined one, `batch`.
//!
//! 0026 §7 (A22)

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use scatter_wikibase_model::entity::{EntityType, Sitelink};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::SiteRegistry;
use serde_json::{Map, Value, json};
use triplespace_api_action::App;
use triplespace_api_action::api::Ctx;
use triplespace_api_action::auth::bearer;
use triplespace_api_action::entity_json::title_of;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Keep, Subject, TenantWide};
use triplespace_api_action::modules::sitelinks::{
    Written, host_named, item_at, on_host, put_link, remove_link, served, shown,
};
use triplespace_api_action::response::ApiError;
use triplespace_projections::common::Partitions as _;
use triplespace_projections::link_hosts::host_of;
use triplespace_projections::read;
use triplespace_projections::sitelinks::{After, linked};

use crate::acl::{context, status_of, write_body};
use crate::entity_route::{self, error, internal};

/// The links a page holds when `limit` is not given.
pub const DEFAULT_LIMIT: i64 = 50;

/// The most links a page holds. Each item is a `Cache-Tag` of a public answer, and a hundred
/// keep the header within what proxies take.
pub const MAX_LIMIT: i64 = 100;

/// The refusal of a sitelink write or lookup: the Action API's code and what it says beside
/// it (`conflict`, `denied`, `foreign`), under the status it stands for.
fn refused(e: &ApiError) -> Response {
    let (status, code) = match e.code.as_str() {
        // The code every `/entity/{id}/…` route gives for it.
        "no-such-entity" => (StatusCode::NOT_FOUND, "entity-not-found"),
        code @ "no-such-sitelink" => (StatusCode::NOT_FOUND, code),
        code @ ("sitelink-conflict" | "ts-foreign-sitelink" | "ts-batch-rejected") => {
            (StatusCode::CONFLICT, code)
        }
        code @ ("ts-sitelink-denied" | "blocked" | "autoblocked") => (StatusCode::FORBIDDEN, code),
        code @ "readonly" => (StatusCode::SERVICE_UNAVAILABLE, code),
        code @ "internal_api_error" => (StatusCode::INTERNAL_SERVER_ERROR, code),
        code => (status_of(e), code),
    };
    let mut body = e.extra.clone();
    body.insert("code".into(), json!(code));
    body.insert("message".into(), json!(e.info));
    let mut r = error(status, code, e.info.clone());
    *r.body_mut() = axum::body::Body::from(Value::Object(body).to_string());
    r
}

fn bad_parameter(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, "bad-parameter", message)
}

/// A link as it is answered: what the entity's JSON says of it, with its host and its URL.
fn link_json(link: &Sitelink, sites: &SiteRegistry) -> Value {
    let link = served(link);
    json!({
        "host": host_of(sites, &link),
        "site": link.site,
        "title": link.title,
        "url": link.url,
        "badges": link.badges,
    })
}

/// `GET /entity/{id}/sitelinks/{host}`.
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path((id, site)): Path<(String, String)>,
) -> Response {
    let pooled = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let client: &tokio_postgres::Client = &pooled;
    let r = match entity_route::resolve(&app, client, &origin, &headers, &id).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let reader = app.l0().reader(client);
    let rules = match reader.link_rules(&r.tenant.slug).await {
        Ok(rules) => rules,
        Err(e) => return internal(&e),
    };
    let Some(host) = rules.sites.site_host(&site) else {
        return error(
            StatusCode::BAD_REQUEST,
            "not-recognized-site",
            format!("\"{site}\" is neither a host nor the ID of a site"),
        );
    };
    let current = match read::current(&reader, app.order(), &r.tenant.slug, &r.id).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let link = current
        .as_ref()
        .and_then(|c| on_host(&rules.sites, &c.resolved.entity.sitelinks, &host));
    let Some(link) = link else {
        return error(
            StatusCode::NOT_FOUND,
            "no-such-sitelink",
            format!("{} has no sitelink to {host}", r.id),
        );
    };
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        json!({"id": r.id.as_str(), "sitelink": link_json(link, &rules.sites)}).to_string(),
        Keep::About.permitted(&method, r.credentialed, false, false),
        &[Subject::Entity(r.id.as_str().to_owned())],
    )
}

/// The fields of a write's body, read: those of the link, and those every write takes, which
/// go to the request's parameters as the Action API has them.
#[derive(Debug, Default, PartialEq)]
struct Fields {
    title: Option<String>,
    url: Option<String>,
    /// `None` where the body says nothing of them.
    badges: Option<Vec<String>>,
    shared: Vec<(&'static str, String)>,
}

/// Reads a body; `link` says whether it may name one. A field that is not known is refused,
/// so that a misspelled `baserevid` does not pass for none.
fn fields(body: &Map<String, Value>, link: bool) -> Result<Fields, String> {
    let text = |name: &str, v: &Value| {
        (v.as_str().map(str::to_string)).ok_or_else(|| format!("`{name}` is a string"))
    };
    let texts = |name: &str, v: &Value| -> Result<Vec<String>, String> {
        v.as_array()
            .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect())
            .ok_or_else(|| format!("`{name}` is a list of strings"))
    };
    let mut out = Fields::default();
    for (name, v) in body.iter().filter(|(_, v)| !v.is_null()) {
        match name.as_str() {
            "title" if link => out.title = Some(text(name, v)?),
            "url" if link => out.url = Some(text(name, v)?),
            "badges" if link => out.badges = Some(texts(name, v)?),
            "summary" => out.shared.push(("summary", text(name, v)?)),
            "batch" => out.shared.push(("batch", text(name, v)?)),
            "watchlist" => out.shared.push(("watchlist", text(name, v)?)),
            "baserevid" => {
                let n = v.as_u64().ok_or("`baserevid` is a revision ID")?;
                out.shared.push(("baserevid", n.to_string()));
            }
            "tags" => {
                let tags = texts(name, v)?;
                out.shared
                    .push(("tags", format!("\u{1f}{}", tags.join("\u{1f}"))));
            }
            "bot" => {
                if v.as_bool().ok_or("`bot` is true or false")? {
                    out.shared.push(("bot", "1".into()));
                }
            }
            other => return Err(format!("`{other}` is no field of this request")),
        }
    }
    let empty = |s: &Option<String>| s.as_deref().is_none_or(|s| s.trim().is_empty());
    if link && empty(&out.title) && empty(&out.url) {
        return Err("the link's page is its `title` or its `url`".into());
    }
    Ok(out)
}

/// A write's context and fields, or the answer to it.
async fn write_of(
    app: &App,
    origin: Origin,
    headers: &HeaderMap,
    body: &Bytes,
    link: bool,
) -> Result<(Ctx, Fields), Response> {
    let mut ctx = context(app, origin, headers).await?;
    let body = write_body(app, &ctx, headers, body)?;
    let fields = fields(&body, link).map_err(|e| error(StatusCode::BAD_REQUEST, "badbody", e))?;
    for (name, value) in &fields.shared {
        ctx.params = ctx.params.with(name, Some(value.clone()));
    }
    Ok((ctx, fields))
}

/// What a write answers: the link that stands now, `null` for none.
fn written(
    ctx: &Ctx,
    headers: &HeaderMap,
    status: StatusCode,
    sites: &SiteRegistry,
    w: &Written,
) -> Response {
    let mut body = json!({
        "id": w.id.as_str(),
        "sitelink": w.link.as_ref().map(|l| link_json(l, sites)),
        "lastrevid": w.lastrevid,
    });
    let batch = ctx.batch.load(std::sync::atomic::Ordering::Relaxed);
    if batch != 0 {
        body["batch"] = json!(batch);
    }
    http_cache::respond(
        headers,
        status,
        "application/json; charset=utf-8",
        body.to_string(),
        http_cache::Class::Private,
        &[],
    )
}

/// `PUT /entity/{id}/sitelinks/{host}`.
pub async fn put(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((id, site)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let (ctx, f) = match write_of(&app, origin, &headers, &body, true).await {
        Ok(read) => read,
        Err(r) => return r,
    };
    let page = (f.title.as_deref(), f.url.as_deref());
    let w = match Box::pin(put_link(&ctx, &id, &site, page, f.badges.as_deref())).await {
        Ok(w) => w,
        Err(e) => return refused(&e),
    };
    let status = match w.was {
        None => StatusCode::CREATED,
        Some(_) => StatusCode::OK,
    };
    match ctx.reader().link_rules(&ctx.tenant.slug).await {
        Ok(rules) => written(&ctx, &headers, status, &rules.sites, &w),
        Err(e) => internal(&e),
    }
}

/// `DELETE /entity/{id}/sitelinks/{host}`.
pub async fn delete(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((id, site)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let (ctx, _) = match write_of(&app, origin, &headers, &body, false).await {
        Ok(read) => read,
        Err(r) => return r,
    };
    let w = match Box::pin(remove_link(&ctx, &id, &site)).await {
        Ok(w) => w,
        Err(e) => return refused(&e),
    };
    match ctx.reader().link_rules(&ctx.tenant.slug).await {
        Ok(rules) => written(&ctx, &headers, StatusCode::OK, &rules.sites, &w),
        Err(e) => internal(&e),
    }
}

/// A lookup's context. An outsider of a private wiki is refused before anything is looked
/// up: the wiki's site aliases and its lists of hosts are its own (09 §4.7).
async fn inside(app: &App, origin: Origin, headers: &HeaderMap) -> Result<Ctx, Response> {
    let ctx = context(app, origin, headers).await?;
    match triplespace_api_action::pages::private_to(&ctx).await {
        Ok(false) => Ok(ctx),
        Ok(true) => Err(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "this wiki is private",
        )),
        Err(e) => Err(refused(&e)),
    }
}

/// `limit`: [`DEFAULT_LIMIT`] when absent, and no more than [`MAX_LIMIT`].
fn limit_of(q: &BTreeMap<String, String>) -> Result<i64, String> {
    match q.get("limit") {
        None => Ok(DEFAULT_LIMIT),
        Some(v) => v
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| format!("limit must be 1 to {MAX_LIMIT}")),
    }
}

/// `continue`, as [`token`] writes it.
fn after_of(q: &BTreeMap<String, String>) -> Result<Option<After>, String> {
    let Some(v) = q.get("continue").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    v.split_once('|')
        .map(|(host, id)| Some((host.to_string(), id.to_string())))
        .ok_or_else(|| "`continue` is not one this route gave".into())
}

/// Where a page ends, as `continue` carries it: the host and the entity. Neither holds a bar.
fn token((host, id): &After) -> String {
    format!("{host}|{id}")
}

/// `GET /sitelinks`.
pub async fn list(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let (limit, after) = match limit_of(&q).and_then(|l| Ok((l, after_of(&q)?))) {
        Ok(read) => read,
        Err(e) => return bad_parameter(e),
    };
    let beneath = match q.get("parents").map(String::as_str) {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return bad_parameter("parents is 0 or 1"),
    };
    let Some(site) = q.get("host").map(|h| h.trim()).filter(|h| !h.is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "param-missing",
            "`host` is the host whose links are listed",
        );
    };
    let ctx = match inside(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let host = match host_named(&ctx, site).await {
        Ok(h) => h,
        Err(e) => return refused(&e),
    };
    let hidden = match ctx.viewer().await {
        Ok(v) => &v.hidden,
        Err(e) => return refused(&e),
    };
    let (reader, slug) = (ctx.reader(), &ctx.tenant.slug);
    let from = (host.as_str(), beneath);
    let page = linked(
        &reader,
        app.order(),
        slug,
        hidden,
        from,
        after.as_ref(),
        limit,
    )
    .await;
    let (links, next) = match page {
        Ok(p) => p,
        Err(e) => return internal(&e),
    };
    let rules = match reader.link_rules(slug).await {
        Ok(r) => r,
        Err(e) => return internal(&e),
    };
    let rows: Vec<Value> = links
        .iter()
        .map(|l| {
            let title = EntityId::parse(&l.entity_id).map_or_else(
                |_| l.entity_id.clone(),
                |id| title_of(&id, &EntityType::parse(&l.entity_type)).1,
            );
            json!({
                "id": l.entity_id,
                "title": title,
                "type": l.entity_type,
                "sitelink": link_json(&shown(&l.link, &rules.sites), &rules.sites),
            })
        })
        .collect();
    let mut body = json!({"host": host, "links": rows});
    if let Some(next) = &next {
        body["continue"] = json!(token(next));
    }
    let subjects: Vec<Subject> = links
        .iter()
        .map(|l| Subject::Entity(l.entity_id.clone()))
        .collect();
    let credentialed = ctx.caller.has_session() || bearer(&headers).is_some();
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Keep::Tenant(TenantWide::List).permitted(&method, credentialed, false, false),
        &subjects,
    )
}

/// `GET /sitelinks/resolve`.
pub async fn resolve(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let Some(url) = q.get("url").map(|u| u.trim()).filter(|u| !u.is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "param-missing",
            "`url` is the page whose item is asked for",
        );
    };
    let ctx = match inside(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (url, id) = match item_at(&ctx, url).await {
        Ok((url, Some(id))) => (url, id),
        Ok((url, None)) => {
            return error(
                StatusCode::NOT_FOUND,
                "unresolved",
                format!("no item has a sitelink to {url}"),
            );
        }
        Err(e) => return refused(&e),
    };
    let title =
        EntityId::parse(&id).map_or_else(|_| id.clone(), |id| title_of(&id, &EntityType::Item).1);
    let credentialed = ctx.caller.has_session() || bearer(&headers).is_some();
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        json!({"url": url, "id": id, "title": title, "type": "item"}).to_string(),
        Keep::About.permitted(&method, credentialed, false, false),
        &[Subject::Entity(id)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(body: &Value, link: bool) -> Result<Fields, String> {
        fields(body.as_object().unwrap(), link)
    }

    // 18 §3.2; 0026 §7: a write's fields are the link's and every write's, and no other.
    #[test]
    fn a_body_is_read_whole_or_refused() {
        let f = read(
            &json!({"title": "A", "badges": ["Q1"], "baserevid": 7, "tags": ["a|b", "c"],
                    "bot": false, "summary": null}),
            true,
        )
        .unwrap();
        assert_eq!(
            (f.title.as_deref(), f.badges),
            (Some("A"), Some(vec!["Q1".into()]))
        );
        let tags = "\u{1f}a|b\u{1f}c".to_string();
        assert_eq!(f.shared, [("baserevid", "7".into()), ("tags", tags)]);
        for (body, link) in [
            (json!({}), true),
            (json!({"title": " "}), true),
            (json!({"title": "A", "baserev": 7}), true),
            (json!({"title": "A", "baserevid": "7"}), true),
            (json!({"title": "A", "badges": "Q1"}), true),
            (json!({"title": "A"}), false),
        ] {
            assert!(read(&body, link).is_err(), "{body}");
        }
        assert_eq!(read(&json!({}), false), Ok(Fields::default()));
    }

    #[test]
    fn a_page_is_continued_from_its_last_link() {
        let at = ("en.wikipedia.org".to_string(), "Q42".to_string());
        let q = |v: String| BTreeMap::from([("continue".to_string(), v)]);
        assert_eq!(after_of(&q(token(&at))), Ok(Some(at)));
        assert_eq!(after_of(&q(String::new())), Ok(None));
        assert!(after_of(&q("Q42".into())).is_err());
    }
}
