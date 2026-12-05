//! The web tier's response cache (0057 §5; 03 §10.2), in both backends: in the process,
//! and in a Valkey named by `TRIPLESPACE_TEST_VALKEY_URL` (skipped, and said so, without
//! one).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, Method, StatusCode, header};
use triplespace_client::cache::{Cached, ResponseCache};
use triplespace_client::transport::BoxFuture;
use triplespace_client::{ApiRequest, ApiResponse, ClientError, Transport};

/// An API of a few resources, which records what it was asked.
#[derive(Clone, Default)]
struct Api {
    /// The version of `/entity`: its body and `ETag` follow it.
    version: Arc<Mutex<u32>>,
    seen: Arc<Mutex<Vec<ApiRequest>>>,
}

impl Api {
    fn asked(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn last(&self) -> ApiRequest {
        self.seen.lock().unwrap().last().cloned().unwrap()
    }
}

impl Transport for Api {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(request.clone());
            let version = *self.version.lock().unwrap();
            let credentialed = request.headers.contains_key(header::COOKIE);
            let path = request.path_and_query.split('?').next().unwrap_or_default();
            let (body, etag, cc, cookie) = match path {
                "/entity" if credentialed => (
                    format!("entity v{version} for Alice"),
                    None,
                    "private, no-cache",
                    false,
                ),
                "/entity" => (
                    format!("entity v{version}"),
                    Some(format!("\"e{version}\"")),
                    "public, max-age=0, s-maxage=60",
                    false,
                ),
                "/siteinfo" => (
                    "siteinfo".to_string(),
                    Some("\"si\"".to_string()),
                    "public, max-age=60, s-maxage=600",
                    false,
                ),
                "/private" => (
                    "yours".to_string(),
                    Some("\"p\"".to_string()),
                    "private, no-cache",
                    false,
                ),
                "/sets-cookie" => (
                    "hello".to_string(),
                    Some("\"c\"".to_string()),
                    "public, max-age=60",
                    true,
                ),
                "/no-etag" => ("plain".to_string(), None, "public, max-age=60", false),
                _ => {
                    return Ok(ApiResponse {
                        status: StatusCode::NOT_FOUND,
                        headers: HeaderMap::new(),
                        body: b"nothing".to_vec(),
                    });
                }
            };
            let mut headers = HeaderMap::new();
            headers.insert(header::CACHE_CONTROL, cc.parse().unwrap());
            if cookie {
                headers.insert(header::SET_COOKIE, "a=b".parse().unwrap());
            }
            if let Some(etag) = &etag {
                headers.insert(header::ETAG, etag.parse().unwrap());
                let held = request
                    .headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok());
                if held == Some(etag.as_str()) {
                    return Ok(ApiResponse {
                        status: StatusCode::NOT_MODIFIED,
                        headers,
                        body: Vec::new(),
                    });
                }
            }
            Ok(ApiResponse {
                status: StatusCode::OK,
                headers,
                body: body.into_bytes(),
            })
        })
    }

    fn embedded(&self) -> bool {
        false
    }
}

