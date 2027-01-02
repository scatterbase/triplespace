//! What every projection needs: the tenant and name of a partition, the record's parts
//! decoded, the operation a change-set record carries, and the header key a subject's
//! records are filed under.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use scatter_log::cbor::{self, Value};
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::Applied;
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_ids::TriplespaceId as _;
use scatter_wikibase_model::id::EntityId;

/// The change-set payload type.
pub const PAYLOAD_CHANGESET: &str = "scatter:v0/changeset";
/// The log-event payload type.
pub const PAYLOAD_LOGEVENT: &str = "scatter:v0/logevent";
/// A reclaimed account (0088 §8; 0018 A17), projected as `reclaim/reclaim`.
pub const PAYLOAD_RECLAIM: &str = "scatter:v0/reclaim";
/// The keyed-surrogate mapping payload type (0009 §7).
pub const PAYLOAD_KEYED_SURROGATE: &str = "scatter:v0/keyed-surrogate";

/// The longest text that `view` and `ops` index, in bytes, and the most that the texts of one
/// index entry come to together. An entry must fit in a third of a Postgres page, which is
/// 2,704 bytes: the rest of it is for the tenant, the graph and the numbers beside them.
pub const MAX_KEY: usize = 2_000;

/// Whether one index entry can hold these texts ([`MAX_KEY`]). The log takes longer ones, and
/// a row that no index can hold stops composition for everyone, so there is none (03 §4.3).
#[must_use]
pub fn indexable(texts: &[&str]) -> bool {
    texts.iter().map(|t| t.len()).sum::<usize>() <= MAX_KEY
}

/// `view.activity.target_kind` codes.
pub mod target_kind {
    /// An entity, by ID.
    pub const ENTITY: i16 = 1;
    /// A page, by page ID.
    pub const PAGE: i16 = 2;
    /// An actor, by key.
    pub const ACTOR: i16 = 3;
    /// A job, by ID.
    pub const JOB: i16 = 4;
    /// A record, as `{partition}:{offset}`.
    pub const RECORD: i16 = 5;
    /// A title, as `{ns}:{title}` with the namespace by number: a `view.page_link` row's
    /// target page, existing or not, so that a link follows the title as MediaWiki's
    /// `pagelinks` does.
    pub const TITLE: i16 = 6;
}

/// A partition's tenant and graph name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    /// The tenant slug, `""` for an instance partition.
    pub tenant: String,
    /// The graph name: `local`, `mirror/wikidata`, `pages`, `log`, …
    pub name: String,
}

impl PartitionInfo {
    /// Whether the partition holds mirrored entities: a provider's mirror, or a tenant's
    /// entity source (0078 §4).
    #[must_use]
    pub fn is_mirror(&self) -> bool {
        self.name.starts_with("mirror/") || self.name.starts_with("source/")
    }

    /// Whether the partition is a tenant's entity source.
    #[must_use]
    pub fn is_source(&self) -> bool {
        self.name.starts_with("source/")
    }

    /// The provider slug of a mirror partition.
    #[must_use]
    pub fn provider_slug(&self) -> Option<&str> {
        self.name
            .strip_prefix("mirror/")
            .or_else(|| self.name.strip_prefix("source/"))
    }
}

/// A connection that answers what changes rarely, from a cache where it keeps one:
/// `log.partition` (which tenant and graph a partition is, and which partition a tenant's
/// graph is), and the clusters entities are members of. Partition rows are fixed at
/// creation, so a unit of work ([`crate::PgCx`]) answers them from its cache after the
/// first lookup; a plain client asks the tables each time; a server's read path answers
/// both from the process's L0 (03 §9.2, §12.2). The cluster methods' defaults ask the
/// tables, which is what a unit of work must do: it reads the rows it has just written.
pub trait Partitions: PgClient {
    /// The tenant and name of a partition.
    fn partition_info(
        &self,
        partition: u64,
    ) -> impl Future<Output = Result<PartitionInfo, String>> + Send;

