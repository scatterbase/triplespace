//! The narrow reads of `log.record` that other crates make: the highest revision ID of a
//! key, the newest header of a key, the records with a page or a revision ID in a span, the
//! keys in a range, the keys erased, the page ID a key carries, a leaf, the times of records,
//! the records whose key has a prefix, the records lost (22 §1.2 rule 13; 0006 A62).
//!
//! Each checks the partition's hash function in the statement that reads, as the log
//! store's own reads do (01 §1.2; 0006 A61): the registry's row is the statement's root
//! and the record is joined to it, so a partition whose row names a function this release
//! does not compute is refused whether or not the read finds a record, at no further round
//! trip. Most of these hash nothing themselves; they are refused all the same, so that the
//! rule reads without exception.
//!
//! [`Slice`] is the one read that another crate's statement holds as a part: the rows of
//! some partitions' records, for a statement that sets them against `view`. It is a type,
//! not text (22 §1.2 rule 13; 0129 §1): the statement is given to [`Slice::query`], which
//! alone runs it, on the registry's rows of the partitions the slice names, and checks
//! each one's hash function whether or not the statement found a record in it.

use std::collections::{BTreeMap, BTreeSet};

use scatter_log::body::CONTENT;
use scatter_log::hash::Hash;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::{Lost, StoreError};

use crate::client::PgClient;
use crate::ids::{from_db, partition_to_db, to_db};
use crate::log::{computes, record_from};
use crate::storage_error;

/// Checks the hash function on each row, whose first two columns are the partition's name
/// and function, and keeps the rows that found something: those `found` holds of.
fn checked(
    rows: Vec<tokio_postgres::Row>,
    found: impl Fn(&tokio_postgres::Row) -> bool,
) -> Result<Vec<tokio_postgres::Row>, StoreError> {
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        computes(r.get(0), r.get(1))?;
        if found(&r) {
            out.push(r);
        }
    }
    Ok(out)
}

/// Whether column `i`, a `bigint`, is not null.
fn int(i: usize) -> impl Fn(&tokio_postgres::Row) -> bool {
    move |r| r.get::<_, Option<i64>>(i).is_some()
}

/// Whether column `i`, a `text`, is not null.
fn text(i: usize) -> impl Fn(&tokio_postgres::Row) -> bool {
    move |r| r.get::<_, Option<String>>(i).is_some()
}

async fn query<C: PgClient>(
    client: &C,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<Vec<tokio_postgres::Row>, StoreError> {
    client
        .query(sql, params)
        .await
        .map_err(|e| storage_error(&e))
}

/// The highest revision ID any record under `key` claims in the partition.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn highest_revid<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
) -> Result<Option<u64>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, (SELECT max(r.revid) FROM log.record r
                                  WHERE r.partition = $1 AND r.key = $2)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &key],
    )
    .await?;
    checked(rows, int(2))?
        .first()
        .map(|r| from_db(r.get(2)))
        .transpose()
}

/// [`highest_revid`] for several keys: each key that claims one, with the highest.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn highest_revids<C: PgClient>(
    client: &C,
    partition: u64,
    keys: &[String],
) -> Result<BTreeMap<String, u64>, StoreError> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = query(
        client,
        "SELECT p.name, p.hash, m.key, m.revid FROM log.partition p
           LEFT JOIN (SELECT key, max(revid) AS revid FROM log.record
                       WHERE partition = $1 AND key = ANY($2) AND revid IS NOT NULL
                       GROUP BY key) m ON true
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &keys],
    )
    .await?;
    checked(rows, text(2))?
        .iter()
        .map(|r| Ok((r.get::<_, String>(2), from_db(r.get(3))?)))
        .collect()
}

/// The offset and header of the newest record under `key` in the partition.
///
/// # Errors
///
/// The database's, a header that does not decode, or a hash function this release does
/// not compute.
pub async fn latest_header<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
) -> Result<Option<(u64, Header)>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.header FROM log.partition p
           LEFT JOIN LATERAL (SELECT \"offset\", header FROM log.record
                               WHERE partition = $1 AND key = $2
                               ORDER BY \"offset\" DESC LIMIT 1) r ON true
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &key],
    )
    .await?;
    match checked(rows, int(2))?.first() {
        Some(r) => Ok(Some((from_db(r.get(2))?, Header::decode(r.get(3))?))),
        None => Ok(None),
    }
}

