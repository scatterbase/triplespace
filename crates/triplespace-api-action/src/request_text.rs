//! The text of a request, read so that a wiki can keep it (18 §1.9): U+FFFD stands for a
//! character no record, column or XML document holds ([`scatter_normalize::text`]), the null
//! character first among them, which Postgres has no way to store.
//!
//! `api.php` reads its own parameters so ([`crate::params`]), and warns of each it changed.
//! Every other route is given a request already read: [`layer`] goes before all of them, so
//! that no handler looks for the character, and none fails on one.

use std::borrow::Cow;

use axum::body::{Body, Bytes, HttpBody as _};
use axum::extract::{FromRequest as _, Request};
use axum::http::{StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use scatter_normalize::text::kept_json;

/// A null character in a URL or a form, and U+FFFD there.
const NULL: &str = "%00";
const REPLACED: &str = "%EF%BF%BD";

/// Reads the request's text before the route it matched does: a null character in its query
/// or its form, and every character that cannot be kept in the strings of a JSON body, as
/// U+FFFD. A path with a null character names nothing, and is not found: a route reads its
/// own part of the path, which was taken from it before this.
pub(crate) async fn layer(req: Request, next: Next) -> Response {
    if req.uri().path().contains(NULL) {
        let message = "no path holds a null character";
        let body = serde_json::json!({"code": "notfound", "message": message});
        return (StatusCode::NOT_FOUND, axum::Json(body)).into_response();
    }
    if req.uri().path().ends_with("/api.php") {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    if let Some(uri) = query_kept(&parts.uri) {
        parts.uri = uri;
    }
    let of = |kind: &str| {
        let given = parts.headers.get(header::CONTENT_TYPE);
        given
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with(kind))
    };
    let form = of("application/x-www-form-urlencoded");
    if of("multipart/form-data") || body.is_end_stream() {
        return next.run(Request::from_parts(parts, body)).await;
    }
    // With the limit the route reads its body by, and its refusal of a longer one.
    match Bytes::from_request(Request::from_parts(parts.clone(), body), &()).await {
        Ok(bytes) => {
            let body = Body::from(body_kept(bytes, form));
            next.run(Request::from_parts(parts, body)).await
        }
        Err(refused) => refused.into_response(),
    }
}

/// A URL with a null character in its query, as it is read; `None` for any other.
fn query_kept(uri: &Uri) -> Option<Uri> {
    let query = uri.query().filter(|q| q.contains(NULL))?;
    let mut parts = uri.clone().into_parts();
    let read = format!("{}?{}", uri.path(), query.replace(NULL, REPLACED));
    parts.path_and_query = Some(read.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// A form's or a JSON document's bytes as they are read. Bytes that are no text are left for
/// the route to refuse.
fn body_kept(bytes: Bytes, form: bool) -> Bytes {
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return bytes;
    };
    let read = if form {
        if !text.contains(NULL) {
            return bytes;
        }
        Cow::Owned(text.replace(NULL, REPLACED))
    } else {
        kept_json(text)
    };
    match read {
        Cow::Owned(read) => Bytes::from(read),
        Cow::Borrowed(_) => bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_and_a_body_are_read_without_a_null_character() {
        let uri = |s: &str| s.parse::<Uri>().unwrap();
        assert_eq!(query_kept(&uri("/w/rest.php/x?a=%2500&b=c")), None);
        assert_eq!(
            query_kept(&uri("/w/rest.php/x?a=%00b&%00=%00")).unwrap(),
            uri("/w/rest.php/x?a=%EF%BF%BDb&%EF%BF%BD=%EF%BF%BD")
        );
        let read = |s: &'static str, form| body_kept(Bytes::from(s), form);
        assert_eq!(read("a=%00&b=\\u0000", true), "a=%EF%BF%BD&b=\\u0000");
        assert_eq!(
            read(r#"{"a":"%00\u0000\\u0000"}"#, false),
            r#"{"a":"%00\ufffd\\u0000"}"#
        );
    }
}
