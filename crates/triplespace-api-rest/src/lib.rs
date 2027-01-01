//! The `triplespace/v0` REST API (0012 §1.3, §5): data only Triplespace has, served at
//! `rest.php/triplespace/v0` under both MediaWiki paths. `v0` makes no stability promise
//! yet. The normative contract is `docs/api/triplespace-v0.openapi.json`; a route here
//! and its entry there change together.
//!
//! Served so far:
//!
//! - `GET /entity/{id}/provenance` ([`provenance`]): which graphs assert the entity and
//!   each statement, the local corrections, each graph's sync state and history policy,
//!   who minted the ID, retention and the canonical ID (0003 §6; 0012 §5).
//! - `GET /entity/{id}/page` ([`page_bundle`]): the page bundle, the entity's JSON and its
//!   provenance in one response, and `GET /labels` ([`labels`]): the labels of up to
//!   1,000 entities in a language chain; the two calls an entity page is drawn from
//!   (0012 A70; 19 §5.1).
//! - `GET /version` and `GET /version/licenses/{id}` ([`version`]): everything
//!   `Special:Version` shows, and one component's licence texts (0077 §10).
//! - `GET /activity` ([`activity`]): a change feed in the row shape of 16 §3.1 — recent
//!   changes, a history or contributions by its target set (0020 §4–5).
//! - `GET /entity/{id}/history` ([`history`]): the one-target feed of an entity, its
//!   local edits, mirror syncs and log events in one list (0012 A71; 19 §3.3).
//! - `GET /entity/{id}/changes/{partition}/{offset}` and `GET /entity/{id}/compare`
//!   ([`diff`]): the structured diff of one change set, and of two local revisions
//!   (0012 §7; 18 §5.1).
//! - `GET /entity/{id}/referrers` ([`referrers`]): the entities that refer to an entity,
//!   with where, paged (0012 §5, A109; 03 §4.3).
//! - `GET`, `PUT` and `DELETE /entity/{id}/sitelinks/{host}`, `GET /sitelinks` and
//!   `GET /sitelinks/resolve` ([`sitelinks`]): an item's link to a host, the links to a host
//!   and those beneath it, and the item that has a page (0026 §7).
//!
//! - `GET /settings/schema`, `GET /settings` and `PATCH /settings` ([`settings`]): the
//!   registered settings, their resolved values with origins, and saving them through the
//!   one validator (0085 §3).
//! - `GET` and `PATCH /account/preferences`, `DELETE /account/preferences/{key}`
//!   ([`account`]): the holder's preferences (0027 §6; 0085 §5).
//! - `GET /account/requests`, `POST /account/requests/{id}/approve` and `…/reject`
//!   ([`account_requests`]): the review of account requests (0087 §6).
//! - `POST /auth/{issuer}/start`, `GET /auth/{issuer}/callback`, `GET /auth/pending` and
//!   `GET /account` ([`auth`]): login through external issuers, the site's door, and the
//!   holder's sign-in methods (0088 §5–§7).
//! - `GET` and `POST /auth/email`, `POST /auth/email/verify`, `…/primary` and
//!   `…/remove` ([`email`]): the login's email addresses and their verification codes
//!   (0100 §7), and `POST /mail/postmark`, Postmark's bounce and complaint webhook
//!   (0100 A2).
//!
//! - `GET /tenancy` ([`tenancy`]): at the farm base, the farm, the primary tenant, the
//!   tenancy policy and the tenant list (0028 §11; 0046 §9; 0079 §7).
//!
//! - `POST /thread`, `GET /thread/{id}`, `POST /thread/{id}/post`,
//!   `PUT /thread/{id}/post/{revid}`, the thread's `rename`, `move`, `attach`, `detach`,
//!   `pin` and `unpin`, and `GET /page/{id}/threads` ([`threads`]): local threads, read and
//!   written through the one thread writer (0019 §9; 0049 §11; 0069 §9).
//! - `GET /reports` and `GET /reports/{name}` ([`reports`]): every report with its state, and
//!   one report's rows, as `list=querypage` serves them (0047 §11).
//!
//! - `GET /record/{partition}/{offset}`, its `checkpoint` and `proof`, and
//!   `GET /record/proofs` ([`record`]): one record of a published partition as an export
//!   shows it, the checkpoint that first covers it, and inclusion proofs, one or a range's
//!   with their shared nodes once (0012 §5; 17 §1.1).
//!
//! - `POST /record/{partition}/{offset}/erase` ([`erase`]): erases parts of a revision of
//!   the tenant's `local` or `pages` partition, with `ts-erase` (0006 A38); `POST /entity/{id}/erase`
//!   and `POST /page/{id}/erase` every revision of an entity or a page (0006 A39).
//!
//! - `POST /export` ([`export`]): the `records` export of selected pages and local
//!   entities, with their proofs (0047 §8; 21 §4.2).
//!   `GET /export/{id}` ([`export_job`]): an export over `export.sync_revisions`, run as
//!   a job, its file kept in the blob store for the account that asked (0104 A9).
//!
//! Every route runs behind the Action API's request layers ([`triplespace_api_action`]):
//! the tenant the host names (421 otherwise), the caller, the redaction of 0012 §8, and
//! the HTTP caching of 0014 §6 ([`triplespace_api_action::http_cache`]). Errors are JSON
//! objects with `code` and `message`, as the Wikibase REST API's are.

