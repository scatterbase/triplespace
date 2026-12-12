//! HTTP caching of API responses (0014 §6; 0057 §5–6).
//!
//! - A `GET` answered for a request without credentials (no session, no bearer), with no
//!   `Set-Cookie` and no error, is the public form, and is sent `public` with
//!   `s-maxage=60`: a proxy keeps it for a minute and a client revalidates every time.
//! - A response no purge, erasure or moderation can change (`meta=siteinfo` alone) is
//!   [`Class::Stable`]: it also carries `max-age`, so the web tier may reuse it without
//!   revalidating (0057 §5).
//! - Everything else is `private, no-cache`, which [`private_unless_said`] also gives any
//!   response that says nothing of its caching, such as an extractor's refusal.
//!
//! Every response carries a strong `ETag`, a hash of its body, and a request whose
//! `If-None-Match` names it gets `304` with no body. Public responses also carry the
//! `Cache-Tag` of every entity and page they are about (`entity:Q42`, `page:17`), which
//! erasure and hiding purge (0014 §5), and their tenant's (`tenant:lb`), which a
//! namespace's, a graph's or the tenant's `read` ACL purges (0014 A36).
//!
//! The `ETag` is computed from the body, so a `304` saves sending and parsing the body,
//! not building it. A module that knows what its answer is drawn from sets a version
//! `ETag` instead (0014 §3; [`crate::version_etag`]), which it checks before it builds,
//! so a `304` saves the building too.

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use sha2::{Digest as _, Sha256};

/// How long a proxy keeps a public response by default (0014 §6), and the value a
/// deployment's `cache.s_maxage` replaces ([`with_s_maxage`]).
pub const S_MAXAGE: u32 = 60;

/// How long a proxy may serve a public response past `s-maxage` while it fetches it again,
/// at the default `s-maxage`.
pub const STALE_WHILE_REVALIDATE: u32 = 300;

/// `cache_control` with the deployment's `s-maxage` (`cache.s_maxage`; 03 §9.6 step 3,
/// §10.1) in place of the default, or `None` where nothing changes: a value that is not
/// public, or carries an `s-maxage` other than the default, is left as it is. A proxy that
/// cannot purge by tag is given a shorter one, so that a restriction reaches it sooner; one
/// that can may be given a longer one. `stale-while-revalidate` is at most five times the
/// `s-maxage`, so that a short one is not undone by serving a stale answer for five
/// minutes, and is left out at 0 (0014 A43).
#[must_use]
pub fn with_s_maxage(cache_control: &str, s_maxage: u32) -> Option<String> {
    let default = format!("s-maxage={S_MAXAGE}");
    if s_maxage == S_MAXAGE
        || !cache_control.starts_with("public")
        || !cache_control.split(',').any(|d| d.trim() == default)
    {
        return None;
    }
    let stale = STALE_WHILE_REVALIDATE.min(s_maxage.saturating_mul(5));
    let directives: Vec<String> = cache_control
        .split(',')
        .map(str::trim)
        .filter_map(|d| {
            if d == default {
                Some(format!("s-maxage={s_maxage}"))
            } else if d.starts_with("stale-while-revalidate=") {
                (stale > 0).then(|| format!("stale-while-revalidate={stale}"))
            } else {
                Some(d.to_string())
            }
        })
        .collect();
    Some(directives.join(", "))
}

/// How long a client may keep a [`Class::Stable`] response without revalidating, and the
/// ceiling of the web tier's `web.cache.max_ttl` (0057 §5).
pub const STABLE_MAX_AGE: u32 = 60;

/// The cache class of a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Class {
    /// Only the client that asked may keep it, and must revalidate.
    #[default]
    Private,
    /// The public form: proxies keep it for [`S_MAXAGE`]; clients revalidate.
    Public,
    /// The public form of something no purge can change: also kept by clients for
    /// [`STABLE_MAX_AGE`].
    Stable,
}