    /// The partition of a graph: the tenant's own for `local` and `pages`, the
    /// instance's (`""`) for a mirror (0018 §2). `None` when no such partition exists.
    fn partition_of(
        &self,
        tenant: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<u64>, String>> + Send;

    /// The cluster `id` is a member of on `tenant` ([`crate::identity::membership`]).
    fn membership(
        &self,
        tenant: &str,
        id: &str,
    ) -> impl Future<Output = Result<Option<crate::identity::Membership>, String>> + Send
    where
        Self: Sized,
    {
        crate::identity::membership(self, tenant, id)
    }

    /// The canonical member of each of `ids` that is a non-canonical member of a cluster
    /// ([`crate::identity::canonical_map`]).
    fn canonical_map(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, String>, String>> + Send
    where
        Self: Sized,
    {
        crate::identity::canonical_map(self, tenant, ids)
    }

    /// The property each of `ids` stands for that is a local property a redirect retired
    /// ([`crate::identity::retired_properties`]).
    fn retired_properties(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, String>, String>> + Send
    where
        Self: Sized,
    {
        crate::identity::retired_properties(self, tenant, ids)
    }

    /// The other members of the cluster of each of `ids` an exact match may serve
    /// ([`crate::identity::exact_matches`]).
    fn exact_matches(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, Vec<String>>, String>> + Send
    where
        Self: Sized,
    {
        crate::identity::exact_matches(self, tenant, ids)
    }

    /// The current ACL of each of these targets, by key, from `view.acl`; a target with
    /// none is not in the map ([`crate::acl_read::acls_by_key`]).
    fn acls(
        &self,
        tenant: &str,
        keys: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, scatter_actors::Acl>, String>> + Send
    where
        Self: Sized,
    {
        crate::acl_read::acls_by_key(self, tenant, keys)
    }

    /// The sets each of these `kind` members (`page`, by page ID, or `entity`) is in, from
    /// `view.set_member`; one that is in none is not in the map
    /// ([`crate::acl_read::sets_by_member`]).
    fn sets_of(
        &self,
        tenant: &str,
        kind: &'static str,
        ids: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, Vec<u64>>, String>> + Send
    where
        Self: Sized,
    {
        crate::acl_read::sets_by_member(self, tenant, kind, ids)
    }

    /// The tenant's ACLs whose `read` restriction encloses something other than its own
    /// target, from `view.acl` ([`crate::acl_read::enclosing_acls`]): what the index of a
    /// viewer is built from (09 §9.2).
    fn enclosing_acls(
        &self,
        tenant: &str,
    ) -> impl Future<Output = Result<Vec<scatter_actors::Acl>, String>> + Send
    where
        Self: Sized,
    {
        crate::acl_read::enclosing_acls(self, tenant)
    }

    /// The members of each of these sets, from `view.set_member`; a set with none is not
    /// in the map ([`crate::acl_read::members_by_set`]).
    fn members_of(
        &self,
        tenant: &str,
        sets: &[u64],
    ) -> impl Future<Output = Result<BTreeMap<u64, Vec<scatter_actors::acl::SetMember>>, String>> + Send
    where
        Self: Sized,
    {
        crate::acl_read::members_by_set(self, tenant, sets)
    }

    /// Which hosts an item of the tenant may link to, and the sites they are
    /// ([`crate::link_hosts::of`]): what every read of an entity with a sitelink asks.
    fn link_rules(
        &self,
        tenant: &str,
    ) -> impl Future<Output = Result<Arc<crate::link_hosts::LinkRules>, String>> + Send
    where
        Self: Sized,
    {
        async move { Ok(Arc::new(crate::link_hosts::of(self, tenant).await?)) }
    }

    /// The tenant's L0 epoch as this reader holds it ([`l0_epoch`]): read once and kept
    /// by a reader that serves one request.
    fn l0_epoch(&self, tenant: &str) -> impl Future<Output = Result<i64, String>> + Send
    where
        Self: Sized,
    {
        l0_epoch(self, tenant)
    }

    /// Whether this reader remembers that no ACL of the tenant refuses the principal
    /// anything, under the tenant's epoch (03 §12.2). A reader with no cache remembers
    /// nothing.
    fn nothing_hidden(
        &self,
        _tenant: &str,
        _principal: &str,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        async { Ok(false) }
    }

    /// Remembers that for [`Self::nothing_hidden`].
    fn remember_nothing_hidden(
        &self,
        _tenant: &str,
        _principal: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Ok(()) }
    }
}

/// Moves the tenant's L0 epoch on (03 §12.2; 0014 A39, A52), in the transaction that
/// changes one of its ACLs or a set's members, or that erases something of the tenant's,
/// so that from the moment that transaction commits every process's L0 stops serving what
/// it holds under the old epoch, no version `ETag` hashed under it is current (03 §9.3),
/// and no L1 entry whose key names it is asked for (03 §9.4).
///
/// The new epoch is the clock in microseconds, or one past the old where that is ahead:
/// so a tenant dropped and made again under its slug never reaches an epoch the old one
/// had, whose entries a process may still hold. With no row the epoch is 0, which only a
/// tenant that never had an ACL, a set or an erasure is at.
///
/// # Errors
///
/// The database's.
pub async fn bump_l0_epoch<C: PgClient>(client: &C, tenant: &str) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO ops.visibility_epoch (tenant, epoch, l0_epoch)
             VALUES ($1, 0, (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
             ON CONFLICT (tenant) DO UPDATE
             SET l0_epoch = greatest(ops.visibility_epoch.l0_epoch + 1, EXCLUDED.l0_epoch)",
            &[&tenant],
        )
        .await
        .map_err(|e| describe(&e))?;
    Ok(())
}

/// The tenant's L0 epoch as it stands (see [`bump_l0_epoch`]); 0 before its first ACL or
/// erasure.
///
/// # Errors
///
/// The database's.
pub async fn l0_epoch<C: PgClient>(client: &C, tenant: &str) -> Result<i64, String> {
    Ok(client
        .query_opt(
            "SELECT l0_epoch FROM ops.visibility_epoch WHERE tenant = $1",
            &[&tenant],
        )
        .await
        .map_err(|e| describe(&e))?
        .map_or(0, |r| r.get(0)))
}

/// The channel on which the projections say, at commit, that what a server's L0 holds of a
/// tenant has changed (03 §9.2; 0014 A38): `cluster:{tenant}` when its clusters, links,
/// blocks or retired IDs change, `registry:{tenant}` when its registry does. The empty
/// tenant is the shared view, which every tenant reads.
pub const L0_CHANNEL: &str = "ts_l0";

/// Says on [`L0_CHANNEL`] that `kind` changed for `tenant`. Postgres delivers it when the
/// transaction commits, and not at all if it rolls back, and sends one of each payload per
/// transaction however often it is said.
///
/// # Errors
///
/// The database's.
pub async fn l0_changed<C: PgClient>(client: &C, kind: &str, tenant: &str) -> Result<(), String> {
    client
        .execute(
            "SELECT pg_notify($1, $2)",
            &[&L0_CHANNEL, &format!("{kind}:{tenant}")],
        )
        .await
        .map_err(|e| describe(&e))?;
    Ok(())
}

/// The registry's row for a partition.
async fn lookup_info<C: PgClient>(client: &C, partition: u64) -> Result<PartitionInfo, String> {
    let row = scatter_log_postgres::registry::describe(client, partition)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("partition {partition} is not registered"))?;
    Ok(PartitionInfo {
        tenant: row.tenant.unwrap_or_default(),
        name: row.name,
    })
}

/// The partition of a tenant's graph, asked of the registry.
async fn lookup_partition<C: PgClient>(
    client: &C,
    tenant: &str,
    name: &str,
) -> Result<Option<u64>, String> {
    let tenant = (!tenant.is_empty()).then_some(tenant);
    Ok(scatter_log_postgres::registry::find(client, tenant, name)
        .await
        .map_err(|e| e.to_string())?
        .map(|r| r.partition))
}

/// A plain client, and a pooled connection outside a unit of work, ask the registry.
macro_rules! uncached_partitions {
    ($($t:ty),*) => {$(
        impl Partitions for $t {
            async fn partition_info(&self, partition: u64) -> Result<PartitionInfo, String> {
                lookup_info(self, partition).await
            }

            async fn partition_of(&self, tenant: &str, name: &str) -> Result<Option<u64>, String> {
                lookup_partition(self, tenant, name).await
            }
        }
    )*};
}
uncached_partitions!(
    tokio_postgres::Client,
    tokio_postgres::Transaction<'_>,
    deadpool_postgres::ClientWrapper,
    deadpool_postgres::Object,
    triplespace_db::lease::Conn
);

/// The tenant and name of a partition.
pub async fn partition_info<C: Partitions>(
    client: &C,
    partition: u64,
) -> Result<PartitionInfo, String> {
    client.partition_info(partition).await
}

/// The partition of a graph (see [`Partitions::partition_of`]).
pub async fn partition_of<C: Partitions>(
    client: &C,
    tenant: &str,
    name: &str,
) -> Result<Option<u64>, String> {
    client.partition_of(tenant, name).await
}

/// The record's comment part as text; `None` when erased, `null` or not text.
pub fn comment(record: &Record) -> Option<String> {
    record
        .body()
        .comment()
        .value()
        .ok()
        .flatten()
        .and_then(|v| v.as_text().map(str::to_owned))
}

/// The record's attestation part; `None` when erased.
pub fn attestation(record: &Record) -> Option<Value> {
    record.body().attestation().value().ok().flatten()
}

/// The attestation's `actor`, `job` and `tags`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attested {
    /// The actor key, absent when erased or hidden.
    pub actor: Option<String>,
    /// The job ID, for a record a job wrote.
    pub job: Option<u64>,
    /// Change tags.
    pub tags: Vec<String>,
}

/// Reads the attestation's common fields.
#[must_use]
pub fn attested(record: &Record) -> Attested {
    let Some(a) = attestation(record) else {
        return Attested::default();
    };
    Attested {
        actor: a.get("actor").and_then(Value::as_text).map(str::to_owned),
        job: a.get("job").and_then(Value::as_u64),
        tags: match a.get("tags") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_text)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        },
    }
}

/// The operation a change-set record carries; `None` when its content is erased.
///
/// Several projections read the operation of the record being applied, and one reads the
/// record back from the store: decoding it each time (the canonical-CBOR check re-encodes
/// it, then serde builds the `Operation`) was about two-fifths of a Wikidata sync's client
/// CPU (`docs/testing/performance.md` §8). Decoding is a pure function of the content
/// bytes, so decoded operations are kept (`DECODED`) with a copy of their bytes and
/// returned again, shared, when the bytes are equal. Every distinct record is still decoded
/// and checked once, unless the operation was put there by whoever encoded it ([`warm`]).
/// A block of records ([`decode_block`]) is decoded before the first projection reads it,
/// so that each projection after it finds the block's operations instead of decoding them
/// again.
pub fn operation(record: &Record) -> Result<Option<Arc<Operation>>, String> {
    let Some(bytes) = record.body().content().bytes() else {
        return Ok(None);
    };
    if let Some(hit) = with_decoded(|d| d.get(bytes).map(|e| e.op.clone())) {
        return Ok(hit);
    }
    let op = decode_operation(record)?.map(Arc::new);
    remember(vec![(
        bytes.to_vec(),
        Entry {
            op: op.clone(),
            hash: scatter_log::hash::content_hash(bytes),
            rows: None,
        },
    )]);
    Ok(op)
}

/// The content hash of a record's content (`Body::content_hash`), `None` when erased:
/// kept with the decoded operation, since a block's hashes are computed with its
/// operations ([`decode_block`], [`warm`]) instead of one by one on the projections' thread.
#[must_use]
pub fn content_hash(record: &Record) -> Option<scatter_log::hash::Hash> {
    let bytes = record.body().content().bytes()?;
    Some(
        with_decoded(|d| d.get(bytes).map(|e| e.hash))
            .unwrap_or_else(|| scatter_log::hash::content_hash(bytes)),
    )
}

/// The shared rows [`crate::entities`] computed ahead for a record's content in `graph`
/// ([`warm`]), if it did.
pub(crate) fn warmed_rows(record: &Record, graph: &str) -> Option<Arc<crate::entities::RowCore>> {
    let bytes = record.body().content().bytes()?;
    with_decoded(|d| d.get(bytes).and_then(|e| e.rows.clone())).filter(|rows| rows.graph == graph)
}

/// What a bootstrap load's preparing threads do for the projections
/// (`scatter_ingest::Warm`; 0013 A74): keep the operation a record's body was just encoded
/// from, as [`operation`] would decode it, with its content hash and, for a mirror's `put`,
/// the entity's shared rows (`entities::RowCore`), so that the coordinator applying
/// the block decodes and computes none of it. An operation encodes to one canonical form
/// and decodes back to itself, which the equivalence of a bootstrap load with the ordinary
/// sync tests. `json` is a `put`'s entity's canonical JSON, when the caller has it.
pub fn warm(graph: &str, body: &scatter_log::body::Body, op: Operation, json: Option<&str>) {
    let rows = crate::entities::RowCore::ahead(graph, &op, json).map(Arc::new);
    keep_encoded(body, op, rows);
}

/// What the ordinary write path does for the projections (`IngestStore::encoded`): keep
/// the operation a record's body was just encoded from, with its content hash, as
/// [`warm`] does but for the entity rows, which only a bootstrap block's set-based path
/// reads. The projections that apply the record then decode none of it.
pub fn remember_encoded(body: &scatter_log::body::Body, op: Operation) {
    keep_encoded(body, op, None);
}

fn keep_encoded(
    body: &scatter_log::body::Body,
    op: Operation,
    rows: Option<Arc<crate::entities::RowCore>>,
) {
    let Some(bytes) = body.content().bytes() else {
        return;
    };
    remember(vec![(
        bytes.to_vec(),
        Entry {
            op: Some(Arc::new(op)),
            hash: scatter_log::hash::content_hash(bytes),
            rows,
        },
    )]);
}

/// The operation in a record's content, decoded and checked.
fn decode_operation(record: &Record) -> Result<Option<Operation>, String> {
    match content(record)? {
        None => Ok(None),
        Some(value) => Ok(Some(
            cbor::from_value::<Operation>(value)
                .map_err(|e| format!("not a change-set operation: {e}"))?,
        )),
    }
}

/// Decodes the operations of a block of records that [`operation`] has not decoded yet, and
/// hashes their content ([`content_hash`]), on as many threads as the machine has, and
/// keeps both. A projection applying a
/// block calls this first; it is idempotent, so the projections after it find the block
/// decoded. A record that does not decode is left for [`operation`] to report.
pub fn decode_block(records: &[Record]) {
    let todo: Vec<&Record> = with_decoded(|d| {
        records
            .iter()
            .filter(|r| {
                r.body()
                    .content()
                    .bytes()
                    .is_some_and(|b| d.get(b).is_none())
            })
            .collect()
    });
    if todo.len() < 2 {
        return;
    }
    let decoded = par_map(todo, |r| {
        let op = decode_operation(r).ok()?.map(Arc::new);
        let bytes = r.body().content().bytes()?;
        let hash = scatter_log::hash::content_hash(bytes);
        Some((
            bytes.to_vec(),
            Entry {
                op,
                hash,
                rows: None,
            },
        ))
    });
    remember(decoded.into_iter().flatten().collect());
}

pub use scatter_projection::par_map;

/// Keeps decoded operations, forgetting the oldest when the cache is full: a block's
/// operations are read by the projections over that block, then not again, and those
/// [`warm`] keeps are kept in the order their blocks come.
///
/// What it forgets is dropped after the lock is released: the last reference to an
/// operation frees its whole entity, which for a large item is long enough work that the
/// preparing threads and the coordinator, all filing or reading here, queued behind it.
fn remember(decoded: Vec<(Vec<u8>, Entry)>) {
    let forgotten = with_decoded(|d| {
        let mut forgotten = Vec::new();
        for (bytes, entry) in decoded {
            forgotten.extend(d.insert(bytes, entry));
        }
        while d.len > DECODED_MAX || d.bytes > DECODED_MAX_BYTES {
            if !d.evict_oldest(&mut forgotten) {
                break;
            }
        }
        forgotten
    });
    drop(forgotten);
}

/// How many decoded operations are kept, and how many content bytes they may come from: a
/// bootstrap load's records prepared ahead of the coordinator (`triplespace-cli`'s window,
/// about 200 per worker thread) and the blocks being applied, without a run of
/// megabyte-sized items holding much.
const DECODED_MAX: usize = 8192;
const DECODED_MAX_BYTES: usize = 128 << 20;

/// Decoded operations by their content bytes, oldest first, with how many there are and
/// the bytes' total length. They are filed by a [`fingerprint`] of the bytes and found by
/// comparing the bytes whole: hashing every byte of every lookup (records run to
/// megabytes) was two-fifths of a bootstrap load's coordinator
/// (`docs/testing/performance.md` §8).
#[derive(Default)]
struct Decoded {
    ops: std::collections::HashMap<u64, Vec<(Vec<u8>, u64, Entry)>>,
    order: std::collections::VecDeque<(u64, u64)>,
    next: u64,
    len: usize,
    bytes: usize,
}

/// What a record's content bytes decoded to, their content hash, and the entity's shared
/// rows if they were computed ahead ([`warm`]).
struct Entry {
    op: Option<Arc<Operation>>,
    hash: scatter_log::hash::Hash,
    rows: Option<Arc<crate::entities::RowCore>>,
}

impl Decoded {
    fn get(&self, bytes: &[u8]) -> Option<&Entry> {
        self.ops
            .get(&fingerprint(bytes))?
            .iter()
            .find(|(b, _, _)| b.as_slice() == bytes)
            .map(|(_, _, e)| e)
    }

