//! How a request reaches the API: over HTTP, or in process (0057 §1.4).

use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

/// A request to the API.
#[derive(Debug, Clone)]
pub struct ApiRequest {
    /// The method.
    pub method: Method,
    /// The path and query, `/w/api.php?action=query&…`.
    pub path_and_query: String,
    /// The headers, already built for the transport ([`crate::forward::headers`]).
    pub headers: HeaderMap,
    /// The body.
    pub body: Vec<u8>,
    /// The browser's connection address, which an in-process call hands the API.
    pub peer: Option<SocketAddr>,
}

/// The API's answer.
#[derive(Debug, Clone)]
pub struct ApiResponse {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body.
    pub body: Vec<u8>,
}

/// The API's answer with its body still to come: what a caller that passes a large body
/// on, an export, takes in place of [`ApiResponse`], so that the body is never held whole.
#[derive(Debug)]
pub struct StreamedResponse {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body, as it arrives. A transfer that fails part-way fails this body, and so
    /// the response it is passed on in.
    pub body: Body,
}

/// Why a call failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// The API could not be reached, or did not answer in time.
    #[error("the API is unreachable: {0}")]
    Unreachable(String),
    /// The API answered with something the client cannot read.
    #[error("the API answered unexpectedly: {0}")]
    Unexpected(String),
    /// The configuration is refused: plain HTTP to an address that is not internal.
    #[error("{0}")]
    Config(String),
    /// The API refused the request with a MediaWiki error code (`invalid-entity-id`,
    /// `permissiondenied`, …), which the page shows as the API meant it.
    #[error("the API refused the request: {code}: {info}")]
    Api {
        /// The error code.
        code: String,
        /// The message.
        info: String,
    },
    /// The API refused the request because its caller is over the `read` rate limit
    /// (07 §6.3): not a failure of the API, and the page says how long to wait
    /// (0057 §4, A23).
    #[error("the API refused the request: over the rate limit, wait {wait} s")]
    Limited {
        /// The seconds to wait, from the API's `Retry-After`.
        wait: u64,
    },
}

/// The wait a rate refusal that names none is given (0057 A23): the wait of the page for
/// an API that is away.
pub const LIMITED_WAIT: u64 = 30;

/// The API's answer, or [`ClientError::Limited`] when it is the rate layer's refusal
/// (07 §6.3): a `429` that is the Action API's `ratelimited` error or the plain text
/// every other path gets. A route's own `429` (sending codes, exports) is a JSON answer
/// with its own code and wait, which its caller reads, and passes.
pub(crate) fn admitted(r: ApiResponse) -> Result<ApiResponse, ClientError> {
    if r.status != StatusCode::TOO_MANY_REQUESTS {
        return Ok(r);
    }
    let header = |name: &str| r.headers.get(name).and_then(|v| v.to_str().ok());
    let layer = header("mediawiki-api-error") == Some("ratelimited")
        || header("content-type").is_some_and(|t| t.starts_with("text/plain"));
    if !layer {
        return Ok(r);
    }
    let wait = header("retry-after")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(LIMITED_WAIT);
    Err(ClientError::Limited { wait })
}

/// A boxed future, as the transport trait returns it.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A way to send requests to the API.
pub trait Transport: Send + Sync {
    /// Sends one request.
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>>;

