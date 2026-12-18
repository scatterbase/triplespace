//! `GET /identifiers?property=&value=` (18 §3.3; 0106 §5, A12): which entities hold each of
//! a list of values for one external-id property, in the caller's resolved view.
//!
//! ```json
//! { "property": "P9001", "found": { "1804886": ["Q12"], "2353424": ["Q40", "Q41"] },
//!   "keys": { "1804886": "1804886", "2353424": "2353424", "999": "999" } }
//! ```
//!
//! It is the lookup a table's identifier cells are matched by (`Special:CreateManyEntities`,
//! 21 §6.6): one call for up to 500 values of a column, where `/resolve` takes one string
//! and serves only the properties a resolver is bound to. `value` is repeated, once per
//! value; the answer is keyed by each value as given and leaves out a value no entity
//! holds. A value is keyed as `view.identifier` keys it, so a bound resolver's normalizer
//! applies; `keys` gives each value as given its key, held or not, so that a caller can
//! tell two spellings of one identifier apart from two identifiers (21 §6.6; 0106 A15). Each entity is the canonical member of its cluster; what the caller may not
//! read is not reported, so the response is public only for a caller without
//! credentials. It carries the `Cache-Tag` of each entity it names.

use axum::extract::{Extension, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::json;
use triplespace_api_action::auth::{Caller, bearer};
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_action::{App, tenant};
use triplespace_projections::resolvers::{self, MAX_HOLDER_VALUES};

use crate::entity_route::{error, internal};

/// The query's `property` and its `value`s, trimmed, empty values dropped.
fn params(query: &str) -> (String, Vec<String>) {
    let mut property = String::new();
    let mut values = Vec::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "property" => property = v.trim().to_string(),
            "value" => {
                let v = v.trim();
                if !v.is_empty() {
                    values.push(v.to_string());
                }
            }
            _ => {}
        }
    }
    (property, values)
}

/// `GET /identifiers`.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let (property, values) = params(&query.unwrap_or_default());
    if property.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "param-missing",
            "`property` is the external-id property to look values up by",
        );
    }
    if values.len() > MAX_HOLDER_VALUES {
        return error(
            StatusCode::BAD_REQUEST,
            "toomany",
            format!("`value` is given at most {MAX_HOLDER_VALUES} times"),
        );
    }
    let pooled = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let client: &tokio_postgres::Client = &pooled;
    let tenant = match tenant::resolve(&app, client, &origin, &headers).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return error(
                StatusCode::MISDIRECTED_REQUEST,
                "misdirected",
                "not a tenant of this instance",
            );
        }
        Err(e) => return internal(&e),
    };
    let caller = match Caller::resolve(client, &tenant.slug, &headers).await {
        Ok(c) => c,
        Err(e) => return internal(&e.info),
    };
    if caller.require("read").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading needs the \"read\" right",
        );
    }
    let hidden = match triplespace_api_action::pages::viewer_of(
        &app,
        client,
        &tenant.slug,
        &caller.effective,
    )
    .await
    {
        Ok(v) => v.hidden,
        Err(e) => return internal(&e),
    };
    let found = match resolvers::holders(client, &tenant.slug, &hidden, &property, &values).await {
        Ok(f) => f,
        Err(e) => return internal(&e),
    };
    let mut tags: Vec<String> = found
        .values()
        .flatten()
        .map(|id| format!("entity:{id}"))
        .collect();
    tags.sort();
    tags.dedup();
    let credentialed = caller.has_session() || bearer(&headers).is_some();
    let class = Class::Public.permitted(&method, credentialed, false, false);
    http_cache::respond(
        &headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        json!({
            "property": property,
            "found": found,
            "keys": resolvers::identifier_keys(&property, &values),
        })
        .to_string(),
        class,
        &tags,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0106 §5: `value` repeats, one per value; blanks are dropped and the rest kept as given.
    #[test]
    fn values_repeat_and_blanks_are_dropped() {
        let (p, v) = params("property=P9001&value=1804886&value=&value=%20CID123%20&other=x");
        assert_eq!(p, "P9001");
        assert_eq!(v, ["1804886", "CID123"]);
    }
}
