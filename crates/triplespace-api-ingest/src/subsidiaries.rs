//! Subsidiary accounts as their operator manages them (0024 §2; 07 §4.2, §4.4): creating
//! one, renaming it, and retiring and reactivating it. The one writer that
//! `/account/subsidiaries` and `Special:Account` share.
//!
//! A subsidiary is its actor records in the tenant's `actors` partition, kind `bot`, with
//! its operator (07 §4.1). Creating one appends its first record, attested by the
//! operator, which `list=logevents` shows as `newusers/create2`; a hand-made subsidiary is
//! never pending and holds no explicit group (07 §4.3). Renaming, retiring and
//! reactivating each append a new record that keeps the operator. Retiring also revokes
//! every key and every session opened with one (07 §4.4); reactivating only clears the
//! status, and the operator then issues a key.

use scatter_actors::actor::{ActorRecord, ActorStatus, UserName};
use scatter_actors::key::ActorKey;
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_ingest::write::append_projected;
use scatter_projection::{Budget, Pipeline};
use triplespace_accounts::{Secret, keys};
use triplespace_projections::PgCx;
use triplespace_projections::actors::payload;

use crate::PgIngest;
use crate::accounts::{CreateError, available, draft, release, store_error};

/// A subsidiary as its operator sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subsidiary {
    /// Its actor key.
    pub actor_key: String,
    /// Its current name.
    pub name: String,
    /// `active`, `retired` or `pending`.
    pub status: String,
    /// The groups it holds explicitly: `bot` is the bot flag (07 §4.3).
    pub groups: Vec<String>,
}

/// Why a subsidiary write was refused, beyond the name rules of [`CreateError`].
#[derive(Debug, thiserror::Error)]
pub enum SubsidiaryError {
    /// The name, or the store.
    #[error(transparent)]
    Create(#[from] CreateError),
    /// The operator holds `subsidiaries.max_per_account` subsidiaries already:
    /// `ts-subsidiary-limit`.
    #[error("an account may operate at most {0} subsidiaries")]
    Limit(i64),
    /// No subsidiary of the operator has that name: `ts-no-subsidiary`.
    #[error("you operate no subsidiary of that name")]
    NotFound,
    /// The subsidiary is retired, and the change needs it active: `ts-subsidiary-retired`.
    #[error("the subsidiary is retired")]
    Retired,
    /// The subsidiary is not retired: `ts-subsidiary-active`.
    #[error("the subsidiary is not retired")]
    NotRetired,
}

/// The operator's subsidiaries, by name, retired ones included.
///
/// # Errors
///
/// If the store fails.
pub async fn list<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    operator: &str,
) -> Result<Vec<Subsidiary>, CreateError> {
    let rows = triplespace_projections::queries::actors::operated_bots(client, tenant, operator)
        .await
        .map_err(store_error)?;
    Ok(rows
        .into_iter()
        .map(|(actor_key, name, status, groups)| Subsidiary {
            actor_key,
            name: name.unwrap_or_default(),
            status,
            groups,
        })
        .collect())
}

/// The operator's subsidiary named `name`.
///
/// # Errors
///
/// [`SubsidiaryError::NotFound`], or the store.
pub async fn find<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    operator: &str,
    name: &str,
) -> Result<Subsidiary, SubsidiaryError> {
    // The name asked for and each bot's name as recorded, in one key (0129 §2, A8).
    let key = UserName::normalize(name).key();
    list(client, tenant, operator)
        .await?
        .into_iter()
        .find(|s| UserName::normalize(&s.name).key() == key)
        .ok_or(SubsidiaryError::NotFound)
}

/// The tenant's `actors` partition.
async fn actors_of(store: &PgIngest, cx: &mut PgCx, tenant: &str) -> Result<u64, CreateError> {
    store
        .partition(cx, tenant, "actors")
        .await
        .map_err(store_error)?
        .ok_or_else(|| CreateError::Store(format!("`{tenant}` has no actors partition")))
}

/// Appends an actor record for the subsidiary with `name` and `status`, keeping its
/// operator.
#[allow(clippy::too_many_arguments)]
async fn append(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    key: &ActorKey,
    record: &ActorRecord,
    attested_by: &str,
    comment: &str,
    now: u64,
) -> Result<(), CreateError> {
    record
        .validate(key)
        .map_err(|e| CreateError::Store(format!("actor record: {e}")))?;
    let actors = actors_of(store, cx, tenant).await?;
    let mut d = draft(
        payload::ACTOR,
        &key.to_string(),
        &serde_json::to_value(record).map_err(store_error)?,
        comment,
        attested_by,
        now,
    )?;
    d.logid = Some(
        store
            .next_id(cx, tenant, &Sequence::Log)
            .await
            .map_err(store_error)?,
    );
    append_projected(store, pipeline, cx, actors, d, Budget::NONE)
        .await
        .map_err(store_error)?;
    Ok(())
}