#![forbid(unsafe_code)]
// A route's helpers answer `Result<T, Response>`: the error is the refusal, ready to send,
// as the async handlers return it. `axum`'s `Response` is 128 bytes, which is exactly where
// this lint starts, so every module with such a helper would need the allow. Boxing it
// would buy nothing: the refusal is built once and moved straight out as the answer.
#![allow(clippy::result_large_err)]

pub mod account;
pub mod account_requests;
pub mod acl;
pub mod activity;
pub mod actor;
pub mod auth;
pub mod backup_keys;
pub mod credential;
pub mod diff;
pub mod email;
mod entity_route;
pub mod entity_sources;
pub mod erase;
pub mod export;
pub mod export_job;
pub mod files;
pub mod groups;
pub mod history;
pub mod identifiers;
pub mod invitation;
pub mod jobs;
pub mod labels;
pub mod mirror;
pub mod nuke;
pub mod page_bundle;
pub mod provenance;
pub mod purges;
pub mod record;
pub mod referrers;
pub mod reports;
pub mod reserve;
pub mod resolve;
pub mod settings;
pub mod sitelinks;
pub mod subsidiaries;
pub mod suggest;
pub mod tenancy;
pub mod tenancy_requests;
pub mod threads;
pub mod updates;
pub mod version;
pub mod watchlist;

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use triplespace_api_action::App;

/// The base paths the REST API answers at.
pub const BASES: [&str; 2] = ["/w/rest.php/triplespace/v0", "/rest.php/triplespace/v0"];

/// Declares every REST operation once, `method "path" => handler`, the path relative to a
/// base and as the OpenAPI document spells it. [`OPERATIONS`], which the contract test reads,
/// and the router [`routes`] builds are both generated from the one table, so a route cannot be
/// served without being listed, or listed without being served (0012 §5; 18 §3.2).
macro_rules! rest_operations {
    ($( $method:ident $path:literal => $handler:path ;)+) => {
        /// Every operation served, `(METHOD, path)`, the path relative to a base.
        pub const OPERATIONS: &[(&str, &str)] = &[$((rest_operations!(@upper $method), $path),)+];

        /// The REST routes, to be merged into the server's router.
        pub fn routes() -> Router<App> {
            let mut r = Router::new();
            for base in BASES {
                $( r = r.route(&format!("{base}{}", $path), $method($handler)); )+
            }
            r.route_layer(middleware::from_fn(report_route))
                .merge(files::media_routes())
        }
    };
    (@upper get) => { "GET" };
    (@upper post) => { "POST" };
    (@upper put) => { "PUT" };
    (@upper patch) => { "PATCH" };
    (@upper delete) => { "DELETE" };
}