    /// Keeps `entry` for `bytes`, replacing what was kept for them: an entry from [`warm`]
    /// carries rows a decoded one lacks. Returns what it did not keep, for the caller to
    /// drop outside the lock.
    fn insert(&mut self, bytes: Vec<u8>, entry: Entry) -> Option<(Vec<u8>, Entry)> {
        let fp = fingerprint(&bytes);
        let seq = self.next;
        self.next += 1;
        let bucket = self.ops.entry(fp).or_default();
        if let Some(slot) = bucket.iter_mut().find(|(b, _, _)| *b == bytes) {
            let unkept = if entry.rows.is_some() || slot.2.rows.is_none() {
                std::mem::replace(&mut slot.2, entry)
            } else {
                entry
            };
            return Some((bytes, unkept));
        }
        self.len += 1;
        self.bytes += bytes.len();
        bucket.push((bytes, seq, entry));
        self.order.push_back((fp, seq));
        None
    }

    /// Forgets the oldest entry, pushing it onto `forgotten` for the caller to drop
    /// outside the lock (nothing is pushed when its slot was already gone). False when
    /// there was nothing to forget.
    fn evict_oldest(&mut self, forgotten: &mut Vec<(Vec<u8>, Entry)>) -> bool {
        let Some((fp, seq)) = self.order.pop_front() else {
            return false;
        };
        if let Some(bucket) = self.ops.get_mut(&fp) {
            if let Some(i) = bucket.iter().position(|(_, s, _)| *s == seq) {
                let (bytes, _, entry) = bucket.swap_remove(i);
                self.len -= 1;
                self.bytes -= bytes.len();
                forgotten.push((bytes, entry));
            }
            if bucket.is_empty() {
                self.ops.remove(&fp);
            }
        }
        true
    }
}

/// A cheap stand-in for content bytes in [`Decoded`]: their length and three 32-byte
/// windows (the start, the middle, the end). Bytes that differ only elsewhere share a
/// fingerprint, which costs a comparison, never a wrong answer.
fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let n = bytes.len();
    let w = 32.min(n);
    let mid = (n - w) / 2;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    n.hash(&mut h);
    bytes[..w].hash(&mut h);
    bytes[mid..mid + w].hash(&mut h);
    bytes[n - w..].hash(&mut h);
    h.finish()
}

