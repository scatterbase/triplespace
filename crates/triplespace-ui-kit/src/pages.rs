//! What every handler shares, and the caching a page composes from the API responses it used
//! (0057 §6).
//!
//! A page is `public` only if every API response it drew on was; its `ETag` is a hash of
//! the build, the interface language, the status and those responses' `ETag`s, so a
//! revalidation costs the API calls but not the rendering; its `Cache-Tag`s are theirs.
//! It varies on `Cookie` and `Accept-Language`, the two inputs a shared cache can see.
//!
//! When the API cannot be reached, or is older than [`MIN_API_VERSION`], the site says so
//! with a `503` and `Retry-After`, in the frame and the shipped theme, and keeps nothing.
//!
//! Which page kind serves a title is the router's to say (`triplespace-ui`); this module
//! is what every page kind draws and answers with, and names none of them.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use axum::Extension;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};
use triplespace_client::{CacheInfo, ClientError, Counts, Incoming, SiteInfo};

use crate::codex::{Message, MessageKind};
use crate::features::Feature;
use crate::features::Features;
use crate::frame::{self, Chrome, Page, title_url};
use crate::i18n::{self, Messages};
use crate::skin::Skin;
use crate::theme::Theme;
use crate::{MIN_API_VERSION, Site, assets};

/// The connection address, when the server was started with `ConnectInfo`.
pub type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

/// The default `s-maxage` and `stale-while-revalidate` of a public page, and the rule that
/// puts a deployment's `s-maxage` in place of the default: the API's rule for
/// `cache.s_maxage` (0014 A43), which the standalone web tier applies to its pages with
/// `web.cache.s_maxage` (03 §10.1; 0014 A48), from the crate both share (0005 A140).
pub use triplespace_cache_control::{CachePolicy, S_MAXAGE, STALE_WHILE_REVALIDATE, with_s_maxage};

/// How long a client waits before trying again after a `503`.
const RETRY_AFTER: &str = "30";

/// The Content Security Policy of every response the site makes (0034 §11, A13; 0057 §7):
/// the site's own origin only and no inline script; stylesheets from the origin and no
/// `<style>` element, but `style` attributes, which wikitext writes and the API's
/// Sanitizer has checked.
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
    style-src-attr 'unsafe-inline'; \
    img-src 'self' data:; font-src 'self'; object-src 'none'; base-uri 'self'; \
    frame-ancestors 'self'; form-action 'self'";

/// The policy of a page of a wiki whose site assets are served from another origin
/// (0034 §11; 0086 §5; 09 §1.4): [`CSP`] with that origin among the sources of images and
/// fonts, and of nothing else. `None` where `media.base_url` is unset, is the site's own
/// origin, or is no `http` or `https` URL, and [`CSP`] stands.
#[must_use]
pub fn csp_with_media(media_base: Option<&str>, own_host: Option<&str>) -> Option<String> {
    let url = url::Url::parse(media_base?).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // The serialization of an origin holds a scheme, a host and a port: nothing that
    // could end the directive or the header.
    let origin = url.origin().ascii_serialization();
    let host = origin.split_once("://").map_or("", |(_, h)| h);
    if own_host.is_some_and(|own| own.eq_ignore_ascii_case(host)) {
        return None;
    }
    Some(
        CSP.replace(
            "img-src 'self' data:",
            &format!("img-src 'self' data: {origin}"),
        )
        .replace("font-src 'self'", &format!("font-src 'self' {origin}")),
    )
}

