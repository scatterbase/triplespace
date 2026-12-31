//! `GET /activity` (0012 §5; 0020 §4–5; 16 §4): a feed as the site shows it, in the
//! row shape of 16 §3.1.
//!
//! Parameters, each optional:
//!
//! - `target={kind}:{id}` — the one-target set: `entity:Q6`, `page:12`, `actor:local:7`,
//!   `job:8`. Without it, the everything set.
//! - `set=watchlist` — the caller's watch set (16 §4.2–4.3), each row with `unseen` when
//!   it is a change they have not seen; mirror syncs on by default, as for a target.
//!   Needs an account and `viewmywatchlist`; the response is private.
//! - `actor={key or name}` — rows by one actor: contributions.
//! - `kind=edit|sync|log|job|erased` — row kinds, several with `|`. The default is every
//!   kind but `sync` for the everything set (16 §4.2), every kind for a target.
//! - `source=local|mirror/wikidata|…` — graphs, several with `|`: a history's source
//!   switch (19 §3.5).
//! - `syncs=on|off` — the sync switch of 16 §4.2, a shorthand on `kind`.
//! - `namespace={n}` — entity namespaces, several with `|`.
//! - `tag`, `job`, `exclude_actor`, `log_type`, `log_action`.
//! - `setting={key}` — the `settings/change` events that changed one setting or tenancy
//!   switch: its history (0085 §4).
//! - `changed=labels|labels:en|claims:P31|…` — entity edits that touched one of these
//!   parts, optionally by language, site or property; several with `|` (16 §4.1).
//! - `show=bot|!bot|minor|!minor|new|!new|patrolled|!patrolled`.
//! - `since`, `until` — ISO 8601 or MediaWiki timestamps.
//! - `dir=older|newer` — `older` (newest first) by default.
//! - `limit` — rows per page, 50 by default, 500 at most.
//! - `continue` — the `next` token of the previous page.
//! - `lang` — the language of the targets' labels, with `mul` and `en` as fallbacks.
//!
//! The response is `{"rows": [...], "next": token?}`. The *related* set waits for its
//! projection (16 §4.2).
//!
//! `GET /activity/stream` is the same feed as server-sent events (16 §4.4; 0020 §5,
//! A23): [`stream`]. It takes the parameters above but `dir`, `limit` and `continue`.
//! It opens with a `ready` event and then sends a `change` event per row written from
//! then on, its `data` the row as `GET /activity` gives it, in commit order within each
//! partition. Every event's `id` is the vector of per-partition high-water marks,
//! `{"partition": offset, …}`, which `Last-Event-ID` (or `from`) resumes after. What
//! the caller may read, and a watchlist's members, are those of the moment it
//! subscribed; the stream is polled from `view.activity` once a second, and ends on a
//! database failure, for the consumer to resume.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::activity::{actor_key_of, ts_row, viewer};
use triplespace_api_action::auth::{Caller, bearer};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class, Keep, TenantWide};
use triplespace_api_action::tenant::{self, Tenant};
use triplespace_projections::feed::{
    self, Cursor, Direction, Feed, Flag, TargetSet, parse_timestamp, target_kind,
};

/// A REST error: `{"code": …, "message": …}` with a status.
fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = json!({"code": code, "message": message.into()}).to_string();
    http_cache::private((
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body,
    ))
}

/// The default and the most rows per page.
const DEFAULT_LIMIT: usize = 50;

/// A target parameter: `{kind}:{id}`.
fn target_of(s: &str) -> Option<TargetSet> {
    let (kind, id) = s.split_once(':')?;
    let kind = match kind {
        "entity" => target_kind::ENTITY,
        "page" => target_kind::PAGE,
        "actor" => target_kind::ACTOR,
        "job" => target_kind::JOB,
        "record" => target_kind::RECORD,
        _ => return None,
    };
    (!id.is_empty()).then(|| TargetSet::Target {
        kind,
        id: id.to_string(),
    })
}

