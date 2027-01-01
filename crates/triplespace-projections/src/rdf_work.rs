//! Queueing the RDF delta consumer's work (02 §6.2; 03 §4.11, §6.1).
//!
//! The delta consumer is a tier-3 consumer of composition: wherever composition writes or
//! removes an entity's row, or a read restriction changes what the public form holds, the
//! entity is queued for it here. The consumer itself renders, and so lives above this
//! crate, in `triplespace-rdf`.
//!
//! Work is queued only for a tenant whose stream is on, which is a row in
//! `ops.tenant_epoch` (0032 A15): an instance that serves no stream pays one index probe
//! per composition statement and nothing else. A shared row's work is queued under the
//! empty-string tenant, whose epoch row exists while any tenant's stream is on.
//!
//! A bulk or bootstrap load switches the queueing off for its duration ([`load_begins`])
//! and ends with a fill ([`load_ends`]), which records what every entity shows and begins
//! a new epoch (0032 A18): a load is a reload, and a delta for each of its entities is
//! work no consumer reads.
//!
//! The work key carries what the consumer needs beyond the entity: the transaction that
//! composed the change, which becomes `rdf_delta.txn`, so that the deltas of one edit are
//! one event (0032 A15), and the record that caused it.

use scatter_log_postgres::PgClient;

use crate::backend::PgCx;

/// The consumer's name in `ops.projection_work`.
pub const CONSUMER: &str = "rdf_delta";

/// The work key that asks for a fill of the tenant's graphs.
pub const FILL_KEY: &str = "0:*";

/// One queued change, as its work key names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The composing transaction.
    pub txn: i64,
    /// The entity, in source form.
    pub entity_id: String,
}

impl Change {
    /// Reads a work key, `{txn}:{entity ID}`. An entity ID may itself hold a colon (a
    /// keyed ID), so the key splits at the first.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        let (txn, id) = key.split_once(':')?;
        Some(Self {
            txn: txn.parse().ok()?,
            entity_id: id.to_string(),
        })
    }
}

/// Queues `ids` on `tenant` for the delta consumer, if the tenant's stream is on.
///
/// # Errors
///
/// The database's.
pub async fn queue(cx: &PgCx, tenant: &str, ids: &[&str]) -> Result<u64, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    cx.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         SELECT $1, $2, 0, 0, (pg_current_xact_id()::text::bigint)::text || ':' || id
           FROM unnest($3::text[]) id
          WHERE EXISTS (SELECT 1 FROM ops.tenant_epoch
                         WHERE tenant = $2 AND enabled AND NOT loading)",
        &[&CONSUMER, &tenant, &ids.to_vec()],
    )
    .await
    .map_err(|e| e.to_string())
}

/// Queues, for every stream that is on, the entities it holds with a link to one of `hosts`
/// or a host beneath one: what a change of the farm's blocklist shows or hides (06 §4.4).
/// The hosts linked to are walked by the `sitelink_host` index, one probe for each, so the
/// links themselves are read only under a host that matches.
///
/// # Errors
///
/// The database's.
// 0026 §3 (A18)
pub(crate) async fn queue_hosts(cx: &PgCx, hosts: &[String]) -> Result<u64, String> {
    if hosts.is_empty() {
        return Ok(0);
    }
    cx.execute(
        "WITH RECURSIVE streams AS (
           SELECT tenant FROM ops.tenant_epoch WHERE enabled AND NOT loading),
         linked (tenant, host) AS (
           SELECT s.tenant, (SELECT min(l.host) FROM view.sitelink l WHERE l.tenant = s.tenant)
             FROM streams s
           UNION ALL
           SELECT p.tenant, (SELECT min(l.host) FROM view.sitelink l
                              WHERE l.tenant = p.tenant AND l.host > p.host)
             FROM linked p WHERE p.host IS NOT NULL)
         INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         SELECT DISTINCT $1, l.tenant, 0, 0,
                (pg_current_xact_id()::text::bigint)::text || ':' || l.entity_id
           FROM linked p JOIN view.sitelink l ON l.tenant = p.tenant AND l.host = p.host
          WHERE EXISTS (SELECT 1 FROM unnest($2::text[]) d
                         WHERE p.host = d OR p.host LIKE '%.' || d)",
        &[&CONSUMER, &hosts],
    )
    .await
    .map_err(|e| crate::common::describe(&e))
}