/// Content bytes decoded, what they decoded to, and their hash: one cache for the process,
/// since a bootstrap load's preparing threads fill it for the coordinator ([`warm`]).
static DECODED: std::sync::LazyLock<std::sync::Mutex<Decoded>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Decoded::default()));

fn with_decoded<T>(f: impl FnOnce(&mut Decoded) -> T) -> T {
    f(&mut DECODED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Whether `name` is a keyed type (0009 §4), as `domain` is.
fn keyed_type(name: &str) -> bool {
    scatter_keyed::KeyedRegistry::default_registry()
        .by_name(name)
        .is_some()
}

/// Whether `id` is a keyed entity's, whose records are filed under a surrogate and not
/// under the ID (0009 §7). An entity source's ID has the same shape, with a colon
/// (0078 §2), but its prefix is no keyed type (0078 §3 rule 1 keeps the names apart),
/// and its key is the ID itself.
#[must_use]
pub fn is_keyed(id: &EntityId) -> bool {
    id.form() == IdForm::Keyed && id.keyed_parts().is_some_and(|(name, _)| keyed_type(name))
}

/// The header key a subject's records are filed under: the entity ID itself, or for a
/// keyed entity ([`is_keyed`]) its surrogate as `{type}#{n}` (0009 §7), looked up in
/// `view.keyed_surrogate`. `None` for a keyed entity that has no surrogate yet.
pub async fn header_key_for<C: PgClient>(
    client: &C,
    id: &EntityId,
) -> Result<Option<String>, String> {
    if !is_keyed(id) {
        return Ok(Some(id.as_str().to_string()));
    }
    let (keyed_type, key) = id.keyed_parts().ok_or("a keyed ID has a type and a key")?;
    let row = client
        .query_opt(
            "SELECT surrogate FROM view.keyed_surrogate WHERE tenant = '' AND keyed_type = $1 AND key = $2",
            &[&keyed_type, &key],
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.map(|r| surrogate_key(keyed_type, r.get::<_, i64>(0))))
}

/// A Postgres error as a projection reports it: the driver's summary with the server's
/// message, code and detail ([`scatter_log_postgres::describe`]).
#[must_use]
pub fn describe(e: &tokio_postgres::Error) -> String {
    scatter_log_postgres::describe(e)
}

/// The error to report from statements sent down the connection together, given each
/// one's (`None` for those that succeeded): the first that is not the aborted
/// transaction's. Once one statement fails, the transaction refuses the rest with
/// `25P02`, and which of the answers a join sees first depends on timing; reporting that
/// one would hide the cause (03 §6.2; 0083 A11). The first error given when every one is
/// the aborted transaction's, and an empty string when there is none.
#[must_use]
pub fn cause<const N: usize>(errors: [Option<String>; N]) -> String {
    let aborted = format!(
        "[{}]",
        tokio_postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION.code()
    );
    let mut errors = errors.into_iter().flatten().peekable();
    let first = errors.peek().cloned().unwrap_or_default();
    errors.find(|e| !e.contains(&aborted)).unwrap_or(first)
}

/// The header key of a surrogate, `domain#17`.
#[must_use]
pub fn surrogate_key(keyed_type: &str, surrogate: i64) -> String {
    format!("{keyed_type}#{surrogate}")
}

/// Splits a surrogate header key into its type and number.
#[must_use]
pub fn parse_surrogate_key(key: &str) -> Option<(&str, i64)> {
    let (t, n) = key.split_once('#')?;
    Some((t, n.parse().ok()?))
}

/// The keyed type and the surrogate number a header key is, where it is a keyed entity's.
/// The model reads `domain#17` as an ID of its own kind of type letters, which it is not,
/// so a key is asked here before it is parsed as an ID.
fn keyed_key(key: &str) -> Option<(&str, i64)> {
    parse_surrogate_key(key).filter(|(name, _)| keyed_type(name))
}

/// The entity a header key names by itself: every entity's but a keyed one, whose key is
/// its surrogate and names it only through [`entity_named`]. `None` for a key that is no
/// entity's, such as a page's ID.
#[must_use]
pub fn entity_of_key(key: &str) -> Option<EntityId> {
    if keyed_key(key).is_some() {
        return None;
    }
    EntityId::parse(key).ok()
}

/// The entity a header key names, a keyed one's found by its surrogate in
/// `view.keyed_surrogate`: what [`header_key_for`] turned into the key. A record whose
/// content is erased says what it was about in its key alone (01 §5.3). `None` for a key
/// that is no entity's, and for a surrogate whose mapping is gone.
///
/// # Errors
///
/// The database's.
pub async fn entity_named<C: PgClient>(client: &C, key: &str) -> Result<Option<EntityId>, String> {
    let Some((keyed_type, surrogate)) = keyed_key(key) else {
        return Ok(entity_of_key(key));
    };
    let row = client
        .query_opt(
            "SELECT key FROM view.keyed_surrogate
              WHERE tenant = '' AND keyed_type = $1 AND surrogate = $2",
            &[&keyed_type, &surrogate],
        )
        .await
        .map_err(|e| describe(&e))?;
    // An erased mapping keeps its number and no key.
    Ok(row
        .and_then(|r| r.get::<_, Option<String>>(0))
        .and_then(|key| EntityId::parse(&format!("{keyed_type}:{key}")).ok()))
}

/// A page's `random` (`page_random`, 03 §4.5), as SQL over the statement's `$1` (the
/// tenant) and `$2` (the page ID): the first 52 bits of the MD5 of `{tenant}:{page_id}`,
/// as a fraction in [0, 1). It is a function of the page, not a draw, so that a rebuild
/// projects the same value the write path did (0047 A29). Migration
/// `0025_page_random.sql` computes the same over existing rows.
#[macro_export]
macro_rules! page_random_sql {
    () => {
        "(('x' || substr(md5($1::text || ':' || $2::bigint::text), 1, 13))::bit(52)::bigint)::double precision / 4503599627370496.0"
    };
}

/// Quotes a string for use inside SQL text.
#[must_use]
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The tenant of a partition, `""` for an instance partition (0018 §2).
pub async fn tenant_of<C: Partitions>(client: &C, partition: u64) -> Result<String, String> {
    Ok(client.partition_info(partition).await?.tenant)
}

/// The layer a membership or block record is in: `tenant` for a tenant's own partition,
/// `instance` for an instance partition (0040 §5).
#[must_use]
pub fn layer_of(tenant: &str) -> &'static str {
    if tenant.is_empty() {
        "instance"
    } else {
        "tenant"
    }
}

/// A record's content part, decoded; `None` when erased or `null`.
pub fn content(record: &Record) -> Result<Option<Value>, String> {
    match record.body().content().value().map_err(|e| e.to_string())? {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(v)),
    }
}

