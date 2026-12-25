//! The web tier's response cache (0057 §5; 03 §10.2): API responses that are the same for
//! everyone, kept in the process ([`ResponseCache::memory`]) or in a named Valkey
//! ([`ResponseCache::valkey`]), behind any [`Transport`] ([`Cached`]).
//!
//! The CDN in front of the web tier is purged by tag and this cache is not, so it never
//! serves a response the API has since changed:
//!
//! - **Only credential-free requests consult it:** a `GET` sent without `Cookie` or
//!   `Authorization`. Every other request goes to the API untouched.
//! - **Only public responses enter it:** `200`, `Cache-Control: public`, an `ETag`, no
//!   `Set-Cookie`, keyed `web:{host}:{hash of method, path, query and Accept-Language}`.
//! - **Every use revalidates:** the cached `ETag` goes in `If-None-Match`, and a `304`
//!   serves the kept body. The cache saves building, sending and parsing the body, not
//!   the round trip.
//! - **Except what no purge can change:** a response whose `max-age` is above zero is
//!   used without revalidation for that long, never longer than `web.cache.max_ttl`.
//!   `s-maxage` is never honoured: it is set for proxies that can be purged.
//!
//! Losing the cache costs only latency: a store that fails is a miss, never an error.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use sha2::{Digest as _, Sha256};
use triplespace_cache_control::directive;

use crate::ClientError;
use crate::transport::{ApiRequest, ApiResponse, BoxFuture, StreamedResponse, Transport};

/// The default of `web.cache.max_ttl`, and its ceiling: the default `s-maxage` of
/// 03 §10.1, whatever `s-maxage` a deployment configures.
pub const MAX_TTL: Duration = Duration::from_mins(1);

/// The largest body kept. A response above it is passed on and not stored: the cache is
/// for the small responses every page asks for, and one export must not evict them.
pub const MAX_BODY: usize = 1024 * 1024;

/// What the in-process cache holds at most, by the bodies' size.
pub const MEMORY_BYTES: u64 = 64 * 1024 * 1024;

/// How long an entry nobody asks for is kept, in either backend. An entry is never
/// served past its validator, so this bounds space, not staleness.
pub const IDLE: Duration = Duration::from_hours(1);

/// What the cache did, counted since the process started (0057 §11).
#[derive(Debug, Default)]
pub struct Stats {
    hits: AtomicU64,
    revalidated: AtomicU64,
    misses: AtomicU64,
    bypassed: AtomicU64,
}

/// A reading of [`Stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Requests answered from the cache without asking the API (`max-age`).
    pub hits: u64,
    /// Requests the API answered `304`, served with the kept body.
    pub revalidated: u64,
    /// Requests that could use the cache and found nothing current.
    pub misses: u64,
    /// Requests that never consult it: credentialed, or not a `GET`.
    pub bypassed: u64,
}

impl Counts {
    /// The requests that could use the cache.
    #[must_use]
    pub fn eligible(&self) -> u64 {
        self.hits + self.revalidated + self.misses
    }
}

impl Stats {
    /// The counts now.
    #[must_use]
    pub fn read(&self) -> Counts {
        Counts {
            hits: self.hits.load(Ordering::Relaxed),
            revalidated: self.revalidated.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            bypassed: self.bypassed.load(Ordering::Relaxed),
        }
    }
}

/// A kept response.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// Seconds since the epoch when the API last sent or confirmed it.
    confirmed: u64,
    /// Its `max-age`, in seconds.
    max_age: u64,
    etag: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl Entry {
    fn of(response: &ApiResponse, now: u64) -> Option<Self> {
        if response.status != StatusCode::OK
            || response.headers.contains_key(header::SET_COOKIE)
            || response.body.len() > MAX_BODY
        {
            return None;
        }
        let cc = cache_control(&response.headers);
        if !cc.iter().any(|d| d == "public") || cc.iter().any(|d| d == directive::NO_STORE) {
            return None;
        }
        let etag = response.headers.get(header::ETAG)?.to_str().ok()?;
        Some(Self {
            confirmed: now,
            max_age: max_age(&cc),
            etag: etag.to_string(),
            headers: response
                .headers
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.as_bytes().to_vec()))
                .collect(),
            body: response.body.clone(),
        })
    }

    fn response(&self) -> ApiResponse {
        let mut headers = HeaderMap::new();
        for (k, v) in &self.headers {
            if let (Ok(k), Ok(v)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_bytes(v),
            ) {
                headers.append(k, v);
            }
        }
        ApiResponse {
            status: StatusCode::OK,
            headers,
            body: self.body.clone(),
        }
    }

    /// Whether it may be used without asking the API: within its `max-age`, and never
    /// longer than `max_ttl`.
    fn fresh(&self, now: u64, max_ttl: Duration) -> bool {
        let limit = self.max_age.min(max_ttl.as_secs());
        limit > 0 && now.saturating_sub(self.confirmed) < limit
    }

    /// One line of JSON for the headers, then the body as it is.
    fn encode(&self) -> Vec<u8> {
        let head = serde_json::json!({
            "confirmed": self.confirmed,
            "max_age": self.max_age,
            "etag": self.etag,
            "headers": self.headers.iter().map(|(k, v)| (k.clone(), String::from_utf8_lossy(v).into_owned())).collect::<Vec<_>>(),
        });
        let mut out = head.to_string().into_bytes();
        out.push(b'\n');
        out.extend_from_slice(&self.body);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let at = bytes.iter().position(|b| *b == b'\n')?;
        let head: serde_json::Value = serde_json::from_slice(&bytes[..at]).ok()?;
        Some(Self {
            confirmed: head["confirmed"].as_u64()?,
            max_age: head["max_age"].as_u64()?,
            etag: head["etag"].as_str()?.to_string(),
            headers: head["headers"]
                .as_array()?
                .iter()
                .filter_map(|p| {
                    Some((
                        p[0].as_str()?.to_string(),
                        p[1].as_str()?.as_bytes().to_vec(),
                    ))
                })
                .collect(),
            body: bytes[at + 1..].to_vec(),
        })
    }
}