/// The entity types a namespace list selects.
fn entity_types_of(namespaces: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for ns in namespaces.split('|').filter(|s| !s.is_empty()) {
        match ns {
            "*" => return Ok(Vec::new()),
            "120" => out.push("item".into()),
            "122" => out.push("property".into()),
            "146" => out.push("lexeme".into()),
            "210" => out.push("domain".into()),
            "212" => out.push("keyword".into()),
            "216" => out.push("notation".into()),
            "314" => out.push("remote".into()),
            other if other.parse::<i64>().is_ok() => {}
            other => return Err(format!("\"{other}\" is not a namespace")),
        }
    }
    Ok(out)
}

/// The feed a query asks for.
#[allow(clippy::too_many_lines)]
pub(crate) async fn feed_of(
    ctx: &triplespace_api_action::api::Ctx,
    q: &BTreeMap<String, String>,
    preset: Option<TargetSet>,
) -> Result<Feed, Response> {
    let bad = |name: &str, v: &str| {
        error(
            StatusCode::BAD_REQUEST,
            "bad-parameter",
            format!("\"{v}\" is not a value for {name}"),
        )
    };
    let internal = |e: &dyn std::fmt::Display| {
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
    };
    let mut feed = Feed::everything(DEFAULT_LIMIT);
    let mut targeted = false;
    if let Some(t) = preset {
        feed.set = t;
        targeted = true;
    } else if let Some(t) = q.get("target") {
        feed.set = target_of(t).ok_or_else(|| bad("target", t))?;
        targeted = true;
        // A target named in the query passed no gate of its own, as a page's or an
        // entity's history route has: the change rows of a deleted page or entity are
        // for those who may read deleted revisions, and for no one else (16 §4.1; 09
        // §6.2; 0020 A26).
        feed.filters.live_only = ctx.caller.require("deletedhistory").is_err();
    }
    if let Some(sources) = q.get("source") {
        feed.filters.sources = sources
            .split('|')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    if let Some(a) = q.get("actor") {
        let key = actor_key_of(ctx, a)
            .await
            .map_err(|e| internal(&e))?
            .unwrap_or_else(|| a.clone());
        match &feed.set {
            TargetSet::Everything => feed.set = TargetSet::Actor(key),
            _ => feed.filters.actor = Some(key),
        }
        targeted = true;
    }
    if let Some(k) = q.get("kind") {
        let kinds: Vec<String> = k
            .split('|')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(unknown) = kinds.iter().find(|k| !feed::KINDS.contains(&k.as_str())) {
            return Err(bad("kind", unknown));
        }
        feed.filters.kinds = kinds;
    } else {
        feed.filters.kinds = feed::KINDS.iter().map(|s| (*s).to_string()).collect();
        let syncs = match q.get("syncs").map(String::as_str) {
            Some("on") => true,
            Some("off") => false,
            None => targeted,
            Some(other) => return Err(bad("syncs", other)),
        };
        if !syncs {
            feed.filters.kinds.retain(|k| k != "sync");
        }
    }
    if let Some(ns) = q.get("namespace") {
        feed.filters.entity_types = entity_types_of(ns).map_err(|e| bad("namespace", &e))?;
    }
    if let Some(t) = q.get("tag") {
        feed.filters.tag = Some(t.clone());
    }
    if let Some(c) = q.get("changed") {
        for s in c.split('|').filter(|s| !s.is_empty()) {
            match feed::Changed::parse(s) {
                Some(part) => feed.filters.changed.push(part),
                None => return Err(bad("changed", s)),
            }
        }
    }
    if let Some(j) = q.get("job") {
        feed.filters.job = Some(j.parse().map_err(|_| bad("job", j))?);
    }
    if let Some(a) = q.get("exclude_actor") {
        feed.filters.exclude_actor = Some(
            actor_key_of(ctx, a)
                .await
                .map_err(|e| internal(&e))?
                .unwrap_or_else(|| a.clone()),
        );
    }
    // A `log` kind takes the records that are also log events: a thread's `create` or a
    // page's `move`, which are `edit` rows with a log ID (16 §2.3), as `list=logevents`
    // takes them.
    if feed.filters.kinds.iter().any(|k| k == "log") {
        feed.filters.log_events = true;
    }
    if let Some(t) = q.get("log_type") {
        feed.filters.log_type = Some(t.clone());
    }
    if let Some(a) = q.get("log_action") {
        feed.filters.log_action = Some(a.clone());
    }
    if let Some(key) = q.get("setting").filter(|k| !k.is_empty()) {
        feed.filters.setting = Some(key.clone());
    }
    if let Some(show) = q.get("show") {
        let show: Vec<String> = show.split('|').map(str::to_string).collect();
        feed.filters.bot = Flag::from_show(&show, "bot");
        feed.filters.minor = Flag::from_show(&show, "minor");
        feed.filters.new = Flag::from_show(&show, "new");
        feed.filters.patrolled = Flag::from_show(&show, "patrolled");
    }
    if let Some(s) = q.get("since") {
        feed.filters.since = Some(parse_timestamp(s).ok_or_else(|| bad("since", s))?);
    }
    if let Some(u) = q.get("until") {
        feed.filters.until = Some(parse_timestamp(u).ok_or_else(|| bad("until", u))?);
    }
    feed.direction = match q.get("dir").map(String::as_str) {
        None | Some("older") => Direction::Older,
        Some("newer") => Direction::Newer,
        Some(other) => return Err(bad("dir", other)),
    };
    if let Some(l) = q.get("limit") {
        let n: usize = l.parse().map_err(|_| bad("limit", l))?;
        feed.limit = n.clamp(1, feed::MAX_LIMIT);
    }
    if let Some(c) = q.get("continue") {
        feed.cursor = Some(Cursor::parse(c).ok_or_else(|| bad("continue", c))?);
    }
    let lang = q.get("lang").map_or("en", String::as_str).to_string();
    feed.languages = if lang == "en" {
        vec!["en".into(), "mul".into()]
    } else {
        vec![lang, "mul".into(), "en".into()]
    };
    Ok(feed)
}

/// The handler.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    serve(app, origin, &method, &headers, &q, None).await
}

