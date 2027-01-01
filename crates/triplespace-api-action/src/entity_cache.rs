//! The `e:` key of L1 (03 §12.1, §9.4; 0014 §4): an entity's composition, kept in Valkey
//! under the versions it was composed at, so that a read finds it without composing it
//! again from the graphs.
//!
//! - **What is kept** is [`Composed`]: the resolved entity in source form, its page
//!   fields, its cluster's canonical member and how it is held. Who may read it, the
//!   rewrite to the consumer's preferred form and the filtering by `props` and
//!   `languages` are worked out on every read, so one entry serves every reader and is
//!   keyed as the public form (0119 A5).
//! - **The key** of an entity the tenant has a row of is
//!   `c{epoch}:{tenant}:e:{id}:{gen}:-{vis epoch}:{ver}`, `{gen}` and `{ver}` naming the
//!   tenant's row and the shared view's, `{tenant gen}.{shared gen}`, the second empty
//!   where there is no shared row, since what is served is composed from both (03 §9.3).
//! - **Shared where the tenant has no row.** A tenant with no row of its own for an entity
//!   reads the shared row (03 §7), so the entry is the shared view's, composed under the
//!   instance policy rather than the tenant's, and kept once for every such tenant under
//!   the shared key `c{epoch}::e:{id}:{gen}:-:{ver}`, of the shared row alone (03 §9.4;
//!   0018 §6). Who may read it is still decided per read, under the reader's tenant.
//! - A write, a hiding and an erasure each move a row's version or generation, so an old
//!   entry is never found again, and the purge queue's consumer deletes it
//!   ([`crate::l1_purge`]), shared or not.
//! - **Written on a miss** by the read that composed it, for [`TTL`]; a read with no
//!   Valkey, or one that does not answer, composes as before (03 §9.8).
//! - **Composed once.** Concurrent misses for one key in a process share one composition
//!   (single flight), and the one composing takes the lock key `lock:{key}` for
//!   [`crate::l1_entry::LOCK_TTL`], so that a server that finds it held waits for the entry the holder
//!   writes, rather than compose the same entity at once (03 §9.4). It waits no longer
//!   than the lock lasts, then composes; without Valkey the lock is skipped and single
//!   flight still holds (03 §9.8).
//!
//! implements 0119 §6 (A18), with [`triplespace_cache::epoch`], [`crate::term_cache`],
//! [`crate::l1_entry`], [`crate::l1_vis`], the threads' keys in [`crate::thread_view`], and
//! the REST provenance, change and suggestion routes.

use std::time::Duration;

use scatter_wikibase_model::id::EntityId;
use triplespace_cache::Key;
use triplespace_cache::key::{Generation, Hashed, Ver, Vis};

use crate::api::Ctx;
use crate::app::App;
use crate::entity_json::Composed;
use crate::response::ApiError;
use triplespace_projections::common::Partitions;

/// The `e:` key's TTL ceiling (03 §12.1).
pub const TTL: Duration = Duration::from_hours(24);

/// Where an entity read on a tenant is kept: its key, and the view it is composed under,
/// the tenant's or, where the tenant has no row of its own, the shared view (`""`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The `e:` key.
    pub key: Key,
    /// The tenant the entry is composed under: the reader's, or `""` for the shared view.
    pub view: String,
}

/// The `e:` key of an entity on `tenant` under `cache_epoch`, from its rows' versions and
/// the tenant's visibility epoch; `None` where neither the tenant nor the shared view has
/// a row, whose answer is not kept.
#[must_use]
pub fn key_of(
    cache_epoch: i64,
    tenant: &str,
    id: &EntityId,
    versions: &[triplespace_projections::read::Version],
    visibility_epoch: i64,
) -> Option<Key> {
    entry_of(cache_epoch, tenant, id, versions, visibility_epoch).map(|e| e.key)
}

/// [`key_of`], with the view the entry is composed under.
#[must_use]
pub fn entry_of(
    cache_epoch: i64,
    tenant: &str,
    id: &EntityId,
    versions: &[triplespace_projections::read::Version],
    visibility_epoch: i64,
) -> Option<Entry> {
    let row = |t: &str| versions.iter().find(|v| v.0 == t);
    let (own, shared) = (row(tenant), row(""));
    if own.is_none() || tenant.is_empty() {
        // The shared row stands for every tenant that has none of its own (03 §7).
        let s = shared?;
        return Some(Entry {
            key: Key::entity_shared(cache_epoch, id, &Generation::row(s.2), &Ver::row(s.1)),
            view: String::new(),
        });
    }
    let (generation, ver) = rows_on(tenant, versions);
    Some(Entry {
        key: Key::entity(
            cache_epoch,
            tenant,
            id,
            &generation,
            &Vis::public(visibility_epoch),
            &ver,
        ),
        view: tenant.to_string(),
    })
}

