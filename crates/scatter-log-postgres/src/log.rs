//! `LogStore` over `log.partition` and `log.record` (0013 §2–3).
//!
//! [`PgLog`] wraps either an owned [`Client`], in which case every mutating call runs in
//! a transaction of its own, or a borrowed [`Transaction`], in which case it joins the
//! caller's: that is how the write path appends a record and applies its projections
//! atomically (0013 §7). Reads run on whichever it holds.
//!
//! An append locks the partition ([`lock_partition`]), takes `next_offset`, inserts the
//! record and its Merkle nodes, and advances the offset; a rollback releases it, so
//! offsets stay gapless (0006 §3). The tree nodes an append completes, and the new root,
//! come from the partition's [`Frontier`], which a writer carries in a [`Frontiers`]
//! across the appends of one unit of work: loaded once per partition from the stored
//! nodes, checked against `next_offset` under the lock on every append, so the append
//! itself reads nothing back from `log.merkle_node`. The first append of a transaction also
//! settles the one time all its records take ([`time`]), after every record committed
//! before it. Erasure rewrites the body in place and marks the `erased` bitmask (bit *i* for
//! part *i* below 15; bit 15 for any part beyond). Compaction deletes the row; the leaf
//! stays in `log.merkle_node` (0006 A14).

use scatter_log::body::Body;
use scatter_log::hash::Hash;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::registry::HASH_SHA256;
use scatter_log::store::{
    Appended, Draft, Head, LogStore, Slot, StoreError, check_appendable, check_restorable,
};
use scatter_log::tree::{Frontier, Segments};
use tokio_postgres::{Client, Transaction};

use crate::check::{AppendPolicy, Appending, Unchecked};
use crate::client::PgClient;

use crate::ids::{from_db, partition_from_db, partition_to_db, record_table, to_db};
use crate::merkle;
use crate::partition::PartitionInfo;
use crate::storage_error;

/// The autovacuum settings of a record partition (0013 A104): vacuum and analyze after
/// 1% and 0.5% of its rows change, not Postgres's 20% and 10%, with a cost limit ten
/// times the default so that a vacuum of a mirror-sized partition finishes. Migration
/// `0003_record_autovacuum` gives existing partitions the same.
const RECORD_AUTOVACUUM: &str = "autovacuum_vacuum_scale_factor = 0.01, \
     autovacuum_vacuum_insert_scale_factor = 0.01, \
     autovacuum_analyze_scale_factor = 0.005, \
     autovacuum_vacuum_cost_limit = 2000";

/// The log over a client or a transaction. Its appends are judged by its policy:
/// [`Unchecked`] unless [`PgLog::with_policy`] gives another.
#[derive(Debug)]
pub struct PgLog<C> {
    client: C,
    frontiers: Frontiers,
    policy: std::sync::Arc<dyn AppendPolicy>,
}

/// The frontiers of the partitions a writer has appended to, by partition. One per unit
/// of work: a frontier is valid for as long as the writer holds the partition's row
/// lock, and [`Frontiers::load`] reloads one whose size disagrees with `next_offset`,
/// which is how an append after another writer's, or after a rollback, recovers.
#[derive(Debug, Default)]
pub struct Frontiers {
    by_partition: std::collections::HashMap<u64, Frontier>,
}

impl Frontiers {
    /// No frontiers yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The frontier of a partition at `size` leaves: the cached one when its size agrees,
    /// else read from the stored nodes.
    pub async fn load<C: PgClient>(
        &mut self,
        client: &C,
        partition: u64,
        size: u64,
    ) -> Result<&mut Frontier, StoreError> {
        let stale = self
            .by_partition
            .get(&partition)
            .is_none_or(|f| f.size() != size);
        if stale {
            let f = merkle::frontier(client, partition, size).await?;
            self.by_partition.insert(partition, f);
        }
        Ok(self
            .by_partition
            .get_mut(&partition)
            .expect("just inserted"))
    }

    /// Forgets a partition's frontier, as after a failed append.
    pub fn forget(&mut self, partition: u64) {
        self.by_partition.remove(&partition);
    }
}

impl<C> PgLog<C> {
    /// Wraps a client (every mutating call in its own transaction) or a borrowed
    /// transaction (joining it).
    pub fn new(client: C) -> Self {
        Self {
            client,
            frontiers: Frontiers::new(),
            policy: std::sync::Arc::new(Unchecked),
        }
    }

    /// The same log, its appends judged by `policy` (01 §1.4).
    #[must_use]
    pub fn with_policy(mut self, policy: std::sync::Arc<dyn AppendPolicy>) -> Self {
        self.policy = policy;
        self
    }

    /// The client or transaction.
    pub fn client(&self) -> &C {
        &self.client
    }

    /// Takes the client back.
    pub fn into_inner(self) -> C {
        self.client
    }
}

/// The bitmask of erased parts: bit *i* for part *i* below 15, bit 15 for any beyond.
#[must_use]
pub fn erased_mask(parts: impl IntoIterator<Item = usize>) -> i16 {
    let mut mask: u16 = 0;
    for p in parts {
        mask |= 1 << p.min(15);
    }
    #[allow(clippy::cast_possible_wrap)]
    {
        mask as i16
    }
}

