//! Requests to `api.php` from pages of other sites (CORS; 18 §1.7), as MediaWiki answers
//! them: a page names its site in `origin`, in the URL.
//!
//! - **`origin=*`** is any site, and the request is anonymous: its cookie and its
//!   `Authorization` are dropped before anything looks at them, so that not even its rate
//!   limit is an account's. No token is given and nobody is logged in ([`Params::from_anyone`]).
//! - **A site's own origin** must be the request's `Origin` header, or the request is refused
//!   with 403. One on the farm's list ([`SETTING`]) may read the answer with the caller's
//!   credentials. One that is not is answered without the headers that let a page read it,
//!   which is how a browser is told no.
//!
//! [`layer`] stands outside the layers that refuse a request before its handler (the rate
//! limits, a rebuild), since a page can only read a refusal that carries the headers too.

use axum::extract::{Request, State};
use axum::http::header::{self, HeaderName};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};

use crate::app::App;
use crate::params::Params;

/// The instance setting that lists the origins whose pages may send logged-in requests.
pub const SETTING: &str = "api.cors_origins";

const REJECTION: HeaderName = HeaderName::from_static("mediawiki-cors-rejection");
const SUPPRESSED: HeaderName = HeaderName::from_static("mediawiki-login-suppressed");
const TIMING: HeaderName = HeaderName::from_static("timing-allow-origin");

/// The headers of ours a page may read, beside those a browser always shows it.
const EXPOSED: &str = "MediaWiki-API-Error, Retry-After, MediaWiki-Login-Suppressed";

/// The request headers a page may send (MediaWiki's `$wgAllowedCorsHeaders`), in lower case.
const ACCEPTED: &[&str] = &[
    "accept",
    "accept-language",
    "content-language",
    "content-type",
    "accept-encoding",
    "dnt",
    "origin",
    "user-agent",
    "api-user-agent",
    "access-control-max-age",
    "authorization",
];

/// Drops what would say who the caller is.
pub fn drop_credentials(headers: &mut HeaderMap) {
    headers.remove(header::COOKIE);
    headers.remove(header::AUTHORIZATION);
}

/// The site a request says it is from.
enum From {
    Anyone,
    Site(HeaderValue),
}

/// Whether the farm's list has an origin. Where the list cannot be read, no.
async fn listed(app: &App, origin: &HeaderValue) -> bool {
    let Ok(client) = crate::lease::get(app.pool()).await else {
        return false;
    };
    match crate::version::instance_setting(&client, SETTING).await {
        Ok(Some(list)) => list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .any(|o| o.as_bytes() == origin.as_bytes()),
        Ok(None) | Err(_) => false,
    }
}

fn reject(headers: &mut HeaderMap, why: &'static str) {
    headers.insert(REJECTION, HeaderValue::from_static(why));
}

/// Lets a page of the site read the answer.
fn allow(from: &From, headers: &mut HeaderMap) {
    let (origin, credentials) = match from {
        From::Anyone => (HeaderValue::from_static("*"), "false"),
        From::Site(o) => {
            headers.insert(TIMING, o.clone());
            (o.clone(), "true")
        }
    };
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static(credentials),
    );
}

/// The answer to a preflight: which methods and headers the request it asks about may have.
fn preflight(from: &From, allowed: bool, asked: Option<&HeaderValue>) -> Response {
    let mut r = crate::http_cache::no_store(StatusCode::OK);
    let h = r.headers_mut();
    if !allowed {
        reject(h, "Origin mismatch");
        return r;
    }
    if let Some(asked) = asked {
        let known = asked.to_str().is_ok_and(|v| {
            v.split(',')
                .map(|n| n.trim().to_ascii_lowercase())
                .all(|n| n.is_empty() || ACCEPTED.contains(&n.as_str()))
        });
        if !known {
            reject(h, "Unsupported header requested in preflight");
            return r;
        }
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked.clone());
    }
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, GET, HEAD"),
    );
    allow(from, h);
    r
}

/// The layer over `api.php`, inside [`crate::lease::scoped`] and outside every other.
pub async fn layer(State(app): State<App>, mut req: Request, next: Next) -> Response {
    if !matches!(req.uri().path(), "/api.php" | "/w/api.php") {
        return next.run(req).await;
    }
    let params = Params::parse(req.uri().query(), None, false);
    let from = match params.get("origin") {
        None => return next.run(req).await,
        Some("*") => From::Anyone,
        Some(named) => match req.headers().get(header::ORIGIN) {
            Some(o) if o.as_bytes() == named.as_bytes() => From::Site(o.clone()),
            _ => {
                return crate::http_cache::no_store((
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "'origin' parameter does not match Origin header\n",
                ));
            }
        },
    };
    let h = req.headers();
    let asks =
        req.method() == Method::OPTIONS && h.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let wanted = h.get(header::ACCESS_CONTROL_REQUEST_HEADERS).cloned();
    let mut r = if asks {
        let allowed = match &from {
            From::Anyone => true,
            From::Site(o) => listed(&app, o).await,
        };
        preflight(&from, allowed, wanted.as_ref())
    } else {
        if matches!(from, From::Anyone) {
            drop_credentials(req.headers_mut());
        }
        let mut r = next.run(req).await;
        if matches!(from, From::Anyone) {
            r.headers_mut().remove(header::SET_COOKIE);
        }
        let allowed = match &from {
            From::Anyone => true,
            From::Site(o) => listed(&app, o).await,
        };
        let h = r.headers_mut();
        if allowed {
            allow(&from, h);
            h.insert(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static(EXPOSED),
            );
        } else {
            reject(h, "Origin mismatch");
        }
        r
    };
    match from {
        From::Anyone => {
            r.headers_mut()
                .insert(SUPPRESSED, HeaderValue::from_static("true"));
        }
        // What the answer says depends on the header, and for `origin=*` it does not.
        From::Site(_) => {
            r.headers_mut()
                .append(header::VARY, HeaderValue::from_static("Origin"));
        }
    }
    r.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(headers: &str) -> HeaderMap {
        let v = HeaderValue::from_str(headers).unwrap();
        preflight(&From::Anyone, true, Some(&v)).headers().clone()
    }

    // 18 §1.7: a preflight allows the headers MediaWiki allows, in any case, and refuses the
    // request whole for one it does not know.
    #[test]
    fn a_preflight_allows_the_headers_it_knows() {
        let h = asked("Content-Type, api-user-agent,AUTHORIZATION");
        assert_eq!(
            h[header::ACCESS_CONTROL_ALLOW_HEADERS],
            "Content-Type, api-user-agent,AUTHORIZATION"
        );
        assert_eq!(h[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let h = asked("content-type, x-foo");
        assert!(!h.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        assert_eq!(h[&REJECTION], "Unsupported header requested in preflight");
    }
}