/// Sets a page's own policy where the wiki's media origin widens it; the middleware
/// leaves a policy a response already carries.
fn media_policy(cx: &Context, headers: &HeaderMap, r: &mut Response) {
    let own = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if let Some(csp) = csp_with_media(cx.site.media_base.as_deref(), own)
        && let Ok(v) = HeaderValue::from_str(&csp)
    {
        r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
}

/// Adds the security headers to every response.
pub async fn security_headers(State(site): State<Site>, request: Request, next: Next) -> Response {
    let mut r = next.run(request).await;
    let h = r.headers_mut();
    // A page that widened `form-action` for its issuers' buttons keeps its own policy.
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    // Assets linked at another base (`web.assets_from`, 0057 §9) are admitted from it.
    if let Some(base) = site.assets_from()
        && let Some(policy) = h
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
        && let Ok(v) = HeaderValue::from_str(&base.widen_csp(policy))
    {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    // In development the policy admits the Vite dev server, and only then (0034 §8).
    if let Some(dev) = site.dev_assets()
        && let Some(policy) = h
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
        && let Ok(v) = HeaderValue::from_str(&dev.widen_csp(policy))
    {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

/// What every framed page needs from the API, and the caching facts of each response a
/// page draws on; a page adds its own.
pub struct Context {
    /// The site.
    pub site: SiteInfo,
    /// The signed-in viewer's name.
    pub user: Option<String>,
    /// The caching facts of every API response the page used.
    pub inputs: Vec<CacheInfo>,
    /// The interface messages.
    pub m: Messages,
    /// The theme.
    pub theme: Theme,
    /// What the site offers.
    pub features: Features,
    /// The signed-in viewer's resolved preferences (`uiprop=options`), for the frame.
    pub prefs: Option<serde_json::Map<String, serde_json::Value>>,
    /// The open account requests, where the viewer reviews them (0087 §6).
    pub account_requests: Option<u64>,
    /// A signed-in viewer's tenant-wide rights (`uiprop=rights`): what decides whether
    /// Protect, Block or `Special:UserRights` are offered. Empty for a reader.
    pub rights: Vec<String>,
    /// A signed-in viewer's groups (`uiprop=groups`), for the lock-out note of the
    /// Protect form (09 §4.5).
    pub groups: Vec<String>,
    /// A signed-in viewer's unread notifications, for the bell and the orange bar
    /// (19 §6.2); `None` where the API serves none or did not answer.
    pub notifications: Option<Counts>,
    /// The skin that draws the page (0097 §8): `useskin=`, the reader's `ui.skin`, the
    /// wiki's `skins.default`, in that order, among the skins the wiki offers; `None`
    /// only when no skin at all is loaded.
    pub skin: Option<std::sync::Arc<Skin>>,
    /// The stylesheet and scripts a page links: the build's, or a dev server's sources.
    pub assets: assets::Entries,
    /// The watch star's facts for the title the page asked about with the session
    /// ([`context_watching`]); `None` where it asked about none, or the API said nothing.
    pub watching: Option<triplespace_client::session::Watching>,
}

impl Context {
    /// Which moderation tabs the page offers the viewer (09 §4.5, §6.2; 19 §6.3):
    /// **Protect** to a holder of `protect`, **Delete** to a holder of `delete`, where
    /// the API serves the forms.
    #[must_use]
    pub fn moderation_tabs(&self) -> ModerationTabs {
        ModerationTabs {
            protect: self.holds("protect") && self.features.has(Feature::Protect),
            delete: self.holds("delete") && self.features.has(Feature::Delete),
            r#move: self.holds("move") && self.features.has(Feature::Move),
            rollback: self.holds("rollback") && self.features.has(Feature::Rollback),
        }
    }

    /// Whether the viewer holds a right tenant-wide.
    #[must_use]
    pub fn holds(&self, right: &str) -> bool {
        self.rights.iter().any(|r| r == right)
    }

    /// Draws a part of a page with the skin (19 §5.10): the template named, one of the
    /// contract's, over the model it takes and the page's `msg`. A template that fails
    /// is an empty part and a line in the log, not a failed page.
    #[must_use]
    pub fn draw(&self, template: &str, model: impl serde::Serialize) -> String {
        draw_part(self.skin.as_deref(), &self.m, template, model)
    }

    /// A Codex message alone, the whole body of a page that says one thing: a refusal, a
    /// title with no page, a call that failed (19 §5.10), as the skin's `message.html`
    /// draws it.
    #[must_use]
    pub fn message(&self, kind: MessageKind, text: &str) -> String {
        drawn_message(self.skin.as_deref(), &self.m, kind, text)
    }

    /// The build a page drawn in this context belongs to (0057 §8; 0097 §15): the
    /// binary's build and the skin that draws the page, with its version. A component
    /// sends it with a region request, and a web tier on another build, or drawing with
    /// another skin or another version of it, answers build skew.
    #[must_use]
    pub fn build_id(&self) -> String {
        match &self.skin {
            Some(s) => format!("{}+{}", assets::build_id(), s.build()),
            None => assets::build_id().to_string(),
        }
    }

    /// Whether a request names another build than this page's, in
    /// `X-Triplespace-UI-Build`; a request without the header is always served.
    #[must_use]
    pub fn build_skewed(&self, headers: &HeaderMap) -> bool {
        headers
            .get("x-triplespace-ui-build")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|b| b != self.build_id())
    }

    /// What the frame needs of the site.
    #[must_use]
    pub fn chrome(&self) -> Chrome<'_> {
        Chrome {
            sitename: &self.site.sitename,
            logo: self.site.logo.as_deref(),
            favicon: self.site.favicon.as_deref(),
            mainpage: &self.site.mainpage,
            features: &self.features,
            assets: &self.assets,
            prefs: self.prefs.as_ref(),
            account_requests: self.account_requests,
            notifications: self
                .notifications
                .as_ref()
                .filter(|_| self.features.has(Feature::Notifications)),
            rights: &self.rights,
            own_namespaces: &self.site.own_namespaces,
        }
    }
}

/// [`Context::draw`], for a page drawn before there is a context.
fn draw_part(
    skin: Option<&Skin>,
    m: &Messages,
    template: &str,
    model: impl serde::Serialize,
) -> String {
    let Some(skin) = skin else {
        eprintln!("triplespace-ui: no skin is loaded");
        return String::new();
    };
    skin.render(template, m, model).unwrap_or_else(|e| {
        eprintln!(
            "triplespace-ui: the skin `{}` failed on {template}: {e:#}",
            skin.name()
        );
        String::new()
    })
}

/// [`Context::message`], for a page drawn before there is a context.
fn drawn_message(skin: Option<&Skin>, m: &Messages, kind: MessageKind, text: &str) -> String {
    draw_part(
        skin,
        m,
        "message.html",
        serde_json::json!({ "message": Message::block(kind, text).model() }),
    )
}

/// The browser's request, as the client forwards it.
pub fn incoming(headers: &HeaderMap, peer: Peer) -> Incoming {
    Incoming::new(headers, peer.map(|Extension(ConnectInfo(a))| a))
}

/// Asks the API who the site is and who the viewer is. A request without credentials is
/// anonymous whatever the API would say, so it is spared the second call. The interface
/// language is `uselang` where given and valid, else the site's (0034 §9).
///
/// # Errors
///
/// The `503` page when the API cannot be reached or is too old; the `502` page when its
/// `siteinfo` or `userinfo` answer cannot be read.
pub async fn context(
    site: &Site,
    incoming: &Incoming,
    query: &BTreeMap<String, String>,
) -> Result<Context, Response> {
    context_watching(site, incoming, query, None).await
}

/// [`context`] for a page that shows the watch star for `watch`, a title: the star's
/// state and tokens are asked for in the same call as who the viewer is, so the page
/// stays within its four API calls (19 §5.1 rule 5).
///
/// # Errors
///
/// As [`context`].
#[allow(clippy::too_many_lines)]
pub async fn context_watching(
    site: &Site,
    incoming: &Incoming,
    query: &BTreeMap<String, String>,
    watch: Option<&str>,
) -> Result<Context, Response> {
    let client = site.client();
    // Who the viewer is, the bell's counts and the star's facts are one call.
    let (si, session) = if incoming.credentialed() {
        let (si, session) =
            tokio::join!(client.siteinfo(incoming), client.session(incoming, watch));
        (si, Some(session))
    } else {
        (client.siteinfo(incoming).await, None)
    };
    let (ui, counts, watching) = match session {
        Some(Ok(s)) => (
            Some(Ok(triplespace_client::api::Fetched {
                value: s.value.user,
                cache: s.cache,
            })),
            s.value.counts,
            s.value.watching,
        ),
        Some(Err(e)) => (Some(Err(e)), None, None),
        None => (None, None, None),
    };
    let si = si.map_err(|e| unavailable(site, incoming, &e, failure_key(&e)))?;
    // The auth base holds no wiki: only the paths its routing table names reach a page
    // there (0057 §3).
    if si.value.at_auth && !AUTH_ROUTE.try_with(|served| *served).unwrap_or(false) {
        return Err(no_wiki_here(site, incoming));
    }
    // An API that is not the instance's (`web.upstream_host = fixed`, 0057 §4) reports no
    // version; what it lacks is hidden by capability discovery (0012 §1.4).
    if !si.value.api_version.serves(MIN_API_VERSION) && !client.transport().fixed_host() {
        return Err(unavailable(
            site,
            incoming,
            &ClientError::Unexpected(format!(
                "the API's api_version is {}; this site needs {MIN_API_VERSION}",
                si.value.api_version
            )),
            "ts-api-too-old",
        ));
    }
    let mut inputs = vec![si.cache.clone()];
    let mut prefs = None;
    let mut account_requests = None;
    let mut rights = Vec::new();
    let mut groups = Vec::new();
    let user = match ui {
        Some(ui) => {
            let ui = ui.map_err(|e| unavailable(site, incoming, &e, failure_key(&e)))?;
            inputs.push(ui.cache);
            if !ui.value.anon {
                // A page drawn for a signed-in viewer is theirs alone, whatever its
                // inputs say: it may hold their name, their tokens or their controls.
                inputs.push(CacheInfo::default());
                prefs = Some(ui.value.options.clone());
                account_requests = ui.value.account_requests;
                rights.clone_from(&ui.value.rights);
                groups.clone_from(&ui.value.groups);
            }
            (!ui.value.anon).then_some(ui.value.name)
        }
        None => None,
    };
    let notifications = counts.filter(|_| user.is_some());
    let watching = watching.filter(|_| user.is_some());
    // `uselang`, then a signed-in reader's own interface language, then the request's
    // `Accept-Language` matched against the languages the interface has messages for,
    // then the site's (0034 §9; 0085 §2.2).
    let lang = query
        .get("uselang")
        .and_then(|l| i18n::valid_code(l))
        .or_else(|| {
            prefs
                .as_ref()
                .and_then(|p: &serde_json::Map<String, serde_json::Value>| p.get("language"))
                .and_then(serde_json::Value::as_str)
                .and_then(i18n::valid_code)
        })
        .or_else(|| {
            incoming
                .headers
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|v| v.to_str().ok())
                .and_then(i18n::negotiate)
        })
        .unwrap_or_else(|| si.value.lang.clone());
    let m =
        Messages::for_language(&lang).with_overrides(si.value.interface.clone(), &si.value.lang);
    let theme = Theme::from_info(si.value.theme.as_ref()).with_chips(&si.value.providers);
    let features = Features::of(&si.value);
    let pref_skin = prefs
        .as_ref()
        .and_then(|p| p.get("ui.skin"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let skin = site
        .skins()
        .choose(
            query.get("useskin").map(String::as_str),
            pref_skin.as_deref(),
            si.value.skins.default.as_deref(),
            si.value.skins.available.as_deref(),
        )
        .cloned();
    Ok(Context {
        site: si.value,
        user,
        inputs,
        m,
        theme,
        features,
        prefs,
        account_requests,
        rights,
        groups,
        notifications,
        skin,
        assets: site.entries().clone(),
        watching,
    })
}

/// The frame's message for a failed call: an answer the site could not read is not the
/// API being away, and says so.
fn failure_key(error: &ClientError) -> &'static str {
    match error {
        ClientError::Unexpected(_) => "ts-api-unexpected",
        _ => "ts-api-unavailable",
    }
}

tokio::task_local! {
    /// Whether the request in hand is for a path the auth base serves (0057 §3).
    static AUTH_ROUTE: bool;
}

/// Runs a request's handler knowing whether its path is one the auth base serves
/// (0057 §3, A8): at the auth base, which `meta=siteinfo` reports as
/// `triplespace.at_auth`, [`context`] gives every other path the plain `404`. The site's
/// router decides `served` from its routing table; a handler run outside this scope is
/// not served there.
pub async fn auth_routed<F: Future>(served: bool, handler: F) -> F::Output {
    AUTH_ROUTE.scope(served, handler).await
}

/// The `404` of a path the auth base does not serve (0057 §3): in the plain frame, since
/// the auth host holds no wiki whose navigation the page could carry.
fn no_wiki_here(site: &Site, incoming: &Incoming) -> Response {
    let m = Messages::for_language("en");
    let mut r = plain(
        site,
        incoming,
        &m,
        m.get("ts-not-found-title"),
        MessageKind::Warning,
        &m.get("ts-not-found"),
    );
    if r.status() == StatusCode::OK {
        *r.status_mut() = StatusCode::NOT_FOUND;
    }
    r
}

/// The page when the frame's own calls fail, with the shipped theme and the reason: `503`
/// with `Retry-After` when the API is away or too old, `502` when it answered something
/// the site cannot read, which waiting will not mend.
fn unavailable(site: &Site, incoming: &Incoming, error: &ClientError, key: &str) -> Response {
    if let ClientError::Limited { wait } = error {
        return limited(site, incoming, *wait);
    }
    let unreadable = key == "ts-api-unexpected";
    if unreadable {
        eprintln!("triplespace-ui: the API's answer could not be read: {error}");
    } else {
        eprintln!("triplespace-ui: the API is unavailable: {error}");
    }
    let m = Messages::for_language("en");
    let mut r = plain(
        site,
        incoming,
        &m,
        m.get("ts-api-unavailable-title"),
        MessageKind::Error,
        &m.get(key),
    );
    if r.status() != StatusCode::OK {
        return r;
    }
    if unreadable {
        *r.status_mut() = StatusCode::BAD_GATEWAY;
    } else {
        *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER));
    }
    r
}

