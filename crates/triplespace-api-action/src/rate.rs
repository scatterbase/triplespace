//! The `read` rate class, and who is asking resolved once per request (07 §6.2–6.3;
//! 0057 §1.4, §4).
//!
//! Every request to the API is counted against its caller's `read` limit before its
//! handler runs: by actor key, or by address key for an anonymous caller (07 §6.3). To
//! count, the layer has to know who is asking, so it resolves the tenant and the caller
//! and leaves both in the request's [`Scope`], where [`crate::tenant::resolve`] and
//! [`crate::auth::Caller::resolve`] find them: a request still costs one session lookup.
//!
//! A page of the embedded site (`server.ui = embedded`) is counted the same way, once,
//! when the page request arrives ([`page`]). Its sub-requests enter the API's router in
//! process, inside the page's scope: they take the caller the page resolved in place of
//! looking the session up again, and are not counted, so a page of four API calls costs
//! one lookup and one count (0057 §4). Visibility, ACLs and redaction run in each
//! sub-request's handler as they would over HTTP; only who is asking is shared.
//!
//! The counters are the `rl:{class}:{key}` keys in Valkey where one is configured and
//! answers, and in process otherwise, which is what an instance without a shared cache has
//! (07 §6.3; 03 §9.8). [`hit`] chooses. An authenticated caller's reads are counted
//! lazily: in process first, and in Valkey only once the process has counted a quarter of
//! the limit (0024 A16; 0119 A3), so most of a signed-in reader's requests cost no round
//! trip.
// not built yet (0024 A16): a response served from L0 or L1 left uncounted, which waits on
// the read path consulting L1 before its handler runs (0119 §6).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use scatter_actors::ratelimit::Limit;
use triplespace_cache::state;

use crate::app::App;
use crate::auth::Caller;
use crate::forwarded::Origin;
use crate::tenant::Tenant;

/// The class every API request is counted in (07 §6.2).
pub const READ: &str = "read";

tokio::task_local! {
    static REQUEST: Arc<Scope>;
}

/// What is known of the request being served: its tenant and caller, once resolved.
/// One scope lasts one request to the API, or one page of the embedded site with every
/// sub-request it makes.
#[derive(Debug)]
pub struct Scope {
    /// Whether this is a page of the embedded site, whose sub-requests share it.
    page: bool,
    /// Set once a sub-request that is not a read has run: what it changed may be the
    /// session itself, so the caller is looked up again from then on.
    stale: AtomicBool,
    tenant: Mutex<Option<(String, Tenant)>>,
    caller: Mutex<Option<Held>>,
    /// The client's address, for the autoblocks it is under (09 §3.5).
    client: Mutex<Option<IpAddr>>,
    stats: Arc<Stats>,
}

/// A resolved caller and what it was resolved from.
#[derive(Debug)]
struct Held {
    tenant: String,
    cookie: Option<String>,
    bearer: Option<String>,
    caller: Caller,
}

impl Scope {
    fn new(app: &App, page: bool) -> Arc<Self> {
        Arc::new(Self {
            page,
            stale: AtomicBool::new(false),
            tenant: Mutex::new(None),
            caller: Mutex::new(None),
            client: Mutex::new(None),
            stats: app.stats().clone(),
        })
    }

    fn current() -> Option<Arc<Self>> {
        REQUEST.try_with(Arc::clone).ok()
    }
}

/// The address of the client this request came from, where the request's layer knows
/// one: what [`crate::auth::Caller::resolve`] checks autoblocks against (09 §3.5).
pub(crate) fn client_address() -> Option<IpAddr> {
    *Scope::current()?.client.lock().ok()?
}

/// The tenant this request already resolved for `host`, if it has.
pub(crate) fn held_tenant(host: &str) -> Option<Tenant> {
    let scope = Scope::current()?;
    let held = scope.tenant.lock().ok()?;
    held.as_ref()
        .filter(|(h, _)| h == host)
        .map(|(_, t)| t.clone())
}

/// Keeps the tenant resolved for `host` for the rest of the request.
pub(crate) fn hold_tenant(host: &str, tenant: &Tenant) {
    if let Some(scope) = Scope::current()
        && let Ok(mut held) = scope.tenant.lock()
    {
        *held = Some((host.to_string(), tenant.clone()));
    }
}

