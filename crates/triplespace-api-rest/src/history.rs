//! `GET /entity/{id}/history` (0012 §5, A71; 0020 §4; 19 §3.3): an entity's history as
//! activity rows, the one-target feed of [`crate::activity`] with the target fixed.
//!
//! Served from `view.activity`'s target index: every record keyed to the entity or to
//! another member of its identity cluster (16 §4.2; 19 §3.3), in any partition the
//! tenant reads, local edits and mirror syncs alike (`syncs` is on for a history), and
//! the log events keyed to them. The members are read from the cluster when the history
//! is, so a link made or broken changes the next read (0020 A22). Each row's target is
//! the member its record is keyed to. The design's further backing, `view.entity_history` with a row per upstream
//! log event, takes over when composition writes it; the route and its parameters do
//! not change.
//!
//! Parameters are `GET /activity`'s, less `target` and `actor`'s set-making meaning:
//! `source` (the source switch of 19 §3.5), `kind`, `since`, `until`, `dir`, `limit`,
//! `continue`, `lang`. The ID takes any form the Action API accepts; an entity that does
//! not exist, or that the viewer may not see, is `404` alike (0056 §5).

use std::collections::BTreeMap;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_projections::feed::TargetSet;

use crate::entity_route::{self, Merged};

/// The handler.
pub async fn handle(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    method: Method,
    headers: HeaderMap,
    Path(id_text): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    // Does the entity exist for this viewer? The same answer as `/provenance` gives.
    let (id, members) = {
        let client = match triplespace_api_action::lease::get(app.pool()).await {
            Ok(c) => c,
            Err(e) => return entity_route::internal(&e),
        };
        let r =
            match entity_route::resolve(&app, &client, &origin, &headers, &id_text, Merged::Itself)
                .await
            {
                Ok(r) => r,
                Err(r) => return r,
            };
        let members = match triplespace_projections::identity::members(
            &**client,
            &r.tenant.slug,
            r.id.as_str(),
        )
        .await
        {
            Ok(m) => m,
            Err(e) => return entity_route::internal(&e),
        };
        (r.id, members)
    };
    let preset = TargetSet::Cluster {
        id: id.as_str().to_string(),
        members,
    };
    crate::activity::serve(app, origin, &method, &headers, &q, Some(preset)).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_contract_names_the_route() {
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/api/triplespace-v0.openapi.json"
        ))
        .unwrap();
        let get = &doc["paths"]["/entity/{id}/history"]["get"];
        assert_eq!(get["operationId"], "getEntityHistory");
        let names: Vec<&str> = get["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        for p in [
            "id", "source", "kind", "since", "until", "dir", "limit", "continue", "lang",
        ] {
            assert!(names.contains(&p), "{p} is not in the contract");
        }
        assert_eq!(
            get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ActivityPage"
        );
    }
}