/// The page when the API refused one of the frame's own calls because the reader is over
/// the `read` rate limit (07 §6.3; 0057 §4, A23): `429` with the API's `Retry-After`, in
/// the plain frame, which asks the API nothing more.
// 0057 §4 (A23)
fn limited(site: &Site, incoming: &Incoming, wait: u64) -> Response {
    let m = Messages::for_language("en");
    let mut r = plain(
        site,
        incoming,
        &m,
        m.get("ts-ratelimited-title"),
        MessageKind::Warning,
        &m.with("ts-ratelimited", &[&wait.to_string()]),
    );
    if r.status() == StatusCode::OK {
        *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(wait));
    }
    r
}

/// A page in the plain frame: the shipped theme, the host for a site name, no feature
/// and no viewer, drawn without asking the API anything. `200`, for the caller to set;
/// `500` when no skin can draw it.
fn plain(
    site: &Site,
    incoming: &Incoming,
    m: &Messages,
    title: String,
    kind: MessageKind,
    text: &str,
) -> Response {
    let sitename = incoming.host().unwrap_or("Triplespace").to_string();
    let none = Features::default();
    let chrome = Chrome {
        sitename: &sitename,
        logo: None,
        favicon: None,
        mainpage: DEFAULT_MAINPAGE,
        features: &none,
        assets: site.entries(),
        prefs: None,
        account_requests: None,
        notifications: None,
        rights: &[],
        own_namespaces: &[],
    };
    let Some(skin) = site.skins().choose(None, None, None, None) else {
        eprintln!("triplespace-ui: no skin is loaded");
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal error\n").into_response();
    };
    let page = Page {
        title,
        body: drawn_message(Some(skin), m, kind, text),
        ..Page::default()
    };
    let html = match frame::render(skin, m, &chrome, &Theme::shipped(), None, &page) {
        Ok(h) => h,
        Err(e) => {
            eprintln!(
                "triplespace-ui: the skin `{}` failed to render: {e:#}",
                skin.name()
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal error\n").into_response();
        }
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

/// A call a page needed failed after the frame's had succeeded: the API is away (`503`),
/// refused the viewer (`403`) or their rate (`429`, with the API's `Retry-After`; 0057
/// A23), or answered something the site cannot read (`502`). The page says which, in the
/// frame, and keeps nothing.
pub fn api_failed(cx: &Context, headers: &HeaderMap, error: &ClientError) -> Response {
    if let ClientError::Limited { wait } = error {
        let wait = *wait;
        let mut r = respond(cx, headers, StatusCode::TOO_MANY_REQUESTS, |m| Page {
            title: m.get("ts-ratelimited-title"),
            body: cx.message(
                MessageKind::Warning,
                &m.with("ts-ratelimited", &[&wait.to_string()]),
            ),
            ..Page::default()
        });
        let h = r.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.remove(header::ETAG);
        h.remove("cache-tag");
        h.insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return r;
    }
    eprintln!("triplespace-ui: an API call failed: {error}");
    let (status, key) = match error {
        ClientError::Unreachable(_) => (StatusCode::SERVICE_UNAVAILABLE, "ts-api-unavailable"),
        ClientError::Api { code, .. } if code == "permissiondenied" || code == "readapidenied" => {
            (StatusCode::FORBIDDEN, "ts-permission-denied")
        }
        _ => (StatusCode::BAD_GATEWAY, "ts-api-unexpected"),
    };
    let mut r = respond(cx, headers, status, |m| Page {
        title: m.get("ts-api-unavailable-title"),
        body: cx.message(MessageKind::Error, &m.get(key)),
        ..Page::default()
    });
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.remove(header::ETAG);
    h.remove("cache-tag");
    if status == StatusCode::SERVICE_UNAVAILABLE {
        h.insert(header::RETRY_AFTER, HeaderValue::from_static(RETRY_AFTER));
    }
    r
}

/// The composed `ETag`, if every input had one. The build it hashes is the binary's
/// and, where the skin draws the page, the skin's name and version (0097 §15), so a
/// skin upgrade or a change of skin is build skew.
fn composed_etag(
    m: &Messages,
    status: StatusCode,
    inputs: &[CacheInfo],
    skin: Option<&str>,
) -> Option<String> {
    let mut h = Sha256::new();
    for part in [
        assets::build_id(),
        m.lang(),
        status.as_str(),
        skin.unwrap_or_default(),
    ] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    for i in inputs {
        h.update(i.etag.as_deref()?.as_bytes());
        h.update([0]);
    }
    Some(format!("\"{}\"", crate::hex(&h.finalize()[..16])))
}

/// Whether `If-None-Match` names the `ETag`.
fn not_modified(request: &HeaderMap, etag: &str) -> bool {
    let want = etag.trim_start_matches("W/");
    request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|t| t == "*" || t.trim_start_matches("W/") == want)
}

/// The most `Cache-Tag`s a page carries (0057 §6): a page is tagged with its subjects
/// and its render-manifest pages, and a list longer than this is no such list.
pub const MAX_CACHE_TAGS: usize = 128;

/// The longest `Cache-Tag` value a page carries, in bytes: within the header limits of
/// the proxies that purge by tag, the smallest of which is 8 KiB for a whole header.
pub const MAX_CACHE_TAG_BYTES: usize = 4096;

/// The `Cache-Tag` value of a page drawn from `inputs`: every tag of every input, once,
/// in order, each written by the one type that read it (03 §10.5; 0127 §2). `Err` when
/// the list is over [`MAX_CACHE_TAGS`] or [`MAX_CACHE_TAG_BYTES`]: a list cut short would
/// leave a kept page that a purge of the tag cut off never reaches, so such a page is
/// not kept by a proxy at all ([`caching`]).
fn cache_tags(inputs: &[CacheInfo]) -> Result<Option<String>, ()> {
    let mut tags: Vec<String> = inputs
        .iter()
        .flat_map(|i| i.tags.iter().map(ToString::to_string))
        .collect();
    tags.sort_unstable();
    tags.dedup();
    if tags.is_empty() {
        return Ok(None);
    }
    let value = tags.join(", ");
    if tags.len() > MAX_CACHE_TAGS || value.len() > MAX_CACHE_TAG_BYTES {
        return Err(());
    }
    Ok(Some(value))
}

/// The caching headers of a page drawn from `inputs`. With the client's choice of a
/// response's subjects (`CacheInfo::about`), this implements 0057 §6 (A24) for the
/// pages built so far; a Table page's rows wait on Table pages.
pub fn caching(h: &mut HeaderMap, etag: Option<&str>, inputs: &[CacheInfo]) {
    let tags = cache_tags(inputs);
    // Over the cap, the page is the viewer's alone: no proxy keeps what no purge reaches.
    let public = inputs.iter().all(|i| i.public) && tags.is_ok();
    if public {
        let cc = format!(
            "public, max-age=0, s-maxage={S_MAXAGE}, stale-while-revalidate={STALE_WHILE_REVALIDATE}"
        );
        if let Ok(v) = HeaderValue::from_str(&cc) {
            h.insert(header::CACHE_CONTROL, v);
        }
    } else {
        CachePolicy::private().write(S_MAXAGE, h);
    }
    if let Some(v) = etag.and_then(|e| HeaderValue::from_str(e).ok()) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Accept-Language"),
    );
    if public
        && let Ok(Some(tags)) = tags
        && let Ok(v) = HeaderValue::from_str(&tags)
    {
        h.insert("cache-tag", v);
    }
}

/// A `304` for a client that holds the response already, when the status allows one.
fn revalidated(
    cx: &Context,
    headers: &HeaderMap,
    status: StatusCode,
) -> (Option<String>, Option<Response>) {
    let skin_build = cx.skin.as_ref().map(|s| s.build());
    let etag = composed_etag(&cx.m, status, &cx.inputs, skin_build.as_deref());
    if status == StatusCode::OK
        && let Some(e) = &etag
        && not_modified(headers, e)
    {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        caching(r.headers_mut(), Some(e), &cx.inputs);
        return (etag, Some(r));
    }
    (etag, None)
}

/// What kind of page a response is, for whoever serves the site to count by (0057 §11):
/// one of a fixed set of names, set on the response by the site's router. The set is
/// closed so that it can label a metric: `entity`, `entity-history`, `page`,
/// `page-history`, `page-edit`, `special`, `fragment`, `form`, `home`, `not-found`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageKind(pub &'static str);

/// The cookie a notice travels in across a redirect (0057 §5): a code from [`NOTICES`],
/// as MediaWiki's `postedit` cookie holds one. It is not state and needs no signing: a
/// value outside the set shows nothing.
pub const NOTICE_COOKIE: &str = "tsnotice";

/// The notices a redirect may leave for the page it leads to: the cookie's value, and
/// the key of the message shown.
pub const NOTICES: &[(&str, &str)] = &[("saved", "ts-notice-saved")];

/// How long a notice waits for the page it was left for, in seconds.
const NOTICE_SECONDS: u32 = 20;

/// The `Set-Cookie` that leaves a notice for the next page, to send with the redirect
/// ([`see_other`]). `None` for a code outside [`NOTICES`].
#[must_use]
pub fn notice_cookie(code: &str) -> Option<HeaderValue> {
    NOTICES.iter().find(|(c, _)| *c == code)?;
    HeaderValue::from_str(&format!(
        "{NOTICE_COOKIE}={code}; Path=/; Max-Age={NOTICE_SECONDS}; SameSite=Lax; HttpOnly"
    ))
    .ok()
}

/// The message key of the notice a request carries, if it carries one of the set.
fn notice_of(headers: &HeaderMap) -> Option<&'static str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(NOTICE_COOKIE)?.strip_prefix('='))
        .find_map(|code| {
            NOTICES
                .iter()
                .find(|(c, _)| *c == code)
                .map(|(_, key)| *key)
        })
}