/// The caller this request already resolved on `tenant` from these credentials, if it
/// has and nothing has changed the session since.
pub(crate) fn held_caller(
    tenant: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
) -> Option<Caller> {
    let scope = Scope::current()?;
    if scope.stale.load(Ordering::Relaxed) {
        return None;
    }
    let held = scope.caller.lock().ok()?;
    held.as_ref()
        .filter(|h| {
            h.tenant == tenant && h.cookie.as_deref() == cookie && h.bearer.as_deref() == bearer
        })
        .map(|h| h.caller.clone())
}

/// Keeps a caller just looked up for the rest of the request, and counts the lookup.
pub(crate) fn hold_caller(
    tenant: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
    caller: &Caller,
) {
    let Some(scope) = Scope::current() else {
        return;
    };
    if cookie.is_some() || bearer.is_some() {
        scope.stats.session_lookups.fetch_add(1, Ordering::Relaxed);
    }
    if !scope.stale.load(Ordering::Relaxed)
        && let Ok(mut held) = scope.caller.lock()
    {
        *held = Some(Held {
            tenant: tenant.to_string(),
            cookie: cookie.map(str::to_string),
            bearer: bearer.map(str::to_string),
            caller: caller.clone(),
        });
    }
}

/// What the server counts of itself, for its metrics and its tests.
#[derive(Debug, Default)]
pub struct Stats {
    session_lookups: AtomicU64,
}

impl Stats {
    /// How many times a request's session or key was looked up.
    #[must_use]
    pub fn session_lookups(&self) -> u64 {
        self.session_lookups.load(Ordering::Relaxed)
    }
}

/// The in-process counters: for each class and key, a count within a window that starts
/// at the first counted act and lasts as long as the limit's window.
#[derive(Debug, Default)]
pub struct Counters {
    windows: Mutex<HashMap<String, Window>>,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    until: Instant,
    count: u64,
}

/// The most windows kept before the expired ones are swept.
const SWEEP_AT: usize = 100_000;

impl Counters {
    /// Counts one act of `class` by `key` under `limit`, or refuses it with the seconds
    /// until the window ends. A concurrency limit (`window_secs` 0) is not a rate and is
    /// not counted here.
    pub fn hit(&self, class: &str, key: &str, limit: Limit) -> Result<(), u64> {
        self.hit_at(class, key, limit, Instant::now())
    }

    fn hit_at(&self, class: &str, key: &str, limit: Limit, now: Instant) -> Result<(), u64> {
        if limit.window_secs == 0 {
            return Ok(());
        }
        let Ok(mut windows) = self.windows.lock() else {
            return Ok(());
        };
        if windows.len() >= SWEEP_AT {
            windows.retain(|_, w| w.until > now);
        }
        let w = windows.entry(format!("{class}:{key}")).or_insert(Window {
            until: now,
            count: 0,
        });
        if w.until <= now {
            *w = Window {
                until: now + Duration::from_secs(limit.window_secs),
                count: 0,
            };
        }
        if w.count >= limit.count {
            return Err(w.until.duration_since(now).as_secs().max(1));
        }
        w.count += 1;
        Ok(())
    }

    /// How many acts of `class` by `key` the current window holds.
    #[must_use]
    pub fn count(&self, class: &str, key: &str) -> u64 {
        let now = Instant::now();
        self.windows
            .lock()
            .ok()
            .and_then(|w| w.get(&format!("{class}:{key}")).copied())
            .filter(|w| w.until > now)
            .map_or(0, |w| w.count)
    }
}

/// The key a caller's reads on a tenant are counted under: the actor key, or the address
/// key of an anonymous caller (07 §6.3). `None` for an anonymous request whose address
/// is unknown, one made in process with no connection behind it, which is not counted.
#[must_use]
pub fn read_key(tenant: &str, caller: &Caller, client: Option<IpAddr>) -> Option<String> {
    match &caller.identity.actor_key {
        Some(actor) => Some(format!("{tenant}:{actor}")),
        None => client.map(|ip| {
            format!(
                "{tenant}:{}",
                triplespace_accounts::challenge::address_key(Some(ip))
            )
        }),
    }
}