rest_operations! {
    get "/entity/{id}/provenance" => provenance::handle;
    get "/entity/{id}/page" => page_bundle::handle;
    get "/labels" => labels::handle;
    get "/suggest" => suggest::handle;
    get "/resolve" => resolve::handle;
    get "/identifiers" => identifiers::handle;
    get "/version" => version::handle;
    get "/version/licenses/{id}" => version::license;
    get "/activity" => activity::handle;
    get "/activity/stream" => activity::stream;
    get "/entity/{id}/history" => history::handle;
    get "/file/{title}" => files::get;
    get "/credential/achievement/{id}" => credential::achievement;
    get "/credential/issuer" => credential::issuer;
    get "/credential/key/{id}" => credential::key;
    get "/credential/requests" => credential::requests;
    post "/credential/requests" => credential::file_request;
    post "/credential/requests/{id}/refusal" => credential::refuse_request;
    get "/credential/status/{n}" => credential::status_list;
    get "/credential/{id}" => credential::award;
    get "/entity/{id}/changes/{partition}/{offset}" => diff::change;
    get "/entity/{id}/compare" => diff::compare;
    get "/entity/{id}/referrers" => referrers::handle;
    get "/entity/{id}/sitelinks/{host}" => sitelinks::get;
    put "/entity/{id}/sitelinks/{host}" => sitelinks::put;
    delete "/entity/{id}/sitelinks/{host}" => sitelinks::delete;
    get "/sitelinks" => sitelinks::list;
    get "/sitelinks/resolve" => sitelinks::resolve;
    get "/settings/schema" => settings::schema;
    get "/settings" => settings::get;
    patch "/settings" => settings::patch;
    get "/account/preferences" => account::get;
    patch "/account/preferences" => account::patch;
    delete "/account/preferences/{key}" => account::delete;
    get "/account/requests" => account_requests::list;
    post "/account/requests/{id}/approve" => account_requests::approve;
    post "/account/requests/{id}/reject" => account_requests::reject;
    get "/actor/{key}" => actor::get;
    get "/account/subsidiaries" => subsidiaries::list;
    post "/account/subsidiaries" => subsidiaries::create;
    post "/account/subsidiaries/{name}/rename" => subsidiaries::rename;
    post "/account/subsidiaries/{name}/retire" => subsidiaries::retire;
    post "/account/subsidiaries/{name}/reactivate" => subsidiaries::reactivate;
    get "/account/subsidiaries/{name}/keys" => subsidiaries::keys_list;
    post "/account/subsidiaries/{name}/keys" => subsidiaries::keys_issue;
    delete "/account/subsidiaries/{name}/keys" => subsidiaries::keys_revoke;
    get "/account/subsidiaries/{name}/signing-keys" => subsidiaries::signing_keys_list;
    post "/account/subsidiaries/{name}/signing-keys" => subsidiaries::signing_keys_register;
    delete "/account/subsidiaries/{name}/signing-keys" => subsidiaries::signing_keys_revoke;
    post "/auth/{issuer}/start" => auth::start;
    get "/auth/{issuer}/callback" => auth::callback;
    get "/auth/pending" => auth::pending;
    get "/account" => auth::account;
    post "/account/links" => auth::link_start;
    delete "/account/links/{target}" => auth::unlink;
    get "/tenancy" => tenancy::handle;
    post "/tenancy/requests" => tenancy_requests::post;
    get "/tenancy/requests" => tenancy_requests::list;
    get "/tenancy/requests/{id}" => tenancy_requests::get;
    post "/tenancy/requests/{id}/invitation" => tenancy_requests::invite;
    post "/tenancy/primary/offer" => tenancy_requests::offer;
    post "/tenancy/primary/withdraw" => tenancy_requests::withdraw;
    post "/tenancy/acceptance" => tenancy_requests::accept;
    get "/tenancy/acceptance" => tenancy_requests::offers_here;
    get "/auth/invitation" => invitation::get;
    post "/auth/invitation" => invitation::post;
    get "/backup-keys" => backup_keys::get;
    put "/backup-keys" => backup_keys::put;
    post "/thread" => threads::create;
    get "/thread/{id}" => threads::get;
    post "/thread/{id}/post" => threads::post;
    put "/thread/{id}/post/{revid}" => threads::edit;
    post "/thread/{id}/rename" => threads::rename;
    post "/thread/{id}/move" => threads::move_to;
    post "/thread/{id}/attach" => threads::attach;
    post "/thread/{id}/detach" => threads::detach;
    post "/thread/{id}/pin" => threads::pin;
    post "/thread/{id}/unpin" => threads::unpin;
    get "/page/{id}/threads" => threads::list;
    get "/page/{id}/history" => threads::history;
    get "/acl/{kind}/{id}" => acl::get;
    put "/acl/{kind}/{id}" => acl::put;
    delete "/acl/{kind}/{id}" => acl::delete;
    get "/acl/tenant/{slug}" => acl::get_tenant;
    put "/acl/tenant/{slug}" => acl::put_tenant;
    delete "/acl/tenant/{slug}" => acl::delete_tenant;
    post "/acl/set" => acl::create_set;
    post "/acl/set/{id}/members" => acl::add_member;
    delete "/acl/set/{id}/members/{kind}/{member}" => acl::remove_member;
    get "/group/{name}" => groups::get;
    put "/group/{name}" => groups::put;
    delete "/group/{name}" => groups::delete;
    get "/acl/empty-groups" => acl::empty_groups;
    get "/purges" => purges::list;
    get "/updates" => updates::poll;
    get "/updates/cursor" => updates::cursor;
    get "/updates/stream" => updates::stream;
    get "/watchlist" => watchlist::list;
    post "/watchlist/seen" => watchlist::seen;
    put "/watchlist/{kind}/{id}" => watchlist::put;
    delete "/watchlist/{kind}/{id}" => watchlist::delete;
    get "/reports" => reports::list;
    get "/reports/{name}" => reports::get;
    get "/auth/email" => email::list;
    post "/auth/email" => email::add;
    post "/auth/email/verify" => email::verify;
    post "/auth/email/primary" => email::primary;
    post "/auth/email/remove" => email::remove;
    post "/mail/postmark" => email::postmark_webhook;
    get "/record/{partition}/{offset}" => record::get;
    get "/record/{partition}/{offset}/checkpoint" => record::checkpoint;
    get "/record/{partition}/{offset}/proof" => record::proof;
    get "/record/proofs" => record::proofs;
    post "/record/{partition}/{offset}/erase" => erase::post;
    post "/entity/{id}/erase" => erase::entity;
    post "/entity/{id}/mirror/erase" => erase::mirror;
    post "/entity/{id}/mirror/release" => erase::release;
    post "/entities/reserve" => reserve::handle;
    post "/page/{id}/erase" => erase::page;
    post "/export" => export::post;
    get "/export/{id}" => export_job::get;
    get "/jobs" => jobs::list;
    get "/jobs/{id}" => jobs::get;
    post "/jobs/{id}/reject" => jobs::reject;
    post "/jobs/{id}/revert" => jobs::revert;
    post "/jobs/{id}/close" => jobs::close;
    get "/nuke/preview" => nuke::preview;
    post "/nuke" => nuke::post;
    get "/entity-sources" => entity_sources::handle;
    get "/provider/{code}/mirror" => mirror::handle;
    post "/provider/{code}/mirror/fetch" => mirror::fetch;
}