/// [`latest_header`] for several keys: each key that has a record, with its newest.
///
/// # Errors
///
/// The database's, a header that does not decode, or a hash function this release does
/// not compute.
pub async fn latest_headers<C: PgClient>(
    client: &C,
    partition: u64,
    keys: &[String],
) -> Result<BTreeMap<String, (u64, Header)>, StoreError> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.key, r.\"offset\", r.header FROM log.partition p
           LEFT JOIN (SELECT k.key, n.\"offset\", n.header FROM unnest($2::text[]) AS k(key)
                       CROSS JOIN LATERAL (SELECT \"offset\", header FROM log.record
                                            WHERE partition = $1 AND key = k.key
                                            ORDER BY \"offset\" DESC LIMIT 1) n) r ON true
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &keys],
    )
    .await?;
    checked(rows, text(2))?
        .iter()
        .map(|r| {
            Ok((
                r.get::<_, String>(2),
                (from_db(r.get(3))?, Header::decode(r.get(4))?),
            ))
        })
        .collect()
}

/// The offsets of `key`'s records with these revision IDs, by revision ID: what
/// [`crate::log::offset_of_revid`] answers for one. It reads the key's history, since no
/// index has the revision ID.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn offsets_of_revids<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
    revids: &[u64],
) -> Result<BTreeMap<u64, u64>, StoreError> {
    if revids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let revids: Vec<i64> = revids.iter().map(|&r| to_db(r)).collect::<Result<_, _>>()?;
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.revid, r.\"offset\" FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND r.key = $2 AND r.revid = ANY($3)
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &key, &revids],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| Ok((from_db(r.get(2))?, from_db(r.get(3))?)))
        .collect()
}

/// A record's offset, and the page ID and the revision ID its header has.
pub type Numbers = (u64, Option<u64>, Option<u64>);

/// The records at offset `from` of the partition or after it whose page ID is above
/// `pages.0` and at most `pages.1`, or whose revision ID is in `revisions` likewise, in
/// offset order. No index has either number, so it reads the partition from `from` on.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn numbered<C: PgClient>(
    client: &C,
    partition: u64,
    from: u64,
    pages: (u64, u64),
    revisions: (u64, u64),
) -> Result<Vec<Numbers>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.page_id, r.revid FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND r.\"offset\" >= $2
                AND ((r.page_id > $3 AND r.page_id <= $4) OR (r.revid > $5 AND r.revid <= $6))
          WHERE p.partition = $1 ORDER BY r.\"offset\"",
        &[
            &partition_to_db(partition),
            &to_db(from)?,
            &to_db(pages.0)?,
            &to_db(pages.1)?,
            &to_db(revisions.0)?,
            &to_db(revisions.1)?,
        ],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| {
            let id = |i| r.get::<_, Option<i64>>(i).map(from_db).transpose();
            Ok((from_db(r.get(2))?, id(3)?, id(4)?))
        })
        .collect()
}

/// The offset of the newest record under `key` in the partition, where none of the records
/// under it has its content part any more and one of them is of a type in `payloads`. A page
/// or a thread was then erased whole; an entity may have lost its change sets one at a time,
/// which this does not tell. A key that has records of other types alone, and one that has
/// none, was not. The first record found that has its content answers for a key that
/// stands, so a long history costs no more than a short one.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn erased_whole<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
    payloads: &[&str],
) -> Result<Option<u64>, StoreError> {
    let content = crate::log::erased_mask([CONTENT]);
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\" FROM log.partition p
           LEFT JOIN LATERAL (SELECT \"offset\" FROM log.record
                               WHERE partition = $1 AND key = $2
                               ORDER BY \"offset\" DESC LIMIT 1) r
             ON NOT EXISTS (SELECT 1 FROM log.record
                             WHERE partition = $1 AND key = $2 AND erased & $3 = 0)
            AND EXISTS (SELECT 1 FROM log.record
                         WHERE partition = $1 AND key = $2 AND payload_type = ANY($4))
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &key, &content, &payloads],
    )
    .await?;
    checked(rows, int(2))?
        .first()
        .map(|r| from_db(r.get(2)))
        .transpose()
}

