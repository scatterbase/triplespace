//! What the site forwards to the API for a browser's request (0057 §4).
//!
//! Over HTTP the web tier is a proxy hop: it forwards the viewer's credentials and
//! language, sends the host the browser asked for as `X-Forwarded-Host`, appends the
//! address that connected to it to `X-Forwarded-For` and its forwarder key, if it has one,
//! to `Triplespace-Forwarder`. It judges none of these; only the API decides what to
//! believe (0057 §10). In process the browser's request is passed as it arrived: every
//! header it carried but those that describe the page request's own body, conditions and
//! connection ([`passed_in_process`]), with its `Host` and whatever forwarded headers it
//! had, and the connection address travels beside it ([`crate::ApiRequest::peer`]).
//!
//! In `development` mode the web tier may be pointed at an API that is not its own
//! (`web.upstream_host = fixed`, 0057 §4): that API is sent its own host and the
//! reader's language and user agent, and nothing that says who the reader is.

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};

use crate::transport::Transport;

/// The parts of the browser's request the site forwards.
#[derive(Debug, Clone, Default)]
pub struct Incoming {
    /// The browser's request headers.
    pub headers: HeaderMap,
    /// The address of the connection the request came on.
    pub peer: Option<SocketAddr>,
}

impl Incoming {
    /// From a request's headers and connection address.
    #[must_use]
    pub fn new(headers: &HeaderMap, peer: Option<SocketAddr>) -> Self {
        Self {
            headers: headers.clone(),
            peer,
        }
    }

    /// The host the browser asked for.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        self.headers.get(header::HOST).and_then(|v| v.to_str().ok())
    }

    /// Whether the browser sent credentials (a cookie or a bearer header).
    #[must_use]
    pub fn credentialed(&self) -> bool {
        self.headers.contains_key(header::COOKIE)
            || self.headers.contains_key(header::AUTHORIZATION)
    }
}

/// The headers passed on in every case.
const PASSED: [HeaderName; 5] = [
    header::COOKIE,
    header::AUTHORIZATION,
    header::ACCEPT_LANGUAGE,
    header::USER_AGENT,
    HeaderName::from_static("x-request-id"),
];

/// The forwarded headers a request may already carry.
const XFF: HeaderName = HeaderName::from_static("x-forwarded-for");
const XFH: HeaderName = HeaderName::from_static("x-forwarded-host");
const XFP: HeaderName = HeaderName::from_static("x-forwarded-proto");
const FORWARDER: HeaderName = HeaderName::from_static("triplespace-forwarder");

fn joined(headers: &HeaderMap, name: &HeaderName) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether the in-process call passes a header of the browser's request on (0057 §2):
/// every header but those that describe the page request itself and would be untrue of
/// the API call made for it. Those are the hop-by-hop headers; what describes its body
/// (`Content-*`, `Expect`); its conditions and range (`If-*`, `Range`), which would have
/// the API answer `304` for the page's `ETag`; and the representation it asked for
/// (`Accept`, `Accept-Encoding`), which is the page's, not the API response's.
#[must_use]
pub fn passed_in_process(name: &HeaderName) -> bool {
    let n = name.as_str();
    !(n.starts_with("content-")
        || n.starts_with("if-")
        || matches!(
            n,
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "expect"
                | "range"
                | "accept"
                | "accept-encoding"
        ))
}