/// A caller's watch set as a feed reads it: the holder, the watches and their expansion.
type Holding = (
    String,
    Vec<triplespace_accounts::watch::Watch>,
    triplespace_projections::watched::Expanded,
);

/// A request for a feed, checked: who asks, what they asked for and what they may see.
struct Asked {
    ctx: triplespace_api_action::api::Ctx,
    feed: Feed,
    viewer: feed::Viewer,
    /// The caller's watch set, for `set=watchlist`.
    holding: Option<Holding>,
    credentialed: bool,
}

/// Checks a request for a feed: the tenant, the caller's right to read, the watch set
/// when it is asked for, the feed and the viewer. `Err` is the answer to give instead.
#[allow(clippy::too_many_lines)]
async fn asked(
    app: App,
    origin: Origin,
    headers: &HeaderMap,
    q: &BTreeMap<String, String>,
    preset: Option<TargetSet>,
) -> Result<Asked, Response> {
    let internal = |e: &dyn std::fmt::Display| {
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
    };
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return Err(internal(&e)),
    };
    let tenant = match tenant::resolve(&app, &**client, &origin, headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return Err(error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            ));
        }
        Err(e) => return Err(internal(&e)),
    };
    let caller = match Caller::resolve(&**client, &tenant.slug, headers).await {
        Ok(c) => c,
        Err(e) => return Err(internal(&e.info)),
    };
    if caller.require("read").is_err() {
        return Err(error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading needs the \"read\" right",
        ));
    }
    let credentialed = caller.has_session() || bearer(headers).is_some();
    let ctx = triplespace_api_action::api::Ctx {
        accounts: tokio::sync::OnceCell::new(),
        app: app.clone(),
        client,
        tenant,
        origin,
        params: triplespace_api_action::params::Params::default(),
        caller,
        formatversion: 2,
        set_cookie: None,
        warnings: Vec::new(),
        cache_class: Keep::Tenant(TenantWide::List),
        subjects: Vec::new(),
        accept_language: None,
        batch: std::sync::atomic::AtomicU64::new(0),
        unchanged: std::sync::Mutex::new(None),
        conflict_patched: std::sync::atomic::AtomicBool::new(false),
        epochs: std::sync::Arc::default(),
        viewer: tokio::sync::OnceCell::new(),
        get: false,
        if_none_match: None,
        version_etag: None,
        module: "main".into(),
    };
    // The caller's watch set (16 §4.3).
    let mut holding = None;
    let mut preset = preset;
    if q.get("set").map(String::as_str) == Some("watchlist") {
        let Some(holder) = ctx.caller.identity.actor_key.clone() else {
            return Err(error(
                StatusCode::FORBIDDEN,
                "notloggedin",
                "a watchlist needs an account",
            ));
        };
        if ctx.caller.require("viewmywatchlist").is_err() {
            return Err(error(
                StatusCode::FORBIDDEN,
                "permissiondenied",
                "reading a watchlist needs the \"viewmywatchlist\" right",
            ));
        }
        match triplespace_api_action::watching::watch_set(&ctx, &holder).await {
            Ok((watches, x)) => {
                preset = Some(triplespace_api_action::watching::target_set(&x));
                holding = Some((holder, watches, x));
            }
            Err(e) => return Err(internal(&e.info)),
        }
    } else if let Some(s) = q.get("set") {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad-parameter",
            format!("\"{s}\" is not a value for set"),
        ));
    }
    let feed = match feed_of(&ctx, q, preset).await {
        Ok(f) => f,
        Err(r) => return Err(r),
    };
    let viewer = match viewer(&ctx).await {
        Ok(v) => v,
        Err(e) => return Err(internal(&e.info)),
    };
    Ok(Asked {
        ctx,
        feed,
        viewer,
        holding,
        credentialed,
    })
}