/// Switches the stream's fill off for a load on `tenant` (0032 A18): until
/// [`load_ends`], no work is queued for the delta consumer and it stores nothing. A load
/// into the instance's own partitions (`""`) writes shared rows, which every tenant's
/// stream reads, so it switches every stream off; a tenant's load switches its own.
/// Returns how many streams were switched off: none where no stream is on.
///
/// # Errors
///
/// The database's.
pub async fn load_begins<C: PgClient>(client: &C, tenant: &str) -> Result<u64, String> {
    client
        .execute(
            "UPDATE ops.tenant_epoch
                SET loading = true, filled = false, fill_at = NULL, fill_start = NULL
              WHERE enabled AND ($1 = '' OR tenant = $1)",
            &[&tenant],
        )
        .await
        .map_err(|e| e.to_string())
}

/// Begins a new epoch of the stream of `tenant`, if it is on and no load has it off: what
/// a `read` restriction on a namespace or on a graph does, in its unit of work, in place
/// of queueing every entity under it (09 §9.7; 0118 A11), and what one that reaches more
/// entities than a fill records at once does in place of withdrawing each (0126 A51). The
/// stream stops being served when this commits, since it is no longer filled; the fill
/// queued here then empties what the stream stored for the tenant, records what each of
/// its entities shows now, without deltas, and begins the epoch, as the end of a load
/// does ([`load_ends`]). A fill that was under way starts over. Returns whether a fill
/// was queued.
///
/// # Errors
///
/// The database's.
// 0118 §8 (A11, A29)
pub async fn refill(cx: &PgCx, tenant: &str) -> Result<bool, String> {
    let queued = cx
        .execute(
            "WITH begun AS (
               UPDATE ops.tenant_epoch
                  SET filled = false, fill_at = NULL, fill_start = NULL
                WHERE tenant = $1 AND enabled AND NOT loading
               RETURNING tenant)
             INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
             SELECT $2, tenant, 0, 0, $3 FROM begun",
            &[&tenant, &CONSUMER, &FILL_KEY],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    Ok(queued > 0)
}

/// Takes off the queue the work this transaction queued for an ID that names no entity,
/// on the tenant or shared: an erasure calls it after the clusters around an erased link
/// are worked out again, since the link's other end may be an ID no graph holds, and the
/// queue would keep that ID until a worker ran (03 §9.10; 0126 A14). Such an ID shows
/// nothing in the stream, so nothing is lost.
///
/// # Errors
///
/// The database's.
pub async fn unqueue_absent(cx: &PgCx, tenant: &str) -> Result<u64, String> {
    cx.execute(
        "DELETE FROM ops.projection_work w
          WHERE w.projection = $1 AND w.tenant = $2
            AND w.key LIKE (pg_current_xact_id()::text::bigint)::text || ':%'
            AND NOT EXISTS (
                SELECT 1 FROM view.entity e
                 WHERE e.tenant IN ($2, '')
                   AND e.id = substr(w.key, strpos(w.key, ':') + 1))",
        &[&CONSUMER, &tenant],
    )
    .await
    .map_err(|e| crate::common::describe(&e))
}

/// Ends what [`load_begins`] began, whether the load finished or failed: each stream it
/// switched off is switched on again with a fill queued, which records what the graphs
/// show now, without deltas, and begins a new epoch (0032 A18). Returns the streams.
///
/// # Errors
///
/// The database's.
pub async fn load_ends<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<String>, String> {
    let rows = client
        .query(
            "WITH ended AS (
               UPDATE ops.tenant_epoch SET loading = false
                WHERE loading AND ($1 = '' OR tenant = $1)
               RETURNING tenant),
             queued AS (
               INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
               SELECT $2, tenant, 0, 0, $3 FROM ended)
             SELECT tenant FROM ended ORDER BY tenant",
            &[&tenant, &CONSUMER, &FILL_KEY],
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 03 §4.11: the work key carries the composing transaction and the entity.
    #[test]
    fn a_work_key_names_the_transaction_and_the_entity() {
        assert_eq!(
            Change::parse("731:WDQ42"),
            Some(Change {
                txn: 731,
                entity_id: "WDQ42".into()
            })
        );
        assert_eq!(
            Change::parse("9:domain:example.org").unwrap().entity_id,
            "domain:example.org"
        );
        assert_eq!(Change::parse("WDQ42"), None);
    }
}