/// A page in the frame, with the caching its inputs allow: a `304` before rendering when
/// the client holds it. A notice left by a redirect is shown above the page once, and
/// the page that shows it is not kept by anyone.
pub fn respond(
    cx: &Context,
    headers: &HeaderMap,
    status: StatusCode,
    build: impl FnOnce(&Messages) -> Page,
) -> Response {
    if let Some(key) = notice_of(headers) {
        let mut page = build(&cx.m);
        page.body = format!(
            "{}{}",
            cx.message(MessageKind::Success, &cx.m.get(key)),
            page.body
        );
        let html = match draw(cx, &page) {
            Ok(h) => h,
            Err(r) => return *r,
        };
        let mut r = Response::new(Body::from(html));
        *r.status_mut() = status;
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        media_policy(cx, headers, &mut r);
        // Spent: the cookie goes with the page that showed it.
        let spent =
            HeaderValue::from_static("tsnotice=; Path=/; Max-Age=0; SameSite=Lax; HttpOnly");
        return with_cookies(r, &[spent]);
    }
    let (etag, fresh) = revalidated(cx, headers, status);
    if let Some(r) = fresh {
        return r;
    }
    let page = build(&cx.m);
    let html = match draw(cx, &page) {
        Ok(h) => h,
        Err(r) => return *r,
    };
    let mut r = Response::new(Body::from(html));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    caching(r.headers_mut(), etag.as_deref(), &cx.inputs);
    media_policy(cx, headers, &mut r);
    r
}