fn request(path: &str, headers: &[(&'static str, &str)]) -> ApiRequest {
    let mut h = HeaderMap::new();
    for (k, v) in headers {
        h.insert(*k, v.parse().unwrap());
    }
    ApiRequest {
        method: Method::GET,
        path_and_query: path.to_string(),
        headers: h,
        body: Vec::new(),
        peer: None,
    }
}

fn text(r: &ApiResponse) -> String {
    String::from_utf8(r.body.clone()).unwrap()
}

/// The rules of 03 §10.2, against one backend. `host` keeps a shared Valkey's keys apart
/// between runs.
#[allow(clippy::too_many_lines)]
async fn the_rules_hold(cache: ResponseCache, host: &str) {
    let api = Api::default();
    let stats = cache.stats();
    let web = Cached::new(api.clone(), cache);
    let anon = |path: &str| {
        request(
            path,
            &[("x-forwarded-host", host), ("accept-language", "en")],
        )
    };

    // A public response enters the cache, and every use revalidates: the API is asked
    // each time, with the kept `ETag`, and its `304` serves the kept body.
    let first = web.send(anon("/entity?id=Q1")).await.unwrap();
    assert_eq!(text(&first), "entity v0");
    assert!(api.last().headers.get(header::IF_NONE_MATCH).is_none());
    let second = web.send(anon("/entity?id=Q1")).await.unwrap();
    assert_eq!(
        second.status,
        StatusCode::OK,
        "the caller never sees the 304"
    );
    assert_eq!(text(&second), "entity v0");
    assert_eq!(second.headers[header::ETAG], "\"e0\"");
    assert_eq!(api.asked(), 2, "max-age=0 is never served unasked");
    assert_eq!(api.last().headers[header::IF_NONE_MATCH], "\"e0\"");
    let c = stats.read();
    assert_eq!((c.misses, c.revalidated, c.hits), (1, 1, 0));

    // A change at the API (an edit, a purge, an erasure) changes the `ETag`: the next use
    // gets the new response, never the kept one.
    *api.version.lock().unwrap() = 1;
    let third = web.send(anon("/entity?id=Q1")).await.unwrap();
    assert_eq!(text(&third), "entity v1");
    let fourth = web.send(anon("/entity?id=Q1")).await.unwrap();
    assert_eq!(text(&fourth), "entity v1");
    assert_eq!(api.last().headers[header::IF_NONE_MATCH], "\"e1\"");

    // Only credential-free requests consult it: a request with a cookie or a bearer
    // header goes to the API as it is, gets its own answer, and leaves nothing behind.
    let before = api.asked();
    let alice = request(
        "/entity?id=Q1",
        &[
            ("x-forwarded-host", host),
            ("accept-language", "en"),
            ("cookie", "session=1"),
        ],
    );
    let r = web.send(alice).await.unwrap();
    assert_eq!(text(&r), "entity v1 for Alice");
    assert!(api.last().headers.get(header::IF_NONE_MATCH).is_none());
    let bearer = request(
        "/entity?id=Q1",
        &[("x-forwarded-host", host), ("authorization", "Bearer x")],
    );
    web.send(bearer).await.unwrap();
    assert!(api.last().headers.get(header::IF_NONE_MATCH).is_none());
    assert_eq!(api.asked(), before + 2);
    assert_eq!(stats.read().bypassed, 2);
    let after = web.send(anon("/entity?id=Q1")).await.unwrap();
    assert_eq!(text(&after), "entity v1", "the anonymous form is unchanged");

    // The key carries the host, the query and the language.
    let asked = api.asked();
    for other in [
        request(
            "/entity?id=Q1",
            &[
                ("x-forwarded-host", &format!("other-{host}")),
                ("accept-language", "en"),
            ],
        ),
        request(
            "/entity?id=Q1",
            &[("x-forwarded-host", host), ("accept-language", "fr")],
        ),
        anon("/entity?id=Q2"),
    ] {
        web.send(other).await.unwrap();
        assert!(
            api.last().headers.get(header::IF_NONE_MATCH).is_none(),
            "another host, language or query is another entry"
        );
    }
    assert_eq!(api.asked(), asked + 3);

    // What no purge can change (`max-age` above zero) is used without asking, and
    // `s-maxage` is never honoured.
    let asked = api.asked();
    assert_eq!(
        text(&web.send(anon("/siteinfo")).await.unwrap()),
        "siteinfo"
    );
    for _ in 0..3 {
        assert_eq!(
            text(&web.send(anon("/siteinfo")).await.unwrap()),
            "siteinfo"
        );
    }
    assert_eq!(api.asked(), asked + 1, "three hits");
    assert_eq!(stats.read().hits, 3);

    // Only public responses with an `ETag` and no `Set-Cookie` enter it.
    for path in ["/private", "/sets-cookie", "/no-etag", "/missing"] {
        let asked = api.asked();
        web.send(anon(path)).await.unwrap();
        web.send(anon(path)).await.unwrap();
        assert_eq!(api.asked(), asked + 2, "{path} is not kept");
        assert!(
            api.last().headers.get(header::IF_NONE_MATCH).is_none(),
            "{path} is not kept"
        );
    }
}

// 0057 §5, in the process.
#[tokio::test]
async fn the_memory_cache_revalidates_every_use() {
    the_rules_hold(
        ResponseCache::memory(Duration::from_mins(1)),
        "librarybase.org",
    )
    .await;
}

// 0057 §5: `web.cache.max_ttl` bounds what `max-age` allows, and zero turns the
// exception off.
#[tokio::test]
async fn max_ttl_bounds_max_age() {
    let api = Api::default();
    let web = Cached::new(api.clone(), ResponseCache::memory(Duration::ZERO));
    let ask = || request("/siteinfo", &[("x-forwarded-host", "librarybase.org")]);
    web.send(ask()).await.unwrap();
    let r = web.send(ask()).await.unwrap();
    assert_eq!(text(&r), "siteinfo");
    assert_eq!(api.asked(), 2, "revalidated, not served unasked");
    assert_eq!(api.last().headers[header::IF_NONE_MATCH], "\"si\"");
    // A `max_ttl` above the ceiling is the ceiling.
    let cache = ResponseCache::memory(Duration::from_hours(1));
    assert!(format!("{cache:?}").contains("max_ttl: 60s"), "{cache:?}");
}

// 0057 §5, in a Valkey.
#[tokio::test]
async fn the_valkey_cache_revalidates_every_use() {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") else {
        eprintln!("skipping: TRIPLESPACE_TEST_VALKEY_URL is not set");
        return;
    };
    let cache = ResponseCache::valkey(&url, None, None, Duration::from_mins(1))
        .await
        .expect("the test Valkey answers");
    assert_eq!(cache.backend_name(), "valkey");
    // A host of this run's own, so that an earlier run's entries are not found.
    let host = format!(
        "run-{}-{}.example",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    the_rules_hold(cache, &host).await;

    // A Valkey that is not there is an error at startup, not a hang.
    let gone =
        ResponseCache::valkey("redis://127.0.0.1:1/", None, None, Duration::from_mins(1)).await;
    assert!(gone.is_err());
    // A password the server does not accept is an error at startup too: the cache does
    // not start on a credential it was given and could not use.
    let wrong =
        ResponseCache::valkey(&url, Some("not-the-password"), None, Duration::from_mins(1)).await;
    assert!(wrong.is_err());
}

// 0057 §5: a Valkey over TLS (`rediss://`), its certificate verified against the authority
// named by `web.cache.valkey_ca_file`. Skipped, and said so, without
// `TRIPLESPACE_TEST_VALKEY_TLS_URL` and `TRIPLESPACE_TEST_VALKEY_CA_FILE`.
#[tokio::test]
async fn the_valkey_cache_over_tls() {
    let (Ok(url), Ok(ca)) = (
        std::env::var("TRIPLESPACE_TEST_VALKEY_TLS_URL"),
        std::env::var("TRIPLESPACE_TEST_VALKEY_CA_FILE"),
    ) else {
        eprintln!("skipping: TRIPLESPACE_TEST_VALKEY_TLS_URL and _CA_FILE are not set");
        return;
    };
    let ca = std::fs::read(ca).expect("the test authority's certificate");
    let minute = Duration::from_mins(1);
    let cache = ResponseCache::valkey(&url, None, Some(&ca), minute)
        .await
        .expect("the test Valkey answers over TLS");
    let host = format!(
        "tls-{}-{}.example",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    the_rules_hold(cache, &host).await;

    // Without the authority, the certificate does not verify against the system's roots,
    // and the cache does not start.
    assert!(
        ResponseCache::valkey(&url, None, None, minute)
            .await
            .is_err()
    );
    // An authority is for a TLS URL.
    assert!(
        ResponseCache::valkey("redis://127.0.0.1:1/", None, Some(&ca), minute)
            .await
            .is_err()
    );
    // The TLS port does not answer in plain text.
    let plain = url.replacen("rediss://", "redis://", 1);
    assert!(
        ResponseCache::valkey(&plain, None, None, minute)
            .await
            .is_err()
    );
}
