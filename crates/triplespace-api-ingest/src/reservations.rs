//! Entity IDs reserved for a signed create (07 §5.4; 0024 A33, A34).
//!
//! A signature covers the content of the record it signs, the entity's ID included, so a
//! client that signs a create must know the ID first. [`reserve`] mints IDs from the
//! tenant's ordinary sequence and holds each for the account in `ops.entity_reservation`;
//! [`take`] gives one up to a create, in the create's unit of work, so that a create
//! that fails keeps its reservation and two creates cannot use one. A reservation that
//! lapses is deleted by the next [`reserve`] in the tenant; its ID is never minted again.

use std::time::{Duration, SystemTime};

use scatter_ingest::IngestError;
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_log_postgres::PgClient;
use scatter_projection::Backend as _;
use scatter_wikibase_model::id::EntityId;
use triplespace_projections::PgCx;

use crate::PgIngest;

/// The most IDs one call reserves.
pub const MAX_COUNT: usize = 50;

/// The most unused reservations an account holds in a tenant, so that an account cannot
/// run the sequence away.
pub const MAX_HELD: usize = 500;

/// Why IDs were not reserved.
#[derive(Debug, thiserror::Error)]
pub enum ReservationError {
    /// The type has no numbered IDs.
    #[error("entities of type {0} have no numbered IDs")]
    Type(String),
    /// The count is zero or above [`MAX_COUNT`].
    #[error("between 1 and {MAX_COUNT} IDs are reserved at once")]
    Count,
    /// The account would hold more than [`MAX_HELD`] unused reservations.
    #[error("the account already holds {0} unused reservations, and may hold {MAX_HELD}")]
    TooMany(usize),
    /// The store's failure.
    #[error("{0}")]
    Store(String),
}

fn store<E: std::fmt::Display>(e: E) -> ReservationError {
    ReservationError::Store(e.to_string())
}

/// Reserves `count` IDs of `entity_type` (`item` or `property`) for `actor`, until
/// `now + ttl`.
///
/// # Errors
///
/// [`ReservationError`].
pub async fn reserve(
    ingest: &PgIngest,
    tenant: &str,
    actor: &str,
    entity_type: &str,
    count: usize,
    now: SystemTime,
    ttl: Duration,
) -> Result<Vec<EntityId>, ReservationError> {
    let letter = match entity_type {
        "item" => 'Q',
        "property" => 'P',
        other => return Err(ReservationError::Type(other.to_owned())),
    };
    if count == 0 || count > MAX_COUNT {
        return Err(ReservationError::Count);
    }
    let mut cx = ingest.begin().await.map_err(store)?;
    let reserved = fill(
        ingest,
        &mut cx,
        tenant,
        actor,
        entity_type,
        letter,
        count,
        now,
        ttl,
    )
    .await;
    match reserved {
        Ok(ids) => {
            ingest.commit(cx).await.map_err(store)?;
            Ok(ids)
        }
        Err(e) => {
            let _ = ingest.rollback(cx).await;
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn fill(
    ingest: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    actor: &str,
    entity_type: &str,
    letter: char,
    count: usize,
    now: SystemTime,
    ttl: Duration,
) -> Result<Vec<EntityId>, ReservationError> {
    cx.execute(
        "DELETE FROM ops.entity_reservation WHERE tenant = $1 AND expires <= $2",
        &[&tenant, &now],
    )
    .await
    .map_err(store)?;
    let held: i64 = cx
        .query_one(
            "SELECT count(*) FROM ops.entity_reservation WHERE tenant = $1 AND actor_key = $2",
            &[&tenant, &actor],
        )
        .await
        .map_err(store)?
        .get(0);
    let held = usize::try_from(held).unwrap_or(usize::MAX);
    if held.saturating_add(count) > MAX_HELD {
        return Err(ReservationError::TooMany(held));
    }
    // Drawn under the lock that the adoption's start holds: it sees them, or they are above
    // the floors it raised (0035 §4).
    if let Some(local) = ingest.partition(cx, tenant, "local").await.map_err(store)? {
        ingest.lock_partition(cx, local).await.map_err(store)?;
    }
    let numbers = ingest
        .next_ids(cx, tenant, &Sequence::Entity(entity_type.to_owned()), count)
        .await
        .map_err(|e: IngestError| store(e))?;
    let expires = now + ttl;
    let mut ids = Vec::with_capacity(numbers.len());
    for n in numbers {
        let id = EntityId::parse(&format!("{letter}{n}")).map_err(store)?;
        cx.execute(
            "INSERT INTO ops.entity_reservation (tenant, entity_id, actor_key, created, expires)
             VALUES ($1, $2, $3, $4, $5)",
            &[&tenant, &id.as_str(), &actor, &now, &expires],
        )
        .await
        .map_err(store)?;
        ids.push(id);
    }
    Ok(ids)
}

/// The IDs reserved in `tenant` that have not lapsed: what an adoption finds given out
/// though no record has them (05 §7.4).
///
/// # Errors
///
/// The database's failure, or an ID that is none.
pub async fn held<C: PgClient>(
    db: &C,
    tenant: &str,
    now: SystemTime,
) -> Result<Vec<EntityId>, ReservationError> {
    db.query(
        "SELECT entity_id FROM ops.entity_reservation
         WHERE tenant = $1 AND expires > $2 ORDER BY entity_id",
        &[&tenant, &now],
    )
    .await
    .map_err(store)?
    .iter()
    .map(|r| EntityId::parse(r.get(0)).map_err(store))
    .collect()
}

/// Whether `actor` holds an unlapsed reservation of `id`: what a create asks before it
/// starts, to refuse early. [`take`] is what decides.
///
/// # Errors
///
/// The database's failure.
pub async fn holds<C: PgClient>(
    db: &C,
    tenant: &str,
    actor: &str,
    id: &EntityId,
    now: SystemTime,
) -> Result<bool, ReservationError> {
    let row = db
        .query_opt(
            "SELECT 1 FROM ops.entity_reservation
             WHERE tenant = $1 AND entity_id = $2 AND actor_key = $3 AND expires > $4",
            &[&tenant, &id.as_str(), &actor, &now],
        )
        .await
        .map_err(store)?;
    Ok(row.is_some())
}

/// Gives `actor`'s reservation of `id` up to the create being written in `cx`: `true`
/// where it held one that has not lapsed, which is now gone unless the unit of work rolls
/// back.
///
/// The lock the create is written under is taken first, and the time is read once it is
/// held: an adoption that starts holds it too, and counts the reservations that have not
/// lapsed by then ([`held`]; 05 §7.4). Taken before it, one that lapsed while the create
/// waited for the lock would be counted by neither.
///
/// # Errors
///
/// The database's failure.
// 0035 §4 (A23)
pub async fn take(
    ingest: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    actor: &str,
    id: &EntityId,
) -> Result<bool, ReservationError> {
    if let Some(local) = ingest.partition(cx, tenant, "local").await.map_err(store)? {
        ingest.lock_partition(cx, local).await.map_err(store)?;
    }
    let now = SystemTime::now();
    let taken = cx
        .execute(
            "DELETE FROM ops.entity_reservation
             WHERE tenant = $1 AND entity_id = $2 AND actor_key = $3 AND expires > $4",
            &[&tenant, &id.as_str(), &actor, &now],
        )
        .await
        .map_err(store)?;
    Ok(taken == 1)
}