/// Draws a page in the frame: the skin's `frame.html` (19 §5.10). `Err` is the internal
/// error to answer with.
fn draw(cx: &Context, page: &Page) -> Result<String, Box<Response>> {
    let failed =
        || Box::new((StatusCode::INTERNAL_SERVER_ERROR, "Internal error\n").into_response());
    let Some(skin) = &cx.skin else {
        eprintln!("triplespace-ui: no skin is loaded");
        return Err(failed());
    };
    frame::render(
        skin,
        &cx.m,
        &cx.chrome(),
        &cx.theme,
        cx.user.as_deref(),
        page,
    )
    .map_err(|e| {
        eprintln!(
            "triplespace-ui: the skin `{}` failed to render: {e:#}",
            skin.name()
        );
        failed()
    })
}

/// A region for `action=render`: its HTML alone, with the caching of the page it belongs
/// to and its links as full URLs. With the regions each page kind draws through it (an
/// entity's, a thread's posts, a table's rows) and [`build_skew`] and [`unknown_region`]
/// beside it, this implements 0057 §8 (A22).
pub fn fragment(
    cx: &Context,
    headers: &HeaderMap,
    status: StatusCode,
    build: impl FnOnce() -> String,
) -> Response {
    let (etag, fresh) = revalidated(cx, headers, status);
    if let Some(r) = fresh {
        return r;
    }
    let mut r = Response::new(Body::from(full_urls(&build(), &cx.site.server)));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    caching(r.headers_mut(), etag.as_deref(), &cx.inputs);
    media_policy(cx, headers, &mut r);
    r
}