/// Registers a partition with its registry row and creates its record table.
///
/// The table is made on its own and then attached to `log.record`, which locks `log.record`
/// against another change of its shape alone: transactions that read the log or append to it
/// are not waited for, and wait for nothing while the caller's is open (03 §2.1; 0013 A138).
/// `CREATE TABLE … PARTITION OF` would take the parent from all of them.
///
/// Attaching gives the table the row triggers of `log.record`; the one that refuses a
/// `TRUNCATE` is a statement trigger, which Postgres copies to no partition, so the table is
/// made with its own (03 §2.4; 0013 A140).
pub async fn create_partition<C: PgClient>(
    client: &C,
    partition: u64,
    segments: Segments,
    info: &PartitionInfo,
) -> Result<(), StoreError> {
    register_partition(client, partition, segments, info).await?;
    let p = partition_to_db(partition);
    let table = record_table(partition);
    client
        .batch_execute(&format!(
            "CREATE TABLE {table} (LIKE log.record INCLUDING ALL) WITH ({RECORD_AUTOVACUUM});
             CREATE INDEX ON {table} (key, \"offset\" DESC);
             CREATE TRIGGER append_only_truncate BEFORE TRUNCATE ON {table}
               EXECUTE FUNCTION log.refuse_rewrite('the log is not emptied');
             ALTER TABLE log.record ATTACH PARTITION {table} FOR VALUES IN ({p});"
        ))
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Registers a partition with its registry row and has `function`, a database function
/// taking the partition's ID, create its record table: for a caller that may insert into
/// `log.partition` but does not own `log.record`, which Postgres requires of whoever
/// creates a partition of it. The function is the caller's policy, named by it; it must
/// make the table [`create_partition`] would.
pub async fn create_partition_via<C: PgClient>(
    client: &C,
    partition: u64,
    segments: Segments,
    info: &PartitionInfo,
    function: &str,
) -> Result<(), StoreError> {
    register_partition(client, partition, segments, info).await?;
    client
        .execute(
            &format!("SELECT {function}($1)"),
            &[&partition_to_db(partition)],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// The autovacuum settings every record table is created with, for a function that
/// creates one as [`create_partition`] does.
pub const RECORD_TABLE_OPTIONS: &str = RECORD_AUTOVACUUM;

async fn register_partition<C: PgClient>(
    client: &C,
    partition: u64,
    segments: Segments,
    info: &PartitionInfo,
) -> Result<(), StoreError> {
    let p = partition_to_db(partition);
    let exists = client
        .query_opt("SELECT 1 FROM log.partition WHERE partition = $1", &[&p])
        .await
        .map_err(|e| storage_error(&e))?;
    if exists.is_some() {
        return Err(StoreError::PartitionExists(partition));
    }
    if !scatter_log::registry::policies_agree(Some(info.history), Some(info.integrity)) {
        return Err(StoreError::Refused(format!(
            "partition `{}`: a `logged` partition keeps its full history",
            info.name
        )));
    }
    if info.hash != HASH_SHA256 {
        return Err(StoreError::Refused(format!(
            "partition `{}`: hash function `{}` is not one this release computes",
            info.name, info.hash
        )));
    }
    client
        .execute(
            "INSERT INTO log.partition (partition, tenant, name, graph_iri, history, integrity, export, segment_k, hash, origin)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            &[
                &p,
                &info.tenant,
                &info.name,
                &info.graph_iri,
                &info.history.as_str(),
                &info.integrity.as_str(),
                &info.export.as_str(),
                &i16::from(segments.exponent()),
                &info.hash,
                &info.origin,
            ],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// A tenant's partitions, each with its name, in the order of the names.
///
/// # Errors
///
/// The database's.
pub async fn partitions_of<C: PgClient>(
    client: &C,
    tenant: &str,
) -> Result<Vec<(u64, String)>, StoreError> {
    Ok(client
        .query(
            "SELECT partition, name FROM log.partition WHERE tenant = $1 ORDER BY name",
            &[&tenant],
        )
        .await
        .map_err(|e| storage_error(&e))?
        .iter()
        .map(|r| (partition_from_db(r.get(0)), r.get(1)))
        .collect())
}

/// Every partition, ascending by ID.
pub async fn partitions<C: PgClient>(client: &C) -> Result<Vec<u64>, StoreError> {
    let rows = client
        .query("SELECT partition FROM log.partition", &[])
        .await
        .map_err(|e| storage_error(&e))?;
    let mut out: Vec<u64> = rows
        .iter()
        .map(|r| partition_from_db(r.get::<_, i64>(0)))
        .collect();
    out.sort_unstable();
    Ok(out)
}

struct PartitionRow {
    size: u64,
    segments: Segments,
    /// The tenant, for a tenant partition.
    tenant: Option<String>,
    /// The partition's name: `local`, `pages`, `mirror/wikidata`, …
    name: String,
    /// Whether its integrity policy is `logged`, which is never compacted (01 §1.2).
    logged: bool,
    /// The time this transaction's records take, once it has settled one ([`time`]).
    time: Option<u64>,
}

/// The tenant partitions every record of which takes a log ID at append, whether or not
/// it projects as a log event (0006 A24; 0013 A57): `local`, `pages`, `log` and
/// `actors`.
const LOGGED_NAMES: [&str; 4] = ["local", "pages", "log", "actors"];

impl PartitionRow {
    /// The tenant whose log IDs a record of this partition takes, if it takes one.
    fn log_id_tenant(&self) -> Option<&str> {
        self.tenant
            .as_deref()
            .filter(|t| !t.is_empty() && LOGGED_NAMES.contains(&self.name.as_str()))
    }
}

/// Gives each of `drafts` without a log ID the next of its tenant's, where `row` is a
/// partition whose records all take one.
async fn fill_log_ids<'d, C: PgClient>(
    client: &C,
    row: &PartitionRow,
    drafts: impl Iterator<Item = &'d mut Draft>,
) -> Result<(), StoreError> {
    let Some(tenant) = row.log_id_tenant() else {
        return Ok(());
    };
    let missing: Vec<&mut Draft> = drafts.filter(|d| d.logid.is_none()).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let ids = crate::sequences::next_n(
        client,
        tenant,
        &crate::sequences::Sequence::Log,
        missing.len(),
    )
    .await?;
    for (d, id) in missing.into_iter().zip(ids) {
        d.logid = Some(id);
    }
    Ok(())
}

/// Locks a partition until the transaction ends, as an append does: a check made
/// after it sees every record appended before its own write (0006 §8, A46). The lock is the
/// partition's row, and an advisory lock taken before it, which the blocks of a bootstrap
/// load share ([`share_partition`]).
///
/// # Errors
///
/// No such partition, or the database fails.
pub async fn lock_partition<C: PgClient>(client: &C, partition: u64) -> Result<(), StoreError> {
    partition_row(client, partition, true).await.map(|_| ())
}

/// Takes a partition for a block of a bootstrap load, beside the load's other blocks, until
/// the transaction ends (0013 §9, A132): a [`lock_partition`] waits for the blocks that hold
/// it so, and a block that asks after one that waits waits for it. The row's own lock would
/// give neither: Postgres lets one transaction after another share a row's lock past one
/// that waits to take it alone.
///
/// # Errors
///
/// When the database fails.
pub async fn share_partition<C: PgClient>(client: &C, partition: u64) -> Result<(), StoreError> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock_shared(hashtext('log.partition'), hashint8($1))",
            &[&partition_to_db(partition)],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Settles the one time this transaction's records take, header field 3, and returns it; or
/// returns the one it has (0013 A136, A137; 03 §6.1). `asked` is the writer's clock. The
/// time is that where it is later than every record of any partition that was committed
/// before, and not ahead of the database's clock. A writer that asks for another has a
/// clock that is off, or has waited, and gets the database's, or a microsecond after the
/// newest record where that one is ahead of the database as well. So a rebuild, which
/// replays every partition by time, meets nothing before what it rests on, whichever server
/// wrote it and whatever its clock said.
///
/// Every append settles it. A writer that needs the time before it appends, to judge a key
/// at it or to write it into the content, asks here once it holds the partition
/// ([`lock_partition`]): what others commit while it waits for that lock would be missed by
/// a time settled before it. The setting that holds the time ends with the transaction, and
/// goes back with a savepoint the append that settled it goes back with. A transaction keeps
/// its time when another commits a later record before its next append: records of one unit
/// of work are known by their one time, and in a partition a rebuild follows the offsets.
///
/// Outside a transaction there is nothing to keep it for, and it is settled anew each time.
///
/// # Errors
///
/// When the database fails.
pub async fn time<C: PgClient>(client: &C, asked: u64) -> Result<u64, StoreError> {
    let row = client
        .query_one(
            "SELECT coalesce(
                      nullif(current_setting('scatter_log.appended_at', true), ''),
                      set_config('scatter_log.appended_at',
                        (SELECT CASE WHEN $1 > newest AND $1 <= clock THEN $1
                                     ELSE greatest(clock, newest + 1) END
                           FROM (SELECT coalesce(max(newest_at), 0) AS newest,
                                        (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS clock
                                   FROM log.partition) t)::text, true))::bigint",
            &[&to_db(asked)?],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    from_db(row.get(0))
}

/// The time of the newest record of any partition, in µs since the epoch, and 0 where there
/// is none (0013 A136): what is appended from here on is dated after it, so a reader who has
/// seen the log as it stands has seen it up to this time, whatever any clock says.
///
/// # Errors
///
/// When the database fails.
pub async fn newest<C: PgClient>(client: &C) -> Result<u64, StoreError> {
    let row = client
        .query_one("SELECT coalesce(max(newest_at), 0) FROM log.partition", &[])
        .await
        .map_err(|e| storage_error(&e))?;
    from_db(row.get(0))
}

/// How far the newest record's time is ahead of the database's clock, in µs, or 0. Until the
/// clock has passed it, records are dated a microsecond apart ([`time`]).
///
/// # Errors
///
/// When the database fails.
pub async fn ahead_of_clock<C: PgClient>(client: &C) -> Result<u64, StoreError> {
    let row = client
        .query_one(
            "SELECT greatest(0, max(newest_at) - (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
               FROM log.partition",
            &[],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    from_db(row.get(0))
}

/// How many records a partition holds: its next offset.
///
/// # Errors
///
/// No such partition, or the database fails.
pub async fn size<C: PgClient>(client: &C, partition: u64) -> Result<u64, StoreError> {
    Ok(partition_row(client, partition, false).await?.size)
}

/// The offset of a key's record with a revision ID (header field 7), read through the
/// `(key, "offset")` index. The partition's hash function is checked in the same statement
/// (01 §1.2; 0006 A61); a partition that does not exist holds no such record.
///
/// # Errors
///
/// A partition under a hash function this release does not compute, or the database fails.
pub async fn offset_of_revid<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
    revid: u64,
) -> Result<Option<u64>, StoreError> {
    let Ok(revid) = i64::try_from(revid) else {
        return Ok(None);
    };
    let Some(row) = client
        .query_opt(
            "SELECT p.name, p.hash, r.\"offset\" FROM log.partition p
             LEFT JOIN log.record r ON r.partition = $1 AND r.key = $2 AND r.revid = $3
             WHERE p.partition = $1",
            &[&partition_to_db(partition), &key, &revid],
        )
        .await
        .map_err(|e| storage_error(&e))?
    else {
        return Ok(None);
    };
    computes(row.get(0), row.get(1))?;
    row.get::<_, Option<i64>>(2).map(from_db).transpose()
}

/// Refuses a partition whose hash function this release does not compute (01 §1.2; 0006
/// A61): every read and append checks it, the reads that take no partition row in the
/// statement that reads.
pub(crate) fn computes(name: &str, hash: &str) -> Result<(), StoreError> {
    if hash == HASH_SHA256 {
        Ok(())
    } else {
        Err(StoreError::Refused(format!(
            "partition `{name}`: hash function `{hash}` is not one this release computes"
        )))
    }
}

/// The records of rows that lead with the partition's name and hash function, then the
/// offset, header and body of a record left-joined to it: the hash function is checked on
/// each, and a partition with no matching record gives one row with no record.
fn joined_records(rows: &[tokio_postgres::Row]) -> Result<Vec<(u64, Record)>, StoreError> {
    let mut records = Vec::with_capacity(rows.len());
    for r in rows {
        computes(r.get(0), r.get(1))?;
        if let Some(offset) = r.get::<_, Option<i64>>(2) {
            records.push((from_db(offset)?, record_from(r.get(3), r.get(4))?));
        }
    }
    Ok(records)
}

/// A partition's row, locked where `lock` is set ([`lock_partition`]). The advisory lock is
/// taken in the statement that locks the row, before the row and with no round trip more:
/// the row is then read as the last writer left it, `FOR UPDATE` following it to its newest
/// version.
async fn partition_row<C: PgClient>(
    client: &C,
    partition: u64,
    lock: bool,
) -> Result<PartitionRow, StoreError> {
    let sql = if lock {
        "SELECT next_offset, segment_k, tenant, name, integrity, hash,
                nullif(current_setting('scatter_log.appended_at', true), '')::bigint
           FROM log.partition
          WHERE partition = $1
            AND pg_advisory_xact_lock(hashtext('log.partition'), hashint8($1)) IS NOT NULL
            FOR UPDATE"
    } else {
        "SELECT next_offset, segment_k, tenant, name, integrity, hash, NULL::bigint
           FROM log.partition WHERE partition = $1"
    };
    let row = client
        .query_opt(sql, &[&partition_to_db(partition)])
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or(StoreError::NoPartition(partition))?;
    let k: i16 = row.get(1);
    let segments = u8::try_from(k)
        .ok()
        .and_then(Segments::new)
        .ok_or_else(|| StoreError::Corrupt(format!("segment_k {k}")))?;
    let name: String = row.get(3);
    // 01 §1.2: the hash function is the partition's, fixed at creation. This release computes
    // SHA-256 only, so a partition under another is refused rather than hashed wrongly.
    computes(&name, row.get(5))?;
    Ok(PartitionRow {
        size: from_db(row.get(0))?,
        segments,
        tenant: row.get(2),
        logged: row.get::<_, &str>(4) == "logged",
        time: row.get::<_, Option<i64>>(6).map(from_db).transpose()?,
        name,
    })
}

/// The partition's size, root and layout.
pub async fn head<C: PgClient>(client: &C, partition: u64) -> Result<Head, StoreError> {
    Ok(signable_head(client, partition).await?.0)
}

/// The partition's head, and whether it is `logged`: what the signer signs, a checkpoint of
/// the head or the manifests of its sealed segments (01 §4.2).
pub(crate) async fn signable_head<C: PgClient>(
    client: &C,
    partition: u64,
) -> Result<(Head, bool), StoreError> {
    let row = partition_row(client, partition, false).await?;
    let head = Head {
        size: row.size,
        root: merkle::root(client, partition, row.size).await?,
        segments: row.segments,
    };
    Ok((head, row.logged))
}

/// The head of `partition` and, for a `hashed` one, its last sealed segment's number and
/// root: what a job's finish record says of a partition it wrote (0006 A24, A36), unsigned.
/// Read inside the caller's transaction, so it covers what that transaction appended.
///
/// # Errors
///
/// [`StoreError`].
pub async fn written_head<C: PgClient>(
    client: &C,
    partition: u64,
) -> Result<(Head, Option<(u64, Hash)>), StoreError> {
    let (head, logged) = signable_head(client, partition).await?;
    let full = head.segments.full_segments(head.size);
    let sealed = if !logged && full > 0 {
        let n = full - 1;
        let root = merkle::subtree_root(
            client,
            partition,
            u32::from(head.segments.exponent()),
            n,
            head.size,
        )
        .await?;
        Some((n, root))
    } else {
        None
    };
    Ok((head, sealed))
}

/// Whether a record may be written at `offset`: its text holds no U+0000 (01 §3.5), and
/// `policy` takes it (01 §1.4). Every append, a block's and a bootstrap's too, asks here
/// about each record before it writes any.
#[allow(clippy::too_many_arguments)]
async fn judge<C: PgClient>(
    client: &C,
    policy: &dyn AppendPolicy,
    partition: u64,
    row: &PartitionRow,
    offset: u64,
    payload_type: &str,
    key: Option<&str>,
    body: &Body,
) -> Result<(), StoreError> {
    check_appendable(payload_type, key, body)?;
    let appending = Appending {
        partition,
        tenant: row.tenant.as_deref(),
        name: &row.name,
        offset,
        payload_type,
        key,
        body,
    };
    policy.check(client.raw(), appending).await.map_err(|why| {
        StoreError::Refused(format!("partition `{}` offset {offset}: {why}", row.name))
    })
}

async fn insert_record<C: PgClient>(
    client: &C,
    partition: u64,
    record: &Record,
    erased: i16,
) -> Result<(), StoreError> {
    let h = record.header();
    let header = record.header().encode();
    let leaf = record.leaf();
    client
        .execute(
            "INSERT INTO log.record (partition, \"offset\", appended_at, payload_type, key, commitment,
                                     revid, logid, page_id, header, leaf, body, erased)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            &[
                &partition_to_db(partition),
                &to_db(h.offset)?,
                &to_db(h.appended_at)?,
                &h.payload_type,
                &h.key,
                &h.commitment.as_slice(),
                &h.revid.map(to_db).transpose()?,
                &h.logid.map(to_db).transpose()?,
                &h.page_id.map(to_db).transpose()?,
                &header.as_slice(),
                &leaf.as_slice(),
                &record.body().encode().as_slice(),
                &erased,
            ],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Moves a partition's `next_offset` to `end`, and its newest time to `newest` unless it has
/// a later one: the one statement each writer ends with (03 §2.1).
async fn grow<C: PgClient>(
    client: &C,
    partition: u64,
    end: u64,
    newest: u64,
) -> Result<(), StoreError> {
    client
        .execute(
            "UPDATE log.partition SET next_offset = $2, newest_at = greatest(newest_at, $3)
              WHERE partition = $1",
            &[&partition_to_db(partition), &to_db(end)?, &to_db(newest)?],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Writes the tree nodes the leaf at `offset` completes and moves `next_offset` past it,
/// `appended_at` being its record's time, if there is one. The frontier is the partition's
/// at `offset` leaves; it is advanced here, and dropped from the cache if the write fails,
/// so a retry reloads it.
async fn advance<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
    appended_at: Option<u64>,
    leaf: [u8; 32],
    frontiers: &mut Frontiers,
) -> Result<Appended, StoreError> {
    let frontier = frontiers.load(client, partition, offset).await?;
    let nodes = frontier.push_leaf_completing(leaf);
    let root = frontier.root();
    let written = async {
        merkle::put_nodes(client, partition, &nodes).await?;
        grow(client, partition, offset + 1, appended_at.unwrap_or(0)).await
    }
    .await;
    if let Err(e) = written {
        frontiers.forget(partition);
        return Err(e);
    }
    Ok(Appended {
        offset,
        appended_at,
        leaf,
        root,
    })
}

/// Appends a draft at the next offset, carrying the partition's frontier in `frontiers`
/// (0013 §2), once `policy` allows it (01 §1.4), at the transaction's [`time`]. Must run
/// inside a transaction.
pub async fn append_with<C: PgClient>(
    client: &C,
    partition: u64,
    draft: Draft,
    frontiers: &mut Frontiers,
    policy: &dyn AppendPolicy,
) -> Result<Appended, StoreError> {
    Ok(
        append_sealed_with(client, partition, draft, frontiers, policy)
            .await?
            .0,
    )
}

/// [`append_with`], returning the record the draft became as well: sealing it hashes
/// every part of its body, which a caller that goes on to use the record need not do a
/// second time.
pub async fn append_sealed_with<C: PgClient>(
    client: &C,
    partition: u64,
    draft: Draft,
    frontiers: &mut Frontiers,
    policy: &dyn AppendPolicy,
) -> Result<(Appended, Record), StoreError> {
    let row = partition_row(client, partition, true).await?;
    judge(
        client,
        policy,
        partition,
        &row,
        row.size,
        &draft.payload_type,
        draft.key.as_deref(),
        &draft.body,
    )
    .await?;
    let mut draft = draft;
    fill_log_ids(client, &row, std::iter::once(&mut draft)).await?;
    let at = match row.time {
        Some(at) => at,
        None => time(client, draft.appended_at).await?,
    };
    let record = draft.dated(at).seal(partition, row.size);
    insert_record(client, partition, &record, 0).await?;
    let appended = advance(
        client,
        partition,
        row.size,
        Some(at),
        record.leaf(),
        frontiers,
    )
    .await?;
    Ok((appended, record))
}

/// Appends a draft at the next offset, with no frontier carried between calls: the
/// frontier is read once from the stored nodes. Must run inside a transaction.
pub async fn append<C: PgClient>(
    client: &C,
    partition: u64,
    draft: Draft,
    policy: &dyn AppendPolicy,
) -> Result<Appended, StoreError> {
    append_with(client, partition, draft, &mut Frontiers::new(), policy).await
}

/// Restores a slot at the next offset. Must run inside a transaction.
pub async fn append_slot_with<C: PgClient>(
    client: &C,
    partition: u64,
    slot: Slot,
    frontiers: &mut Frontiers,
) -> Result<Appended, StoreError> {
    let row = partition_row(client, partition, true).await?;
    check_restorable(&slot, partition, row.size)?;
    let (leaf, at) = (slot.leaf(), slot.appended_at());
    if let Slot::Record(record) = &slot {
        insert_record(client, partition, record, erased_of(record)).await?;
    }
    advance(client, partition, row.size, at, leaf, frontiers).await
}

/// Restores a slot at the next offset, with no frontier carried between calls.
pub async fn append_slot<C: PgClient>(
    client: &C,
    partition: u64,
    slot: Slot,
) -> Result<Appended, StoreError> {
    append_slot_with(client, partition, slot, &mut Frontiers::new()).await
}

/// Appends drafts at consecutive offsets, a block at a time, by binary `COPY`: bootstrap
/// mode's writer (0013 §9; 05 §3.8). One row lock, one `COPY` of the records, one `COPY`
/// of the tree nodes their leaves complete (the frontier is carried in `frontiers`, as
/// [`append_with`] carries it), and `next_offset` moved once. Each draft comes with its
/// body's commitment, which the caller computed on worker threads. The records take the
/// transaction's [`time`], the first draft's being what is asked, as when each is appended
/// by itself. Returns them in order. Must run inside a transaction; a failure forgets the
/// frontier, as an append's does. `policy` judges every draft before any is written (01
/// §1.4).
pub async fn append_many<C: PgClient>(
    client: &C,
    partition: u64,
    drafts: Vec<(Draft, Hash)>,
    frontiers: &mut Frontiers,
    policy: &dyn AppendPolicy,
) -> Result<Vec<Record>, StoreError> {
    if drafts.is_empty() {
        return Ok(Vec::new());
    }
    let row = partition_row(client, partition, true).await?;
    for ((d, _), offset) in drafts.iter().zip(row.size..) {
        judge(
            client,
            policy,
            partition,
            &row,
            offset,
            &d.payload_type,
            d.key.as_deref(),
            &d.body,
        )
        .await?;
    }
    let mut drafts = drafts;
    fill_log_ids(client, &row, drafts.iter_mut().map(|(d, _)| d)).await?;
    let asked = drafts.first().map(|(d, _)| d.appended_at);
    let at = match row.time {
        Some(at) => at,
        None => time(client, asked.unwrap_or(0)).await?,
    };
    let records: Vec<Record> = drafts
        .into_iter()
        .zip(row.size..)
        .map(|((draft, commitment), offset)| {
            draft
                .dated(at)
                .seal_committed(partition, offset, commitment)
        })
        .collect();
    let end = row.size + records.len() as u64;
    let written = async {
        copy_records(client, partition, records.iter().map(|r| (r, 0))).await?;
        let frontier = frontiers.load(client, partition, row.size).await?;
        let mut nodes = Vec::with_capacity(records.len() * 2);
        for r in &records {
            nodes.extend(frontier.push_leaf_completing(r.leaf()));
        }
        copy_nodes(client, partition, &nodes).await?;
        grow(client, partition, end, at).await
    }
    .await;
    if let Err(e) = written {
        frontiers.forget(partition);
        return Err(e);
    }
    Ok(records)
}

/// A block a bootstrap load has sealed at offsets it assigned, with the tree nodes its
/// leaves complete, which the load folded in order (0013 §9, A82): one `COPY` of the
/// records and one of the nodes. Takes no row lock and leaves `next_offset` alone, so that
/// several blocks can be written at once; [`advance_next_offset`] moves it, last in each
/// block's transaction, once every earlier block has committed. The records are written with
/// the time they were sealed with, which the load settled as each block began ([`time`]).
///
/// `policy` judges every record before any is written (01 §1.4).
///
/// # Errors
///
/// When the policy refuses a record, or the database fails.
pub async fn write_sealed<C: PgClient>(
    client: &C,
    partition: u64,
    records: &[Record],
    nodes: &[(u32, u64, Hash)],
    policy: &dyn AppendPolicy,
) -> Result<(), StoreError> {
    if !records.is_empty() {
        let row = partition_row(client, partition, false).await?;
        for r in records {
            let h = r.header();
            judge(
                client,
                policy,
                partition,
                &row,
                h.offset,
                &h.payload_type,
                h.key.as_deref(),
                r.body(),
            )
            .await?;
        }
    }
    copy_records(client, partition, records.iter().map(|r| (r, 0))).await?;
    copy_nodes(client, partition, nodes).await
}

/// Moves `next_offset` from `start` to `end`, and the partition's newest time to `newest`,
/// the block's (0013 §9, A82, A137). Fails when `next_offset` is not at `start`: the blocks
/// of a bootstrap load commit in order, and this is where an out-of-order commit would show.
///
/// # Errors
///
/// When the database fails, or `next_offset` is not `start`.
pub async fn advance_next_offset<C: PgClient>(
    client: &C,
    partition: u64,
    start: u64,
    end: u64,
    newest: u64,
) -> Result<(), StoreError> {
    let n = client
        .execute(
            "UPDATE log.partition SET next_offset = $3, newest_at = greatest(newest_at, $4)
              WHERE partition = $1 AND next_offset = $2",
            &[
                &partition_to_db(partition),
                &to_db(start)?,
                &to_db(end)?,
                &to_db(newest)?,
            ],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    if n == 1 {
        Ok(())
    } else {
        Err(StoreError::Storage(format!(
            "partition {partition}: next_offset is not {start}; a block committed out of order"
        )))
    }
}

/// The mask of a record's erased parts, as `log.record.erased` holds it.
fn erased_of(record: &Record) -> i16 {
    erased_mask(
        record
            .body()
            .parts()
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_erased())
            .map(|(i, _)| i),
    )
}

/// Restores slots at consecutive offsets from the next one, a block at a time, by binary
/// `COPY`: what [`append_slot_with`] does for one, for a restore's many (0103 §4). One row
/// lock; every slot checked as [`append_slot_with`] checks it (its partition, its offset
/// and its body against its commitment) before anything is written; one `COPY` of the
/// records still there, erased parts marked; one `COPY` of the tree nodes the leaves
/// complete, compacted slots' leaves among them; and `next_offset` moved once, with the
/// partition's newest time, the latest of the records', which keep their own. Returns the
/// leaves in order. Must run inside a transaction; a failure forgets the frontier, as an
/// append's does.
///
/// # Errors
///
/// When a slot is not the next one or its body does not match its commitment, in which
/// case nothing was written, or the database fails.
pub async fn append_slots<C: PgClient>(
    client: &C,
    partition: u64,
    slots: &[Slot],
    frontiers: &mut Frontiers,
) -> Result<Vec<Hash>, StoreError> {
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    let row = partition_row(client, partition, true).await?;
    for (slot, offset) in slots.iter().zip(row.size..) {
        check_restorable(slot, partition, offset)?;
    }
    let leaves: Vec<Hash> = slots.iter().map(Slot::leaf).collect();
    let end = row.size + slots.len() as u64;
    let newest = slots.iter().filter_map(Slot::appended_at).max();
    let newest = newest.unwrap_or(0);
    let written = async {
        let records = slots
            .iter()
            .filter_map(Slot::record)
            .map(|r| (r, erased_of(r)));
        copy_records(client, partition, records).await?;
        let frontier = frontiers.load(client, partition, row.size).await?;
        let mut nodes = Vec::with_capacity(leaves.len() * 2);
        for leaf in &leaves {
            nodes.extend(frontier.push_leaf_completing(*leaf));
        }
        copy_nodes(client, partition, &nodes).await?;
        grow(client, partition, end, newest).await
    }
    .await;
    if let Err(e) = written {
        frontiers.forget(partition);
        return Err(e);
    }
    Ok(leaves)
}

/// The records of [`append_many`] and [`append_slots`], each with its mask of erased
/// parts, by binary `COPY` into the partition's own table, with
/// the columns [`insert_record`] writes. Into the child table, not
/// `log.record`: every record is the one partition's, and Postgres refuses `COPY FROM` into
/// a table with row-level security for a role it applies to, which `log.record` has for a
/// database whose roles keep a partition from some of them (Triplespace's accounts
/// partition). The child table's own grants decide who may write it.
async fn copy_records<'a, C: PgClient>(
    client: &C,
    partition: u64,
    records: impl Iterator<Item = (&'a Record, i16)> + Send,
) -> Result<(), StoreError> {
    use tokio_postgres::binary_copy::BinaryCopyInWriter;
    use tokio_postgres::types::Type;
    let table = record_table(partition);
    let sink = client
        .raw()
        .copy_in(&format!(
            "COPY {table} (partition, \"offset\", appended_at, payload_type, key, commitment,
                              revid, logid, page_id, header, leaf, body, erased)
             FROM STDIN BINARY"
        ))
        .await
        .map_err(|e| storage_error(&e))?;
    let writer = BinaryCopyInWriter::new(
        sink,
        &[
            Type::INT8,
            Type::INT8,
            Type::INT8,
            Type::TEXT,
            Type::TEXT,
            Type::BYTEA,
            Type::INT8,
            Type::INT8,
            Type::INT8,
            Type::BYTEA,
            Type::BYTEA,
            Type::BYTEA,
            Type::INT2,
        ],
    );
    let mut writer = std::pin::pin!(writer);
    let p = partition_to_db(partition);
    for (record, erased) in records {
        let h = record.header();
        let header = h.encode();
        let leaf = record.leaf();
        let body = record.body().encode();
        writer
            .as_mut()
            .write(&[
                &p,
                &to_db(h.offset)?,
                &to_db(h.appended_at)?,
                &h.payload_type,
                &h.key,
                &h.commitment.as_slice(),
                &h.revid.map(to_db).transpose()?,
                &h.logid.map(to_db).transpose()?,
                &h.page_id.map(to_db).transpose()?,
                &header.as_slice(),
                &leaf.as_slice(),
                &body.as_slice(),
                &erased,
            ])
            .await
            .map_err(|e| storage_error(&e))?;
    }
    writer.finish().await.map_err(|e| storage_error(&e))?;
    Ok(())
}

/// The tree nodes of [`append_many`], by binary `COPY` into `log.merkle_node`, as
/// [`merkle::put_nodes`] stores them.
async fn copy_nodes<C: PgClient>(
    client: &C,
    partition: u64,
    nodes: &[(u32, u64, Hash)],
) -> Result<(), StoreError> {
    use tokio_postgres::binary_copy::BinaryCopyInWriter;
    use tokio_postgres::types::Type;
    let sink = client
        .raw()
        .copy_in("COPY log.merkle_node (partition, level, index, hash) FROM STDIN BINARY")
        .await
        .map_err(|e| storage_error(&e))?;
    let writer = BinaryCopyInWriter::new(sink, &[Type::INT8, Type::INT2, Type::INT8, Type::BYTEA]);
    let mut writer = std::pin::pin!(writer);
    let p = partition_to_db(partition);
    for (level, index, hash) in nodes {
        let level = i16::try_from(*level).map_err(|_| StoreError::Corrupt("level".into()))?;
        writer
            .as_mut()
            .write(&[&p, &level, &to_db(*index)?, &hash.as_slice()])
            .await
            .map_err(|e| storage_error(&e))?;
    }
    writer.finish().await.map_err(|e| storage_error(&e))?;
    Ok(())
}

pub(crate) fn record_from(header: &[u8], body: &[u8]) -> Result<Record, StoreError> {
    Ok(Record::new(Header::decode(header)?, Body::decode(body)?)?)
}

/// The leaf at offset 0 of every tenant partition named `name`, by tenant: what an issuer
/// derived from a founding record is read from (0079 §1).
///
/// # Errors
///
/// When the database fails.
pub async fn first_leaves<C: PgClient>(
    client: &C,
    name: &str,
) -> Result<Vec<(String, Hash)>, StoreError> {
    let rows = client
        .query(
            "SELECT p.tenant, r.leaf, p.hash FROM log.partition p
             JOIN log.record r ON r.partition = p.partition AND r.\"offset\" = 0
             WHERE p.name = $1 AND p.tenant IS NOT NULL",
            &[&name],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    rows.iter()
        .map(|r| {
            computes(name, r.get(2))?;
            let leaf: &[u8] = r.get(1);
            let leaf = Hash::try_from(leaf).map_err(|_| StoreError::Corrupt("leaf".into()))?;
            Ok((r.get(0), leaf))
        })
        .collect()
}

/// The slot at an offset.
pub async fn read<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
) -> Result<Slot, StoreError> {
    let row = partition_row(client, partition, false).await?;
    if offset >= row.size {
        return Err(StoreError::NoOffset { partition, offset });
    }
    let found = client
        .query_opt(
            "SELECT header, body FROM log.record WHERE partition = $1 AND \"offset\" = $2",
            &[&partition_to_db(partition), &to_db(offset)?],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    if let Some(r) = found {
        return Ok(Slot::Record(record_from(r.get(0), r.get(1))?));
    }
    let leaf = merkle::node(client, partition, 0, offset)
        .await?
        .ok_or_else(|| {
            StoreError::Corrupt(format!("offset {offset} has neither a row nor a leaf"))
        })?;
    Ok(Slot::Compacted { leaf })
}

/// The records at several offsets of a partition, in offset order: what a sync's unit
/// reads at its subjects' cursors in one statement (0013 A76). A compacted offset has no
/// row and is not returned, nor is an offset past the end.
pub async fn read_many<C: PgClient>(
    client: &C,
    partition: u64,
    offsets: &[u64],
) -> Result<Vec<(u64, Record)>, StoreError> {
    if offsets.is_empty() {
        return Ok(Vec::new());
    }
    let offsets: Vec<i64> = offsets
        .iter()
        .map(|&o| to_db(o))
        .collect::<Result<_, _>>()?;
    let rows = client
        .query(
            "SELECT p.name, p.hash, r.\"offset\", r.header, r.body FROM log.partition p
             LEFT JOIN log.record r ON r.partition = $1 AND r.\"offset\" = ANY($2)
             WHERE p.partition = $1 ORDER BY r.\"offset\"",
            &[&partition_to_db(partition), &offsets],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    joined_records(&rows)
}

/// Every record under a header key, in offset order: the replay a projection does to
/// fold one subject's history (0013 §2: the `(key, "offset")` index). Compacted offsets
/// have no row and are not returned; nor is anything for a partition that does not
/// exist, since its caller has the partition from the registry already.
pub async fn read_by_key<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
) -> Result<Vec<(u64, Record)>, StoreError> {
    read_by_key_from(client, partition, key, 0).await
}

/// [`read_by_key`] from an offset on: the records under a key that a reader of a view
/// which has read the partition up to `from` does not find there.
pub async fn read_by_key_from<C: PgClient>(
    client: &C,
    partition: u64,
    key: &str,
    from: u64,
) -> Result<Vec<(u64, Record)>, StoreError> {
    let rows = client
        .query(
            "SELECT p.name, p.hash, r.\"offset\", r.header, r.body FROM log.partition p
             LEFT JOIN log.record r ON r.partition = $1 AND r.key = $2 AND r.\"offset\" >= $3
             WHERE p.partition = $1 ORDER BY r.\"offset\"",
            &[&partition_to_db(partition), &key, &to_db(from)?],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    joined_records(&rows)
}

/// Up to `limit` records from `from`.
pub async fn scan<C: PgClient>(
    client: &C,
    partition: u64,
    from: u64,
    limit: usize,
) -> Result<Vec<(u64, Record)>, StoreError> {
    partition_row(client, partition, false).await?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT \"offset\", header, body FROM log.record
             WHERE partition = $1 AND \"offset\" >= $2 ORDER BY \"offset\" LIMIT $3",
            &[
                &partition_to_db(partition),
                &to_db(from)?,
                &i64::try_from(limit).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    rows.iter()
        .map(|r| Ok((from_db(r.get(0))?, record_from(r.get(1), r.get(2))?)))
        .collect()
}

/// Erases parts of a record, recording `erased_by`, the offset of the `erase` record
/// (0013 §3), when the caller has one. Must run inside a transaction.
pub async fn erase_parts<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
    parts: &[usize],
    erased_by: Option<u64>,
) -> Result<(), StoreError> {
    let row = partition_row(client, partition, true).await?;
    if offset >= row.size {
        return Err(StoreError::NoOffset { partition, offset });
    }
    let found = client
        .query_opt(
            "SELECT header, body, erased FROM log.record WHERE partition = $1 AND \"offset\" = $2 FOR UPDATE",
            &[&partition_to_db(partition), &to_db(offset)?],
        )
        .await
        .map_err(|e| storage_error(&e))?
        .ok_or(StoreError::Compacted { partition, offset })?;
    let mut record = record_from(found.get(0), found.get(1))?;
    for &p in parts {
        record.body_mut().erase(p)?;
    }
    let was: i16 = found.get(2);
    let mask = was | erased_mask(parts.iter().copied());
    client
        .execute(
            "UPDATE log.record SET body = $3, erased = $4, erased_by = COALESCE($5, erased_by)
             WHERE partition = $1 AND \"offset\" = $2",
            &[
                &partition_to_db(partition),
                &to_db(offset)?,
                &record.body().encode().as_slice(),
                &mask,
                &erased_by.map(to_db).transpose()?,
            ],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Deletes records, leaving their leaves. Must run inside a transaction.
pub async fn compact<C: PgClient>(
    client: &C,
    partition: u64,
    offsets: &[u64],
) -> Result<(), StoreError> {
    let row = partition_row(client, partition, true).await?;
    let mut db: Vec<i64> = Vec::with_capacity(offsets.len());
    for &o in offsets {
        if o >= row.size {
            return Err(StoreError::NoOffset {
                partition,
                offset: o,
            });
        }
        db.push(to_db(o)?);
    }
    client
        .execute(
            "DELETE FROM log.record WHERE partition = $1 AND \"offset\" = ANY($2)",
            &[&partition_to_db(partition), &db],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    Ok(())
}

/// Compacts a `latest` partition by key: every record for each key but the newest and the
/// one carrying the key's highest revision ID, where that is an older record (0013 §3,
/// A96): a deletion or redirect without a revision ID would otherwise lose the revisions
/// the key has claimed (0092 §2). Returns the offsets removed. Must run inside a
/// transaction.
pub async fn compact_keys<C: PgClient>(
    client: &C,
    partition: u64,
    keys: &[String],
) -> Result<Vec<u64>, StoreError> {
    let row = partition_row(client, partition, true).await?;
    if row.logged {
        return Err(StoreError::Refused(format!(
            "partition `{}`: a `logged` partition is never compacted",
            row.name
        )));
    }
    let rows = client
        .query(
            "DELETE FROM log.record r
             USING (SELECT key, max(\"offset\") AS keep,
                           (array_agg(\"offset\" ORDER BY revid DESC, \"offset\" DESC)
                              FILTER (WHERE revid IS NOT NULL))[1] AS claim
                    FROM log.record
                    WHERE partition = $1 AND key = ANY($2) GROUP BY key) k
             WHERE r.partition = $1 AND r.key = k.key AND r.\"offset\" < k.keep
               AND r.\"offset\" IS DISTINCT FROM k.claim
             RETURNING r.\"offset\"",
            &[&partition_to_db(partition), &keys],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    let mut out: Vec<u64> = rows
        .iter()
        .map(|r| from_db(r.get(0)))
        .collect::<Result<_, _>>()?;
    out.sort_unstable();
    Ok(out)
}

/// The keys among `keys` whose newest record is not the one carrying their highest
/// revision ID (0013 §3, A96): for each, the offsets of the newest record and of that
/// older one, and the older one's mask of erased parts. Must run inside a transaction.
/// The partition's hash function is checked in the same statement (01 §1.2; 0006 A61),
/// which gives one row with no claim where none is older.
///
/// # Errors
///
/// A partition under a hash function this release does not compute, or the database fails.
pub async fn older_claims<C: PgClient>(
    client: &C,
    partition: u64,
    keys: &[String],
) -> Result<Vec<(u64, u64, i16)>, StoreError> {
    let rows = client
        .query(
            "SELECT p.name, p.hash, o.keep, o.claim, o.erased
               FROM log.partition p
               LEFT JOIN (
                 SELECT k.keep, k.claim, c.erased
                   FROM (SELECT key, max(\"offset\") AS keep,
                                (array_agg(\"offset\" ORDER BY revid DESC, \"offset\" DESC)
                                   FILTER (WHERE revid IS NOT NULL))[1] AS claim
                           FROM log.record
                          WHERE partition = $1 AND key = ANY($2) GROUP BY key) k
                   JOIN log.record c ON c.partition = $1 AND c.\"offset\" = k.claim
                  WHERE k.claim < k.keep
               ) o ON true
              WHERE p.partition = $1
              ORDER BY o.claim",
            &[&partition_to_db(partition), &keys],
        )
        .await
        .map_err(|e| storage_error(&e))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        computes(r.get(0), r.get(1))?;
        if let (Some(keep), Some(claim)) = (r.get::<_, Option<i64>>(2), r.get::<_, Option<i64>>(3))
        {
            out.push((from_db(keep)?, from_db(claim)?, r.get(4)));
        }
    }
    Ok(out)
}

/// A connection that no transaction is open on: a [`PgLog`] over one makes each call that
/// changes the log a transaction of its own, and keeps none open between two calls. One it
/// owns, or one it borrows, as from a pool.
pub trait Connection: Send + Sync {
    /// To read on.
    fn shared(&self) -> &Client;
    /// To open a transaction on.
    fn alone(&mut self) -> &mut Client;
}

impl Connection for Client {
    fn shared(&self) -> &Client {
        self
    }

    fn alone(&mut self) -> &mut Client {
        self
    }
}

impl Connection for &mut Client {
    fn shared(&self) -> &Client {
        self
    }

    fn alone(&mut self) -> &mut Client {
        self
    }
}

impl<C: Connection> LogStore for PgLog<C> {
    async fn create_partition(
        &mut self,
        partition: u64,
        segments: Segments,
    ) -> Result<(), StoreError> {
        let tx = self
            .client
            .alone()
            .transaction()
            .await
            .map_err(|e| storage_error(&e))?;
        create_partition(
            &tx,
            partition,
            segments,
            &PartitionInfo::compactable(partition),
        )
        .await?;
        tx.commit().await.map_err(|e| storage_error(&e))
    }

    async fn partitions(&self) -> Result<Vec<u64>, StoreError> {
        partitions(self.client.shared()).await
    }

    async fn head(&self, partition: u64) -> Result<Head, StoreError> {
        head(self.client.shared(), partition).await
    }

    async fn append(&mut self, partition: u64, draft: Draft) -> Result<Appended, StoreError> {
        let tx = self
            .client
            .alone()
            .transaction()
            .await
            .map_err(|e| storage_error(&e))?;
        let a = append_with(
            &tx,
            partition,
            draft,
            &mut self.frontiers,
            self.policy.as_ref(),
        )
        .await?;
        tx.commit().await.map_err(|e| storage_error(&e))?;
        Ok(a)
    }

    async fn append_slot(&mut self, partition: u64, slot: Slot) -> Result<Appended, StoreError> {
        let tx = self
            .client
            .alone()
            .transaction()
            .await
            .map_err(|e| storage_error(&e))?;
        let a = append_slot_with(&tx, partition, slot, &mut self.frontiers).await?;
        tx.commit().await.map_err(|e| storage_error(&e))?;
        Ok(a)
    }

    async fn read(&self, partition: u64, offset: u64) -> Result<Slot, StoreError> {
        read(self.client.shared(), partition, offset).await
    }

    async fn scan(
        &self,
        partition: u64,
        from: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Record)>, StoreError> {
        scan(self.client.shared(), partition, from, limit).await
    }

    async fn erase_parts(
        &mut self,
        partition: u64,
        offset: u64,
        parts: &[usize],
    ) -> Result<(), StoreError> {
        let tx = self
            .client
            .alone()
            .transaction()
            .await
            .map_err(|e| storage_error(&e))?;
        erase_parts(&tx, partition, offset, parts, None).await?;
        tx.commit().await.map_err(|e| storage_error(&e))
    }

    async fn compact(&mut self, partition: u64, offsets: &[u64]) -> Result<(), StoreError> {
        let tx = self
            .client
            .alone()
            .transaction()
            .await
            .map_err(|e| storage_error(&e))?;
        compact(&tx, partition, offsets).await?;
        tx.commit().await.map_err(|e| storage_error(&e))
    }
}

impl LogStore for PgLog<&Transaction<'_>> {
    async fn create_partition(
        &mut self,
        partition: u64,
        segments: Segments,
    ) -> Result<(), StoreError> {
        create_partition(
            self.client,
            partition,
            segments,
            &PartitionInfo::compactable(partition),
        )
        .await
    }

    async fn partitions(&self) -> Result<Vec<u64>, StoreError> {
        partitions(self.client).await
    }

    async fn head(&self, partition: u64) -> Result<Head, StoreError> {
        head(self.client, partition).await
    }

    async fn append(&mut self, partition: u64, draft: Draft) -> Result<Appended, StoreError> {
        append_with(
            self.client,
            partition,
            draft,
            &mut self.frontiers,
            self.policy.as_ref(),
        )
        .await
    }

    async fn append_slot(&mut self, partition: u64, slot: Slot) -> Result<Appended, StoreError> {
        append_slot_with(self.client, partition, slot, &mut self.frontiers).await
    }

    async fn read(&self, partition: u64, offset: u64) -> Result<Slot, StoreError> {
        read(self.client, partition, offset).await
    }

    async fn scan(
        &self,
        partition: u64,
        from: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Record)>, StoreError> {
        scan(self.client, partition, from, limit).await
    }

    async fn erase_parts(
        &mut self,
        partition: u64,
        offset: u64,
        parts: &[usize],
    ) -> Result<(), StoreError> {
        erase_parts(self.client, partition, offset, parts, None).await
    }

    async fn compact(&mut self, partition: u64, offsets: &[u64]) -> Result<(), StoreError> {
        compact(self.client, partition, offsets).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erased_masks() {
        assert_eq!(erased_mask([]), 0);
        assert_eq!(erased_mask([0]), 1);
        assert_eq!(erased_mask([1, 2]), 0b110);
        assert_eq!(erased_mask([15]), i16::MIN);
        assert_eq!(erased_mask([40]), i16::MIN);
        assert_eq!(erased_mask([0, 200]), i16::MIN | 1);
    }
}