impl Class {
    /// The `Cache-Control` value.
    #[must_use]
    pub fn cache_control(self) -> String {
        match self {
            Self::Private => "private, no-cache".to_string(),
            Self::Public => {
                format!(
                    "public, max-age=0, s-maxage={S_MAXAGE}, stale-while-revalidate={STALE_WHILE_REVALIDATE}"
                )
            }
            Self::Stable => format!(
                "public, max-age={STABLE_MAX_AGE}, s-maxage={S_MAXAGE}, stale-while-revalidate={STALE_WHILE_REVALIDATE}"
            ),
        }
    }

    /// The class of a `GET` whose answer is the same for every caller without a
    /// credential: public for them, private for a session or a bearer.
    #[must_use]
    pub fn for_caller(headers: &HeaderMap, caller: &crate::auth::Caller) -> Self {
        let credentialed = caller.has_session() || crate::auth::bearer(headers).is_some();
        Self::Public.permitted(&Method::GET, credentialed, false, false)
    }

    /// The class a request permits: a response may be public only for a credential-free
    /// `GET` that sets no cookie and did not fail.
    #[must_use]
    pub fn permitted(
        self,
        method: &Method,
        credentialed: bool,
        sets_cookie: bool,
        failed: bool,
    ) -> Self {
        if method == Method::GET && !credentialed && !sets_cookie && !failed {
            self
        } else {
            Self::Private
        }
    }
}

/// The `Cache-Tag` of a document page (03 §10.1): `page:{page ID}`. It is the tag the purge
/// queue names for the page (03 §9.6), so that a purge by tag reaches every response about
/// it; `p:` is the prefix of the page's L1 keys, not a tag.
#[must_use]
pub fn page_tag(page_id: u64) -> String {
    format!("page:{page_id}")
}

/// The `Cache-Tag` of a tenant (03 §9.6; 0014 A36): `tenant:{slug}`, on every public
/// answer the tenant serves. A `read` ACL on a namespace, a graph or the tenant bumps the
/// tenant's visibility epoch, which every L1 key carries, and queues this tag, which
/// does the same for the proxy and the CDN: every public answer of the tenant lapses.
#[must_use]
pub fn tenant_tag(slug: &str) -> String {
    format!("tenant:{slug}")
}

/// The namespaces whose pages are entities (`namespaces.toml`), as
/// [`crate::entity_json::title_of`] names them.
const ENTITY_NAMESPACES: [i64; 6] = [120, 122, 210, 212, 216, 314];

/// The tags of the pages an Action API answer lists in `query.pages` (03 §9.6, §12.4;
/// 0014 A36): `page:{page ID}` for each page found, and `entity:{id}` for an entity's
/// page, since what restricts or erases an entity purges by its ID. A missing page has
/// no page ID and no tag. Both `formatversion`s are read: an array of pages, or an
/// object keyed by page ID.
#[must_use]
pub fn listed_page_tags(answer: &serde_json::Value) -> Vec<String> {
    let pages = &answer["query"]["pages"];
    let list: Vec<&serde_json::Value> = match pages {
        serde_json::Value::Array(a) => a.iter().collect(),
        serde_json::Value::Object(o) => o.values().collect(),
        _ => return Vec::new(),
    };
    let mut tags = Vec::new();
    for p in list {
        let Some(id) = p["pageid"].as_u64().filter(|id| *id > 0) else {
            continue;
        };
        tags.push(page_tag(id));
        if p["ns"]
            .as_i64()
            .is_some_and(|ns| ENTITY_NAMESPACES.contains(&ns))
            && let Some(title) = p["title"].as_str()
            && let Ok(e) = crate::modules::entities::parse_id(title)
        {
            tags.push(format!("entity:{}", e.as_str()));
        }
    }
    tags
}

/// A strong `ETag` for a body: the first 128 bits of its SHA-256, quoted.
#[must_use]
pub fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        let _ = write!(hex, "{b:02x}");
    }
    format!("\"{hex}\"")
}