/// The class of expansions a client asks for directly, and of purges (07 §6.2).
pub const PARSE: &str = "parse";

/// The share of the `read` limit an authenticated caller's reads are counted in process
/// before each is also counted in Valkey: a quarter (0024 A16; 0119 A3).
const LAZY_SHARE: u64 = 4;

/// Counts one act of `class` by `key` under `limit`, or refuses it with the seconds until
/// the window ends: in the shared counter `rl:{class}:{key}` where Valkey is configured
/// and answers, in process otherwise (07 §6.3; 03 §9.8). A concurrency limit
/// (`window_secs` 0) is not a rate and is not counted (0119 §2).
pub async fn hit(app: &App, class: &str, key: &str, limit: Limit) -> Result<(), u64> {
    if limit.window_secs == 0 {
        return Ok(());
    }
    if let Some(over) = shared(app, class, key, limit).await {
        return over;
    }
    app.rates().hit(class, key, limit)
}

/// Counts one act in the shared counter: `None` where Valkey is absent or did not answer,
/// so that nothing was counted there.
async fn shared(app: &App, class: &str, key: &str, limit: Limit) -> Option<Result<(), u64>> {
    let l1 = app.l1();
    if !l1.configured() {
        return None;
    }
    // Boxed: the command's future is large, and this one is held by every request's.
    let counted = Box::pin(l1.hit(
        &state::rate(class, key),
        Duration::from_secs(limit.window_secs),
    ))
    .await
    .ok()?;
    Some(if counted.count > limit.count {
        Err(counted.left.as_secs().max(1))
    } else {
        Ok(())
    })
}

/// Counts one read (07 §6.3). An anonymous caller's is counted as any act is ([`hit`]). An
/// authenticated caller's is counted in process, and also in Valkey once this process
/// has counted a quarter of the limit (0024 A16); a Valkey that does not answer leaves
/// the process's count to stand alone.
async fn read(app: &App, caller: &Caller, key: &str, limit: Limit) -> Result<(), u64> {
    if caller.identity.actor_key.is_none() {
        return hit(app, READ, key, limit).await;
    }
    app.rates().hit(READ, key, limit)?;
    if limit.window_secs == 0 || app.rates().count(READ, key) <= limit.count / LAZY_SHARE {
        return Ok(());
    }
    shared(app, READ, key, limit).await.unwrap_or(Ok(()))
}

/// Counts `acts` acts of `class` by a caller on a tenant, under the limit of the caller's
/// groups, or refuses them all with the seconds until the caller's window ends; what was
/// counted before the refusal stays counted. A caller no row limits, and an anonymous
/// one with no address behind it, is not counted.
pub async fn charge(
    app: &App,
    class: &str,
    tenant: &str,
    caller: &Caller,
    client: Option<IpAddr>,
    acts: usize,
) -> Result<(), u64> {
    let Some(limit) = app.rate_limits().limit_for(class, &caller.effective) else {
        return Ok(());
    };
    let Some(key) = read_key(tenant, caller, client) else {
        return Ok(());
    };
    for _ in 0..acts {
        hit(app, class, &key, limit).await?;
    }
    Ok(())
}

/// Resolves the request's tenant and caller, leaving both in the scope, and counts one
/// read. `Err` is how long a caller over its limit waits. A request whose tenant or
/// caller cannot be resolved is let through: its handler answers for that.
async fn admit(app: &App, origin: &Origin, headers: &HeaderMap, writes: bool) -> Result<(), u64> {
    if let Some(scope) = Scope::current()
        && let Ok(mut held) = scope.client.lock()
    {
        *held = origin.client;
    }
    let Ok(client) = crate::lease::get(app.pool()).await else {
        return Ok(());
    };
    let Ok(Some(tenant)) = crate::tenant::resolve(app, &**client, origin, headers).await else {
        return Ok(());
    };
    let Ok(caller) = Caller::resolve(&**client, &tenant.slug, headers).await else {
        return Ok(());
    };
    if writes {
        note_autoblock(&**client, &tenant.slug, &caller, origin.client).await;
    }
    let Some(limit) = app.rate_limits().limit_for(READ, &caller.effective) else {
        return Ok(());
    };
    let Some(key) = read_key(&tenant.slug, &caller, origin.client) else {
        return Ok(());
    };
    read(app, &caller, &key, limit).await
}