/// Marks each row of a watchlist with whether its holder has seen it (16 §4.3).
fn mark_unseen(rows: &mut [Value], read: &[feed::Row], holding: &Holding) {
    let (holder, watches, x) = holding;
    for (v, r) in rows.iter_mut().zip(read) {
        let unseen = match (r.target.kind, r.target.id.as_deref()) {
            (Some(k), Some(id)) => triplespace_api_action::watching::unseen(
                watches,
                x,
                k,
                id,
                i64::try_from(r.time).unwrap_or(i64::MAX),
                r.actor_key(),
                holder,
            ),
            _ => false,
        };
        v["unseen"] = json!(unseen);
    }
}

/// Serves a feed: the one the query names, or the `preset` target set, which
/// `GET /entity/{id}/history` passes ([`crate::history`]).
pub(crate) async fn serve(
    app: App,
    origin: Origin,
    method: &Method,
    headers: &HeaderMap,
    q: &BTreeMap<String, String>,
    preset: Option<TargetSet>,
) -> Response {
    let internal = |e: &dyn std::fmt::Display| {
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
    };
    let Asked {
        ctx,
        feed,
        viewer,
        holding,
        credentialed,
    } = match asked(app, origin, headers, q, preset).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let page = match feed::query(ctx.db(), &ctx.tenant.slug, &feed, &viewer).await {
        Ok(p) => p,
        Err(e) => return internal(&e),
    };
    let names =
        match triplespace_projections::pages::TenantNames::load(ctx.db(), &ctx.tenant.slug).await {
            Ok(n) => n,
            Err(e) => return internal(&e),
        };
    let mut body = body(&ctx.tenant, &names, &feed, &page);
    if let Some(holding) = &holding {
        if let Some(rows) = body["rows"].as_array_mut() {
            mark_unseen(rows, &page.rows, holding);
        }
        body["set"] = json!("watchlist");
    }
    let body = body.to_string();
    // A feed changes with every write, so the public form caches only briefly at L2
    // (18 §3.1). A history is about its entity or its page, whose hiding or erasure
    // purges it; a feed of no one subject carries its tenant's tag alone, as a list does
    // (03 §12.4). A watchlist is private.
    let class = if holding.is_some() {
        Class::Private
    } else {
        Keep::Tenant(TenantWide::List).permitted(method, credentialed, false, false)
    };
    let subjects: Vec<http_cache::Subject> = match &feed.set {
        TargetSet::Target { id, kind } if *kind == target_kind::ENTITY => {
            vec![http_cache::Subject::Entity(id.clone())]
        }
        TargetSet::Target { id, kind } if *kind == target_kind::PAGE => id
            .parse()
            .ok()
            .map(http_cache::Subject::Page)
            .into_iter()
            .collect(),
        // A cluster's history changes with any member's.
        TargetSet::Cluster { id, members } => std::iter::once(id)
            .chain(members)
            .map(|m| http_cache::Subject::Entity(m.clone()))
            .collect(),
        TargetSet::Talk(page)
        | TargetSet::Titled {
            page: Some(page), ..
        } => {
            vec![http_cache::Subject::Page(*page)]
        }
        _ => Vec::new(),
    };
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body,
        class,
        &subjects,
    )
}