/// Whether a record of the payload type that was appended within one of `spans`, each from
/// a time (µs since the epoch) to another with both included, has lost its content part.
/// It reads the whole partition where none has, as no index tells the erased.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn erased_within<C: PgClient>(
    client: &C,
    partition: u64,
    payload: &str,
    spans: &[(u64, u64)],
) -> Result<bool, StoreError> {
    let mut bounds = (Vec::new(), Vec::new());
    for (from, to) in spans {
        bounds.0.push(to_db(*from)?);
        bounds.1.push(to_db(*to)?);
    }
    let content = crate::log::erased_mask([CONTENT]);
    let rows = query(
        client,
        "SELECT p.name, p.hash, (SELECT r.\"offset\" FROM log.record r
                                  WHERE r.partition = $1 AND r.payload_type = $2 AND r.erased & $5 <> 0
                                    AND EXISTS (SELECT FROM unnest($3::bigint[], $4::bigint[]) AS s(a, b)
                                                 WHERE r.appended_at BETWEEN s.a AND s.b) LIMIT 1)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &payload, &bounds.0, &bounds.1, &content],
    )
    .await?;
    Ok(!checked(rows, int(2))?.is_empty())
}

/// The records lost from the partition (01 §8.3; 0006 A82): the offsets below its head that
/// hold no record; `None` where there are none. The caller asks of a partition whose history
/// is `full` alone, since a compaction leaves such offsets in one that is `latest`, and goes
/// by the signed record that registers it, which the registry's row only repeats (01 §8.1;
/// 0006 A83). A partition that is whole is counted, on its primary key's index where the
/// table has been vacuumed, and one that is not is read through once more for where the gaps
/// are. A statement sees an append whole or not at all, so one that commits meanwhile is no
/// gap.
///
/// # Errors
///
/// The database's, a hash function this release does not compute, or a partition none of
/// whose records this login may read.
pub async fn lost<C: PgClient>(client: &C, partition: u64) -> Result<Option<Lost>, StoreError> {
    let id = partition_to_db(partition);
    let rows = query(
        client,
        "SELECT p.name, p.hash, p.tenant, p.next_offset,
                (SELECT count(*) FROM log.record r
                  WHERE r.partition = $1 AND r.\"offset\" < p.next_offset)
           FROM log.partition p WHERE p.partition = $1",
        &[&id],
    )
    .await?;
    let rows = checked(rows, |r| r.get::<_, i64>(3) != r.get::<_, i64>(4))?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    readable(client, partition).await?;
    let size: i64 = row.get(3);
    let gaps = query(
        client,
        "WITH held AS (
           SELECT \"offset\" AS at,
                  lag(\"offset\", 1, -1::bigint) OVER (ORDER BY \"offset\") AS before
             FROM log.record WHERE partition = $1 AND \"offset\" < $2)
         SELECT before + 1, at FROM held WHERE at > before + 1
         UNION ALL
         SELECT coalesce(max(at), -1) + 1, $2 FROM held HAVING coalesce(max(at), -1) + 1 < $2
         ORDER BY 1",
        &[&id, &size],
    )
    .await?;
    let run = |r: &tokio_postgres::Row| Ok(from_db(r.get(0))?..from_db(r.get(1))?);
    Ok(Some(Lost {
        partition: Some(partition),
        tenant: row.get(2),
        name: row.get(0),
        runs: gaps.iter().map(run).collect::<Result<_, StoreError>>()?,
    }))
}

/// Whether any of the records [`lost`] would name is at offset `from` or after it. The caller
/// asks, as there, of a partition whose history is `full` alone. What is before `from` is not
/// read.
///
/// # Errors
///
/// As [`lost`].
pub async fn lost_since<C: PgClient>(
    client: &C,
    partition: u64,
    from: u64,
) -> Result<bool, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, p.next_offset - $2::bigint,
                (SELECT count(*) FROM log.record r
                  WHERE r.partition = $1 AND r.\"offset\" >= $2 AND r.\"offset\" < p.next_offset)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &to_db(from)?],
    )
    .await?;
    let lacks = checked(rows, |r| r.get::<_, i64>(2) > r.get::<_, i64>(3))?;
    if lacks.is_empty() {
        return Ok(false);
    }
    readable(client, partition).await?;
    Ok(true)
}

/// How many of the partition's records, from its first on, are known to have been appended by
/// `time` (µs since the epoch), whether or not each is still there: those up to the last that
/// is left and says so, since a partition's times follow its offsets (0013 A136), and those
/// that a checkpoint written by then covers. What a later one may have been is not known, so
/// with [`lost_since`] it tells whether anything appended after `time` may be lost.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn appended_by<C: PgClient>(
    client: &C,
    partition: u64,
    time: u64,
) -> Result<u64, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash,
                greatest((SELECT r.\"offset\" + 1 FROM log.record r
                           WHERE r.partition = $1 AND r.appended_at <= $2
                           ORDER BY r.\"offset\" DESC LIMIT 1),
                         (SELECT max(c.tree_size) FROM log.checkpoint c
                           WHERE c.partition = $1
                             AND extract(epoch FROM c.written_at) * 1000000 <= $2::bigint),
                         0)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &to_db(time)?],
    )
    .await?;
    checked(rows, int(2))?
        .first()
        .map_or(Ok(0), |r| from_db(r.get(2)))
}

