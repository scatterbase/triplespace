//! The Action API (mediawiki-compat.md; wikibase-compat.md; 0012 §4): the modules a
//! Wikibase bot client needs to log in, read entities and save edits, served the way
//! MediaWiki serves them so that WikibaseIntegrator and Pywikibot work unchanged.
//!
//! - `GET|POST {script path}/api.php` — [`api::handle`]: `action=query` with
//!   `meta=siteinfo|tokens|userinfo`, `action=login` (bot passwords, 0024 §4),
//!   `action=clientlogin` (primary accounts, 0007 §3), `action=logout`, `wbgetentities`,
//!   `wbsearchentities`, `wbparsevalue`, `wbformatvalue`, and the write modules `wbeditentity`, `wbcreateclaim`,
//!   `wbsetclaim`, `wbremoveclaims`, `wbsetlabel`, `wbsetdescription`, `wbsetaliases`,
//!   `wbsetqualifier`, `wbremovequalifiers`, `wbsetreference`, `wbremovereferences`,
//!   `wbsetsitelink`, `wblinktitles`, `wbmergeitems`, `wbcreateredirect`;
//!   `list=recentchanges`, `list=usercontribs`, `list=logevents` ([`modules::changes`]);
//!   `prop=revisions` ([`modules::revisions`]).
//! - `GET /wiki/Special:EntityData/{id}.json` and `GET /entity/{id}` (0001 §1; 0002 §4).
//!
//! Every request is served for the tenant its `Host` names (0056 §10): an unregistered
//! host is 421, unless the server runs in development mode with a fallback tenant, and
//! every tenant's is 503 while a rebuild has not finished the views ([`rebuilding`]).
//! Writes run the path of 0013 §7 as far as the milestone builds it: identity and
//! permissions ([`triplespace_accounts`]), the CSRF token, the base-offset check and the
//! append with inline projections ([`scatter_ingest::write`]). Rate limits, ACLs beyond
//! the `owner` group and edit filters are not yet in front of the append.

#![forbid(unsafe_code)]

pub mod acl_api;
pub mod activity;
pub mod api;
pub mod app;
pub mod auth;
pub mod batch;
pub mod blob_worker;
pub mod cors;
pub mod dump_worker;
pub mod edit;
pub mod entity_cache;
pub mod entity_json;
pub mod external;
pub mod flows;
pub mod formatters;
pub mod forwarded;
pub mod group_api;
pub mod http_cache;
pub mod interface;
pub mod l0;
pub mod l1_entry;
pub mod l1_purge;
pub mod l1_vis;
pub mod languages;
pub mod mediawiki_xml;
pub mod message;
pub mod modules;
pub mod pages;
pub mod params;
pub mod prefs;
pub mod purge_hook;
pub mod purge_keep;
pub mod rate;
pub mod rebuilding;
pub mod reports;
mod request_text;
pub mod response;
pub mod rest_actor;
pub mod served;
pub mod shared;
pub mod signing;
pub mod talk_html;
pub mod talk_text;
pub mod tenant;
pub mod term_cache;
pub mod thread_html;
pub mod thread_view;
pub mod version;
pub mod version_etag;
pub mod watching;

pub use app::{App, Config, MailSettings, Mode};

/// The version of the REST routes and the `triplespace` siteinfo property, a semantic
/// version `MAJOR.MINOR.PATCH` (0097 §5), reported as `api_version` in
/// `meta=siteinfo&siprop=triplespace` and, for a caller with no tenant's host to name,
/// in the `Triplespace-Api-Version` header of `/healthz` (0057 §9). The integer reported
/// before is its minor at major 0; the minor rises whenever a route, module or field
/// the site relies on is added. This implements 0097 §5 (A18) with the web tier's check.
///
/// The minors of major 0:
///
/// - 1: `siprop=triplespace` with `api_version` and `theme`; `ETag`, `Cache-Control`,
///   `Cache-Tag` and `304` on public responses; `GET /entity/{id}/provenance` in REST v0.
/// - 2: `GET /version` and `GET /version/licenses/{id}` in REST v0; `siprop=libraries`;
///   `general.dbversion`; `build` in `siprop=triplespace` (0077 §10).
/// - 3: `list=recentchanges`, `list=usercontribs` and `list=logevents`; `GET /activity`
///   in REST v0; the `recentchanges` and `activity` capabilities (0020 §5).
/// - 4: `GET /entity/{id}/history` in REST v0, `source` on `GET /activity`, and the
///   `history` capability (0012 A71).
/// - 5: `prop=revisions` with `rvprop=content|record`; `GET /entity/{id}/changes/{partition}/{offset}`
///   and `GET /entity/{id}/compare` in REST v0; the `revisions` and `diff` capabilities
///   (0012 §4, §7; 0083 A1).
/// - 6: login through external issuers: `POST /auth/{issuer}/start`,
///   `GET /auth/{issuer}/callback`, `GET /auth/pending` and `GET /account` in REST v0;
///   `login` in `siprop=triplespace`; `action=linkaccount` and `action=unlinkaccount`;
///   `createpreservestate` (0088).
/// - 7: `roles` in `siprop=triplespace`, the role map the statement UI reads (06 §1.4).
pub const API_VERSION: &str = "0.7.0";