/// The directives of `Cache-Control`, lower-cased.
fn cache_control(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|d| d.trim().to_ascii_lowercase())
        .collect()
}

/// `max-age`, and never `s-maxage`.
fn max_age(directives: &[String]) -> u64 {
    directives
        .iter()
        .find_map(|d| d.strip_prefix(directive::MAX_AGE)?.parse().ok())
        .unwrap_or(0)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where the entries are kept.
#[derive(Clone)]
enum Backend {
    Memory(moka::future::Cache<String, Arc<Entry>>),
    Valkey(redis::aio::ConnectionManager),
}

/// The response cache: a backend, `web.cache.max_ttl`, and its counters.
#[derive(Clone)]
pub struct ResponseCache {
    backend: Backend,
    max_ttl: Duration,
    stats: Arc<Stats>,
}

impl std::fmt::Debug for ResponseCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseCache")
            .field("backend", &self.backend_name())
            .field("max_ttl", &self.max_ttl)
            .finish_non_exhaustive()
    }
}

impl ResponseCache {
    /// `web.cache = memory`: in the process, at most [`MEMORY_BYTES`] of bodies.
    /// `max_ttl` above [`MAX_TTL`] is [`MAX_TTL`].
    #[must_use]
    pub fn memory(max_ttl: Duration) -> Self {
        let cache = moka::future::Cache::builder()
            .max_capacity(MEMORY_BYTES)
            .weigher(|k: &String, e: &Arc<Entry>| {
                u32::try_from(k.len() + e.body.len() + 512).unwrap_or(u32::MAX)
            })
            .time_to_idle(IDLE)
            .build();
        Self {
            backend: Backend::Memory(cache),
            max_ttl: max_ttl.min(MAX_TTL),
            stats: Arc::default(),
        }
    }

    /// `web.cache = valkey`: in the Valkey at `url` (`redis://host:port/db`, or `rediss://`
    /// for TLS), with `password` (`web.cache.valkey_password_file`) for `AUTH` where it has
    /// one. Over TLS the server's certificate is verified against the system's roots, or
    /// against `ca` alone (`web.cache.valkey_ca_file`, PEM) where the Valkey's authority is
    /// a private one.
    ///
    /// # Errors
    /// A URL that is not one, a `ca` without a `rediss://` URL, or a server that cannot be
    /// reached, whose certificate does not verify, or that refuses the password.
    pub async fn valkey(
        url: &str,
        password: Option<&str>,
        ca: Option<&[u8]>,
        max_ttl: Duration,
    ) -> Result<Self, ClientError> {
        let bad = |e: redis::RedisError| {
            ClientError::Unreachable(format!("the response cache's Valkey: {e}"))
        };
        let mut info: redis::ConnectionInfo =
            redis::IntoConnectionInfo::into_connection_info(url).map_err(bad)?;
        if let Some(p) = password {
            let settings = info.redis_settings().clone().set_password(p);
            info = info.set_redis_settings(settings);
        }
        let tls = matches!(info.addr(), redis::ConnectionAddr::TcpTls { .. });
        let client = match ca {
            Some(_) if !tls => {
                return Err(ClientError::Unreachable(
                    "the response cache's Valkey: a CA file is for a `rediss://` URL".to_string(),
                ));
            }
            Some(pem) => redis::Client::build_with_tls(
                info,
                redis::TlsCertificates {
                    client_tls: None,
                    root_cert: Some(pem.to_vec()),
                },
            ),
            None => redis::Client::open(info),
        }
        .map_err(bad)?;
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(2)))
            .set_response_timeout(Some(Duration::from_secs(1)))
            .set_number_of_retries(1);
        let mut manager = redis::aio::ConnectionManager::new_with_config(client, config)
            .await
            .map_err(bad)?;
        redis::cmd("PING")
            .query_async::<String>(&mut manager)
            .await
            .map_err(bad)?;
        Ok(Self {
            backend: Backend::Valkey(manager),
            max_ttl: max_ttl.min(MAX_TTL),
            stats: Arc::default(),
        })
    }

    /// `memory` or `valkey`.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::Memory(_) => "memory",
            Backend::Valkey(_) => "valkey",
        }
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> Arc<Stats> {
        self.stats.clone()
    }

    async fn get(&self, key: &str) -> Option<Arc<Entry>> {
        match &self.backend {
            Backend::Memory(c) => c.get(key).await,
            Backend::Valkey(m) => {
                let bytes: Option<Vec<u8>> = redis::cmd("GET")
                    .arg(key)
                    .query_async(&mut m.clone())
                    .await
                    .ok()?;
                Entry::decode(&bytes?).map(Arc::new)
            }
        }
    }

    async fn put(&self, key: &str, entry: Entry) {
        match &self.backend {
            Backend::Memory(c) => c.insert(key.to_string(), Arc::new(entry)).await,
            Backend::Valkey(m) => {
                // A store that fails is the next request's miss.
                let _: Result<(), _> = redis::cmd("SET")
                    .arg(key)
                    .arg(entry.encode())
                    .arg("EX")
                    .arg(IDLE.as_secs())
                    .query_async(&mut m.clone())
                    .await;
            }
        }
    }

    async fn drop_entry(&self, key: &str) {
        match &self.backend {
            Backend::Memory(c) => c.invalidate(key).await,
            Backend::Valkey(m) => {
                let _: Result<(), _> = redis::cmd("DEL").arg(key).query_async(&mut m.clone()).await;
            }
        }
    }
}