/// Refuses to judge a partition none of whose records are seen by a login that row-level
/// security applies to, as the accounts' are not by a public role's (03 §1.2): they are
/// there, or they are lost, and to this login both look the same.
///
/// # Errors
///
/// As above; the database's.
async fn readable<C: PgClient>(client: &C, partition: u64) -> Result<(), StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.tenant, current_user::text FROM log.partition p
          WHERE p.partition = $1 AND row_security_active('log.record')
            AND NOT EXISTS (SELECT 1 FROM log.record r WHERE r.partition = $1)",
        &[&partition_to_db(partition)],
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(());
    };
    let (name, tenant, user): (String, Option<String>, String) =
        (row.get(0), row.get(1), row.get(2));
    let of = tenant.map(|t| format!(" of `{t}`")).unwrap_or_default();
    Err(StoreError::Storage(format!(
        "whether `{name}`{of} has lost records cannot be told with the database login `{user}`, \
         which may not read them: use the login of the database's owner"
    )))
}

/// [`lost`], of the records at `offsets` alone, which are below the partition's head: one
/// lookup in the index each.
///
/// # Errors
///
/// As [`lost`].
pub async fn lost_among<C: PgClient>(
    client: &C,
    partition: u64,
    offsets: &[u64],
) -> Result<Option<Lost>, StoreError> {
    let offsets = offsets
        .iter()
        .map(|o| to_db(*o))
        .collect::<Result<Vec<i64>, _>>()?;
    let rows = query(
        client,
        "SELECT p.name, p.hash, x.at, p.tenant FROM log.partition p
           LEFT JOIN (SELECT DISTINCT o.at FROM unnest($2::bigint[]) AS o(at)
                       WHERE NOT EXISTS (SELECT 1 FROM log.record r
                                          WHERE r.partition = $1 AND r.\"offset\" = o.at)) x
             ON true
          WHERE p.partition = $1 ORDER BY x.at",
        &[&partition_to_db(partition), &offsets],
    )
    .await?;
    let rows = checked(rows, int(2))?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    readable(client, partition).await?;
    let mut runs = Vec::new();
    for r in &rows {
        Lost::extend(&mut runs, from_db(r.get(2))?);
    }
    Ok(Some(Lost {
        partition: Some(partition),
        tenant: first.get(3),
        name: first.get(0),
        runs,
    }))
}

/// Whether a record of the payload type is at offset `from` of the partition or after it.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn appended_since<C: PgClient>(
    client: &C,
    partition: u64,
    payload: &str,
    from: u64,
) -> Result<bool, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, (SELECT \"offset\" FROM log.record
                                  WHERE partition = $1 AND \"offset\" >= $3 AND payload_type = $2
                                  ORDER BY \"offset\" LIMIT 1)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &payload, &to_db(from)?],
    )
    .await?;
    Ok(!checked(rows, int(2))?.is_empty())
}

/// The records of the payload type at offset `from` of the partition or after it, in offset
/// order: what a reader of a view that has read the partition up to `from` does not find
/// there.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn of_payload_from<C: PgClient>(
    client: &C,
    partition: u64,
    payload: &str,
    from: u64,
) -> Result<Vec<Record>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.header, r.body FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND r.\"offset\" >= $3 AND r.payload_type = $2
          WHERE p.partition = $1 ORDER BY r.\"offset\"",
        &[&partition_to_db(partition), &payload, &to_db(from)?],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| record_from(r.get(3), r.get(4)))
        .collect()
}

