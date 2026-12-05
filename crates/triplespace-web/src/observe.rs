//! What the web tier says about itself (0057 §11; 22 §4.7): a request ID on every page,
//! passed to the API; a `tracing` span for each call to the API; and the tier's metrics,
//! rendered in the Prometheus text format on `web.admin_listen`.
//!
//! The metrics:
//!
//! - `web_page_duration_seconds{kind}`: how long a page took, by page kind.
//! - `web_page_api_calls{kind}`: how many calls to the API a page made.
//! - `web_api_calls_total{outcome}`: calls to the API, `ok` or `error` (the API could
//!   not be reached, or answered `5xx`); the error rate is the one over their sum.
//! - `web_response_cache_requests_total{result}`: what the response cache did with a
//!   request, `hit`, `revalidated`, `miss` or `bypass`; the hit and revalidation rates
//!   are each over the sum of the first three.
//!
//! Nothing here logs a cookie, a credential, a token or a forwarder key: a span carries
//! the method, the path without its query, the request ID, the status and the time.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use tracing::Instrument as _;
use triplespace_client::cache::Stats;
use triplespace_client::transport::{BoxFuture, StreamedResponse};
use triplespace_client::{ApiRequest, ApiResponse, ClientError, Transport};
use triplespace_ui::pages::PageKind;

/// The header a request's ID travels in.
pub const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

tokio::task_local! {
    /// The calls to the API the page in hand has made.
    static PAGE_CALLS: Arc<AtomicU32>;
}

/// Whether an ID a client sent can be used as it is: short, and of characters that
/// cannot break a log line or a header.
fn usable(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// A request ID of this process's own: when it started, and a count.
fn mint() -> String {
    static STARTED: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    });
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "{:x}-{:x}-{:x}",
        *STARTED & 0xffff_ffff_ffff,
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The kind of page a response is: what the site's router said, or, for what it does not
/// mark, a file of the site, a form, or anything else.
fn kind(response: &Response, path: &str, get: bool) -> &'static str {
    if let Some(PageKind(k)) = response.extensions().get::<PageKind>() {
        return k;
    }
    if path.starts_with("/ui/") {
        "asset"
    } else if get {
        "other"
    } else {
        "form"
    }
}

/// Around every request to the site: gives it a request ID where it has none, which the
/// client passes to the API and the response carries back; and measures the page.
pub async fn page(mut request: Request, next: Next) -> Response {
    let id = request
        .headers()
        .get(&REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .filter(|id| usable(id))
        .map_or_else(mint, str::to_string);
    let value = HeaderValue::from_str(&id).unwrap_or_else(|_| HeaderValue::from_static("-"));
    request.headers_mut().insert(REQUEST_ID, value.clone());
    let path = request.uri().path().to_string();
    let get = matches!(request.method().as_str(), "GET" | "HEAD");
    let span =
        tracing::info_span!("page", request_id = %id, method = %request.method(), path = %path);
    let calls = Arc::new(AtomicU32::new(0));
    let started = Instant::now();
    let mut response = PAGE_CALLS
        .scope(calls.clone(), next.run(request))
        .instrument(span.clone())
        .await;
    let elapsed = started.elapsed();
    let kind = kind(&response, &path, get);
    let calls = calls.load(Ordering::Relaxed);
    // A file of the site is not a page: it asks nothing of the API.
    if kind != "asset" {
        metrics::histogram!("web_page_duration_seconds", "kind" => kind)
            .record(elapsed.as_secs_f64());
        metrics::histogram!("web_page_api_calls", "kind" => kind).record(f64::from(calls));
    }
    span.in_scope(|| {
        tracing::debug!(
            status = response.status().as_u16(),
            kind,
            api_calls = calls,
            ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "page served"
        );
    });
    response.headers_mut().insert(REQUEST_ID, value);
    response
}

/// A transport whose every call is a `tracing` span and is counted. It goes beneath the
/// response cache, so what it sees are the calls that reach the API. With [`page`] and
/// [`render`], this implements 0057 §11 (A19).
pub struct Observed<T>(pub T);

impl<T> Observed<T> {
    fn span(request: &ApiRequest) -> tracing::Span {
        let id = request
            .headers
            .get(&REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-");
        // The path without its query: a query can hold a token.
        let path = request.path_and_query.split('?').next().unwrap_or_default();
        tracing::info_span!(
            "api_call",
            request_id = %id,
            method = %request.method,
            path = %path,
            status = tracing::field::Empty,
            ms = tracing::field::Empty,
        )
    }

    fn counted(span: &tracing::Span, started: Instant, status: Option<u16>) {
        let _ = PAGE_CALLS.try_with(|c| c.fetch_add(1, Ordering::Relaxed));
        let failed = status.is_none_or(|s| s >= 500);
        let outcome = if failed { "error" } else { "ok" };
        metrics::counter!("web_api_calls_total", "outcome" => outcome).increment(1);
        span.record(
            "ms",
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        );
        if let Some(s) = status {
            span.record("status", s);
        }
        span.in_scope(|| {
            if failed {
                tracing::warn!("the API call failed");
            } else {
                tracing::debug!("the API answered");
            }
        });
    }
}

impl<T: Transport> Transport for Observed<T> {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        let span = Self::span(&request);
        Box::pin(async move {
            let started = Instant::now();
            let r = self.0.send(request).instrument(span.clone()).await;
            Self::counted(&span, started, r.as_ref().ok().map(|r| r.status.as_u16()));
            r
        })
    }

    fn send_streamed(
        &self,
        request: ApiRequest,
    ) -> BoxFuture<'_, Result<StreamedResponse, ClientError>> {
        let span = Self::span(&request);
        Box::pin(async move {
            let started = Instant::now();
            let r = self.0.send_streamed(request).instrument(span.clone()).await;
            Self::counted(&span, started, r.as_ref().ok().map(|r| r.status.as_u16()));
            r
        })
    }

    fn embedded(&self) -> bool {
        self.0.embedded()
    }

    fn forwarder_key(&self) -> Option<&str> {
        self.0.forwarder_key()
    }

    fn fixed_host(&self) -> bool {
        self.0.fixed_host()
    }
}