/// The headers for a call to the API on behalf of `incoming`, as `transport` sends them.
/// With the transports of [`crate::transport`] and the page scope of the API's `rate`
/// module, this implements 0057 §4 (A21).
#[must_use]
pub fn headers(incoming: &Incoming, transport: &dyn Transport) -> HeaderMap {
    let mut out = HeaderMap::new();
    if transport.embedded() {
        // As it arrived (0057 §2): the API judges the
        // request, and its forwarded headers, as if the browser had called it.
        for (name, v) in &incoming.headers {
            if passed_in_process(name) {
                out.append(name.clone(), v.clone());
            }
        }
        return out;
    }
    if transport.fixed_host() {
        // An API that is not this instance's: no credential, no forwarded header and no
        // forwarder key leaves for it.
        for name in [&header::ACCEPT_LANGUAGE, &header::USER_AGENT] {
            for v in incoming.headers.get_all(name) {
                out.append(name.clone(), v.clone());
            }
        }
        return out;
    }
    for name in &PASSED {
        for v in incoming.headers.get_all(name) {
            out.append(name.clone(), v.clone());
        }
    }
    // A proxy hop.
    if let Some(h) = incoming.headers.get(header::HOST) {
        out.insert(XFH, h.clone());
    }
    // The scheme as the hop before said it; where none did, the browser reached this
    // listener itself, which is plain HTTP (TLS ends at the edge; 0057 §4).
    out.insert(
        XFP,
        incoming
            .headers
            .get(&XFP)
            .cloned()
            .unwrap_or(HeaderValue::from_static("http")),
    );
    let mut xff = joined(&incoming.headers, &XFF);
    if let Some(peer) = incoming.peer {
        xff.push(peer.ip().to_canonical().to_string());
    }
    if !xff.is_empty()
        && let Ok(v) = HeaderValue::from_str(&xff.join(", "))
    {
        out.insert(XFF, v);
    }
    let mut keys = joined(&incoming.headers, &FORWARDER);
    if let Some(k) = transport.forwarder_key() {
        keys.push(k.to_string());
    }
    if !keys.is_empty()
        && let Ok(v) = HeaderValue::from_str(&keys.join(", "))
    {
        out.insert(FORWARDER, v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ApiRequest, ApiResponse, BoxFuture, ClientError};

    #[derive(Default)]
    struct Fake {
        embedded: bool,
        key: Option<&'static str>,
        fixed: bool,
    }

    impl Transport for Fake {
        fn send(&self, _: ApiRequest) -> BoxFuture<'_, Result<ApiResponse, ClientError>> {
            unreachable!()
        }
        fn embedded(&self) -> bool {
            self.embedded
        }
        fn forwarder_key(&self) -> Option<&str> {
            self.key
        }
        fn fixed_host(&self) -> bool {
            self.fixed
        }
    }

    fn incoming() -> Incoming {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "librarybase.org".parse().unwrap());
        h.insert(header::COOKIE, "triplespace_session=abc".parse().unwrap());
        h.insert(header::ACCEPT_LANGUAGE, "de".parse().unwrap());
        h.insert("x-forwarded-for", "198.51.100.7".parse().unwrap());
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        h.insert("triplespace-forwarder", "kE".parse().unwrap());
        h.insert("x-unrelated", "dropped".parse().unwrap());
        Incoming::new(&h, Some("10.0.0.2:41000".parse().unwrap()))
    }

    #[test]
    fn a_proxy_hop_appends_and_judges_nothing() {
        let h = headers(
            &incoming(),
            &Fake {
                key: Some("kW"),
                ..Fake::default()
            },
        );
        assert_eq!(h["x-forwarded-host"], "librarybase.org");
        assert!(
            h.get(header::HOST).is_none(),
            "the transport sets the API's own host"
        );
        assert_eq!(h["x-forwarded-for"], "198.51.100.7, 10.0.0.2");
        assert_eq!(h["x-forwarded-proto"], "https");
        assert_eq!(h["triplespace-forwarder"], "kE, kW");
        assert_eq!(h[header::COOKIE], "triplespace_session=abc");
        assert_eq!(h[header::ACCEPT_LANGUAGE], "de");
        assert!(h.get("x-unrelated").is_none());
        // A browser that reached the tier itself, with no hop before it to say the
        // scheme, came over plain HTTP, and the tier says so; hop-by-hop headers stay.
        let mut direct = incoming();
        direct.headers.remove("x-forwarded-proto");
        direct
            .headers
            .insert(header::CONNECTION, "keep-alive".parse().unwrap());
        direct
            .headers
            .insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
        let h = headers(
            &direct,
            &Fake {
                key: Some("kW"),
                ..Fake::default()
            },
        );
        assert_eq!(h["x-forwarded-proto"], "http");
        assert!(h.get(header::CONNECTION).is_none());
        assert!(h.get(header::TRANSFER_ENCODING).is_none());
    }

    #[test]
    fn in_process_the_request_is_passed_as_it_arrived() {
        // 0057 §2: the embedded call carries the original request's headers unchanged.
        let mut incoming = incoming();
        for (name, value) in [
            ("origin", "https://librarybase.org"),
            ("referer", "https://librarybase.org/wiki/Item:Q6"),
            ("sec-fetch-site", "same-origin"),
            ("x-triplespace-ui-build", "0.1.0-abc"),
            // What describes the page request itself stays behind.
            ("if-none-match", "\"page\""),
            ("content-type", "application/x-www-form-urlencoded"),
            ("content-length", "12"),
            ("accept", "text/html"),
            ("accept-encoding", "gzip"),
            ("connection", "keep-alive"),
            ("range", "bytes=0-1"),
        ] {
            incoming.headers.insert(name, value.parse().unwrap());
        }
        let h = headers(
            &incoming,
            &Fake {
                embedded: true,
                ..Fake::default()
            },
        );
        assert_eq!(h[header::HOST], "librarybase.org");
        assert_eq!(h["x-forwarded-for"], "198.51.100.7");
        assert_eq!(h["triplespace-forwarder"], "kE");
        assert!(h.get("x-forwarded-host").is_none());
        let kept = [
            "host",
            "cookie",
            "accept-language",
            "x-forwarded-for",
            "x-forwarded-proto",
            "triplespace-forwarder",
            "x-unrelated",
            "origin",
            "referer",
            "sec-fetch-site",
            "x-triplespace-ui-build",
        ];
        for name in kept {
            assert_eq!(h.get(name), incoming.headers.get(name), "{name}");
        }
        assert_eq!(h.len(), kept.len(), "{h:?}");
    }

    #[test]
    fn a_fixed_upstream_host_is_sent_nothing_of_the_reader_but_language_and_agent() {
        // 0057 §4: `web.upstream_host = fixed`, for an API that is not the instance's.
        let mut incoming = incoming();
        incoming
            .headers
            .insert(header::USER_AGENT, "Browser/1".parse().unwrap());
        incoming
            .headers
            .insert(header::AUTHORIZATION, "Bearer k".parse().unwrap());
        let h = headers(
            &incoming,
            &Fake {
                key: Some("kW"),
                fixed: true,
                ..Fake::default()
            },
        );
        assert_eq!(h[header::ACCEPT_LANGUAGE], "de");
        assert_eq!(h[header::USER_AGENT], "Browser/1");
        assert_eq!(h.len(), 2, "{h:?}");
    }
}