/// Whether `If-None-Match` names the `ETag` (`*` matches anything; weak validators
/// compare by their opaque part, as RFC 9110 §13.1.2 has it for `If-None-Match`).
#[must_use]
pub fn not_modified(request: &HeaderMap, etag: &str) -> bool {
    if_none_match(request).is_some_and(|v| names(&v, etag))
}

/// The request's `If-None-Match`, its values joined by commas; `None` without one.
#[must_use]
pub fn if_none_match(request: &HeaderMap) -> Option<String> {
    let values: Vec<&str> = request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// Whether an `If-None-Match` value names the `ETag` (see [`not_modified`]).
#[must_use]
pub fn names(if_none_match: &str, etag: &str) -> bool {
    let want = etag.trim_start_matches("W/");
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || t.trim_start_matches("W/") == want)
}

/// The layer under every route: a response that says nothing of its caching is
/// `private, no-cache`, so that what no handler built, an extractor's refusal or a route
/// that forgot, is never kept by a proxy (03 §10.1).
pub async fn private_unless_said(mut r: Response) -> Response {
    if !r.headers().contains_key(header::CACHE_CONTROL) {
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    }
    r
}

/// Builds the response: status, content type, body, the caching headers, and `304`
/// instead when the client already holds this body.
#[must_use]
pub fn respond(
    request: &HeaderMap,
    status: StatusCode,
    content_type: &'static str,
    body: impl Into<axum::body::Bytes>,
    class: Class,
    tags: &[String],
) -> Response {
    respond_tagged(request, status, content_type, body, class, tags, None)
}