/// A tenant's `prov:` key about an entity (03 §12.1):
/// `c{epoch}:{tenant}:prov:{id}:{gen}:-{vis}:{ver}:{standing}`, `standing` hashing what
/// can change with no new version.
#[must_use]
pub fn provenance_key(
    cache_epoch: i64,
    tenant: &str,
    id: &EntityId,
    versions: &[triplespace_projections::read::Version],
    visibility_epoch: i64,
    standing: &Hashed,
) -> Key {
    let (generation, ver) = rows_on(tenant, versions);
    Key::provenance(
        cache_epoch,
        tenant,
        id,
        &generation,
        &Vis::public(visibility_epoch),
        &ver,
        standing,
    )
}

/// The `d:` key of a record of an entity's history (03 §12.1):
/// `c{epoch}:{tenant}:d:{partition}:{offset}:{id}:{gen}:-{vis}`, `{gen}` naming the tenant's
/// row and the shared view's, `{tenant}.{shared}`, as [`rows_on`] does. A record never
/// changes, so the key names no version; the generation moves on a hiding or an erasure
/// (03 §9.6), and the purge of `record:{partition}:{offset}` finds it. `{id}` is the entity
/// the change is asked about, whose read decision and generations the key was made under, so
/// that a record is never served under another entity's URL (0119 A10; 0118 §1).
#[must_use]
pub fn record_key(
    cache_epoch: i64,
    tenant: &str,
    record: (u64, u64),
    id: &EntityId,
    versions: &[triplespace_projections::read::Version],
    visibility_epoch: i64,
) -> Key {
    Key::diff(
        cache_epoch,
        tenant,
        record,
        id,
        &rows_on(tenant, versions).0,
        &Vis::public(visibility_epoch),
    )
}

/// The `{gen}` and `{ver}` of a tenant's key about an entity (03 §9.4): each names the
/// tenant's row and the shared view's, `{tenant}.{shared}`, either empty where there is no
/// such row. They are made here, from the read of the entity's versions, and nowhere else.
#[must_use]
pub fn rows_on(
    tenant: &str,
    versions: &[triplespace_projections::read::Version],
) -> (Generation, Ver) {
    let row = |t: &str| versions.iter().find(|v| v.0 == t);
    let (own, shared) = (row(tenant), row(""));
    (
        Generation::rows(own.map(|v| v.2), shared.map(|v| v.2)),
        Ver::rows(own.map(|v| v.1), shared.map(|v| v.1)),
    )
}

/// The tenant's visibility epoch (03 §9.4), 0 where none was bumped.
///
/// # Errors
///
/// The database's.
pub async fn visibility_epoch(db: &tokio_postgres::Client, tenant: &str) -> Result<i64, String> {
    let row = db
        .query_opt(
            "SELECT epoch FROM ops.visibility_epoch WHERE tenant = $1",
            &[&tenant],
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.map_or(0, |r| r.get(0)))
}

/// The entity's composition: from L1 where it holds the entity at its current versions,
/// else composed from the graphs and kept there. `None` for an entity no graph holds.
///
/// # Errors
///
/// The database's.
pub async fn composed(ctx: &Ctx, id: &EntityId) -> Result<Option<Composed>, ApiError> {
    composed_in(&ctx.app, ctx.db(), &ctx.reader(), &ctx.tenant.slug, id)
        .await
        .map_err(ApiError::internal)
}