/// CBOR to JSON for a `jsonb` column: byte strings, which JSON lacks, become lower-case
/// hex text, so a `key:` record's public key is still inspectable.
#[must_use]
pub fn to_jsonb(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Int(i) => i64::try_from(*i)
            .map(serde_json::Value::from)
            .or_else(|_| u64::try_from(*i).map(serde_json::Value::from))
            .unwrap_or_else(|_| serde_json::Value::String(i.to_string())),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Bytes(b) => serde_json::Value::String(scatter_log::hash::hex(b)),
        Value::Text(t) => serde_json::Value::String(t.clone()),
        Value::Array(a) => serde_json::Value::Array(a.iter().map(to_jsonb).collect()),
        Value::Map(m) => serde_json::Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Value::Text(t) => t.clone(),
                        other => other.to_string(),
                    };
                    (key, to_jsonb(v))
                })
                .collect(),
        ),
    }
}

/// A header key split at its first colon: `kind:code`, `acl:page:7` → `("acl", "page:7")`.
#[must_use]
pub fn split_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(':')
}

/// The time a header's µs-since-epoch becomes, for `timestamptz` columns.
#[must_use]
pub fn time_of(micros: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_micros(micros)
}

/// The offset as `bigint`.
pub fn offset_db(record: &Record) -> Result<i64, String> {
    scatter_log_postgres::ids::to_db(record.header().offset).map_err(|e| e.to_string())
}