/// [`respond`], with `version` for the `ETag` in place of the body's hash where given:
/// the version `ETag` of 03 §9.3, which a module checks before it builds the body
/// ([`crate::version_etag`]).
#[must_use]
pub fn respond_tagged(
    request: &HeaderMap,
    status: StatusCode,
    content_type: &'static str,
    body: impl Into<axum::body::Bytes>,
    class: Class,
    tags: &[String],
    version: Option<&str>,
) -> Response {
    let body = body.into();
    let tag = version.map_or_else(|| etag(&body), str::to_string);
    let fresh = status == StatusCode::OK && not_modified(request, &tag);
    let mut r = if fresh {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r
    } else {
        let mut r = Response::new(Body::from(body));
        *r.status_mut() = status;
        r.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        r
    };
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&tag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&class.cache_control()) {
        h.insert(header::CACHE_CONTROL, v);
    }
    h.insert(
        header::VARY,
        HeaderValue::from_static("Accept, Accept-Language"),
    );
    if class != Class::Private && !tags.is_empty() {
        let mut uniq: Vec<&str> = tags.iter().map(String::as_str).collect();
        uniq.sort_unstable();
        uniq.dedup();
        if let Ok(v) = HeaderValue::from_str(&uniq.join(", ")) {
            h.insert("cache-tag", v);
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0014 §5 rule 3, §6 (A43); 03 §9.6 step 3, §10.1: the deployment's `s-maxage` replaces the default
    /// on a public answer, `stale-while-revalidate` follows it down, and nothing else is
    /// touched.
    #[test]
    fn a_deployment_sets_the_proxy_s_maxage() {
        let public = Class::Public.cache_control();
        let stable = Class::Stable.cache_control();
        assert_eq!(with_s_maxage(&public, S_MAXAGE), None);
        assert_eq!(
            with_s_maxage(&public, 10).as_deref(),
            Some("public, max-age=0, s-maxage=10, stale-while-revalidate=50")
        );
        assert_eq!(
            with_s_maxage(&stable, 10).as_deref(),
            Some("public, max-age=60, s-maxage=10, stale-while-revalidate=50")
        );
        assert_eq!(
            with_s_maxage(&public, 0).as_deref(),
            Some("public, max-age=0, s-maxage=0")
        );
        assert_eq!(
            with_s_maxage(&public, 3600).as_deref(),
            Some("public, max-age=0, s-maxage=3600, stale-while-revalidate=300")
        );
        assert_eq!(with_s_maxage(&Class::Private.cache_control(), 10), None);
        assert_eq!(with_s_maxage("public, s-maxage=86400", 10), None);
    }

    /// 03 §10.1; 03 §9.6: a page's tag is the one the purge queue names for it.
    #[test]
    fn a_page_s_tag_is_the_purge_queue_s() {
        assert_eq!(page_tag(17), "page:17");
    }

    /// 03 §9.6, §12.4 (0014 A36): an answer is tagged with the pages it lists, and an
    /// entity's page with the entity, in either `formatversion`.
    #[test]
    fn the_pages_an_answer_lists_are_its_tags() {
        let v2 = serde_json::json!({"query": {"pages": [
            {"pageid": 17, "ns": 0, "title": "Home"},
            {"pageid": 40, "ns": 120, "title": "Item:Q6"},
            {"ns": 0, "title": "Nowhere", "missing": true},
        ]}});
        assert_eq!(listed_page_tags(&v2), ["page:17", "page:40", "entity:Q6"]);
        let v1 = serde_json::json!({"query": {"pages": {
            "41": {"pageid": 41, "ns": 122, "title": "Property:P31"},
            "-1": {"ns": 0, "title": "Nowhere", "missing": ""},
        }}});
        assert_eq!(listed_page_tags(&v1), ["page:41", "entity:P31"]);
        assert!(listed_page_tags(&serde_json::json!({"query": {}})).is_empty());
        assert_eq!(tenant_tag("lb"), "tenant:lb");
    }

    #[test]
    fn classes() {
        assert_eq!(Class::Private.cache_control(), "private, no-cache");
        assert!(
            Class::Public
                .cache_control()
                .contains("max-age=0, s-maxage=60")
        );
        assert!(
            Class::Stable
                .cache_control()
                .starts_with("public, max-age=60")
        );
        let get = Method::GET;
        assert_eq!(
            Class::Public.permitted(&get, false, false, false),
            Class::Public
        );
        assert_eq!(
            Class::Public.permitted(&get, true, false, false),
            Class::Private
        );
        assert_eq!(
            Class::Public.permitted(&get, false, true, false),
            Class::Private
        );
        assert_eq!(
            Class::Public.permitted(&get, false, false, true),
            Class::Private
        );
        assert_eq!(
            Class::Stable.permitted(&Method::POST, false, false, false),
            Class::Private
        );
    }

    #[test]
    fn etags_and_revalidation() {
        let t = etag(b"{}");
        assert!(t.starts_with('"') && t.ends_with('"') && t.len() == 34);
        assert_ne!(t, etag(b"{ }"));
        let mut h = HeaderMap::new();
        assert!(!not_modified(&h, &t));
        h.insert(
            header::IF_NONE_MATCH,
            format!("\"x\", W/{t}").parse().unwrap(),
        );
        assert!(not_modified(&h, &t));
        let mut star = HeaderMap::new();
        star.insert(header::IF_NONE_MATCH, "*".parse().unwrap());
        assert!(not_modified(&star, &t));
    }

    #[test]
    fn respond_sends_304_and_tags() {
        let body = "{\"a\":1}".to_string();
        let tag = etag(body.as_bytes());
        let tags = vec!["entity:Q6".to_string(), "entity:Q6".to_string()];
        let r = respond(
            &HeaderMap::new(),
            StatusCode::OK,
            "application/json; charset=utf-8",
            body.clone(),
            Class::Public,
            &tags,
        );
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()["etag"], tag.as_str());
        assert_eq!(r.headers()["cache-tag"], "entity:Q6");
        let mut h = HeaderMap::new();
        h.insert(header::IF_NONE_MATCH, tag.parse().unwrap());
        let r = respond(
            &h,
            StatusCode::OK,
            "application/json; charset=utf-8",
            body,
            Class::Private,
            &tags,
        );
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        assert!(
            r.headers().get("cache-tag").is_none(),
            "private responses carry no tags"
        );
    }
}
