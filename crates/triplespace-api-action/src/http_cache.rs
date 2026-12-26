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
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};
pub use triplespace_cache_control::{
    CachePolicy, Cacheable, STABLE_MAX_AGE, Subject, Tag, TenantWide, tags_of,
};

/// The default `s-maxage` and `stale-while-revalidate` of a public response, and the rule
/// that puts a deployment's `cache.s_maxage` in place of the default (0014 §6, A43), shared
/// with the site's pages (0005 A140).
pub use triplespace_cache_control::{S_MAXAGE, STALE_WHILE_REVALIDATE, with_s_maxage};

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
    /// The policy of an answer of this class about `subjects` on `tenant` (03 §10.4): a
    /// public answer about no subject is the tenant's alone, and a stable one is always
    /// that. A class is public only once [`Class::permitted`] has let it be, so the proof
    /// is made here, for the one writer.
    #[must_use]
    pub fn policy(self, tenant: &str, subjects: &[Subject]) -> CachePolicy {
        let Some(proof) = (self != Self::Private).then(open_get).flatten() else {
            return CachePolicy::private();
        };
        match self {
            Self::Private => CachePolicy::private(),
            Self::Stable => CachePolicy::stable(proof, tenant, TenantWide::Unsaid),
            Self::Public => CachePolicy::public(proof, tenant, subjects.iter().cloned())
                .unwrap_or_else(|| CachePolicy::tenant_wide(proof, tenant, TenantWide::Unsaid)),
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
        let request = triplespace_cache_control::Request {
            get: method == Method::GET,
            credentialed,
            sets_cookie,
            failed,
            // A handler asks for a public class only for what an outsider is shown.
            open: true,
        };
        if Cacheable::test(request).is_some() {
            self
        } else {
            Self::Private
        }
    }
}

/// The proof for an answer its handler has already found to be a credential-free `GET`'s
/// that did not fail, or to be the same bytes for every caller: the handler attests the
/// facts of 03 §10.1, and this states them to the one test.
#[must_use]
pub fn open_get() -> Option<Cacheable> {
    Cacheable::test(triplespace_cache_control::Request {
        get: true,
        credentialed: false,
        sets_cookie: false,
        failed: false,
        open: true,
    })
}

/// The tenant this request resolved, by its slug, or the empty string where it resolved
/// none: the tenant a public answer is tagged with (03 §9.6; 0014 A36).
#[must_use]
pub fn tenant() -> String {
    crate::rate::cache_scope().0
}

/// Writes `policy` on `headers` for the deployment's proxy (`cache.s_maxage`, and whether
/// `purge.url` is set; 03 §10.1): every answer of the API is written here, by the one
/// writer (03 §10.4).
// implements 0127 §1 (A10)
pub fn write(policy: &CachePolicy, headers: &mut HeaderMap) {
    policy.write(crate::rate::cache_scope().1, headers);
}

/// The namespaces whose pages are entities (`namespaces.toml`), as
/// [`crate::entity_json::title_of`] names them.
const ENTITY_NAMESPACES: [i64; 6] = [120, 122, 210, 212, 216, 314];