/// How many keys' statements a projection sends at once ([`by_key`]).
pub(crate) const PIPELINE_WIDTH: usize = 32;

/// Runs the futures together on the caller's task and returns their results in order, or
/// the first error in order once all have finished. Statements the futures send on one
/// connection while the others wait are pipelined by the driver: sent without waiting
/// for the answers before them.
pub(crate) async fn join_all<T>(
    mut futures: Vec<scatter_projection::BoxFuture<'_, Result<T, String>>>,
) -> Result<Vec<T>, String> {
    let mut results: Vec<Option<Result<T, String>>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|task| {
        let mut waiting = false;
        for (future, result) in futures.iter_mut().zip(results.iter_mut()) {
            if result.is_none() {
                match future.as_mut().poll(task) {
                    std::task::Poll::Ready(r) => *result = Some(r),
                    std::task::Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    results
        .into_iter()
        .map(|r| r.expect("every future finished"))
        .collect()
}

/// Applies a block's records a key at a time (0013 A93): the records of one header key in
/// order, the keys together, [`PIPELINE_WIDTH`] at a time, so that the statements of
/// different keys are pipelined rather than each waiting for the one before. For a
/// projection whose rows for a record are its key's alone: what it reads and writes for
/// one key is then untouched by another's, and the rows are those of applying the
/// records in order. A record with no key is applied by itself.
pub(crate) async fn by_key<'r, 'f, F>(
    records: impl IntoIterator<Item = &'r Record>,
    apply: &'f F,
) -> Result<Applied, String>
where
    'r: 'f,
    F: Fn(&'r Record) -> scatter_projection::BoxFuture<'f, Result<Applied, String>> + Sync,
{
    by_key_groups(records, &|group: Vec<&'r Record>| {
        Box::pin(async move {
            let mut applied = Applied::default();
            for record in group {
                let a = apply(record).await?;
                applied.rows += a.rows;
                applied.fanout.extend(a.fanout);
            }
            Ok(applied)
        })
    })
    .await
}

/// [`by_key`], with each key's records handed over together, in order: for a projection
/// that can do better by a key's records than one after another.
pub(crate) async fn by_key_groups<'r, 'f, F>(
    records: impl IntoIterator<Item = &'r Record>,
    apply: &'f F,
) -> Result<Applied, String>
where
    'r: 'f,
    F: Fn(Vec<&'r Record>) -> scatter_projection::BoxFuture<'f, Result<Applied, String>> + Sync,
{
    let mut groups: Vec<Vec<&'r Record>> = Vec::new();
    let mut index: std::collections::BTreeMap<&'r str, usize> = std::collections::BTreeMap::new();
    for record in records {
        match record.header().key.as_deref() {
            Some(key) => {
                if let Some(&i) = index.get(key) {
                    groups[i].push(record);
                } else {
                    index.insert(key, groups.len());
                    groups.push(vec![record]);
                }
            }
            None => groups.push(vec![record]),
        }
    }
    let mut out = Applied::default();
    let mut groups = groups.into_iter();
    loop {
        let futures: Vec<scatter_projection::BoxFuture<'f, Result<Applied, String>>> =
            groups.by_ref().take(PIPELINE_WIDTH).map(apply).collect();
        if futures.is_empty() {
            break;
        }
        for a in join_all(futures).await? {
            out.rows += a.rows;
            out.fanout.extend(a.fanout);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cause_is_not_the_aborted_transaction() {
        let aborted = || Some("db error: current transaction is aborted [25P02]".to_string());
        let refused = || Some("db error: Q2 refused [P0001]".to_string());
        assert_eq!(cause([aborted(), None, refused()]), refused().unwrap());
        assert_eq!(cause([refused(), aborted()]), refused().unwrap());
        assert_eq!(cause([None, aborted()]), aborted().unwrap());
        assert_eq!(cause::<2>([None, None]), "");
    }

    fn tombstone_record(id: &str) -> Record {
        let op = Operation::Tombstone {
            id: EntityId::parse(id).unwrap(),
            upstream: scatter_wikibase_changeset::Upstream::revision(7, None),
        };
        let body = scatter_log::body::Body::core(
            &cbor::to_value(&op).unwrap(),
            &Value::Null,
            &Value::Null,
        )
        .unwrap();
        let header = scatter_log::header::Header {
            version: 1,
            partition: 7,
            offset: 3,
            appended_at: 1_790_000_000_000_042,
            payload_type: PAYLOAD_CHANGESET.into(),
            key: Some(id.into()),
            commitment: [0; 32],
            revid: None,
            logid: None,
            page_id: None,
        };
        Record::seal(header, body)
    }

    fn tombstoned(record: &Record) -> String {
        match operation(record).unwrap().as_deref() {
            Some(Operation::Tombstone { id, .. }) => id.to_string(),
            other => panic!("{other:?}"),
        }
    }

    /// The decoded operation is reused for equal content bytes, a copy read back from the
    /// store included, and never for a different record (performance.md §8).
    #[test]
    fn operations_are_decoded_once_per_content() {
        let a = tombstone_record("WDQ1");
        let b = tombstone_record("WDQ2");
        assert_eq!(tombstoned(&a), "WDQ1");
        assert_eq!(tombstoned(&a), "WDQ1", "again, from the cache");
        let read_back = Record::decode(&a.encode()).unwrap();
        assert_eq!(
            tombstoned(&read_back),
            "WDQ1",
            "equal bytes, another allocation"
        );
        assert_eq!(tombstoned(&b), "WDQ2", "a different record is decoded");
        assert_eq!(tombstoned(&a), "WDQ1", "and back");
        let mut erased = a.clone();
        erased.body_mut().erase(scatter_log::body::CONTENT).unwrap();
        assert!(
            operation(&erased).unwrap().is_none(),
            "erased content is none"
        );
    }

    /// The cache forgets its oldest entries first, so those kept ahead of the coordinator
    /// outlast the blocks it has applied; bytes sharing a fingerprint stay apart.
    #[test]
    fn the_cache_forgets_the_oldest_first() {
        let entry = || Entry {
            op: None,
            hash: [0; 32],
            rows: None,
        };
        let mut d = Decoded::default();
        let same_shape = |c: u8| {
            let mut b = vec![0u8; 200];
            b[50] = c; // outside the fingerprint's three windows
            b
        };
        assert_eq!(fingerprint(&same_shape(1)), fingerprint(&same_shape(2)));
        assert!(d.insert(same_shape(1), entry()).is_none());
        assert!(d.insert(same_shape(2), entry()).is_none());
        assert!(d.insert(vec![3; 10], entry()).is_none());
        let unkept = d.insert(vec![3; 10], entry());
        assert_eq!(
            unkept.map(|(b, _)| b),
            Some(vec![3; 10]),
            "handed back to drop"
        );
        assert_eq!((d.len, d.bytes), (3, 410), "an equal insert replaces");
        assert!(d.get(&same_shape(1)).is_some() && d.get(&same_shape(2)).is_some());
        let mut gone = Vec::new();
        assert!(d.evict_oldest(&mut gone));
        let gone: Vec<_> = gone.into_iter().map(|(b, _)| b).collect();
        assert_eq!(gone, [same_shape(1)], "the oldest goes first, handed back");
        assert!(d.get(&same_shape(1)).is_none());
        assert!(d.get(&same_shape(2)).is_some() && d.get(&[3; 10]).is_some());
        let mut rest = Vec::new();
        assert!(d.evict_oldest(&mut rest) && d.evict_oldest(&mut rest));
        assert!(!d.evict_oldest(&mut rest));
        assert_eq!(rest.len(), 2);
        assert_eq!((d.len, d.bytes), (0, 0));
    }

    #[test]
    fn jsonb_conversion() {
        let v = Value::map(vec![
            (Value::text("k"), Value::Bytes(vec![0xab, 0xcd])),
            (Value::text("n"), Value::Int(5)),
            (Value::text("big"), Value::Int(i128::from(u64::MAX))),
            (
                Value::text("a"),
                Value::Array(vec![Value::Bool(true), Value::Null]),
            ),
        ]);
        let j = to_jsonb(&v);
        assert_eq!(j["k"], "abcd");
        assert_eq!(j["n"], 5);
        assert_eq!(j["big"], u64::MAX);
        assert_eq!(j["a"][0], true);
        assert_eq!(split_key("acl:page:7"), Some(("acl", "page:7")));
        assert_eq!(layer_of(""), "instance");
        assert_eq!(layer_of("librarybase"), "tenant");
        assert_eq!(surrogate_key("domain", 17), "domain#17");
        assert_eq!(parse_surrogate_key("domain#17"), Some(("domain", 17)));
        assert_eq!(parse_surrogate_key("Q17"), None);
        // 0009 §7; 0078 §2: a key names its entity but for a keyed one's, which is a
        // surrogate; and only a keyed type's ID is filed under one.
        let named = |key: &str| entity_of_key(key).map(|id| id.as_str().to_string());
        assert_eq!(named("Q17").as_deref(), Some("Q17"));
        assert_eq!(named("lb:Q17").as_deref(), Some("lb:Q17"));
        assert_eq!(named("domain#17"), None);
        assert_eq!(named("17"), None);
        let keyed = |id: &str| is_keyed(&EntityId::parse(id).unwrap());
        assert!(keyed("domain:example.org") && !keyed("lb:Q17") && !keyed("Q17"));
        assert_eq!(quote("it's"), "'it''s'");
    }

    /// A future that waits one poll, so that futures run together take turns.
    struct Turn(bool);

    impl Future for Turn {
        type Output = ();
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            task: &mut std::task::Context<'_>,
        ) -> std::task::Poll<()> {
            if self.0 {
                std::task::Poll::Ready(())
            } else {
                self.0 = true;
                task.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        }
    }

    /// [`by_key`] applies a key's records in order and the keys together (0013 A93): the
    /// second key starts before the first has finished, and each key's records come in
    /// the order they were given; an error comes back once every key has finished.
    #[tokio::test]
    async fn keys_are_applied_together_and_each_in_order() {
        let mut records = Vec::new();
        for (offset, id) in ["Q1", "Q2", "Q1", "Q2", "Q1"].into_iter().enumerate() {
            let record = tombstone_record(id);
            let mut header = record.header().clone();
            header.offset = offset as u64;
            records.push(Record::seal(header, record.body().clone()));
        }
        let seen: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());
        let seen = &seen;
        let applied = by_key(&records, &|record: &Record| {
            Box::pin(async move {
                Turn(false).await;
                let h = record.header();
                seen.lock()
                    .unwrap()
                    .push((h.key.clone().unwrap_or_default(), h.offset));
                Ok(Applied::rows(1))
            })
        })
        .await
        .unwrap();
        assert_eq!(applied.rows, 5);
        let order = seen.lock().unwrap().clone();
        let of = |key: &str| -> Vec<u64> {
            order
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, o)| *o)
                .collect()
        };
        assert_eq!(of("Q1"), vec![0, 2, 4], "a key's records in order");
        assert_eq!(of("Q2"), vec![1, 3]);
        assert_eq!(
            order[..2]
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            vec!["Q1", "Q2"],
            "the keys take turns: {order:?}"
        );

        let failed = by_key(&records, &|record: &Record| {
            Box::pin(async move {
                Turn(false).await;
                if record.header().offset == 1 {
                    Err("the second record fails".to_string())
                } else {
                    Ok(Applied::rows(1))
                }
            })
        })
        .await;
        assert_eq!(failed.unwrap_err(), "the second record fails");
    }
}