    /// Sends one request and answers once the headers are in, the body following as a
    /// stream. Never retried: the caller passes the body on as it comes. A transport that
    /// cannot stream answers with the whole body in one piece, which is the default.
    fn send_streamed(
        &self,
        request: ApiRequest,
    ) -> BoxFuture<'_, Result<StreamedResponse, ClientError>> {
        Box::pin(async move {
            let r = self.send(request).await?;
            Ok(StreamedResponse {
                status: r.status,
                headers: r.headers,
                body: Body::from(r.body),
            })
        })
    }

    /// Whether this transport calls the API in process, so the browser's request is
    /// passed as it arrived rather than forwarded by a proxy hop.
    fn embedded(&self) -> bool;

    /// The forwarder key this hop appends, if it has one (0057 §10).
    fn forwarder_key(&self) -> Option<&str> {
        None
    }

    /// Whether the API is sent its own host in place of the browser's
    /// (`web.upstream_host = fixed`, 0057 §4): an API that is not this instance's, such
    /// as www.wikidata.org, which is sent nothing that says who the reader is.
    fn fixed_host(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------
// In process
// ---------------------------------------------------------------------------------------

/// The API's own router, called in process: no network hop, the same middleware.
#[derive(Clone)]
pub struct ServiceTransport<S> {
    service: S,
}

impl<S> ServiceTransport<S> {
    /// Wraps a service, typically the API's `axum::Router`.
    pub fn new(service: S) -> Self {
        Self { service }
    }
}

impl<S> Transport for ServiceTransport<S>
where
    S: tower::Service<Request<Body>, Response = Response, Error = Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send,
{
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        let service = self.service.clone();
        Box::pin(async move {
            let mut req = Request::builder()
                .method(request.method)
                .uri(&request.path_and_query)
                .body(Body::from(request.body))
                .map_err(|e| ClientError::Unexpected(e.to_string()))?;
            *req.headers_mut() = request.headers;
            if let Some(peer) = request.peer {
                req.extensions_mut().insert(ConnectInfo(peer));
            }
            let Ok(response) = service.oneshot(req).await;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response
                .into_body()
                .collect()
                .await
                .map_err(|e| ClientError::Unexpected(e.to_string()))?
                .to_bytes()
                .to_vec();
            Ok(ApiResponse {
                status,
                headers,
                body,
            })
        })
    }

    fn send_streamed(
        &self,
        request: ApiRequest,
    ) -> BoxFuture<'_, Result<StreamedResponse, ClientError>> {
        let service = self.service.clone();
        Box::pin(async move {
            let mut req = Request::builder()
                .method(request.method)
                .uri(&request.path_and_query)
                .body(Body::from(request.body))
                .map_err(|e| ClientError::Unexpected(e.to_string()))?;
            *req.headers_mut() = request.headers;
            if let Some(peer) = request.peer {
                req.extensions_mut().insert(ConnectInfo(peer));
            }
            let Ok(response) = service.oneshot(req).await;
            let (parts, body) = response.into_parts();
            Ok(StreamedResponse {
                status: parts.status,
                headers: parts.headers,
                body,
            })
        })
    }

    fn embedded(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------
// Over HTTP
// ---------------------------------------------------------------------------------------

/// Whether an address is internal: loopback, link-local, private (RFC 1918, RFC 4193) or
/// shared (RFC 6598, which clusters and overlay networks use). Plain HTTP to the API is
/// allowed only to these (0057 §4).
#[must_use]
pub fn is_internal(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Resolves names for plain-HTTP calls, refusing a name any of whose addresses is not
/// internal, at every resolution, so a name that starts resolving publicly is refused
/// from then on (0057 §4).
#[derive(Debug, Default)]
struct InternalOnly;

impl reqwest::dns::Resolve for InternalOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let addrs = all_internal(&host, addrs)?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// What a name resolved to, if every address is internal: the check made each time the
/// name is resolved, at startup and for every later connection (0057 §4).
fn all_internal(host: &str, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, String> {
    if addrs.is_empty() {
        return Err(format!("`{host}` resolved to nothing"));
    }
    if let Some(a) = addrs.iter().find(|a| !is_internal(a.ip())) {
        return Err(format!(
            "`{host}` resolves to {}, which is not internal; plain HTTP to the API is allowed only to internal addresses (0057 §4)",
            a.ip()
        ));
    }
    Ok(addrs)
}

/// Runs `attempt`, and once more where the request is a `GET` and the first failure is
/// one `again` admits (the connection could not be made, or timed out): an idempotent
/// read may be retried once, a write never (0057 §4).
async fn retried<T, E, Fut>(
    method: &Method,
    mut attempt: impl FnMut() -> Fut,
    again: impl Fn(&E) -> bool,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
{
    match attempt().await {
        Err(e) if *method == Method::GET && again(&e) => attempt().await,
        r => r,
    }
}

/// The API over the network.
#[derive(Clone)]
pub struct HttpTransport {
    client: reqwest::Client,
    base: url::Url,
    forwarder_key: Option<Arc<str>>,
    fixed_host: bool,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport")
            .field("base", &self.base.as_str())
            .field("forwarder_key", &self.forwarder_key.is_some())
            .finish_non_exhaustive()
    }
}

impl HttpTransport {
    /// A transport to the API at `base` (`https://api.internal:8080`, `http://api.svc`).
    /// Plain `http` is refused unless the host is an internal address or resolves only to
    /// internal addresses, now and at every later resolution (0057 §4).
    pub async fn new(base: &str, forwarder_key: Option<String>) -> Result<Self, ClientError> {
        let base = url::Url::parse(base)
            .map_err(|e| ClientError::Config(format!("the API's URL `{base}`: {e}")))?;
        let host = base
            .host()
            .ok_or_else(|| ClientError::Config(format!("the API's URL `{base}` names no host")))?;
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        match base.scheme() {
            "https" => {}
            "http" => {
                match host {
                    url::Host::Ipv4(ip) if !is_internal(IpAddr::V4(ip)) => {
                        return Err(ClientError::Config(format!(
                            "plain HTTP to {ip}, which is not internal; use https (0057 §4)"
                        )));
                    }
                    url::Host::Ipv6(ip) if !is_internal(IpAddr::V6(ip)) => {
                        return Err(ClientError::Config(format!(
                            "plain HTTP to {ip}, which is not internal; use https (0057 §4)"
                        )));
                    }
                    url::Host::Domain(name) => {
                        // Checked now, so a misconfiguration fails at start, and again at
                        // every resolution.
                        let port = base.port_or_known_default().unwrap_or(80);
                        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name, port))
                            .await
                            .map_err(|e| ClientError::Config(format!("resolving `{name}`: {e}")))?
                            .collect();
                        if addrs.is_empty() || addrs.iter().any(|a| !is_internal(a.ip())) {
                            return Err(ClientError::Config(format!(
                                "plain HTTP to `{name}`, which does not resolve only to internal addresses; use https (0057 §4)"
                            )));
                        }
                    }
                    _ => {}
                }
                builder = builder.dns_resolver(Arc::new(InternalOnly));
            }
            other => {
                return Err(ClientError::Config(format!(
                    "the API's URL has scheme `{other}`; http or https"
                )));
            }
        }
        let client = builder
            .build()
            .map_err(|e| ClientError::Config(format!("the HTTP client: {e}")))?;
        Ok(Self {
            client,
            base,
            forwarder_key: forwarder_key.map(Into::into),
            fixed_host: false,
        })
    }

    /// The transport sending the API its own host in place of the browser's
    /// (`web.upstream_host = fixed`, 0057 §4), for development against an API that is
    /// not this instance's. Such an API is sent no forwarder key.
    #[must_use]
    pub fn with_fixed_host(mut self) -> Self {
        self.fixed_host = true;
        self.forwarder_key = None;
        self
    }

    /// The API's base URL.
    #[must_use]
    pub fn base(&self) -> &url::Url {
        &self.base
    }
}

/// What an error from the HTTP client says, without the URL it was for: a query can carry
/// a token, and none is ever logged (0057 §4).
fn unreachable(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

impl Transport for HttpTransport {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        Box::pin(async move {
            let url = self
                .base
                .join(request.path_and_query.trim_start_matches('/'))
                .map_err(|e| ClientError::Unexpected(e.to_string()))?;
            let resp = retried(
                &request.method,
                || {
                    self.client
                        .request(request.method.clone(), url.clone())
                        .headers(request.headers.clone())
                        .body(request.body.clone())
                        .send()
                },
                |e: &reqwest::Error| e.is_connect() || e.is_timeout(),
            )
            .await
            .map_err(|e| ClientError::Unreachable(unreachable(e)))?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = resp
                .bytes()
                .await
                .map_err(|e| ClientError::Unreachable(unreachable(e)))?
                .to_vec();
            Ok(ApiResponse {
                status,
                headers,
                body,
            })
        })
    }

    fn send_streamed(
        &self,
        request: ApiRequest,
    ) -> BoxFuture<'_, Result<StreamedResponse, ClientError>> {
        Box::pin(async move {
            let url = self
                .base
                .join(request.path_and_query.trim_start_matches('/'))
                .map_err(|e| ClientError::Unexpected(e.to_string()))?;
            let resp = self
                .client
                .request(request.method, url)
                .headers(request.headers)
                .body(request.body)
                .send()
                .await
                .map_err(|e| ClientError::Unreachable(unreachable(e)))?;
            Ok(StreamedResponse {
                status: resp.status(),
                headers: resp.headers().clone(),
                body: Body::from_stream(resp.bytes_stream()),
            })
        })
    }

    fn embedded(&self) -> bool {
        false
    }

    fn forwarder_key(&self) -> Option<&str> {
        self.forwarder_key.as_deref()
    }

    fn fixed_host(&self) -> bool {
        self.fixed_host
    }
}