/// The first `most` records of any of the payload types at offset `from` of the partition or
/// after it, in offset order: for a reader that goes through all of them a part at a time.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn first_of_payloads<C: PgClient>(
    client: &C,
    partition: u64,
    payloads: &[&str],
    from: u64,
    most: u32,
) -> Result<Vec<Record>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.header, r.body FROM log.partition p
           LEFT JOIN LATERAL (SELECT * FROM log.record
                               WHERE partition = $1 AND \"offset\" >= $3 AND payload_type = ANY($2)
                               ORDER BY \"offset\" LIMIT $4) r ON true
          WHERE p.partition = $1 ORDER BY r.\"offset\"",
        &[
            &partition_to_db(partition),
            &payloads,
            &to_db(from)?,
            &i64::from(most),
        ],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| record_from(r.get(3), r.get(4)))
        .collect()
}

/// The keys of the records at offsets `from` up to `to`, each once.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn keys_between<C: PgClient>(
    client: &C,
    partition: u64,
    from: u64,
    to: u64,
) -> Result<Vec<String>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, k.key FROM log.partition p
           LEFT JOIN (SELECT DISTINCT key FROM log.record
                       WHERE partition = $1 AND \"offset\" >= $2 AND \"offset\" < $3
                         AND key IS NOT NULL) k ON true
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &to_db(from)?, &to_db(to)?],
    )
    .await?;
    Ok(checked(rows, text(2))?.iter().map(|r| r.get(2)).collect())
}

/// Those of `keys` that have a record before `before`.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn keys_before<C: PgClient>(
    client: &C,
    partition: u64,
    keys: &[&str],
    before: u64,
) -> Result<BTreeSet<String>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, k.key FROM log.partition p
           LEFT JOIN (SELECT DISTINCT key FROM log.record
                       WHERE partition = $1 AND key = ANY($2) AND \"offset\" < $3) k ON true
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &keys, &to_db(before)?],
    )
    .await?;
    Ok(checked(rows, text(2))?.iter().map(|r| r.get(2)).collect())
}

/// The statement of [`page_id_of`] (`$1` the key, `$2` the tenant or null).
const PAGE_ID_OF: &str = "SELECT p.name, p.hash, x.page_id FROM log.partition p
           LEFT JOIN LATERAL (
             SELECT r.page_id FROM log.record r
              WHERE r.partition = p.partition AND r.key = $1 AND r.page_id IS NOT NULL
              LIMIT 1) x ON true
          WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL";

/// The statement of [`page_ids_of`] (`$1` the keys, `$2` the tenant or null).
const PAGE_IDS_OF: &str = "SELECT p.name, p.hash, x.key, x.page_id FROM log.partition p
           LEFT JOIN LATERAL (
             SELECT r.key, r.page_id FROM log.record r
              WHERE r.partition = p.partition AND r.key = ANY($1) AND r.page_id IS NOT NULL
              OFFSET 0) x ON true
          WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL";

/// The plans of the statements of [`page_id_of`] and [`page_ids_of`] for one key, each as
/// `EXPLAIN (ANALYZE)` prints it, for a test of which record tables they open
/// (0013 A109). The statements are not exported as text: one that reads `log.record` is
/// run by this module, which checks the hash function (22 §1.2 rule 13; 0129 §1).
///
/// # Errors
///
/// The database's.
pub async fn page_id_plans<C: PgClient>(
    client: &C,
    tenant: Option<&str>,
    key: &str,
) -> Result<[String; 2], StoreError> {
    const EXPLAIN: &str = "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF)";
    let lines = |rows: Vec<tokio_postgres::Row>| {
        rows.iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let one = query(client, &format!("{EXPLAIN} {PAGE_ID_OF}"), &[&key, &tenant]).await?;
    let keys = vec![key.to_owned()];
    let several = query(
        client,
        &format!("{EXPLAIN} {PAGE_IDS_OF}"),
        &[&keys, &tenant],
    )
    .await?;
    Ok([lines(one), lines(several)])
}

/// The page ID a key's records carry, among a tenant's partitions and the instance's
/// (none: the instance's alone). `log.record` is partitioned by `partition`: the lateral
/// read runs once for each of those partitions, with the partition as its parameter, so
/// only their record tables are opened, where a plain join opens every tenant's
/// (0013 A109).
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn page_id_of<C: PgClient>(
    client: &C,
    tenant: Option<&str>,
    key: &str,
) -> Result<Option<u64>, StoreError> {
    let rows = query(client, PAGE_ID_OF, &[&key, &tenant]).await?;
    checked(rows, int(2))?
        .first()
        .map(|r| from_db(r.get(2)))
        .transpose()
}

/// [`page_id_of`] for several keys: each key with a page ID it carries.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn page_ids_of<C: PgClient>(
    client: &C,
    tenant: Option<&str>,
    keys: &[String],
) -> Result<BTreeMap<String, u64>, StoreError> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = query(client, PAGE_IDS_OF, &[&keys, &tenant]).await?;
    let mut out = BTreeMap::new();
    for r in checked(rows, text(2))? {
        let key: String = r.get(2);
        if let std::collections::btree_map::Entry::Vacant(e) = out.entry(key) {
            e.insert(from_db(r.get(3))?);
        }
    }
    Ok(out)
}

