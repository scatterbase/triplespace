//! What an instance answers while a rebuild has emptied its views and not made them all
//! again (03 §6.1; 0013 A133, A134): 503 with `Retry-After`, to every request that asks for
//! anything of a wiki.
//!
//! The lookup of a request's tenant finds none while the mark stands ([`crate::tenant`]),
//! so nothing is read from the views, and each handler answers 421 as it does for a host
//! that is no wiki's. The lookup notes why it found none ([`crate::lease::note_refused`]),
//! since the rebuild may end before the answer comes by here, and [`layer`] says 503 in its
//! place: the host is right, and the wiki will be back. It looks at the mark itself where an
//! answer is 421 and nothing was looked up, and only there, so a request that is served pays
//! nothing for it.
//!
//! A request that found its tenant before the views were emptied is refused its unit of work
//! once a rebuild waits to empty them, and its handler makes of that what it makes of any
//! failure of the store. Where that is an error, and the request committed nothing, it did
//! nothing, and is told the same 503 ([`crate::lease::refused`]).

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};

use crate::app::App;

/// The seconds a client is told to wait: a rebuild takes minutes or hours and does not say
/// how many, so this is how often one is asked again.
const WAIT: u16 = 30;

/// The Action API's code for it.
pub const CODE: &str = "ts-rebuilding";

/// The header in which `api.php` names an answer's error.
const ERROR: header::HeaderName = header::HeaderName::from_static("mediawiki-api-error");

const TEXT: &str = "This wiki is being rebuilt from its log and answers nothing until that has \
                    ended. Nothing is lost: try again later.";

/// The layer, outside every handler's and inside [`crate::lease::scoped`], whose connection
/// it reads the mark on.
pub async fn layer(State(app): State<App>, req: Request, next: Next) -> Response {
    let uri = req.uri().clone();
    let r = next.run(req).await;
    if crate::lease::refused() && failed(&r) {
        return unavailable(uri.path());
    }
    if r.status() != StatusCode::MISDIRECTED_REQUEST {
        return r;
    }
    let Ok(client) = crate::lease::get(app.pool()).await else {
        return r;
    };
    match triplespace_db::rebuild::standing(&**client).await {
        Ok(Some(_)) => unavailable(uri.path()),
        Ok(None) | Err(_) => r,
    }
}

/// Whether an answer is an error: by its status, or at `api.php`, which answers an error
/// with 200, by the header that names it.
fn failed(r: &Response) -> bool {
    r.status().is_client_error() || r.status().is_server_error() || r.headers().contains_key(ERROR)
}

/// 503 with `Retry-After`: the Action API's error at `api.php`, plain text elsewhere, as the
/// rate layer's refusal is ([`crate::rate`]).
fn unavailable(path: &str) -> Response {
    let mut r = if path.ends_with("/api.php") {
        (
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (ERROR, CODE),
            ],
            serde_json::json!({"error": {"code": CODE, "info": TEXT}}).to_string(),
        )
            .into_response()
    } else {
        (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("{TEXT}\n"),
        )
            .into_response()
    };
    *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(WAIT));
    crate::http_cache::no_store(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_client_is_told_in_its_own_terms() {
        for (path, kind) in [
            ("/w/api.php", "application/json; charset=utf-8"),
            ("/entity/Q1", "text/plain; charset=utf-8"),
        ] {
            let r = unavailable(path);
            assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(r.headers()[header::RETRY_AFTER], "30");
            assert_eq!(r.headers()[header::CACHE_CONTROL], "private, no-store");
            assert_eq!(r.headers()[header::CONTENT_TYPE], kind);
            assert_eq!(
                r.headers().contains_key("mediawiki-api-error"),
                path.ends_with("api.php")
            );
        }
    }
}
