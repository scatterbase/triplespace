//! The narrow reads of `log.record` that other crates make: the highest revision ID of a
//! key, the newest header of a key, the keys in a range, the page ID a key carries, a
//! leaf, the records whose key has a prefix (22 §1.2 rule 13; 0006 A62).
//!
//! Each checks the partition's hash function in the statement that reads, as the log
//! store's own reads do (01 §1.2; 0006 A61): the registry's row is the statement's root
//! and the record is joined to it, so a partition whose row names a function this release
//! does not compute is refused whether or not the read finds a record, at no further round
//! trip. Most of these hash nothing themselves; they are refused all the same, so that the
//! rule reads without exception.
//!
//! [`slice()`] is the one read that another crate's statement holds as a part: the rows of
//! some partitions' records, for a statement that sets them against `view`. That
//! statement joins the registry ([`crate::registry::join`]) for the rows' partitions and
//! hands each row's name and function to [`check_hash`].

use std::collections::{BTreeMap, BTreeSet};

use scatter_log::hash::Hash;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::StoreError;

use crate::client::PgClient;
use crate::ids::{from_db, partition_to_db, to_db};
use crate::log::{computes, record_from};
use crate::storage_error;

/// Refuses a partition whose registry row names a hash function this release does not
/// compute (01 §1.2): for a statement that reads records through [`slice()`] and has the
/// row's `name` and `hash` beside each.
///
/// # Errors
///
/// [`StoreError::Refused`] for any other function.
pub fn check_hash(name: &str, hash: &str) -> Result<(), StoreError> {
    computes(name, hash)
}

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

/// The statement of [`page_id_of`] (`$1` the key, `$2` the tenant or null), for a test of
/// its plan.
pub const PAGE_ID_OF: &str = "SELECT p.name, p.hash, x.page_id FROM log.partition p
           LEFT JOIN LATERAL (
             SELECT r.page_id FROM log.record r
              WHERE r.partition = p.partition AND r.key = $1 AND r.page_id IS NOT NULL
              LIMIT 1) x ON true
          WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL";

/// The statement of [`page_ids_of`] (`$1` the keys, `$2` the tenant or null).
pub const PAGE_IDS_OF: &str = "SELECT p.name, p.hash, x.key, x.page_id FROM log.partition p
           LEFT JOIN LATERAL (
             SELECT r.key, r.page_id FROM log.record r
              WHERE r.partition = p.partition AND r.key = ANY($1) AND r.page_id IS NOT NULL
              OFFSET 0) x ON true
          WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL";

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

/// The rows of some partitions' records, as a part of another crate's statement: each
/// record's `partition`, `"offset"`, `payload_type`, `key` and `page_id`, from the
/// partitions the `bigint[]` `partitions` names, at offsets from `from` up to `to` (each a
/// `bigint` that may be null) or at those the `bigint[]` `at` names (which may be null).
/// The statement joins the registry for each row's partition and passes its name and hash
/// function to [`check_hash`].
#[must_use]
pub fn slice(partitions: &str, from: &str, to: &str, at: &str) -> String {
    format!(
        "(SELECT r.partition, r.\"offset\", r.payload_type, r.key, r.page_id FROM log.record r
          WHERE r.partition = ANY({partitions})
            AND ({from}::bigint IS NULL OR r.\"offset\" >= {from})
            AND ({to}::bigint IS NULL OR r.\"offset\" < {to})
            AND ({at}::bigint[] IS NULL OR r.\"offset\" = ANY({at})))"
    )
}