/// The path of the route a request matched, relative to the base, as `routes.toml`
/// spells it: `/account`.
fn route_path(matched: &str) -> &str {
    BASES
        .iter()
        .find_map(|b| matched.strip_prefix(b))
        .unwrap_or(matched)
}

/// Reports every request a REST route matched to the process's observer of routes, which
/// the Action API crate holds for these routes and its own (0108 §1.2, A1):
/// `{METHOD} {path}`, the path relative to the base.
async fn report_route(req: Request, next: Next) -> Response {
    if let Some(matched) = req.extensions().get::<MatchedPath>() {
        triplespace_api_action::report_route(req.method().as_str(), route_path(matched.as_str()));
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    // 0108 §1.2: a matched route is named relative to either base, in routes.toml's spelling.
    #[test]
    fn routes_are_named_as_the_catalogue_names_them() {
        let name = |method, matched| {
            triplespace_api_action::served::route_name(method, super::route_path(matched))
        };
        assert_eq!(
            name("GET", "/w/rest.php/triplespace/v0/account"),
            "GET /account"
        );
        assert_eq!(
            name("POST", "/rest.php/triplespace/v0/jobs/{id}/close"),
            "POST /jobs/{id}/close"
        );
        // `HEAD` is answered by the `GET` route, the one the catalogue lists (0108 A1).
        assert_eq!(
            name("HEAD", "/rest.php/triplespace/v0/account"),
            "GET /account"
        );
    }

    #[test]
    fn every_route_is_in_the_contract() {
        // Operations, not only paths: a method the router serves and the contract lacks, or
        // the reverse, fails here (0012 §5; 18 §3.2).
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/api/triplespace-v0.openapi.json"
        ))
        .unwrap();
        let mut contract = std::collections::BTreeSet::new();
        for (path, item) in doc["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                if ["get", "post", "put", "patch", "delete"].contains(&method.as_str()) {
                    contract.insert((method.to_uppercase(), path.clone()));
                }
            }
        }
        let served: std::collections::BTreeSet<(String, String)> = super::OPERATIONS
            .iter()
            .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
            .collect();
        assert_eq!(
            served.len(),
            super::OPERATIONS.len(),
            "an operation declared twice"
        );
        let unlisted: Vec<_> = served.difference(&contract).collect();
        let unserved: Vec<_> = contract.difference(&served).collect();
        assert!(
            unlisted.is_empty(),
            "served but not in the OpenAPI document: {unlisted:?}"
        );
        assert!(
            unserved.is_empty(),
            "in the OpenAPI document but not served: {unserved:?}"
        );
    }
}