/// The Merkle leaf of the record at an offset, while its row stands.
///
/// # Errors
///
/// The database's, a leaf that is not 32 bytes, or a hash function this release does not
/// compute.
pub async fn leaf_at<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
) -> Result<Option<Hash>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.leaf FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND r.\"offset\" = $2
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &to_db(offset)?],
    )
    .await?;
    checked(rows, |r| r.get::<_, Option<&[u8]>>(2).is_some())?
        .first()
        .map(|r| {
            let leaf: &[u8] = r.get(2);
            Hash::try_from(leaf).map_err(|_| StoreError::Corrupt("leaf".into()))
        })
        .transpose()
}

/// When the record at each of some offsets was appended, in µs since the epoch (01 §1.3). An
/// offset with no row is left out.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn times_at<C: PgClient>(
    client: &C,
    partition: u64,
    offsets: &[u64],
) -> Result<BTreeMap<u64, u64>, StoreError> {
    let offsets: Vec<i64> = offsets
        .iter()
        .map(|o| to_db(*o))
        .collect::<Result<_, _>>()?;
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.appended_at FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND r.\"offset\" = ANY($2)
          WHERE p.partition = $1",
        &[&partition_to_db(partition), &offsets],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| Ok((from_db(r.get(2))?, from_db(r.get(3))?)))
        .collect()
}

/// The records whose key starts with `prefix`, in offset order, each with its leaf.
///
/// # Errors
///
/// The database's, a record that does not decode, or a hash function this release does
/// not compute.
pub async fn by_key_prefix<C: PgClient>(
    client: &C,
    partition: u64,
    prefix: &str,
) -> Result<Vec<(u64, Record, Hash)>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash, r.\"offset\", r.header, r.body, r.leaf FROM log.partition p
           LEFT JOIN log.record r ON r.partition = $1 AND starts_with(r.key, $2)
          WHERE p.partition = $1
          ORDER BY r.\"offset\"",
        &[&partition_to_db(partition), &prefix],
    )
    .await?;
    checked(rows, int(2))?
        .iter()
        .map(|r| {
            let leaf: &[u8] = r.get(5);
            Ok((
                from_db(r.get(2))?,
                record_from(r.get(3), r.get(4))?,
                Hash::try_from(leaf).map_err(|_| StoreError::Corrupt("leaf".into()))?,
            ))
        })
        .collect()
}

/// The highest number among the keys that are `prefix` and then a number of up to 18
/// digits (`login:7`): what a sequence that mints such keys must move past.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn highest_numbered<C: PgClient>(
    client: &C,
    partition: u64,
    prefix: &str,
) -> Result<Option<u64>, StoreError> {
    let rows = query(
        client,
        "SELECT p.name, p.hash,
                (SELECT max(substring(r.key from length($2) + 1)::bigint) FROM log.record r
                  WHERE r.partition = $1 AND starts_with(r.key, $2)
                    AND substring(r.key from length($2) + 1) ~ '^[0-9]{1,18}$')
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &prefix],
    )
    .await?;
    checked(rows, int(2))?
        .first()
        .map(|r| from_db(r.get(2)))
        .transpose()
}

