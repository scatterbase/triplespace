//! `GET /file/{title}` (0039 §17; 12 §7.1): a file's current version in the shape of
//! MediaWiki REST's `v1/file`. The logic is
//! [`triplespace_api_action::modules::imageinfo::file_view`]; this is the HTTP around it.
//!
//! And the media base's routes at the wiki's own origin, `/media/file/{h}/{name}` and
//! `/media/asset/{h}/{name}` (12 §4.2), over [`triplespace_api_action::modules::media`].

use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::modules::{imageinfo, media};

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

/// The media base's routes, at the path of the default `media.base_url`,
/// `{tenant base}/media`.
pub fn media_routes() -> axum::Router<App> {
    axum::Router::new()
        .route("/media/file/{h}/{name}", axum::routing::get(original))
        .route("/media/asset/{h}/{name}", axum::routing::get(asset))
}

async fn original(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((h, name)): Path<(String, String)>,
) -> Response {
    match context(&app, origin, &headers).await {
        Ok(ctx) => media::serve(&ctx, &headers, &h, &name, false).await,
        Err(r) => r,
    }
}

async fn asset(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path((h, name)): Path<(String, String)>,
) -> Response {
    match context(&app, origin, &headers).await {
        Ok(ctx) => media::serve(&ctx, &headers, &h, &name, true).await,
        Err(r) => r,
    }
}
