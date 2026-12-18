//! `GET /resolve` (18 §3.3): what a string names, for the resolver pages of 06 §3.3; and
//! `GET /identifiers` (0106 §5, A12): which entities hold a column's identifier values.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use percent_encoding::utf8_percent_encode;
use serde::Deserialize;

use crate::api::{CacheInfo, Fetched};
use crate::entity::QUERY;
use crate::transport::ClientError;
use crate::{Client, Incoming};

/// An entity a resolver names.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Named {
    /// Its ID, the canonical member of its cluster.
    pub id: String,
    /// Its page's title.
    pub title: String,
    /// Its values for the resolver's properties, as keys; empty for a `target`.
    #[serde(default)]
    pub values: Vec<String>,
}

/// What `GET /identifiers` answers for one property's values (18 §3.3; 0106 A12, A15).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Identifiers {
    /// The entities holding each value, keyed by the value as given; a value no entity
    /// holds is left out.
    #[serde(default)]
    pub found: BTreeMap<String, Vec<String>>,
    /// The key each value is matched by, keyed by the value as given: two values with one
    /// key are one identifier (`10.1000/ABC` and `10.1000/abc` for a DOI property).
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
}

/// What a string names: `kind` is `entity-source`, `entity`, `resolver` or `page`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Resolution {
    /// What answered.
    pub kind: String,
    /// `entity` and `page`: the page's title.
    #[serde(default)]
    pub title: Option<String>,
    /// `resolver`: its name (`doi`).
    #[serde(default)]
    pub resolver: Option<String>,
    /// `resolver`: its display name (`DOI`).
    #[serde(default)]
    pub label: Option<String>,
    /// `resolver`: its namespace (`DOI`).
    #[serde(default)]
    pub namespace: Option<String>,
    /// `resolver`: the normalized key.
    #[serde(default)]
    pub key: Option<String>,
    /// `resolver`: where the key resolves outside the instance.
    #[serde(default)]
    pub external: Option<String>,
    /// `resolver`: the properties bound to it.
    #[serde(default)]
    pub properties: Vec<String>,
    /// `resolver`: the one entity the key names.
    #[serde(default)]
    pub target: Option<Named>,
    /// `resolver`, without a target: the entities holding the key.
    #[serde(default)]
    pub candidates: Vec<Named>,
    /// `resolver`: why the string is not a valid key; `entity-source`: not one of the
    /// source's IDs.
    #[serde(default)]
    pub invalid: Option<String>,
    /// `entity-source`: the source's name (`mhc`).
    #[serde(default)]
    pub source: Option<String>,
    /// `entity-source`: the source entity's canonical ID (`mhc:Q1`).
    #[serde(default)]
    pub id: Option<String>,
    /// `entity-source`, without a target: whether the entity is queued for the source's
    /// mirror.
    #[serde(default)]
    pub fetching: bool,
}

impl Client {
    /// `GET /resolve?q=`: what the string names, or `None` where it names nothing.
    ///
    /// # Errors
    /// The API's, other than `404 unresolved`.
    pub async fn resolve(
        &self,
        incoming: &Incoming,
        q: &str,
    ) -> Result<Fetched<Option<Resolution>>, ClientError> {
        let path = format!(
            "/w/rest.php/triplespace/v0/resolve?q={}",
            utf8_percent_encode(q, QUERY)
        );
        let r = self.get(incoming, &path).await?;
        let cache = CacheInfo::of(&r);
        let value = match r.status {
            StatusCode::NOT_FOUND => None,
            StatusCode::OK => Some(
                serde_json::from_slice(&r.body)
                    .map_err(|e| ClientError::Unexpected(format!("resolve: {e}")))?,
            ),
            _ => return Err(crate::entity::rest_error(&r)),
        };
        Ok(Fetched { value, cache })
    }

    /// `GET /identifiers`: the entities holding each of `values` for the external-id
    /// `property`, and the key each value is matched by. The values are asked for
    /// [`IDENTIFIERS_PER_CALL`] at a time, so that no request line is long.
    ///
    /// # Errors
    /// The API's.
    pub async fn identifiers(
        &self,
        incoming: &Incoming,
        property: &str,
        values: &[String],
    ) -> Result<Identifiers, ClientError> {
        let mut out = Identifiers::default();
        for chunk in values.chunks(IDENTIFIERS_PER_CALL) {
            let mut path = format!(
                "/w/rest.php/triplespace/v0/identifiers?property={}",
                utf8_percent_encode(property, QUERY)
            );
            for v in chunk {
                path.push_str("&value=");
                path.push_str(&utf8_percent_encode(v, QUERY).to_string());
            }
            let r = self.get(incoming, &path).await?;
            if r.status != StatusCode::OK {
                return Err(crate::entity::rest_error(&r));
            }
            let h: Identifiers = serde_json::from_slice(&r.body)
                .map_err(|e| ClientError::Unexpected(format!("identifiers: {e}")))?;
            out.found.extend(h.found);
            out.keys.extend(h.keys);
        }
        Ok(out)
    }
}

/// How many values one `GET /identifiers` request carries.
pub const IDENTIFIERS_PER_CALL: usize = 100;