/// The rows of some partitions' records, as a part of another crate's statement (22 §1.2
/// rule 13; 0129 §1): each record's `partition`, `"offset"`, `payload_type`, `key`,
/// `page_id` and `body`, its canonical bytes.
///
/// It is not text. It has no `Display`, `Deref` or `AsRef<str>`, and nothing returns its
/// SQL: a statement holds it only inside [`Slice::query`], which runs the statement and
/// checks the hash function of every partition the slice names (01 §1.2; 0006 A62). So a
/// statement that reads `log.record` through a slice cannot be run without the check.
///
/// ```
/// use scatter_log::store::StoreError;
/// use scatter_log_postgres::PgClient;
/// use scatter_log_postgres::reads::Slice;
///
/// async fn keys<C: PgClient>(client: &C, records: Slice) -> Result<usize, StoreError> {
///     let rows = records
///         .query(client, |r| format!("SELECT r.partition, r.key FROM {r} r"), &[])
///         .await?;
///     Ok(rows.len())
/// }
/// ```
///
/// The same statement, built around the slice and run without it, does not compile:
///
/// ```compile_fail
/// use scatter_log::store::StoreError;
/// use scatter_log_postgres::PgClient;
/// use scatter_log_postgres::reads::Slice;
///
/// async fn keys<C: PgClient>(client: &C, records: Slice) -> Result<usize, StoreError> {
///     let rows = client
///         .query(&format!("SELECT r.partition, r.key FROM {records} r"), &[])
///         .await
///         .map_err(|e| StoreError::Storage(e.to_string()))?;
///     Ok(rows.len())
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slice {
    /// The number of the `bigint[]` parameter that names the partitions.
    partitions: usize,
    /// The parenthesized `SELECT` over `log.record`.
    records: String,
}

impl Slice {
    /// The index, in a row [`Slice::query`] returns, of the first column of the statement
    /// it ran: the partition's name and hash function come before it.
    pub const FIRST: usize = 2;

    /// The records of the partitions the statement's parameter `partitions` names (a
    /// `bigint[]`), at offsets from parameter `from` up to parameter `to` (each a `bigint`
    /// that may be null) or at those parameter `at` names (a `bigint[]` that may be null).
    /// Each argument is a parameter's number: `2` for `$2`.
    #[must_use]
    pub fn new(partitions: usize, from: usize, to: usize, at: usize) -> Self {
        Self {
            partitions,
            records: format!(
                "(SELECT r.partition, r.\"offset\", r.payload_type, r.key, r.page_id, r.body FROM log.record r
          WHERE r.partition = ANY(${partitions})
            AND (${from}::bigint IS NULL OR r.\"offset\" >= ${from})
            AND (${to}::bigint IS NULL OR r.\"offset\" < ${to})
            AND (${at}::bigint[] IS NULL OR r.\"offset\" = ANY(${at})))"
            ),
        }
    }

    /// Runs the statement `statement` writes around the slice, which it is given as the
    /// text to put after a `FROM` or `JOIN`, and returns the statement's rows. The
    /// statement must have a column named `partition`, the partition of the record a row
    /// is about, and `params` must hold the parameters the slice was made with.
    ///
    /// The statement runs as a part of one whose root is the registry: one row for each
    /// partition the slice names, joined to the statement's rows for it. Each partition's
    /// hash function is checked, so a partition whose row names a function this release
    /// does not compute is refused whether or not the statement found a record in it, as
    /// the other reads of this module are. A partition the registry does not hold has no
    /// record and gives no row.
    ///
    /// Each row returned leads with the partition's name and its hash function; the
    /// statement's own columns follow, from [`Slice::FIRST`]. The rows are in no order,
    /// whatever order the statement asks for.
    ///
    /// # Errors
    ///
    /// The database's, or a hash function this release does not compute.
    pub async fn query<C: PgClient>(
        &self,
        client: &C,
        statement: impl FnOnce(&str) -> String,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Result<Vec<tokio_postgres::Row>, StoreError> {
        let partitions = self.partitions;
        let statement = statement(&self.records);
        let sql = format!(
            "SELECT slice_p.name, slice_p.hash, slice_q.*,
                    slice_q.partition IS NOT NULL AS slice_found
               FROM log.partition slice_p
               LEFT JOIN ({statement}) slice_q ON slice_q.partition = slice_p.partition
              WHERE slice_p.partition = ANY(${partitions})"
        );
        let rows = query(client, &sql, params).await?;
        checked(rows, |r| r.get::<_, bool>(r.len() - 1))
    }
}