/// A fragment's links as full URLs, as MediaWiki's `action=render` makes them (0057 §8):
/// every `href`, `src` and `action` that is a path on the site gains the site's base
/// (`general.server`), since a fragment is read where its page's URL is not the base. A
/// page keeps its paths. The markup is the site's own, so an attribute's opening is never
/// found in text, which is escaped. A site that reports no absolute base is left as it is.
fn full_urls(html: &str, server: &str) -> String {
    let server = server.trim_end_matches('/');
    if !(server.starts_with("https://") || server.starts_with("http://")) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(at) = [" href=\"/", " src=\"/", " action=\"/"]
        .iter()
        .filter_map(|a| rest.find(a).map(|i| i + a.len() - 1))
        .min()
    {
        out.push_str(&rest[..at]);
        // `//host/…` names its own host.
        if !rest[at..].starts_with("//") {
            out.push_str(server);
        }
        rest = &rest[at..];
    }
    out.push_str(rest);
    out
}

/// A component built for another release asked for a region: `409` with no body, so it
/// reloads the page instead of swapping in markup its styles do not match (0057 §8).
#[must_use]
pub fn build_skew() -> Response {
    (StatusCode::CONFLICT, [(header::CACHE_CONTROL, "no-store")]).into_response()
}

/// `400` for a region no page has, MediaWiki-shaped.
#[must_use]
pub fn unknown_region(region: &str) -> Response {
    let body = serde_json::json!({"error": {
        "code": "badregion",
        "info": format!("Unrecognized value for parameter \"region\": {region}."),
    }})
    .to_string();
    (
        StatusCode::BAD_REQUEST,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

/// The main page's title when the API does not say (a stock Wikibase says `Main Page`).
pub const DEFAULT_MAINPAGE: &str = "Project:Home";

/// A title from a URL: underscores as spaces; empty for the main page.
pub fn display_title(raw: &str) -> String {
    raw.replace('_', " ").trim().to_string()
}

/// A title with its first letter upper-cased, as MediaWiki's titles have it.
fn first_upper(t: &str) -> String {
    let mut c = t.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// A title with the project namespace written canonically: `librarybase:Home` and
/// `project:home` are `Project:Home`.
pub fn canonical(title: &str, sitename: &str) -> String {
    let t = title.replace('_', " ");
    if let Some((ns, rest)) = t.split_once(':')
        && (ns.trim().eq_ignore_ascii_case("project") || ns.trim().eq_ignore_ascii_case(sitename))
    {
        return format!("Project:{}", first_upper(rest.trim()));
    }
    first_upper(t.trim())
}

/// Whether a title is the main page's.
#[must_use]
pub fn is_mainpage(title: &str, site: &SiteInfo) -> bool {
    canonical(title, &site.sitename) == canonical(&site.mainpage, &site.sitename)
}

/// A `302` to a page, cached as its inputs allow.
pub fn redirect_to(cx: &Context, title: &str) -> Response {
    redirect_to_with(cx, title, &BTreeMap::new())
}

/// A `302` to a title's page, keeping the request's query (`?tab=…`, `?diff=…`).
pub fn redirect_to_with(cx: &Context, title: &str, query: &BTreeMap<String, String>) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FOUND;
    let mut location = format!("/wiki/{}", title_url(title));
    for (i, (k, v)) in query.iter().enumerate() {
        location.push(if i == 0 { '?' } else { '&' });
        location.push_str(
            &percent_encoding::utf8_percent_encode(k, percent_encoding::NON_ALPHANUMERIC)
                .to_string(),
        );
        location.push('=');
        location.push_str(
            &percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
                .to_string(),
        );
    }
    if let Ok(v) = HeaderValue::from_str(&location) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    caching(r.headers_mut(), None, &cx.inputs);
    r
}

/// The `404` for a title the site has no page for: a special page it does not serve, or,
/// where the API serves no pages, any other title (0008).
pub fn no_page(cx: &Context, headers: &HeaderMap, title: String) -> Response {
    let special = title.starts_with("Special:");
    if cx.site.mainpage != "Main Page" && title.eq_ignore_ascii_case("Main Page") {
        return redirect_to(cx, &cx.site.mainpage.clone());
    }
    respond(cx, headers, StatusCode::NOT_FOUND, |m| {
        let text = if special {
            m.with("ts-no-special-page", &[&title])
        } else {
            m.with("ts-no-page", &[&title])
        };
        Page {
            returnto: Some(title.clone()),
            title,
            body: cx.message(MessageKind::Notice, &text),
            ..Page::default()
        }
    })
}

/// A request's query or form: by name, the last value of each, and in order, every
/// value, for the few parameters that repeat (`statement=` on `Special:NewItem`).
#[derive(Debug, Clone, Default)]
pub struct Params {
    /// The last value of each name.
    pub map: BTreeMap<String, String>,
    /// Every pair, in order.
    pub pairs: Vec<(String, String)>,
    /// The files a `multipart/form-data` body carried, by field name, each with its
    /// file name.
    pub files: BTreeMap<String, (String, Vec<u8>)>,
}

impl Params {
    /// From the pairs, in order.
    #[must_use]
    pub fn new(pairs: Vec<(String, String)>) -> Self {
        Self {
            map: pairs.iter().cloned().collect(),
            pairs,
            files: BTreeMap::new(),
        }
    }

    /// A posted body: `application/x-www-form-urlencoded`, or `multipart/form-data` with
    /// its text fields as parameters and its files kept by field name.
    pub async fn posted(headers: &HeaderMap, body: axum::body::Bytes) -> Result<Self, Response> {
        use axum::extract::{FromRequest as _, Multipart};
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if !content_type.starts_with("multipart/form-data") {
            let pairs: Vec<(String, String)> = url::form_urlencoded::parse(&body)
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            return Ok(Self::new(pairs));
        }
        let bad = |e: String| {
            (
                StatusCode::BAD_REQUEST,
                format!("the form could not be read: {e}"),
            )
                .into_response()
        };
        let request = Request::builder()
            .header(header::CONTENT_TYPE, &content_type)
            .body(Body::from(body))
            .map_err(|e| bad(e.to_string()))?;
        let mut multipart = Multipart::from_request(request, &())
            .await
            .map_err(|e| bad(e.body_text()))?;
        let mut params = Self::default();
        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|e| bad(e.body_text()))?
        {
            let Some(name) = field.name().map(str::to_string) else {
                continue;
            };
            if let Some(file_name) = field.file_name().map(str::to_string) {
                let bytes = field.bytes().await.map_err(|e| bad(e.body_text()))?;
                if !bytes.is_empty() {
                    params.files.insert(name, (file_name, bytes.to_vec()));
                }
            } else {
                let text = field.text().await.map_err(|e| bad(e.body_text()))?;
                params.map.insert(name.clone(), text.clone());
                params.pairs.push((name, text));
            }
        }
        Ok(params)
    }

    /// Every value of a name, in order.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.pairs
            .iter()
            .filter(move |(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Which moderation tabs a page offers (see [`Context::moderation_tabs`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one per tab
pub struct ModerationTabs {
    /// **Protect**.
    pub protect: bool,
    /// **Delete**.
    pub delete: bool,
    /// **Move**.
    pub r#move: bool,
    /// **Roll back** (0117 §5).
    pub rollback: bool,
}

/// `response` with `policy` written on it by the one writer (03 §10.4; 0127 §1). A public
/// page is written at the default `s-maxage`; the site's layer puts the deployment's in
/// its place afterwards, until the public pages are written here too.
#[must_use]
pub fn with_policy(response: impl IntoResponse, policy: &CachePolicy) -> Response {
    let mut r = response.into_response();
    policy.write(S_MAXAGE, r.headers_mut());
    r
}

/// `response` for the reader who asked alone, who revalidates it
/// ([`CachePolicy::private`]).
#[must_use]
pub fn private(response: impl IntoResponse) -> Response {
    with_policy(response, &CachePolicy::private())
}

/// `response` kept by no one ([`CachePolicy::no_store`]): a download, an answer that sets
/// a cookie.
#[must_use]
pub fn no_store(response: impl IntoResponse) -> Response {
    with_policy(response, &CachePolicy::no_store())
}

/// Relays the API's `Set-Cookie` headers on a response, which is then the viewer's alone
/// and kept by no one (0057 §4, §6).
#[must_use]
pub fn with_cookies(mut r: Response, cookies: &[HeaderValue]) -> Response {
    if cookies.is_empty() {
        return r;
    }
    for c in cookies {
        r.headers_mut().append(header::SET_COOKIE, c.clone());
    }
    // The policy's writer takes the tag off too.
    let mut r = no_store(r);
    r.headers_mut().remove(header::ETAG);
    r
}

/// A `303` after a form: on to `href`, with the cookies the API set.
#[must_use]
pub fn see_other(href: &str, cookies: &[HeaderValue]) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::SEE_OTHER;
    if let Ok(v) = HeaderValue::from_str(href) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    with_cookies(no_store(r), cookies)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 03 §10.1; 0014 A48: a standalone web tier's `web.cache.s_maxage` replaces the
    // default on a public page, and only there.
    #[test]
    fn a_web_tier_sets_the_pages_s_maxage() {
        let mut h = HeaderMap::new();
        caching(&mut h, None, &[]);
        let public = h[header::CACHE_CONTROL].to_str().unwrap().to_string();
        assert_eq!(with_s_maxage(&public, S_MAXAGE), None);
        assert_eq!(
            with_s_maxage(&public, 10).as_deref(),
            Some("public, max-age=0, s-maxage=10, stale-while-revalidate=50")
        );
        assert_eq!(
            with_s_maxage(&public, 0).as_deref(),
            Some("public, max-age=0, s-maxage=0")
        );
        assert_eq!(
            with_s_maxage(&public, 3600).as_deref(),
            Some("public, max-age=0, s-maxage=3600, stale-while-revalidate=300")
        );
        assert_eq!(with_s_maxage("private, no-cache", 10), None);
        assert_eq!(
            with_s_maxage("public, max-age=31536000, immutable", 10),
            None
        );
    }

    // 0057 §8: a fragment's links are full URLs.
    #[test]
    fn a_fragment_s_links_are_full_urls() {
        let html = r##"<a class="x" href="/wiki/Item:Q1">Q1</a><img src="/ui/a.png"><form action="/w/index.php"><a href="//other.example/x">o</a><a href="https://a.example/">a</a><a href="#top">t</a> href=&quot;/no&quot;"##;
        assert_eq!(
            full_urls(html, "https://librarybase.org"),
            r##"<a class="x" href="https://librarybase.org/wiki/Item:Q1">Q1</a><img src="https://librarybase.org/ui/a.png"><form action="https://librarybase.org/w/index.php"><a href="//other.example/x">o</a><a href="https://a.example/">a</a><a href="#top">t</a> href=&quot;/no&quot;"##
        );
        assert_eq!(full_urls(html, ""), html);
        assert_eq!(full_urls(html, "//librarybase.org"), html);
    }

    use triplespace_cache_control::Tag;

    fn info(public: bool, etag: Option<&str>, tags: &[&str]) -> CacheInfo {
        CacheInfo {
            public,
            etag: etag.map(str::to_string),
            tags: tags.iter().map(|t| Tag::parse(t).unwrap()).collect(),
        }
    }

    #[test]
    fn a_page_is_public_only_if_every_input_was() {
        let mut h = HeaderMap::new();
        caching(
            &mut h,
            Some("\"x\""),
            &[
                info(true, Some("\"a\""), &["entity:Q2"]),
                info(true, Some("\"b\""), &["entity:Q1", "entity:Q2"]),
            ],
        );
        assert!(
            h[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .starts_with("public")
        );
        assert_eq!(h["cache-tag"], "entity:Q1, entity:Q2");
        assert_eq!(h[header::VARY], "Cookie, Accept-Language");
        let mut h = HeaderMap::new();
        caching(
            &mut h,
            None,
            &[info(true, None, &["entity:Q2"]), info(false, None, &[])],
        );
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        assert!(h.get("cache-tag").is_none());
        assert!(h.get(header::ETAG).is_none());
    }

    #[test]
    fn the_composed_etag_needs_every_input_etag() {
        let m = Messages::for_language("en");
        let a = composed_etag(&m, StatusCode::OK, &[info(true, Some("\"a\""), &[])], None).unwrap();
        let b = composed_etag(&m, StatusCode::OK, &[info(true, Some("\"b\""), &[])], None).unwrap();
        let n = composed_etag(
            &m,
            StatusCode::NOT_FOUND,
            &[info(true, Some("\"a\""), &[])],
            None,
        )
        .unwrap();
        assert_ne!(a, b);
        assert_ne!(a, n);
        assert!(composed_etag(&m, StatusCode::OK, &[info(true, None, &[])], None).is_none());
        // The skin that drew the page is part of the build it hashes (0097 §15).
        let worksheet = composed_etag(
            &m,
            StatusCode::OK,
            &[info(true, Some("\"a\""), &[])],
            Some("worksheet 0.2.1"),
        )
        .unwrap();
        let plain = composed_etag(
            &m,
            StatusCode::OK,
            &[info(true, Some("\"a\""), &[])],
            Some("plain 0.2.1"),
        )
        .unwrap();
        assert_ne!(worksheet, plain);
        assert_ne!(worksheet, a);
        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, format!("W/{a}").parse().unwrap());
        assert!(not_modified(&req, &a));
        assert!(!not_modified(&req, &b));
    }

    // 0057 §6: the tag list is capped by count and by length, and a page over the cap is
    // not kept by a proxy, since a list cut short would hide the page from a purge.
    #[test]
    fn a_page_over_the_tag_cap_is_not_kept() {
        let many =
            |n: usize| -> Vec<Tag> { (0..n).map(|i| Tag::Entity(format!("Q{i}"))).collect() };
        let input = |tags: Vec<Tag>| CacheInfo {
            public: true,
            etag: Some("\"a\"".into()),
            tags,
        };
        let mut h = HeaderMap::new();
        caching(&mut h, Some("\"p\""), &[input(many(MAX_CACHE_TAGS))]);
        assert!(
            h[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .starts_with("public")
        );
        assert_eq!(
            h["cache-tag"].to_str().unwrap().split(", ").count(),
            MAX_CACHE_TAGS
        );
        // One more, across two inputs that share a tag: counted once each.
        let mut h = HeaderMap::new();
        caching(
            &mut h,
            Some("\"p\""),
            &[input(many(MAX_CACHE_TAGS)), input(many(MAX_CACHE_TAGS + 1))],
        );
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        assert!(h.get("cache-tag").is_none(), "never a list cut short");
        // Few tags, but long ones.
        let long: Vec<Tag> = (0..40)
            .map(|i| Tag::Entity(format!("domain:{}.example.org", "x".repeat(100 + i))))
            .collect();
        assert!(long.len() < MAX_CACHE_TAGS);
        let mut h = HeaderMap::new();
        caching(&mut h, Some("\"p\""), &[input(long)]);
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        assert!(h.get("cache-tag").is_none());
    }

    // 0127 §2; 03 §10.5: a page relays the tags of what it drew on, each written by the
    // one type that read it.
    #[test]
    fn a_page_relays_the_tags_of_its_inputs() {
        let mut h = HeaderMap::new();
        caching(
            &mut h,
            Some("\"p\""),
            &[
                info(true, Some("\"a\""), &["tenant:lb", "page:12", "record:7:9"]),
                info(true, Some("\"b\""), &["file:lb:12", "page:12"]),
            ],
        );
        assert_eq!(h["cache-tag"], "file:lb:12, page:12, record:7:9, tenant:lb");
    }

    #[test]
    fn the_policy_allows_style_attributes_only() {
        // 0034 §11; 09 §1.4: another origin for site assets joins the sources of images
        // and fonts only; the wiki's own origin, or no URL, leaves the policy as it is.
        let media = csp_with_media(
            Some("https://media.example.org/lb/"),
            Some("lb.example.org"),
        )
        .unwrap();
        assert!(media.contains("img-src 'self' data: https://media.example.org;"));
        assert!(media.contains("font-src 'self' https://media.example.org;"));
        assert!(media.contains("script-src 'self';") && media.contains("style-src 'self';"));
        assert_eq!(media.matches("media.example.org").count(), 2);
        assert_eq!(csp_with_media(None, Some("lb.example.org")), None);
        assert_eq!(
            csp_with_media(Some("https://LB.example.org/media"), Some("lb.example.org")),
            None
        );
        assert_eq!(csp_with_media(Some("/media"), None), None);
        assert_eq!(csp_with_media(Some("javascript:alert(1)"), None), None);
        assert_eq!(
            csp_with_media(Some("https://m.example.org:8443/x; script-src *"), None).as_deref(),
            csp_with_media(Some("https://m.example.org:8443"), None).as_deref(),
            "only the origin is taken"
        );
        assert!(CSP.contains("style-src 'self';"));
        assert!(CSP.contains("style-src-attr 'unsafe-inline';"));
        assert!(!CSP.contains("script-src 'self' 'unsafe-inline'"));
        assert!(!CSP.contains("style-src-elem"));
    }

    #[test]
    fn titles() {
        assert_eq!(display_title("Main_Page"), "Main Page");
        assert_eq!(display_title(""), "");
        let site = SiteInfo {
            sitename: "librarybase".into(),
            mainpage: "Project:Home".into(),
            ..SiteInfo::default()
        };
        for t in [
            "Project:Home",
            "project:home",
            "librarybase:Home",
            "Project:_Home",
        ] {
            assert!(is_mainpage(t, &site), "{t}");
        }
        assert!(!is_mainpage("Home", &site));
        assert!(!is_mainpage("Main Page", &site));
    }
}