/// The key of a request: `web:{host}:{hash of method, path, query and Accept-Language}`.
/// The host is the one the browser named, which the web tier forwards.
#[must_use]
pub fn key(request: &ApiRequest) -> String {
    let text = |name: &HeaderName| {
        request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let host = text(&HeaderName::from_static("x-forwarded-host")).to_ascii_lowercase();
    let mut h = Sha256::new();
    h.update(request.method.as_str().as_bytes());
    h.update([0]);
    h.update(request.path_and_query.as_bytes());
    h.update([0]);
    h.update(text(&header::ACCEPT_LANGUAGE).as_bytes());
    let digest = h.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        let _ = write!(hex, "{b:02x}");
    }
    let host = if host.is_empty() { "-" } else { host.as_str() };
    format!("web:{host}:{hex}")
}

/// Whether a request may consult the cache: a `GET` with no credential, that is not
/// itself conditional.
fn eligible(request: &ApiRequest) -> bool {
    request.method == Method::GET
        && !request.headers.contains_key(header::COOKIE)
        && !request.headers.contains_key(header::AUTHORIZATION)
        && !request.headers.contains_key(header::IF_NONE_MATCH)
}

/// A transport with the response cache in front of it. With a cache chosen by
/// `web.cache`, this implements 0057 §5 (A20) for `triplespace-web`; the embedded site uses
/// none.
#[derive(Clone)]
pub struct Cached<T> {
    inner: T,
    cache: ResponseCache,
}

impl<T> Cached<T> {
    /// `inner` behind `cache`.
    pub fn new(inner: T, cache: ResponseCache) -> Self {
        Self { inner, cache }
    }
}

impl<T: Transport> Transport for Cached<T> {
    fn send(&self, mut request: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
        Box::pin(async move {
            let stats = &self.cache.stats;
            if !eligible(&request) {
                stats.bypassed.fetch_add(1, Ordering::Relaxed);
                return self.inner.send(request).await;
            }
            let key = key(&request);
            let kept = self.cache.get(&key).await;
            if let Some(e) = &kept {
                if e.fresh(now(), self.cache.max_ttl) {
                    stats.hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(e.response());
                }
                if let Ok(v) = HeaderValue::from_str(&e.etag) {
                    request.headers.insert(header::IF_NONE_MATCH, v);
                }
            }
            let response = self.inner.send(request).await?;
            if let Some(e) = &kept
                && response.status == StatusCode::NOT_MODIFIED
            {
                stats.revalidated.fetch_add(1, Ordering::Relaxed);
                let mut confirmed = (**e).clone();
                confirmed.confirmed = now();
                // The `304` may carry a new lifetime; what it says replaces what was kept.
                let cc = cache_control(&response.headers);
                if !cc.is_empty() {
                    confirmed.max_age = max_age(&cc);
                }
                let answer = confirmed.response();
                self.cache.put(&key, confirmed).await;
                return Ok(answer);
            }
            stats.misses.fetch_add(1, Ordering::Relaxed);
            match Entry::of(&response, now()) {
                Some(entry) => self.cache.put(&key, entry).await,
                // What was kept is no longer what the API answers: private now, gone, or
                // refused.
                None if kept.is_some() => self.cache.drop_entry(&key).await,
                None => {}
            }
            Ok(response)
        })
    }

    fn send_streamed(
        &self,
        request: ApiRequest,
    ) -> BoxFuture<'_, Result<StreamedResponse, ClientError>> {
        self.inner.send_streamed(request)
    }

    fn embedded(&self) -> bool {
        self.inner.embedded()
    }

    fn forwarder_key(&self) -> Option<&str> {
        self.inner.forwarder_key()
    }

    fn fixed_host(&self) -> bool {
        self.inner.fixed_host()
    }
}
