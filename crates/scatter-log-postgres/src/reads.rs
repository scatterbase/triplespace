//! The narrow reads of `log.record` that other crates make: the highest revision ID of a
//! key, the newest header of a key, the keys in a range, the keys erased, the page ID a key
//! carries, a leaf, the records whose key has a prefix (22 §1.2 rule 13; 0006 A62).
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
use scatter_log::store::StoreError;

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

/// Whether a record of the payload type that was appended at one of `times` (µs since the
/// epoch) has lost its content part. It reads the whole partition where none has, as no
/// index tells the erased.
///
/// # Errors
///
/// The database's, or a hash function this release does not compute.
pub async fn erased_at<C: PgClient>(
    client: &C,
    partition: u64,
    payload: &str,
    times: &[u64],
) -> Result<bool, StoreError> {
    let times = times
        .iter()
        .map(|t| to_db(*t))
        .collect::<Result<Vec<i64>, _>>()?;
    let content = crate::log::erased_mask([CONTENT]);
    let rows = query(
        client,
        "SELECT p.name, p.hash, (SELECT \"offset\" FROM log.record
                                  WHERE partition = $1 AND payload_type = $2 AND appended_at = ANY($3)
                                    AND erased & $4 <> 0 LIMIT 1)
           FROM log.partition p WHERE p.partition = $1",
        &[&partition_to_db(partition), &payload, &times, &content],
    )
    .await?;
    Ok(!checked(rows, int(2))?.is_empty())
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