#[cfg(test)]
mod tests {
    // 0057 §4 (A23): the rate layer's refusal is told from a route's own 429.
    #[test]
    fn the_rate_layers_refusal_is_limited_and_a_routes_own_429_passes() {
        let answer = |headers: &[(&'static str, &'static str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in headers {
                h.insert(*k, v.parse().unwrap());
            }
            ApiResponse {
                status: StatusCode::TOO_MANY_REQUESTS,
                headers: h,
                body: Vec::new(),
            }
        };
        let action = answer(&[
            ("mediawiki-api-error", "ratelimited"),
            ("retry-after", "41"),
        ]);
        assert!(matches!(
            admitted(action),
            Err(ClientError::Limited { wait: 41 })
        ));
        let rest = answer(&[("content-type", "text/plain; charset=utf-8")]);
        assert!(matches!(
            admitted(rest),
            Err(ClientError::Limited { wait: LIMITED_WAIT })
        ));
        let own = answer(&[("content-type", "application/json"), ("retry-after", "60")]);
        assert_eq!(admitted(own).unwrap().status, StatusCode::TOO_MANY_REQUESTS);
    }

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn internal_addresses() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_internal(ip(a)), "{a}");
        }
        for a in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2001:db8::1",
            "198.51.100.7",
        ] {
            assert!(!is_internal(ip(a)), "{a}");
        }
    }

    #[tokio::test]
    async fn a_get_is_retried_once_and_a_write_never() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // What each attempt answers, in order; `true` is a failure to connect.
        async fn run(method: Method, answers: &[Result<u8, bool>]) -> (Result<u8, bool>, usize) {
            let n = AtomicUsize::new(0);
            let r = retried(
                &method,
                || {
                    let i = n.fetch_add(1, Ordering::SeqCst);
                    let a = answers[i];
                    async move { a }
                },
                |connect: &bool| *connect,
            )
            .await;
            (r, n.load(Ordering::SeqCst))
        }
        // 0057 §4: a `GET` whose connection failed is sent once more.
        assert_eq!(run(Method::GET, &[Err(true), Ok(7)]).await, (Ok(7), 2));
        // Once, not until it works.
        assert_eq!(
            run(Method::GET, &[Err(true), Err(true), Ok(7)]).await,
            (Err(true), 2)
        );
        // A failure that is not the connection's is the answer.
        assert_eq!(
            run(Method::GET, &[Err(false), Ok(7)]).await,
            (Err(false), 1)
        );
        // A write is never sent twice.
        for method in [Method::POST, Method::PUT, Method::DELETE] {
            assert_eq!(run(method, &[Err(true), Ok(7)]).await, (Err(true), 1));
        }
    }

    // 0057 §4: a name passes only while every address it resolves to is internal, at each
    // resolution, so one that later resolves to a public address is refused then.
    #[test]
    fn a_name_is_judged_each_time_it_resolves() {
        let at = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 0);
        assert!(all_internal("api.internal", vec![at("10.0.0.5"), at("fd00::5")]).is_ok());
        let e = all_internal("api.internal", vec![at("10.0.0.5"), at("203.0.113.9")]).unwrap_err();
        assert!(
            e.contains("203.0.113.9") && e.contains("not internal"),
            "{e}"
        );
        assert!(all_internal("api.internal", vec![]).is_err());
    }

    // 0057 §4: an error from the HTTP client names no URL, whose query can carry a token.
    #[tokio::test]
    async fn an_unreachable_api_is_reported_without_the_url() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let t = HttpTransport::new(&format!("http://127.0.0.1:{port}"), None)
            .await
            .unwrap();
        let e = t
            .send(ApiRequest {
                method: Method::GET,
                path_and_query: "/w/api.php?action=query&token=s3cret".to_string(),
                headers: HeaderMap::new(),
                body: Vec::new(),
                peer: None,
            })
            .await
            .unwrap_err();
        let said = e.to_string();
        assert!(
            !said.contains("s3cret") && !said.contains("api.php"),
            "{said}"
        );
    }

    #[tokio::test]
    async fn plain_http_only_to_internal_addresses() {
        assert!(
            HttpTransport::new("http://127.0.0.1:8080", None)
                .await
                .is_ok()
        );
        assert!(
            HttpTransport::new("http://localhost:8080", None)
                .await
                .is_ok()
        );
        assert!(
            HttpTransport::new("https://203.0.113.5", None)
                .await
                .is_ok()
        );
        assert!(matches!(
            HttpTransport::new("http://203.0.113.5", None).await,
            Err(ClientError::Config(_))
        ));
        assert!(matches!(
            HttpTransport::new("ftp://api.internal", None).await,
            Err(ClientError::Config(_))
        ));
    }
}