/// A person whose block says `autoblock` is writing from an address: the address is
/// blocked with them for `autoblock.expiry` (09 §3.5; 0016 §3, A49). A subsidiary's key
/// or bot password is not a person's browser, so a request with a credential notes
/// nothing: a tool's server is not blocked for its operator.
// not built yet (0028 §4): an autoblock that follows a farm account's global block, which
// waits on farm accounts and their blocks (0028 §2).
async fn note_autoblock<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    caller: &Caller,
    address: Option<IpAddr>,
) {
    let id = &caller.identity;
    let (true, None, Some(actor), Some(address)) =
        (id.autoblock, &id.credential, &id.actor_key, address)
    else {
        return;
    };
    let ttl = match triplespace_accounts::settings::load(client, Some(tenant)).await {
        Ok((settings, _)) => settings
            .value("autoblock.expiry")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(triplespace_accounts::autoblock::EXPIRY_SECS),
        Err(_) => triplespace_accounts::autoblock::EXPIRY_SECS,
    };
    // A failure here must not fail the request: the block itself still refuses the write.
    let _ = triplespace_accounts::autoblock::note(client, tenant, actor, address, ttl).await;
}

/// 429 with `Retry-After` (07 §6.3): the Action API's `ratelimited` error at `api.php`,
/// plain text elsewhere.
fn refused(path: &str, wait: u64) -> Response {
    let mut r = if path.ends_with("/api.php") {
        let body = serde_json::json!({"error": {
            "code": "ratelimited",
            "info": "You've exceeded your rate limit. Please wait some time and try again.",
        }})
        .to_string();
        (
            StatusCode::TOO_MANY_REQUESTS,
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (
                    header::HeaderName::from_static("mediawiki-api-error"),
                    "ratelimited",
                ),
            ],
            body,
        )
            .into_response()
    } else {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "Too many requests: wait and try again.\n",
        )
            .into_response()
    };
    let h = r.headers_mut();
    h.insert(header::RETRY_AFTER, HeaderValue::from(wait));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The API's layer, inside [`crate::forwarded::layer`]: counts the request in the `read`
/// class and resolves its caller once. A sub-request of an embedded page is neither
/// counted nor resolved again (0057 §4).
pub async fn layer(State(app): State<App>, req: Request, next: Next) -> Response {
    if let Some(scope) = Scope::current()
        && scope.page
    {
        let reads = matches!(*req.method(), Method::GET | Method::HEAD);
        let mut r = next.run(req).await;
        if !reads {
            scope.stale.store(true, Ordering::Relaxed);
        }
        tag_tenant(&mut r);
        return r;
    }
    if req.uri().path() == "/healthz" {
        return next.run(req).await;
    }
    let origin = req
        .extensions()
        .get::<Origin>()
        .cloned()
        .unwrap_or_default();
    let writes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    // `admit` is boxed here and in [`page`]: with its Valkey round trips its future is
    // large, and an embedded page nests a request's future inside another's.
    REQUEST
        .scope(Scope::new(&app, false), async move {
            match Box::pin(admit(&app, &origin, req.headers(), writes)).await {
                Ok(()) => {
                    let mut r = next.run(req).await;
                    tag_tenant(&mut r);
                    proxy_s_maxage(&mut r, app.s_maxage());
                    r
                }
                Err(wait) => refused(req.uri().path(), wait),
            }
        })
        .await
}