/// How often an idle stream looks for new rows.
const POLL: Duration = Duration::from_secs(1);

/// What a stream holds between polls: no connection, so an idle subscriber costs the
/// pool nothing.
struct Subscription {
    app: App,
    tenant: Tenant,
    names: triplespace_projections::pages::TenantNames,
    feed: Feed,
    viewer: feed::Viewer,
    /// What the caller came with, its session or key: who it is and what it may read are
    /// asked again whenever there are rows to send.
    credentials: HeaderMap,
    /// The address the subscription came from: the blocks on it hold for the stream as they
    /// did for the request (09 §3.5), and those set since as well.
    address: Option<std::net::IpAddr>,
    /// The caller as last resolved.
    caller: Caller,
    holding: Option<Holding>,
    /// The views as the stream began on them ([`triplespace_projections::tenants::whole`]).
    views: Option<i64>,
    /// Where the next poll reads from.
    marks: feed::Marks,
    /// The marks as of the last event sent: the next event's ID once its row is added.
    sent: feed::Marks,
    queue: VecDeque<(feed::Row, Value)>,
}

/// The next `change` event of a stream: the next row read, or, when none is left, the
/// rows written since the marks, looked for once a [`POLL`] until there are some. `None`
/// ends the stream, on a database failure or once a rebuild has emptied the views (0013
/// A133); the consumer resumes from its last event's ID.
async fn next_change(
    mut sub: Subscription,
) -> Option<(Result<SseEvent, Infallible>, Subscription)> {
    loop {
        if let Some((row, data)) = sub.queue.pop_front() {
            sub.sent
                .insert(row.partition, i64::try_from(row.offset).unwrap_or(i64::MAX));
            let event = SseEvent::default()
                .id(feed::marks_token(&sub.sent))
                .event("change")
                .data(data.to_string());
            return Some((Ok(event), sub));
        }
        // Every row read is sent: what the filters passed over is passed too.
        sub.sent.clone_from(&sub.marks);
        let client = triplespace_api_action::lease::get(sub.app.pool())
            .await
            .ok()?;
        let (mut rows, mut next) = feed::since(
            &**client,
            &sub.tenant.slug,
            &sub.feed,
            &sub.viewer,
            &sub.marks,
        )
        .await
        .ok()?;
        // No row of a target the caller may not read is sent, whenever the restriction
        // was written or the caller left the group it names (09 §5.3; 0020 A24, A25):
        // something was written since the last read, so the caller is resolved again and
        // what is hidden from it asked again, and where either has changed the rows are
        // read again. A stream nothing is written under asks nothing more. A caller that
        // is no longer who subscribed, or may no longer read, is sent nothing further:
        // the stream ends, and a new subscription answers it as it now stands.
        if next != sub.marks {
            let caller =
                Caller::resolve_at(&**client, &sub.tenant.slug, &sub.credentials, sub.address)
                    .await
                    .ok()?;
            if caller.identity.actor_key != sub.caller.identity.actor_key
                || caller.require("read").is_err()
            {
                return None;
            }
            let viewer = triplespace_api_action::pages::viewer_of(
                &sub.app,
                &**client,
                &sub.tenant.slug,
                &caller.effective,
            )
            .await
            .ok()?;
            sub.caller = caller;
            if !viewer.reads_alike(&sub.viewer) {
                sub.viewer = viewer;
                (rows, next) = feed::since(
                    &**client,
                    &sub.tenant.slug,
                    &sub.feed,
                    &sub.viewer,
                    &sub.marks,
                )
                .await
                .ok()?;
            }
            // What a rebuild has made again of the views it emptied may lack what hides
            // it: the stream ends, and a new subscription is answered when the views are
            // whole (0013 A133).
            if !triplespace_projections::tenants::still_whole(&**client, sub.views)
                .await
                .ok()?
            {
                return None;
            }
        }
        drop(client);
        sub.marks = next;
        if rows.is_empty() {
            tokio::time::sleep(POLL).await;
            continue;
        }
        let namespaces = sub.names.named();
        let mut values: Vec<Value> = rows
            .iter()
            .map(|r| ts_row(&sub.tenant, &namespaces, r))
            .collect();
        if let Some(holding) = &sub.holding {
            mark_unseen(&mut values, &rows, holding);
        }
        sub.queue.extend(rows.into_iter().zip(values));
    }
}