/// The header `/healthz` reports [`API_VERSION`] in.
pub const API_VERSION_HEADER: &str = "triplespace-api-version";
pub use modules::query::observe_modules;
pub use response::ApiError;
pub use served::{observe_routes, report_route};

use axum::Router;
use axum::extract::DefaultBodyLimit;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};

/// The characters a `/wiki/{title}` segment keeps, as MediaWiki's `wfUrlencode` does.
pub const TITLE_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'-')
    .remove(b'.')
    .remove(b':')
    .remove(b'/')
    .remove(b'(')
    .remove(b')')
    .remove(b'~')
    .remove(b'!')
    .remove(b'*')
    .remove(b';')
    .remove(b'@')
    .remove(b'$')
    .remove(b',');

/// The characters a query value keeps.
pub const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'-')
    .remove(b'.')
    .remove(b'~');

/// HTML-escapes text, for `parsedcomment`.
#[must_use]
pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}
use axum::routing::get;

/// The most a request body to `api.php` may be: the ceiling of `import.max_upload`
/// (0047 A36), which bounds every tenant's setting; a module reads the tenant's value.
pub const BODY_LIMIT: usize = 1024 * 1024 * 1024;

/// The router: `api.php` at both MediaWiki paths, the entity routes, and a health check.
pub fn router(app: App) -> Router {
    router_with(app, Router::new())
}

/// One connection per pool for each request ([`triplespace_db::lease`]), for the REST API's
/// handlers too.
pub use triplespace_db::lease;

/// Every request in a lease scope of its own, outside every other layer, so that the
/// connections the layers take are the request's too.
async fn lease_scope(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    lease::scoped(next.run(req)).await
}

/// The router with more routes merged in (the REST API's), all behind the same layers.
///
/// Every route runs behind [`forwarded::layer`], which works out the client behind
/// trusted proxies. The server must be served with
/// `into_make_service_with_connect_info::<SocketAddr>()` for the peer address to be known.
pub fn router_with(app: App, extra: Router<App>) -> Router {
    // The routes outside `rest.php` that the route catalogue lists (18 §3.2) report
    // themselves to the probe as the REST routes do (0108 A1).
    let listed: Router<App> = Router::new()
        .route("/dumps/", get(modules::dumps::list))
        .route("/dumps/local/", get(modules::dumps::list_local))
        .route("/dumps/local/bundle/", get(modules::dumps::list_bundles))
        .route(
            "/dumps/local/bundle/{name}/",
            get(modules::dumps::bundle_listing),
        )
        .route(
            "/dumps/local/bundle/{name}/{*path}",
            get(modules::dumps::bundle_file),
        )
        .route("/dumps/local/{name}/{file}", get(modules::dumps::get_local))
        .route("/dumps/{name}/{file}", get(modules::dumps::get))
        .route(served::TLOG, get(modules::tlog::handle))
        .route_layer(axum::middleware::from_fn(served::layer));
    Router::new()
        .route(
            "/api.php",
            get(api::handle)
                .post(api::handle)
                .layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/w/api.php",
            get(api::handle)
                .post(api::handle)
                .layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route(
            "/wiki/Special:EntityData/{file}",
            get(modules::entitydata::special_entity_data),
        )
        .route("/entity/{id}", get(modules::entitydata::concept_uri))
        .route("/page/{id}", get(modules::entitydata::page_address))
        .route(
            "/healthz",
            // About this process alone, and never kept (03 §10.1).
            get(|| async { http_cache::no_store(([(API_VERSION_HEADER, API_VERSION)], "ok")) }),
        )
        .merge(listed)
        .merge(extra)
        .layer(axum::middleware::from_fn(request_text::layer))
        .layer(axum::middleware::map_response(
            http_cache::private_unless_said,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            rate::layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            forwarded::layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            rebuilding::layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            cors::layer,
        ))
        .layer(axum::middleware::from_fn(lease_scope))
        .with_state(app)
}