/// Adds the tenant's tag to a public answer (03 §9.6; 0014 A36), once, whichever route
/// built it: the tenant is the one the request resolved, and an answer for no tenant, or
/// one that is not public, is left as it is.
fn tag_tenant(r: &mut Response) {
    let public = r
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("public"));
    if !public {
        return;
    }
    let Some(slug) = Scope::current().and_then(|s| {
        s.tenant
            .lock()
            .ok()
            .and_then(|t| t.as_ref().map(|(_, t)| t.slug.clone()))
    }) else {
        return;
    };
    let tag = crate::http_cache::tenant_tag(&slug);
    let value = match r.headers().get("cache-tag").and_then(|v| v.to_str().ok()) {
        Some(v) if v.split(',').any(|t| t.trim() == tag) => return,
        Some(v) if !v.trim().is_empty() => format!("{v}, {tag}"),
        _ => tag,
    };
    if let Ok(v) = HeaderValue::from_str(&value) {
        r.headers_mut().insert("cache-tag", v);
    }
}

/// Gives a public answer the deployment's `s-maxage` (`cache.s_maxage`; 03 §9.6 step 3,
/// §10.1), whichever route built it ([`crate::http_cache::with_s_maxage`]). With the purge
/// hook and the `Cache-Tag`s, implements 0014 §5 rule 3 (A43).
fn proxy_s_maxage(r: &mut Response, s_maxage: u32) {
    let Some(value) = r
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| crate::http_cache::with_s_maxage(v, s_maxage))
    else {
        return;
    };
    if let Ok(v) = HeaderValue::from_str(&value) {
        r.headers_mut().insert(header::CACHE_CONTROL, v);
    }
}

/// The embedded site's layer (`server.ui = embedded`), around the site's router: a page
/// is counted once in the `read` class when its request arrives, and the caller resolved
/// then serves every sub-request the page makes (0057 §4). This implements 0057 §1 rule 4 (A4). The
/// site's own files are neither counted nor resolved for. A public page is given the
/// deployment's `s-maxage`, as the API's answers are ([`proxy_s_maxage`]; 03 §10.1; 0014
/// A48), since the CDN in front of the server holds both.
pub async fn page(State(app): State<App>, req: Request, next: Next) -> Response {
    if req.uri().path().starts_with("/ui/") {
        return next.run(req).await;
    }
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    let origin = crate::forwarded::origin(&app, peer, req.headers()).await;
    let writes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    REQUEST
        .scope(Scope::new(&app, true), async move {
            match Box::pin(admit(&app, &origin, req.headers(), writes)).await {
                Ok(()) => {
                    let mut r = next.run(req).await;
                    proxy_s_maxage(&mut r, app.s_maxage());
                    r
                }
                Err(wait) => refused(req.uri().path(), wait),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    // 07 §6.3: a count per window, refused over the limit with the time to wait.
    #[test]
    fn a_window_counts_to_its_limit_and_starts_again() {
        let c = Counters::default();
        let limit = Limit::per_minute(2);
        let t0 = Instant::now();
        assert_eq!(c.hit_at(READ, "k", limit, t0), Ok(()));
        assert_eq!(c.hit_at(READ, "k", limit, t0), Ok(()));
        assert_eq!(c.hit_at(READ, "k", limit, t0), Err(60));
        assert_eq!(
            c.hit_at(READ, "k", limit, t0 + Duration::from_secs(45)),
            Err(15)
        );
        assert_eq!(c.hit_at(READ, "other", limit, t0), Ok(()), "keys are apart");
        assert_eq!(
            c.hit_at("edit", "k", limit, t0),
            Ok(()),
            "classes are apart"
        );
        assert_eq!(
            c.hit_at(READ, "k", limit, t0 + Duration::from_mins(1)),
            Ok(()),
            "a new window"
        );
        assert_eq!(c.count(READ, "k"), 1);
        assert_eq!(c.count(READ, "nobody"), 0);
    }

    #[test]
    fn a_concurrency_limit_is_not_counted_here() {
        let c = Counters::default();
        for _ in 0..10 {
            assert_eq!(c.hit(READ, "k", Limit::concurrent(1)), Ok(()));
        }
    }

    #[test]
    fn a_refusal_is_429_with_retry_after() {
        let r = refused("/w/api.php", 7);
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()[header::RETRY_AFTER], "7");
        assert_eq!(r.headers()["mediawiki-api-error"], "ratelimited");
        let r = refused("/w/rest.php/triplespace/v0/activity", 1);
        assert_eq!(r.headers()[header::RETRY_AFTER], "1");
        assert!(r.headers().get("mediawiki-api-error").is_none());
    }
}