/// [`composed`], for a caller with a connection and a tenant rather than an Action API
/// request: the REST routes.
///
/// # Errors
///
/// The database's.
pub async fn composed_in<R: Partitions>(
    app: &App,
    db: &tokio_postgres::Client,
    reader: &R,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Composed>, String> {
    let mut found = kept_in(app, db, reader, tenant, id).await?;
    if let Some(c) = &mut found {
        triplespace_projections::read::permitted(reader, tenant, &mut c.entity).await?;
    }
    Ok(found)
}

/// [`composed_in`], before the tenant's lists of hosts are applied.
async fn kept_in<R: Partitions>(
    app: &App,
    db: &tokio_postgres::Client,
    reader: &R,
    tenant: &str,
    id: &EntityId,
) -> Result<Option<Composed>, String> {
    let l1 = app.l1();
    if !l1.configured() {
        return compose(app, reader, tenant, id).await;
    }
    let versions =
        triplespace_projections::read::versions(db, tenant, &[id.as_str().to_string()]).await?;
    let Some(rows) = versions.get(id.as_str()) else {
        return compose(app, reader, tenant, id).await;
    };
    // The visibility epoch is in a tenant's key only: a shared key carries none (03 §9.4).
    let vis = if rows.iter().any(|v| v.0 == tenant) {
        visibility_epoch(db, tenant).await?
    } else {
        0
    };
    let Some(entry) = entry_of(l1.epoch(), tenant, id, rows, vis) else {
        return compose(app, reader, tenant, id).await;
    };
    crate::l1_entry::through(l1, app.entity_flights(), &entry.key, TTL, || {
        compose(app, reader, &entry.view, id)
    })
    .await
}

/// The entity composed from the graphs under `view`, the reader's tenant or `""` for the
/// shared view, before the tenant's lists of hosts are applied: an entry is kept for every
/// tenant that reads the shared row, and outlives a change of a list (06 §4.4).
async fn compose<R: Partitions>(
    app: &App,
    reader: &R,
    view: &str,
    id: &EntityId,
) -> Result<Option<Composed>, String> {
    Ok(
        triplespace_projections::read::held(reader, app.order(), view, id)
            .await?
            .as_ref()
            .map(Composed::of),
    )
}

#[cfg(test)]
mod tests {
    use super::{entry_of, key_of, record_key};
    use scatter_wikibase_model::id::EntityId;

    fn id(s: &str) -> EntityId {
        EntityId::parse(s).unwrap()
    }

    // 03 §9.4, §12.1: the tenant, then the ID, the generations, the public form's
    // visibility epoch and the versions, of the tenant's row and the shared view's.
    #[test]
    fn keys_name_both_rows() {
        let own = ("lb".to_string(), 17, 0, 9);
        let shared = (String::new(), 20, 1, 9);
        assert_eq!(
            key_of(3, "lb", &id("Q42"), &[own.clone(), shared.clone()], 2)
                .unwrap()
                .as_str(),
            "c3:lb:e:Q42:0.1:-2:17.20"
        );
        assert_eq!(
            key_of(3, "lb", &id("Q42"), &[own], 0).unwrap().as_str(),
            "c3:lb:e:Q42:0.:-0:17."
        );
        // 03 §7, §9.4: a tenant with no row of its own reads the shared row, kept once
        // for every such tenant under the shared key, composed under the shared view.
        let entry = entry_of(3, "lb", &id("WDQ1"), std::slice::from_ref(&shared), 4).unwrap();
        assert_eq!(entry.key.as_str(), "c3::e:WDQ1:1:-:20");
        assert_eq!(entry.view, "");
        assert_eq!(
            key_of(3, "other", &id("WDQ1"), &[shared], 0)
                .unwrap()
                .as_str(),
            "c3::e:WDQ1:1:-:20"
        );
        assert_eq!(key_of(3, "lb", &id("Q42"), &[], 0), None);
    }

    // 03 §12.1; 0119 A10: a record's `d:` key names the entity it is asked about, so two
    // entities whose generations agree never share an entry; and it still begins with the
    // record, so the purge of `record:{partition}:{offset}` (03 §9.6 step 2) finds it.
    #[test]
    fn a_record_key_names_its_entity() {
        let own = ("lb".to_string(), 17, 0, 9);
        let q1 = record_key(3, "lb", (12, 345), &id("Q1"), std::slice::from_ref(&own), 2);
        let q2 = record_key(3, "lb", (12, 345), &id("Q2"), std::slice::from_ref(&own), 2);
        assert_eq!(q1.as_str(), "c3:lb:d:12:345:Q1:0.:-2");
        assert_ne!(q1, q2);
        for k in [&q1, &q2] {
            assert!(
                triplespace_cache::key::purge_patterns(3, "record:12:345")
                    .iter()
                    .any(|p| triplespace_cache::key::matches(p, k.as_str())),
                "{k}"
            );
        }
    }
}