/// Creates a subsidiary of `operator` in the caller's unit of work and returns its actor
/// key (07 §4.2). The name follows the rules of any hand-made name; the operator may hold
/// at most `limit` subsidiaries that are not retired. The caller checks that the operator
/// is a primary account holding `createaccount`.
///
/// # Errors
///
/// A [`SubsidiaryError`]; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn create(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    secret: &Secret,
    tenant: &str,
    name: &str,
    operator: &str,
    limit: i64,
    now: u64,
) -> Result<String, SubsidiaryError> {
    let held = list(cx.conn(), tenant, operator)
        .await?
        .iter()
        .filter(|s| s.status != ActorStatus::Retired.name())
        .count();
    if i64::try_from(held).unwrap_or(i64::MAX) >= limit {
        return Err(SubsidiaryError::Limit(limit));
    }
    // `subsidiaries.name_pattern` (07 §4.2) is not built yet: no pattern is required.
    let name = available(cx, secret, tenant, name, false).await?;
    let operator_key = ActorKey::parse(operator).map_err(|e| CreateError::Store(e.to_string()))?;
    let issuer = triplespace_projections::tenants::issuer_of(cx.conn(), tenant)
        .await
        .map_err(store_error)?
        .ok_or_else(|| CreateError::Store(format!("tenant `{tenant}` is not registered")))?;
    // The ID is drawn under the lock its record is written under (0035 §4, A20).
    let actors = actors_of(store, cx, tenant).await?;
    store
        .lock_partition(cx, actors)
        .await
        .map_err(store_error)?;
    let id = store
        .next_id(cx, tenant, &Sequence::User)
        .await
        .map_err(store_error)?;
    let key = ActorKey::numeric(&issuer, id);
    let record = ActorRecord::subsidiary(name.as_str(), operator_key);
    append(
        store,
        pipeline,
        cx,
        tenant,
        &key,
        &record,
        operator,
        "subsidiary created",
        now,
    )
    .await?;
    Ok(key.to_string())
}

/// What [`change`] does to a subsidiary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    /// Renames it; the old name is released and never reused.
    Rename(&'a str),
    /// Retires it and revokes its keys.
    Retire,
    /// Reactivates a retired one.
    Reactivate,
}

/// Renames, retires or reactivates the operator's subsidiary `name` in the caller's unit
/// of work (07 §4.4, §4.5). Returns the subsidiary as it now is.
///
/// # Errors
///
/// A [`SubsidiaryError`]; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn change(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    secret: &Secret,
    tenant: &str,
    operator: &str,
    name: &str,
    what: Change<'_>,
    now: u64,
) -> Result<Subsidiary, SubsidiaryError> {
    let mut sub = find(cx.conn(), tenant, operator, name).await?;
    let retired = sub.status == ActorStatus::Retired.name();
    let key = ActorKey::parse(&sub.actor_key).map_err(|e| CreateError::Store(e.to_string()))?;
    let operator_key = ActorKey::parse(operator).map_err(|e| CreateError::Store(e.to_string()))?;
    let status = match sub.status.as_str() {
        "pending" => ActorStatus::Pending,
        "retired" => ActorStatus::Retired,
        _ => ActorStatus::Active,
    };
    let (renamed, status, comment) = match what {
        Change::Rename(to) => {
            if retired {
                return Err(SubsidiaryError::Retired);
            }
            let to = available(cx, secret, tenant, to, false).await?;
            (Some(to), status, "subsidiary renamed")
        }
        Change::Retire => {
            if retired {
                return Err(SubsidiaryError::Retired);
            }
            for k in keys::list(cx.conn(), &sub.actor_key)
                .await
                .map_err(store_error)?
            {
                if k.revoked_at.is_none() {
                    keys::revoke(cx.conn(), &sub.actor_key, &k.key_id)
                        .await
                        .map_err(store_error)?;
                }
            }
            (None, ActorStatus::Retired, "subsidiary retired")
        }
        Change::Reactivate => {
            if !retired {
                return Err(SubsidiaryError::NotRetired);
            }
            (None, ActorStatus::Active, "subsidiary reactivated")
        }
    };
    // A rename writes the new name in its normal form; any other change keeps the name
    // as the row has it.
    let new_name = renamed.as_ref().map_or(sub.name.as_str(), UserName::as_str);
    let mut record = ActorRecord::subsidiary(new_name, operator_key);
    record.status = status;
    append(
        store, pipeline, cx, tenant, &key, &record, operator, comment, now,
    )
    .await?;
    if let Some(to) = renamed {
        let old = UserName::normalize(&sub.name);
        if to.key() != old.key() {
            release(cx, secret, tenant, &sub.actor_key, &old).await?;
        }
        sub.name = to.into_string();
    }
    sub.status = status.name().to_string();
    Ok(sub)
}
