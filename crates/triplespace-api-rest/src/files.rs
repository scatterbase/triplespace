//! `GET /file/{title}` (0039 §17; 12 §7.1): a file's current version in the shape of
//! MediaWiki REST's `v1/file`. The logic is
//! [`triplespace_api_action::modules::imageinfo::file_view`]; this is the HTTP around it.

use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::modules::imageinfo;

use crate::acl::{context, ok, refused};

/// `GET /file/{title}`.
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(title): Path<String>,
) -> Response {
    let mut ctx = match context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match imageinfo::file_view(&mut ctx, &title).await {
        Ok(v) => ok(&headers, &v),
        Err(e) => refused(&e),
    }
}