/// `GET /activity/stream` (16 §4.4; 0020 §5, A23): a feed as server-sent events.
pub async fn stream(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let internal = |e: &dyn std::fmt::Display| {
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
    };
    // A stream has no page: the paging parameters are refused, not ignored.
    for name in ["dir", "limit", "continue"] {
        if q.contains_key(name) {
            return error(
                StatusCode::BAD_REQUEST,
                "bad-parameter",
                format!("a stream takes no {name}"),
            );
        }
    }
    let given = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .or_else(|| q.get("from").map(String::as_str));
    let resumed = match given.map(feed::parse_marks) {
        None => None,
        Some(Some(m)) => Some(m),
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "bad-parameter",
                "a stream resumes from the ID of one of its events",
            );
        }
    };
    let Asked {
        ctx,
        mut feed,
        viewer,
        holding,
        ..
    } = match asked(app.clone(), origin, &headers, &q, None).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    feed.limit = feed::MAX_LIMIT;
    let names =
        match triplespace_projections::pages::TenantNames::load(ctx.db(), &ctx.tenant.slug).await {
            Ok(n) => n,
            Err(e) => return internal(&e),
        };
    let marks = match resumed {
        Some(m) => m,
        None => match feed::marks_now(ctx.db(), &ctx.tenant.slug).await {
            Ok(m) => m,
            Err(e) => return internal(&e),
        },
    };
    let views = match triplespace_projections::tenants::whole(ctx.db()).await {
        Ok(v) => v,
        Err(e) => return internal(&e),
    };
    let sub = Subscription {
        app,
        tenant: ctx.tenant.clone(),
        names,
        feed,
        viewer,
        credentials: headers.clone(),
        address: triplespace_api_action::rate::client_address(),
        caller: ctx.caller.clone(),
        holding,
        views,
        sent: marks.clone(),
        marks,
        queue: VecDeque::new(),
    };
    drop(ctx);
    let ready = SseEvent::default()
        .id(feed::marks_token(&sub.sent))
        .event("ready")
        .data("{}");
    let changes = futures_util::stream::unfold(sub, next_change);
    let events = futures_util::StreamExt::chain(futures_util::stream::iter([Ok(ready)]), changes);
    // Not to be stored or buffered on the way (18 §3.1).
    http_cache::no_store(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// The response body.
fn body(
    tenant: &Tenant,
    names: &triplespace_projections::pages::TenantNames,
    feed: &Feed,
    page: &feed::Page,
) -> Value {
    let namespaces = names.named();
    let rows: Vec<Value> = page
        .rows
        .iter()
        .map(|r| ts_row(tenant, &namespaces, r))
        .collect();
    let mut v = json!({
        "rows": rows,
        "set": match &feed.set {
            TargetSet::Everything => json!("everything"),
            TargetSet::Target { kind, id } => json!({"kind": match *kind {
                target_kind::ENTITY => "entity",
                target_kind::PAGE => "page",
                target_kind::ACTOR => "actor",
                target_kind::JOB => "job",
                _ => "record",
            }, "id": id}),
            // The members are not named here: a row names the member it is keyed to,
            // and only the rows pass the viewer's restrictions.
            TargetSet::Cluster { id, .. } => json!({"kind": "entity", "id": id}),
            TargetSet::Actor(key) => json!({"actor": key}),
            TargetSet::Talk(id) => json!({"kind": "page", "id": id.to_string(), "threads": true}),
            TargetSet::Titled { page, from } => {
                json!({"kind": "page", "id": page.map(|p| p.to_string()), "title": from})
            }
            TargetSet::Watched { .. } => json!("watchlist"),
        },
        "kinds": feed.filters.kinds,
        "sources": feed.filters.sources,
    });
    if let Some(n) = page.next {
        v["next"] = json!(n.token());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENAPI: &str = include_str!("../../../docs/api/triplespace-v0.openapi.json");

    #[test]
    fn targets_parse() {
        assert_eq!(
            target_of("entity:Q6"),
            Some(TargetSet::Target {
                kind: target_kind::ENTITY,
                id: "Q6".into()
            })
        );
        assert_eq!(
            target_of("actor:local:7"),
            Some(TargetSet::Target {
                kind: target_kind::ACTOR,
                id: "local:7".into()
            })
        );
        assert_eq!(target_of("thing:1"), None);
        assert_eq!(target_of("entity:"), None);
    }

    #[test]
    fn the_contract_names_the_route_and_the_body_meets_it() {
        let doc: Value = serde_json::from_str(OPENAPI).unwrap();
        let get = &doc["paths"]["/activity"]["get"];
        assert_eq!(get["operationId"], "getActivity");
        let names: Vec<&str> = get["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        for p in [
            "target",
            "actor",
            "kind",
            "syncs",
            "namespace",
            "tag",
            "changed",
            "job",
            "exclude_actor",
            "log_type",
            "log_action",
            "setting",
            "show",
            "since",
            "until",
            "dir",
            "limit",
            "continue",
            "lang",
        ] {
            assert!(names.contains(&p), "{p} is not in the contract");
        }
        let schema = &doc["components"]["schemas"]["ActivityPage"];
        let props = schema["properties"].as_object().unwrap();
        let tenant = Tenant {
            slug: "t".into(),
            issuer: "t".into(),
            base: "https://t.example".into(),
            public_base: "https://t.example".into(),
            host: "t.example".into(),
            writable: true,
        };
        let b = body(
            &tenant,
            &triplespace_projections::pages::TenantNames::default(),
            &Feed::everything(5),
            &feed::Page::default(),
        );
        for key in b.as_object().unwrap().keys() {
            assert!(props.contains_key(key), "{key} is not in ActivityPage");
        }
        let row = &doc["components"]["schemas"]["ActivityRow"]["properties"];
        for key in [
            "kind",
            "time",
            "source",
            "record",
            "revid",
            "logid",
            "target",
            "actor",
            "operator",
            "requested_by",
            "job",
            "upstream",
            "summary",
            "comment",
            "tags",
            "flags",
            "patrolled",
            "size",
            "delta",
            "changes",
            "log",
            "visibility",
            "links",
        ] {
            assert!(row.get(key).is_some(), "{key} is not in ActivityRow");
        }
    }
}