/// The buckets of a page's latency, in seconds.
const SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// The buckets of a page's calls to the API: the budget is four (19 §5.1).
const CALLS: &[f64] = &[0.0, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 32.0];

/// A recorder for the tier's metrics, with the handle that renders them.
///
/// # Errors
/// Bucket lists the exporter will not take; none of these.
pub fn recorder() -> anyhow::Result<metrics_exporter_prometheus::PrometheusRecorder> {
    Ok(PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Full("web_page_duration_seconds".into()), SECONDS)?
        .set_buckets_for_metric(Matcher::Full("web_page_api_calls".into()), CALLS)?
        .build_recorder())
}

/// The metrics in the Prometheus text format, with the response cache's counts as they
/// stand.
#[must_use]
pub fn render(handle: &PrometheusHandle, cache: Option<&Stats>) -> String {
    let mut out = handle.render();
    if let Some(stats) = cache {
        let c = stats.read();
        out.push_str("# TYPE web_response_cache_requests_total counter\n");
        for (result, n) in [
            ("hit", c.hits),
            ("revalidated", c.revalidated),
            ("miss", c.misses),
            ("bypass", c.bypassed),
        ] {
            let _ = writeln!(
                out,
                "web_response_cache_requests_total{{result=\"{result}\"}} {n}"
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, Method, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt as _;
    use triplespace_client::Client;
    use triplespace_client::cache::{Cached, ResponseCache};

    use super::*;

    /// An API that answers what it is told to, and records the request IDs it was sent.
    #[derive(Clone, Default)]
    struct Api {
        fail: bool,
        ids: Arc<Mutex<Vec<String>>>,
    }

    impl Transport for Api {
        fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
            Box::pin(async move {
                self.ids.lock().unwrap().push(
                    request
                        .headers
                        .get(&REQUEST_ID)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string(),
                );
                if self.fail {
                    return Err(ClientError::Unreachable("refused".into()));
                }
                let mut headers = HeaderMap::new();
                headers.insert("etag", "\"a\"".parse().unwrap());
                headers.insert("cache-control", "public, max-age=60".parse().unwrap());
                Ok(ApiResponse {
                    status: StatusCode::OK,
                    headers,
                    body: b"{}".to_vec(),
                })
            })
        }

        fn embedded(&self) -> bool {
            false
        }
    }

    /// Records the spans opened under it: their names and their `request_id`s.
    #[derive(Clone, Default)]
    struct Spans(Arc<Mutex<Vec<(String, String)>>>);

    struct Field(String);

    impl tracing::field::Visit for Field {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "request_id" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl tracing::Subscriber for Spans {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            let mut id = Field(String::new());
            attrs.record(&mut id);
            let mut spans = self.0.lock().unwrap();
            spans.push((attrs.metadata().name().to_string(), id.0));
            tracing::span::Id::from_u64(spans.len() as u64)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, _: &tracing::Event<'_>) {}

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// A site of one page, which calls the API `calls` times through `client`.
    fn site(client: Client, calls: usize) -> Router {
        Router::new()
            .route(
                "/wiki/{title}",
                get(move |headers: HeaderMap| {
                    let client = client.clone();
                    async move {
                        let incoming = triplespace_client::Incoming {
                            headers,
                            ..Default::default()
                        };
                        for n in 0..calls {
                            let _ = client
                                .get(&incoming, &format!("/w/api.php?n={n}&token=secret"))
                                .await;
                        }
                        let mut r = Response::new(Body::from("page"));
                        r.extensions_mut().insert(PageKind("entity"));
                        r
                    }
                }),
            )
            .route("/ui/assets/site.css", get(|| async { "css" }))
            .layer(axum::middleware::from_fn(page))
    }

    async fn ask(router: &Router, path: &str, id: Option<&str>) -> Response {
        let mut req = axum::http::Request::builder()
            .method(Method::GET)
            .uri(path)
            .header("host", "librarybase.org");
        if let Some(id) = id {
            req = req.header(&REQUEST_ID, id);
        }
        router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    // 0057 §11: `X-Request-Id` is passed to the API, each API call is a `tracing` span,
    // and the named metrics are counted and rendered.
    #[tokio::test]
    async fn a_page_is_traced_and_counted() {
        let recorder = recorder().unwrap();
        let handle = recorder.handle();
        let _metrics = metrics::set_default_local_recorder(&recorder);
        let spans = Spans::default();
        let _tracing = tracing::subscriber::set_default(spans.clone());

        let api = Api::default();
        let cache = ResponseCache::memory(std::time::Duration::from_mins(1));
        let stats = cache.stats();
        let client = Client::new(Cached::new(Observed(api.clone()), cache));
        let router = site(client, 3);

        // The request's own ID goes to the API with each call, and comes back.
        let r = ask(&router, "/wiki/Item:Q6", Some("req-abc.1")).await;
        assert_eq!(r.headers()[&REQUEST_ID], "req-abc.1");
        assert_eq!(*api.ids.lock().unwrap(), ["req-abc.1"; 3]);
        // Each call is a span, under the page's, with the ID and never the query.
        let seen = spans.0.lock().unwrap().clone();
        assert_eq!(seen.iter().filter(|(n, _)| n == "page").count(), 1);
        let calls: Vec<_> = seen.iter().filter(|(n, _)| n == "api_call").collect();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|(_, id)| id == "req-abc.1"), "{calls:?}");

        // A request with no ID, or one that could break a log line, gets one of the
        // tier's own.
        api.ids.lock().unwrap().clear();
        let r = ask(&router, "/wiki/Item:Q7", None).await;
        let minted = r.headers()[&REQUEST_ID].to_str().unwrap().to_string();
        assert!(usable(&minted), "{minted}");
        let r = ask(&router, "/wiki/Item:Q8", Some("a b\"c")).await;
        let replaced = r.headers()[&REQUEST_ID].to_str().unwrap().to_string();
        assert!(usable(&replaced) && replaced != minted, "{replaced}");
        // The second and third pages asked the same three things: the cache answered.
        assert!(api.ids.lock().unwrap().is_empty(), "served from the cache");

        // A file of the site is no page.
        ask(&router, "/ui/assets/site.css", None).await;

        let text = render(&handle, Some(&stats));
        assert!(
            text.contains("web_page_duration_seconds_count{kind=\"entity\"} 3"),
            "{text}"
        );
        assert!(
            text.contains("web_page_api_calls_sum{kind=\"entity\"} 3"),
            "three calls reached the API, all from the first page: {text}"
        );
        assert!(text.contains("web_page_api_calls_bucket{kind=\"entity\",le=\"4\"} 3"));
        assert!(!text.contains("kind=\"asset\""), "{text}");
        assert!(
            text.contains("web_api_calls_total{outcome=\"ok\"} 3"),
            "{text}"
        );
        assert!(text.contains("web_response_cache_requests_total{result=\"miss\"} 3"));
        assert!(text.contains("web_response_cache_requests_total{result=\"hit\"} 6"));
        assert!(text.contains("web_response_cache_requests_total{result=\"revalidated\"} 0"));

        // An API that cannot be reached is the error rate's numerator.
        let down = Api {
            fail: true,
            ..Api::default()
        };
        let router = site(Client::new(Observed(down)), 2);
        ask(&router, "/wiki/Item:Q9", None).await;
        let text = render(&handle, None);
        assert!(
            text.contains("web_api_calls_total{outcome=\"error\"} 2"),
            "{text}"
        );
        assert!(!text.contains("secret"), "a query never reaches a metric");
    }
}
