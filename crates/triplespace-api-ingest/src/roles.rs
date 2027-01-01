//! Writing a `role` record (06 §1.3; 23 §2.2; 0003 A21): the properties a tenant binds to
//! a role, keyed `role:{name}`.
//!
//! The record is validated before it is appended: the role's name is well formed, each
//! property is one the tenant holds, and a property bound to `key-scheme` is a `string`
//! property, since its values are schemes (04 §3.9), and one bound to `formatter-url` a
//! `string` or `url` one (06 §1.3). The projections read it from
//! `view.registry` ([`triplespace_projections::roles`]).

use scatter_actors::evaluate::Effective;
use scatter_ingest::store::IngestStore as _;
use scatter_ingest::write::append_projected;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::registry::PAYLOAD_CONFIG;
use scatter_log::store::Draft;
use scatter_projection::{Budget, Pipeline};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::value::DataType;
use triplespace_projections::PgCx;
use triplespace_projections::roles::{FORMATTER_URL, KEY_SCHEME, KIND, is_role_name};

use crate::PgIngest;

/// Why a `role` record was not written.
#[derive(Debug, thiserror::Error)]
pub enum RoleWriteError {
    /// The writer lacks a right.
    #[error("this needs the \"{0}\" right")]
    Denied(&'static str),
    /// The role's name is not one.
    #[error(
        "`{0}` is not a role name: lowercase letters, digits and single hyphens, starting with a letter"
    )]
    BadName(String),
    /// A role is bound for a tenant: the instance's bindings are not written here yet.
    #[error("a role is bound for a tenant; name one")]
    NoTenant,
    /// The tenant has no such property.
    #[error("`{0}` is not a property of this wiki")]
    NotAProperty(String),
    /// The role takes properties of another data type.
    #[error("`{property}` is `{found}`, and the role `{role}` takes `{wanted}` properties")]
    WrongDatatype {
        /// The role.
        role: String,
        /// The property.
        property: String,
        /// Its data type.
        found: String,
        /// The data type the role takes.
        wanted: &'static str,
    },
    /// The store failed.
    #[error("{0}")]
    Store(String),
}

impl RoleWriteError {
    /// The refusal's code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied(_) => "permissiondenied",
            Self::BadName(_) | Self::NoTenant => "ts-role-invalid",
            Self::NotAProperty(_) | Self::WrongDatatype { .. } => "ts-role-property",
            Self::Store(_) => "internal",
        }
    }
}

fn store_err(e: impl std::fmt::Display) -> RoleWriteError {
    RoleWriteError::Store(e.to_string())
}

/// Binds `role` to `properties` on `tenant` (`Some`), or retires the binding (`None`), and
/// returns the record as written. It needs `ts-config`.
///
/// # Errors
///
/// A [`RoleWriteError`].
#[allow(clippy::too_many_arguments)]
pub async fn write(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor: &str,
    who: &Effective,
    role: &str,
    properties: Option<&[EntityId]>,
    reason: &str,
    now: u64,
) -> Result<Option<serde_json::Value>, RoleWriteError> {
    if !who.holds("ts-config") {
        return Err(RoleWriteError::Denied("ts-config"));
    }
    if !is_role_name(role) {
        return Err(RoleWriteError::BadName(role.to_string()));
    }
    if tenant.is_empty() {
        return Err(RoleWriteError::NoTenant);
    }
    let record = match properties {
        None => None,
        Some(properties) => {
            let mut ids: Vec<String> = Vec::new();
            for p in properties {
                let found = store
                    .datatype(cx, tenant, p)
                    .await
                    .map_err(store_err)?
                    .ok_or_else(|| RoleWriteError::NotAProperty(p.as_str().to_string()))?;
                // What a role's property must hold, where the role says.
                let wanted = match role {
                    KEY_SCHEME if found != DataType::String => Some("string"),
                    FORMATTER_URL if !matches!(found, DataType::String | DataType::Url) => {
                        Some("string or url")
                    }
                    _ => None,
                };
                if let Some(wanted) = wanted {
                    return Err(RoleWriteError::WrongDatatype {
                        role: role.to_string(),
                        property: p.as_str().to_string(),
                        found: found.id().to_string(),
                        wanted,
                    });
                }
                if !ids.iter().any(|i| i == p.as_str()) {
                    ids.push(p.as_str().to_string());
                }
            }
            Some(serde_json::json!({"kind": KIND, "name": role, "properties": ids}))
        }
    };
    let partition = store
        .partition(cx, tenant, "config")
        .await
        .map_err(store_err)?
        .ok_or_else(|| store_err(format!("no `config` partition for `{tenant}`")))?;
    let content = record.as_ref().map_or(Value::Null, Value::from_json);
    let draft = Draft {
        appended_at: now,
        payload_type: PAYLOAD_CONFIG.into(),
        key: Some(format!("{KIND}:{role}")),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(
            &content,
            &Value::text(reason),
            &Value::map(vec![(Value::text("actor"), Value::text(actor))]),
        )
        .map_err(store_err)?,
    };
    append_projected(store, pipeline, cx, partition, draft, Budget::NONE)
        .await
        .map_err(store_err)?;
    Ok(record)
}