/// The subjects an Action API answer is about, from the pages it lists in `query.pages`
/// (03 §9.6, §12.4; 0014 A36): each page found, and the entity of an entity's page, since
/// what restricts or erases an entity purges by its ID. A missing page has no page ID
/// and is no subject. Both `formatversion`s are read: an array of pages, or an object
/// keyed by page ID.
#[must_use]
pub fn listed_pages(answer: &serde_json::Value) -> Vec<Subject> {
    let pages = &answer["query"]["pages"];
    let list: Vec<&serde_json::Value> = match pages {
        serde_json::Value::Array(a) => a.iter().collect(),
        serde_json::Value::Object(o) => o.values().collect(),
        _ => return Vec::new(),
    };
    let mut subjects = Vec::new();
    for p in list {
        let Some(id) = p["pageid"].as_u64().filter(|id| *id > 0) else {
            continue;
        };
        subjects.push(Subject::Page(id));
        if p["ns"]
            .as_i64()
            .is_some_and(|ns| ENTITY_NAMESPACES.contains(&ns))
            && let Some(title) = p["title"].as_str()
            && let Ok(e) = crate::modules::entities::parse_id(title)
        {
            subjects.push(Subject::Entity(e.as_str().to_owned()));
        }
    }
    subjects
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

/// `response` with `policy` written on it by the one writer (03 §10.4; 0127 §1), a
/// public answer at the deployment's `s-maxage` ([`write()`]).
#[must_use]
pub fn with_policy(response: impl IntoResponse, policy: &CachePolicy) -> Response {
    let mut r = response.into_response();
    write(policy, r.headers_mut());
    r
}

/// `response` for the client that asked alone, which revalidates it
/// ([`CachePolicy::private`]).
#[must_use]
pub fn private(response: impl IntoResponse) -> Response {
    with_policy(response, &CachePolicy::private())
}

/// `response` kept by no one ([`CachePolicy::no_store`]): a stream, a download, an answer
/// that holds a secret or sets a cookie.
#[must_use]
pub fn no_store(response: impl IntoResponse) -> Response {
    with_policy(response, &CachePolicy::no_store())
}

/// The layer under every route: a response that says nothing of its caching has the
/// unset policy, which is private (03 §10.4), so that what no handler built, an
/// extractor's refusal or a route that forgot, is never kept by a proxy (03 §10.1).
pub async fn private_unless_said(r: Response) -> Response {
    if r.headers().contains_key(header::CACHE_CONTROL) {
        r
    } else {
        with_policy(r, &CachePolicy::default())
    }
}

/// Builds the response: status, content type, body, the caching headers, and `304`
/// instead when the client already holds this body. `subjects` is what the answer is
/// about: a public answer carries their tags, which are the tags a purge of each queues
/// (03 §10.5; 0127 §2).
#[must_use]
pub fn respond(
    request: &HeaderMap,
    status: StatusCode,
    content_type: &'static str,
    body: impl Into<axum::body::Bytes>,
    class: Class,
    subjects: &[Subject],
) -> Response {
    respond_tagged(request, status, content_type, body, class, subjects, None)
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
    subjects: &[Subject],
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
    // A private answer varies as a public one does, for the client that keeps it.
    h.insert(
        header::VARY,
        HeaderValue::from_static("Accept, Accept-Language"),
    );
    // 0127 §2; 03 §10.5: a response's tags are its subjects' and its tenant's, from the
    // one function a purge of them takes its tags from.
    write(&class.policy(&tenant(), subjects), h);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use triplespace_cache_control::Proxy;

    /// 0014 §5 rule 3, §6 (A43); 03 §9.6 step 3, §10.1: the deployment's `s-maxage` replaces the default
    /// on a public answer, `stale-while-revalidate` follows it down, and nothing else is
    /// touched.
    #[test]
    fn a_deployment_sets_the_proxy_s_maxage() {
        let cc = |class: Class| {
            class
                .policy("lb", &[])
                .headers(Proxy::unpurged(S_MAXAGE))
                .cache_control
        };
        let public = cc(Class::Public);
        let stable = cc(Class::Stable);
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
        assert_eq!(with_s_maxage(&cc(Class::Private), 10), None);
        assert_eq!(with_s_maxage("public, s-maxage=86400", 10), None);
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
        assert_eq!(
            listed_pages(&v2),
            [
                Subject::Page(17),
                Subject::Page(40),
                Subject::Entity("Q6".into())
            ]
        );
        let v1 = serde_json::json!({"query": {"pages": {
            "41": {"pageid": 41, "ns": 122, "title": "Property:P31"},
            "-1": {"ns": 0, "title": "Nowhere", "missing": ""},
        }}});
        assert_eq!(
            listed_pages(&v1),
            [Subject::Page(41), Subject::Entity("P31".into())]
        );
        assert!(listed_pages(&serde_json::json!({"query": {}})).is_empty());
    }

    #[test]
    fn classes() {
        // 0127 §1; 03 §10.4: a class is written as a policy, by the one writer. An answer
        // about subjects takes the deployment's `s-maxage` and its subjects' tags with
        // its tenant's; one about none is the tenant's alone, at the default.
        let of = |class: Class, subjects: &[Subject]| {
            class.policy("lb", subjects).headers(Proxy::unpurged(10))
        };
        assert_eq!(of(Class::Private, &[]).cache_control, "private, no-cache");
        assert_eq!(of(Class::Private, &[Subject::Page(1)]).cache_tag, None);
        let about = of(Class::Public, &[Subject::Page(1)]);
        assert_eq!(
            about.cache_control,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(about.cache_tag.as_deref(), Some("page:1, tenant:lb"));
        // 0127 A8: an answer about no one target takes the lower of the default and the
        // deployment's, so a longer one does not reach it and a shorter one does.
        let long = |class: Class| class.policy("lb", &[]).headers(Proxy::unpurged(3600));
        let wide = long(Class::Public);
        assert!(wide.cache_control.contains("max-age=0, s-maxage=60"));
        assert_eq!(wide.cache_tag.as_deref(), Some("tenant:lb"));
        assert!(
            of(Class::Public, &[])
                .cache_control
                .contains("max-age=0, s-maxage=10")
        );
        assert!(
            long(Class::Stable)
                .cache_control
                .starts_with("public, max-age=60, s-maxage=60")
        );
        assert!(
            of(Class::Stable, &[])
                .cache_control
                .starts_with("public, max-age=60, s-maxage=10")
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
        // 0127 §2; 03 §10.5: the tags are the subjects', each once.
        let tags = vec![
            Subject::Entity("Q6".into()),
            Subject::Page(40),
            Subject::Entity("Q6".into()),
        ];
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
        assert_eq!(r.headers()["cache-tag"], "entity:Q6, page:40");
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
