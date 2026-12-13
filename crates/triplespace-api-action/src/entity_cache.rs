//! The `e:` key of L1 (03 §12.1, §9.4; 0014 §4): an entity's composition, kept in Valkey
//! under the versions it was composed at, so that a read finds it without composing it
//! again from the graphs.
//!
//! - **What is kept** is [`Composed`]: the resolved entity in source form, its page
//!   fields, its cluster's canonical member and how it is held. Who may read it, the
//!   rewrite to the consumer's preferred form and the filtering by `props` and
//!   `languages` are worked out on every read, so one entry serves every reader and is
//!   keyed as the public form (0119 A5).
//! - **The key** is `c{epoch}:{tenant}:e:{id}:{gen}:-{vis epoch}:{ver}`, `{gen}` and
//!   `{ver}` naming the tenant's row and the shared view's, `{tenant gen}.{shared gen}`,
//!   either side empty where there is no such row, since what is served is composed from
//!   both (03 §9.3). A write, a hiding and an erasure each move one of them, so an old
//!   entry is never found again, and the purge queue's consumer deletes it
//!   ([`crate::l1_purge`]).
//! - **Written on a miss** by the read that composed it, for [`TTL`]; a read with no
//!   Valkey, or one that does not answer, composes as before (03 §9.8).
// not built yet (03 §9.4): single flight within a process and the lock key between
// servers, which a large entity's first reads after a write would want.

use std::time::Duration;

use scatter_wikibase_model::id::EntityId;
use triplespace_cache::key;

use crate::api::Ctx;
use crate::entity_json::Composed;
use crate::response::ApiError;

/// The `e:` key's TTL ceiling (03 §12.1).
pub const TTL: Duration = Duration::from_hours(24);

/// The `e:` key of an entity on `tenant` under `cache_epoch`, from its rows' versions and
/// the tenant's visibility epoch; `None` where neither the tenant nor the shared view has
/// a row, whose answer is not kept.
#[must_use]
pub fn key_of(
    cache_epoch: i64,
    tenant: &str,
    id: &str,
    versions: &[triplespace_projections::read::Version],
    visibility_epoch: i64,
) -> Option<String> {
    let row = |t: &str| versions.iter().find(|v| v.0 == t);
    let (own, shared) = (row(tenant), row(""));
    if own.is_none() && shared.is_none() {
        return None;
    }
    let part = |v: Option<&triplespace_projections::read::Version>, f: fn(&_) -> String| {
        v.map(f).unwrap_or_default()
    };
    let generation = format!(
        "{}.{}",
        part(own, |v| v.2.to_string()),
        part(shared, |v| v.2.to_string())
    );
    let version = format!(
        "{}.{}",
        part(own, |v| v.1.to_string()),
        part(shared, |v| v.1.to_string())
    );
    Some(key::cached(
        cache_epoch,
        Some(tenant),
        &format!(
            "e:{}:{generation}:-{visibility_epoch}:{version}",
            key::escape(id)
        ),
    ))
}

/// The tenant's visibility epoch (03 §9.4), 0 where none was bumped.
async fn visibility_epoch(ctx: &Ctx) -> Result<i64, ApiError> {
    let row = ctx
        .db()
        .query_opt(
            "SELECT epoch FROM ops.visibility_epoch WHERE tenant = $1",
            &[&ctx.tenant.slug],
        )
        .await
        .map_err(ApiError::internal)?;
    Ok(row.map_or(0, |r| r.get(0)))
}

/// The entity's composition: from L1 where it holds the entity at its current versions,
/// else composed from the graphs and kept there. `None` for an entity no graph holds.
///
/// # Errors
///
/// The database's.
pub async fn composed(ctx: &Ctx, id: &EntityId) -> Result<Option<Composed>, ApiError> {
    let l1 = ctx.app.l1();
    if !l1.configured() {
        return compose(ctx, id).await;
    }
    let versions = triplespace_projections::read::versions(
        ctx.db(),
        &ctx.tenant.slug,
        &[id.as_str().to_string()],
    )
    .await
    .map_err(ApiError::internal)?;
    let Some(rows) = versions.get(id.as_str()) else {
        return compose(ctx, id).await;
    };
    let vis = visibility_epoch(ctx).await?;
    let Some(k) = key_of(l1.epoch(), &ctx.tenant.slug, id.as_str(), rows, vis) else {
        return compose(ctx, id).await;
    };
    // Boxed: a Valkey command's future is large, and this one is held by every read's.
    if let Some(body) = Box::pin(l1.get(&k)).await
        && let Ok(kept) = serde_json::from_slice::<Composed>(&body)
    {
        return Ok(Some(kept));
    }
    let composed = compose(ctx, id).await?;
    if let Some(c) = &composed
        && let Ok(body) = serde_json::to_vec(c)
    {
        let _ = Box::pin(l1.set(&k, &body, TTL)).await;
    }
    Ok(composed)
}

/// The entity composed from the graphs.
async fn compose(ctx: &Ctx, id: &EntityId) -> Result<Option<Composed>, ApiError> {
    Ok(crate::edit::current_read(ctx, id)
        .await?
        .as_ref()
        .map(Composed::of))
}

#[cfg(test)]
mod tests {
    use super::key_of;

    // 03 §9.4, §12.1: the tenant, then the ID, the generations, the public form's
    // visibility epoch and the versions, of the tenant's row and the shared view's.
    #[test]
    fn keys_name_both_rows() {
        let own = ("lb".to_string(), 17, 0, 9);
        let shared = (String::new(), 20, 1, 9);
        assert_eq!(
            key_of(3, "lb", "Q42", &[own.clone(), shared.clone()], 2).as_deref(),
            Some("c3:lb:e:Q42:0.1:-2:17.20")
        );
        assert_eq!(
            key_of(3, "lb", "Q42", &[own], 0).as_deref(),
            Some("c3:lb:e:Q42:0.:-0:17.")
        );
        assert_eq!(
            key_of(3, "lb", "WDQ1", &[shared], 0).as_deref(),
            Some("c3:lb:e:WDQ1:.1:-0:.20")
        );
        assert_eq!(key_of(3, "lb", "Q42", &[], 0), None);
    }
}
