//! What a job needs of the store, beyond the projection [`Backend`] it extends: appending
//! inside the same unit of work the projections run in (0013 §7), the per-tenant
//! sequences and their floors (0013 §6; 0035 §4), the version cursor (0002 §8.4), match
//! keys (0002 §8.5), surrogates (0009 §7) and the property type map (0002 §8.6).
//!
//! The Postgres implementation lives with the surfaces; [`crate::memory::MemoryIngest`]
//! is the in-memory one the tests use.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use scatter_log::hash::Hash;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::{Appended, Draft};
use scatter_log::tree::Frontier;
use scatter_projection::Backend;
use scatter_providers::Registry;
use scatter_wikibase_changeset::MatchKey;
use scatter_wikibase_model::entity::Sitelink;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::SiteRegistry;
use scatter_wikibase_model::value::DataType;

use crate::IngestError;
use crate::adopt::Floors;

/// Why a store without concurrent bootstrap blocks refuses to write one.
const NOT_CONCURRENT: &str = "this store writes one bootstrap block at a time";

/// A partition's head as a job leaves it ([`IngestStore::written_head`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenHead {
    /// The number of records: the next offset.
    pub size: u64,
    /// The tree head over them.
    pub root: [u8; 32],
    /// For a `hashed` partition, the last sealed segment's number and root.
    pub sealed: Option<(u64, [u8; 32])>,
}

impl WrittenHead {
    /// The JSON a finish record carries for the partition of graph `graph`.
    #[must_use]
    pub fn to_json(&self, graph: &str) -> serde_json::Value {
        let mut m = serde_json::json!({
            "graph": graph,
            "size": self.size,
            "root": scatter_log::hash::hex(&self.root),
        });
        if let Some((n, root)) = &self.sealed {
            m["sealed"] = serde_json::json!({"segment": n, "root": scatter_log::hash::hex(root)});
        }
        m
    }
}

/// An entity that holds a page as a sitelink ([`IngestStore::sitelink_holders`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageHolder {
    /// The entity.
    pub entity: String,
    /// Whether the link is the tenant's own, not a mirror's or a source's.
    pub local: bool,
}

/// A per-tenant sequence (0013 §6). The instance's own sequences are under the tenant `""`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Sequence {
    /// Header field 7 of a `local` or `pages` record.
    Revision,
    /// Header field 8 of a record that projects as a log event.
    Log,
    /// Header field 9, the first time a key is written.
    Page,
    /// A minted entity type's counter, by type name (`item`, `property`).
    Entity(String),
    /// A keyed type's surrogate counter (0009 §7), instance-wide.
    Surrogate(String),
    /// Job IDs (0011 §6.3), minted by the instance.
    Job,
    /// Local user IDs (0007 §3), per tenant.
    User,
    /// The tenant's surrogates, `actor:{n}` (0007 §5, A27).
    ActorSurrogate,
}

/// A graph's current record for an entity: the version cursor of 0002 §8.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The record's offset in the graph's partition.
    pub offset: u64,
    /// The upstream version the record carries, if any.
    pub version: Option<String>,
    /// `H(0x03 ‖ content)` of the record.
    pub content_hash: [u8; 32],
    /// The record's `appended_at`, µs since the epoch.
    pub synced_at: u64,
    /// The size the record declared, or its content length.
    pub size: u64,
}

/// An adoption a tenant ran before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierAdoption {
    /// Its job.
    pub job_id: u64,
    /// The source's base URL.
    pub source: String,
    /// When its start record was appended, by that record: what it wrote is no older, and
    /// what was made here before it is.
    pub started: u64,
    /// The floors it set: a number up to them is the source's, and one above them was given
    /// out here (0035 §4). `None` where its record does not say.
    pub floors: Option<Floors>,
}

/// The IDs above one number, up to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Not among them, nor anything below it.
    pub above: u64,
    /// The last of them.
    pub to: u64,
}

impl Span {
    /// Whether `n` is among them.
    #[must_use]
    pub fn holds(&self, n: u64) -> bool {
        n > self.above && n <= self.to
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.to <= self.above
    }
}

/// A record by the numbers its header has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbered {
    /// Its offset.
    pub offset: u64,
    /// Its page ID.
    pub page_id: Option<u64>,
    /// Its revision ID.
    pub revid: Option<u64>,
}

/// Where a tenant's revision is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionAt {
    /// The partition.
    pub partition: u64,
    /// The key of its record: the entity, or the page's ID.
    pub key: String,
    /// The offset.
    pub offset: u64,
}

/// The record a draft became, from where and when it was appended.
fn sealed_as(draft: Draft, partition: u64, appended: &Appended) -> Record {
    let at = appended.appended_at.unwrap_or(draft.appended_at);
    draft.dated(at).seal(partition, appended.offset)
}

/// What the store knows beyond the pipeline's backend.
pub trait IngestStore: Backend {
    /// Held while a sync job of one tenant, source and graph runs: released when dropped,
    /// and by the database when the process dies (0011 A37).
    type LoadLock: Send;

    /// Takes the load lock of a tenant, source and graph, waiting at most `wait` for it
    /// (`None`: as long as it takes); [`IngestError::LoadRunning`] when it is not had in
    /// time. Every sync job holds it, so a job found `running` once it is held is one whose
    /// process died (0011 A36, A37).
    fn lock_load(
        &self,
        tenant: &str,
        source: &str,
        graph: &str,
        wait: Option<std::time::Duration>,
    ) -> impl Future<Output = Result<Self::LoadLock, IngestError>> + Send;

    /// The one time the unit of work's records take, header field 3 (0013 A136, A137; 03
    /// §6.1): `asked`, the writer's clock, or what the store dates them instead so that none
    /// is before a record it already holds. The first append settles it; a writer that needs
    /// it sooner asks here, once it holds the partition it writes to.
    fn time(
        &self,
        cx: &mut Self::Cx,
        asked: u64,
    ) -> impl Future<Output = Result<u64, IngestError>> + Send;

    /// Appends a draft to a partition inside the unit of work, at the unit's [`Self::time`].
    fn append(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        draft: Draft,
    ) -> impl Future<Output = Result<Appended, IngestError>> + Send;

    /// [`Self::append`], returning the record the draft became: sealing hashes every part
    /// of its body, and the write path goes on to project the record. The default seals
    /// it again; a store that sealed it to append it returns that.
    fn append_sealed(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        draft: Draft,
    ) -> impl Future<Output = Result<(Appended, Record), IngestError>> + Send {
        async move {
            let appended = self.append(cx, partition, draft.clone()).await?;
            let record = sealed_as(draft, partition, &appended);
            Ok((appended, record))
        }
    }

    /// Verifies a client signature a write submitted (01 §2.4; 0015 §1) inside the write's
    /// unit of work: `signature` must be by a key `actor` holds in `tenant`, current and
    /// valid at the time the unit's records take, which is [`Self::time`] of `asked`, and must
    /// verify over `preimage`, [`scatter_log::hash::signature_preimage`] of the content and
    /// comment parts the write is about to append. The default knows no keys and refuses
    /// every signature.
    ///
    /// # Errors
    ///
    /// [`IngestError::BadSignature`] for a signature that is not accepted; the store's.
    fn verify_signature(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        actor: &str,
        signature: &crate::write::ClientSignature,
        preimage: &scatter_log::hash::Hash,
        asked: u64,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, tenant, actor, preimage, asked);
        let key = signature.key.clone();
        async move {
            Err(IngestError::bad_signature(format!(
                "this store holds no signing keys, so key `{key}` cannot be checked"
            )))
        }
    }

    /// Hands the projections an operation the write path has just encoded into `body`,
    /// before the record is appended: a projection that would otherwise decode the
    /// record's content can keep what it was encoded from (0013 A74). The default does
    /// nothing.
    fn encoded(&self, body: &scatter_log::body::Body, op: scatter_wikibase_changeset::Operation) {
        let _ = (body, op);
    }

    /// Whether a bootstrap load may write several blocks at once, each in a unit of work
    /// of its own (0013 §9, A82): whether [`Self::share_partition`], [`Self::frontier`],
    /// [`Self::write_sealed`] and [`Self::advance_partition`] are implemented and units of
    /// work run concurrently. The default is `false`, and a load then writes one block at a
    /// time.
    fn concurrent_blocks(&self) -> bool {
        false
    }

    /// Takes a partition for a block of a bootstrap load until the unit of work ends, beside
    /// the load's other blocks (0013 §9, A132): [`Self::lock_partition`], and so every other
    /// writer, waits for the blocks that hold it so, and a block that asks after a writer
    /// that waits waits for that writer. Only for a store whose
    /// [`Self::concurrent_blocks`] is `true`; the default refuses.
    fn share_partition(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, partition);
        async { Err(IngestError::Adapter(NOT_CONCURRENT.into())) }
    }

    /// The right edge of the tree over a partition's first `size` records, from which a load
    /// folds on after another writer's records (0013 §9, A132). Only for a store whose
    /// [`Self::concurrent_blocks`] is `true`; the default refuses.
    fn frontier(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        size: u64,
    ) -> impl Future<Output = Result<Frontier, IngestError>> + Send {
        let _ = (cx, partition, size);
        async { Err(IngestError::Adapter(NOT_CONCURRENT.into())) }
    }

    /// Writes a block a bootstrap load has sealed at offsets it assigned, with the tree
    /// nodes its leaves complete, which the load folded in order (0013 §9, A82). Takes no
    /// lock on the partition's row and leaves its next offset alone: the load moves it with
    /// [`Self::advance_partition`] once every earlier block has committed. Only for a
    /// store whose [`Self::concurrent_blocks`] is `true`; the default refuses.
    fn write_sealed(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        records: &[Record],
        nodes: &[(u32, u64, Hash)],
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, partition, records, nodes);
        async { Err(IngestError::Adapter(NOT_CONCURRENT.into())) }
    }

    /// Moves a partition's next offset from `start` to `end`, last in a bootstrap block's
    /// unit of work (0013 §9, A82), whose records are dated `at`. Fails if the next offset is
    /// not `start`, which would mean a block committing out of order. Only for a store whose
    /// [`Self::concurrent_blocks`] is `true`; the default refuses.
    fn advance_partition(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        start: u64,
        end: u64,
        at: u64,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, partition, start, end, at);
        async { Err(IngestError::Adapter(NOT_CONCURRENT.into())) }
    }

    /// Appends drafts at consecutive offsets of a partition inside the unit of work, each
    /// with its body's commitment, which the caller computed: bootstrap mode's block write
    /// (0013 §9). Returns the records in order. The default appends one at a time; a store
    /// with a bulk path (binary `COPY` in Postgres) overrides it.
    fn append_many(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        drafts: Vec<(Draft, Hash)>,
    ) -> impl Future<Output = Result<Vec<Record>, IngestError>> + Send {
        async move {
            let mut out = Vec::with_capacity(drafts.len());
            for (draft, _) in drafts {
                let appended = self.append(cx, partition, draft.clone()).await?;
                out.push(sealed_as(draft, partition, &appended));
            }
            Ok(out)
        }
    }

    /// Refreshes the query planner's statistics on the tables a load writes. A bootstrap
    /// load (0013 §9) grows them from nothing faster than a database's own statistics
    /// keep up with, and a plan chosen for an empty table (an index that narrows only by
    /// tenant) costs a scan of every row written so far, on every block. The default does
    /// nothing: a store without a planner has nothing to refresh.
    fn refresh_statistics(
        &self,
        cx: &mut Self::Cx,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = cx;
        async { Ok(()) }
    }

    /// Whether the current unit of work's commit waits until it is on disk. A bootstrap
    /// load's blocks do not (0013 §9, A72): a crash loses the last blocks committed, never
    /// consistency, and the load's last unit, which waits, makes everything before it
    /// durable. Only for the unit of work in `cx`; the default does nothing, for a store
    /// whose commit has no such choice.
    fn commit_waits_for_disk(
        &self,
        cx: &mut Self::Cx,
        wait: bool,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, wait);
        async { Ok(()) }
    }

    /// What a job's finish record says of a partition it wrote (0006 A24, A36): its size
    /// and root inside the unit of work, and for a `hashed` partition its last sealed
    /// segment's number and root. Nothing is signed.
    fn written_head(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
    ) -> impl Future<Output = Result<WrittenHead, IngestError>> + Send;

    /// Says that a job has ended, and which partitions it wrote, once the unit of work
    /// commits: whatever signs the log's heads signs these then, not when its cadence comes
    /// to them (01 §4.2; 0006 A36). The default does nothing, for a store nothing signs.
    fn job_ended(
        &self,
        cx: &mut Self::Cx,
        partitions: &[u64],
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, partitions);
        async { Ok(()) }
    }

    /// How many records a partition holds: its next offset. Zero is the empty partition a
    /// bootstrap load requires (0013 §9).
    fn partition_size(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
    ) -> impl Future<Output = Result<u64, IngestError>> + Send;

    /// The record at an offset; `None` when compacted away.
    fn read(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        offset: u64,
    ) -> impl Future<Output = Result<Option<Record>, IngestError>> + Send;

    /// The highest revision ID any record under a key in a partition carries (header
    /// field 7), whatever the record is: the revisions a mirror has claimed for an entity,
    /// a tombstone or a redirect in between notwithstanding (0092 §2: an undeleted entity
    /// comes back at a revision already recorded).
    fn highest_revid(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        key: &str,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send;

    /// Holds back every other append to a partition until the unit of work ends, so that a
    /// base check made after it sees every record appended before its own write (0006 §8,
    /// A45). The default does nothing, for a store whose units of work never overlap.
    fn lock_partition(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
    ) -> impl Future<Output = Result<(), IngestError>> + Send {
        let _ = (cx, partition);
        async { Ok(()) }
    }

    /// The offset of a key's record with a revision ID in a partition (header field 7).
    fn offset_of_revid(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        key: &str,
        revid: u64,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send;

    /// [`Self::offset_of_revid`] for several revision IDs of one key; those with no record
    /// are absent. The default asks one at a time.
    fn offsets_of_revids(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        key: &str,
        revids: &[u64],
    ) -> impl Future<Output = Result<BTreeMap<u64, u64>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for &revid in revids {
                if let Some(offset) = self.offset_of_revid(cx, partition, key, revid).await? {
                    out.insert(revid, offset);
                }
            }
            Ok(out)
        }
    }

    /// Every record under a key in a partition, in offset order.
    fn records_of_key(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        key: &str,
    ) -> impl Future<Output = Result<Vec<Record>, IngestError>> + Send;

    /// Every graph but `local` that holds a current record for an entity, the tenant's and
    /// the instance's, with that record's offset (`view.entity_source`).
    fn sources_of(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity_id: &EntityId,
    ) -> impl Future<Output = Result<Vec<(String, u64)>, IngestError>> + Send;

    /// Whether a statement projected onto an entity (06 §7.6) has this ID. The default
    /// knows of none.
    fn projected_statement(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity_id: &EntityId,
        statement: &str,
    ) -> impl Future<Output = Result<bool, IngestError>> + Send {
        let _ = (cx, tenant, entity_id, statement);
        async { Ok(false) }
    }

    /// The header of the newest record under a key in a partition, with its offset.
    fn latest_for_key(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        key: &str,
    ) -> impl Future<Output = Result<Option<(u64, Header)>, IngestError>> + Send;

    /// [`Self::latest_for_key`] for several keys of a partition at once; keys with no record
    /// are absent. The default asks one at a time.
    fn latest_for_keys(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        keys: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, (u64, Header)>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for key in keys {
                if let Some(found) = self.latest_for_key(cx, partition, key).await? {
                    out.insert(key.clone(), found);
                }
            }
            Ok(out)
        }
    }

    /// The offset of the newest record under `key` in `partition` when the page, thread or
    /// entity it names was erased whole (0006 A39, A64, A71). A page or a thread was when no
    /// record under the key has its content any more, an upload to a file page among them.
    /// An entity was when an erasure after its newest record named it by its key, besides:
    /// each of its change sets can be erased on its own, the only one it has among them, and
    /// the entity stands. The default erases nothing.
    fn erased_whole(
        &self,
        _cx: &mut Self::Cx,
        _partition: u64,
        _key: &str,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send {
        async move { Ok(None) }
    }

    /// The page ID a key already has, in any partition the tenant reads (its own and the
    /// shared ones), since every record for a key repeats it (0015 §2).
    fn page_id_of(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send;

    /// The partition of a graph: a tenant's `local`, `pages`, `log` or `actors`, or with
    /// the tenant `""` the instance's `log` or a `mirror/{slug}` (0018 §2).
    fn partition(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        graph: &str,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send;

    /// The next value of a sequence.
    fn next_id(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        sequence: &Sequence,
    ) -> impl Future<Output = Result<u64, IngestError>> + Send;

    /// The next `n` values of a sequence, in order: a block for a bootstrap load
    /// (0013 §9). The default takes them one at a time.
    fn next_ids(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        sequence: &Sequence,
        n: usize,
    ) -> impl Future<Output = Result<Vec<u64>, IngestError>> + Send {
        async move {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(self.next_id(cx, tenant, sequence).await?);
            }
            Ok(out)
        }
    }

    /// Raises a sequence past `consumed`, never lowering it (0035 §4).
    fn floor(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        sequence: &Sequence,
        consumed: u64,
    ) -> impl Future<Output = Result<(), IngestError>> + Send;

    /// A graph's cursor for an entity (`view.entity_source`).
    fn cursor(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity_id: &EntityId,
        graph: &str,
    ) -> impl Future<Output = Result<Option<Cursor>, IngestError>> + Send;

    /// [`Self::cursor`] for several entities at once: a sync's unit read set-based
    /// (0013 A76). Those with no cursor are absent. The default asks one at a time.
    fn cursors(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity_ids: &[EntityId],
        graph: &str,
    ) -> impl Future<Output = Result<BTreeMap<EntityId, Cursor>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for id in entity_ids {
                if let Some(c) = self.cursor(cx, tenant, id, graph).await? {
                    out.insert(id.clone(), c);
                }
            }
            Ok(out)
        }
    }

    /// [`Self::read`] at several offsets of a partition at once, by offset; a compacted
    /// slot is absent. The default reads one at a time.
    fn read_many(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        offsets: &[u64],
    ) -> impl Future<Output = Result<BTreeMap<u64, Record>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for &offset in offsets {
                if let Some(r) = self.read(cx, partition, offset).await? {
                    out.insert(offset, r);
                }
            }
            Ok(out)
        }
    }

    /// [`Self::highest_revid`] for several keys of a partition at once; keys with no
    /// revision are absent. The default asks one at a time.
    fn highest_revids(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        keys: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, u64>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for key in keys {
                if let Some(r) = self.highest_revid(cx, partition, key).await? {
                    out.insert(key.clone(), r);
                }
            }
            Ok(out)
        }
    }

    /// Those of `keys` that are held in `partition` (01 §5.4; 0006 A66; 0126 A64): keys of a
    /// mirror or of a tenant's entity source that a takedown erased, which nothing writes
    /// until they are released.
    /// The default holds none.
    fn held(
        &self,
        _cx: &mut Self::Cx,
        _partition: u64,
        _keys: &[String],
    ) -> impl Future<Output = Result<BTreeSet<String>, IngestError>> + Send {
        async move { Ok(BTreeSet::new()) }
    }

    /// [`Self::page_id_of`] for several keys at once; keys with no page ID yet are absent.
    /// The default asks one at a time.
    fn page_ids_of(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        keys: &[String],
    ) -> impl Future<Output = Result<BTreeMap<String, u64>, IngestError>> + Send {
        async move {
            let mut out = BTreeMap::new();
            for key in keys {
                if let Some(p) = self.page_id_of(cx, tenant, key).await? {
                    out.insert(key.clone(), p);
                }
            }
            Ok(out)
        }
    }

    /// Every entity a graph currently contributes to, for the `snapshot` sweep.
    fn entities_of_graph(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        graph: &str,
    ) -> impl Future<Output = Result<Vec<EntityId>, IngestError>> + Send;

    /// The keyed entity each upstream item of a key-mapped provider owns
    /// (`view.keyed_map`, merge aliases excluded), as the mirror graph `graph` last
    /// recorded it: upstream item ID → keyed ID (0009 §9).
    fn keyed_owners(
        &self,
        cx: &mut Self::Cx,
        graph: &str,
    ) -> impl Future<Output = Result<BTreeMap<String, EntityId>, IngestError>> + Send;

    /// The entity a match key finds (`view.identifier` for an identifier key; the entity
    /// itself, if present, for a foreign ID).
    fn find_match(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        key: &MatchKey,
    ) -> impl Future<Output = Result<Option<EntityId>, IngestError>> + Send;

    /// The surrogate of a keyed entity, if one was minted (`view.keyed_surrogate`).
    fn surrogate(
        &self,
        cx: &mut Self::Cx,
        keyed_type: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<u64>, IngestError>> + Send;

    /// Per link of `links`, the entities that hold its page as a sitelink in the tenant's
    /// resolved view, a mirror's included, the one that has the page first (06 §4.5), and
    /// whoever may read them.
    fn sitelink_holders(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        registry: &Registry,
        links: &[Sitelink],
    ) -> impl Future<Output = Result<Vec<Vec<PageHolder>>, IngestError>> + Send;

    /// Which of `hosts` an item of the tenant may not link to, each with the setting whose
    /// list does not permit it (06 §4.4).
    fn denied_hosts(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        hosts: &BTreeSet<String>,
    ) -> impl Future<Output = Result<BTreeMap<String, String>, IngestError>> + Send;

    /// The site aliases of the tenant: its own over the embedded ones (06 §4.3).
    fn sites(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
    ) -> impl Future<Output = Result<SiteRegistry, IngestError>> + Send;

    /// Each of `links` as the tenant stores it, in their order: one to a page of its own by
    /// the page's permanent address, and any other as it is; or why it cannot be one (06
    /// §4.6).
    fn own_pages(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        links: Vec<Sitelink>,
    ) -> impl Future<Output = Result<Vec<Result<Sitelink, String>>, IngestError>> + Send;

    /// The members of the cluster an entity is in on a tenant, itself included; none where
    /// it is in none.
    fn cluster_of(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity: &str,
    ) -> impl Future<Output = Result<Vec<String>, IngestError>> + Send;

    /// A property's data type, from the resolved view.
    fn datatype(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        property: &EntityId,
    ) -> impl Future<Output = Result<Option<DataType>, IngestError>> + Send;

    /// The key schemes a property's own statements restrict its values to (04 §3.9;
    /// 0110 A7), as written; none for a property that takes any key of its type, and in a
    /// store that keeps no role bindings.
    fn key_schemes(
        &self,
        _cx: &mut Self::Cx,
        _tenant: &str,
        _property: &EntityId,
    ) -> impl Future<Output = Result<Vec<String>, IngestError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Whether every change-set record in a partition is an `adopt` (0035 §2,
    /// precondition 3): true for an empty partition. A record that no longer says who wrote
    /// it, since it was erased, is not held against it (0035 A17).
    fn only_adoptions(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
    ) -> impl Future<Output = Result<bool, IngestError>> + Send;

    /// The surrogate actor key, `actor:{n}`, a tenant already minted for a raw value of a
    /// surrogate kind (`anonymous`, `imported`), from its actor records (0007 §5, A27).
    fn surrogate_actor(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        kind: &str,
        raw: &str,
    ) -> impl Future<Output = Result<Option<String>, IngestError>> + Send;

    /// The tenant's earlier adoption jobs (`view.job` with mode `adopt`).
    fn adoptions(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
    ) -> impl Future<Output = Result<Vec<EarlierAdoption>, IngestError>> + Send;

    /// The highest floor the tenant's adoptions set for a type of entity, 0 where none set
    /// one (0035 §4): a number of the type at or below it was drawn before the floor was
    /// raised.
    fn entity_floor(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        entity_type: &str,
    ) -> impl Future<Output = Result<u64, IngestError>> + Send {
        async move {
            Ok(self
                .adoptions(cx, tenant)
                .await?
                .iter()
                .filter_map(|a| a.floors.as_ref()?.entity.get(entity_type).copied())
                .max()
                .unwrap_or(0))
        }
    }

    /// [`Self::page_id_of`] an entity and [`Self::entity_floor`] of its type: what the write
    /// of a new one asks, in one trip where the store can.
    fn page_id_and_floor(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        key: &str,
        entity_type: &str,
    ) -> impl Future<Output = Result<(Option<u64>, u64), IngestError>> + Send {
        async move {
            Ok((
                self.page_id_of(cx, tenant, key).await?,
                self.entity_floor(cx, tenant, entity_type).await?,
            ))
        }
    }

    /// The tenant's own accounts that have one of these keys or one of these names, as
    /// `(key, name)`: under the lock of its `actors`, as they are until the unit of work
    /// ends. One that vanished (07 §3.2) is found by the placeholder it shows, and not by its
    /// key, since that is no name of its own.
    fn named_accounts(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        keys: &[String],
        names: &[String],
    ) -> impl Future<Output = Result<Vec<(String, String)>, IngestError>> + Send;

    /// The tenant's partitions whose records take page IDs and revision IDs from its
    /// sequences, by name: `local` and `pages`, and in a store that has them its entity
    /// sources'.
    fn numbered_partitions(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
    ) -> impl Future<Output = Result<Vec<u64>, IngestError>> + Send {
        async move {
            let mut out = Vec::new();
            for graph in ["local", "pages"] {
                out.extend(self.partition(cx, tenant, graph).await?);
            }
            Ok(out)
        }
    }

    /// The records of a partition at offset `from` or after it whose page ID is in `pages`
    /// or whose revision ID is in `revisions`.
    fn numbered(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        from: u64,
        pages: Span,
        revisions: Span,
    ) -> impl Future<Output = Result<Vec<Numbered>, IngestError>> + Send;

    /// The page IDs in `pages` that the tenant gave to something that has no record under
    /// them, each with what it is: a talk page, and what the tenant's `log` names from
    /// offset `from` on, a reserved title or a restriction set. An ACL of a page names its
    /// ID there as a reserved title's does, so one that has records under it can be listed
    /// too. The default has none.
    fn page_ids_taken(
        &self,
        _cx: &mut Self::Cx,
        _tenant: &str,
        _pages: Span,
        _log: u64,
        _from: u64,
    ) -> impl Future<Output = Result<Vec<(u64, String)>, IngestError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// The entity IDs kept for creates that have still to come (07 §5.4). The default keeps
    /// none.
    fn entities_reserved(
        &self,
        _cx: &mut Self::Cx,
        _tenant: &str,
    ) -> impl Future<Output = Result<Vec<EntityId>, IngestError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Where the tenant's revisions with these IDs are, whatever entity or page each is of.
    /// One whose record was erased may be absent: [`Self::offsets_of_revids`] finds it.
    fn revisions_at(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        revids: &[u64],
    ) -> impl Future<Output = Result<BTreeMap<u64, RevisionAt>, IngestError>> + Send;

    /// The tenant's jobs still `running` for a source and graph (`view.job`), oldest
    /// first: what the next load of the same source and graph marks interrupted (0011 A36).
    /// A follower's job stays open between its batches (0092 A6), so it is listed only
    /// when `followers` is set.
    fn running_jobs(
        &self,
        cx: &mut Self::Cx,
        tenant: &str,
        source: &str,
        graph: &str,
        followers: bool,
    ) -> impl Future<Output = Result<Vec<u64>, IngestError>> + Send;

    /// Compacts a `latest` partition by the keys of its records at offsets `from..to`
    /// (0013 §3, A96): each such key keeps its newest record, and the one carrying its
    /// highest revision ID where that is older (0092 §2), and loses every other record
    /// wherever it is in the partition. Where the newest record is a tombstone or a redirect, the
    /// older one stays with its content, comment and attestation parts erased (A112, A114). A key a
    /// tenant retains is left whole (0002 §5), and so is a partition whose history policy
    /// is `full`. Returns how many records went.
    fn compact_range(
        &self,
        cx: &mut Self::Cx,
        partition: u64,
        from: u64,
        to: u64,
    ) -> impl Future<Output = Result<u64, IngestError>> + Send;
}

/// Fresh page IDs, the first time a key is written (0015 §2): `owner`'s own sequence for a
/// tenant, below 2^40; for the instance, `log."instance.page_id"` in the instance's page range,
/// `INSTANCE_PAGE_RANGE << 40 | n` (0015 A70), since the range below 2^40 is every tenant's
/// own and a key the instance holds is read on every tenant (04 §5.3).
///
/// # Errors
///
/// The store's, or a counter past the range.
pub async fn fresh_page_ids<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    owner: &str,
    n: usize,
) -> Result<Vec<u64>, IngestError> {
    let ids = store.next_ids(cx, owner, &Sequence::Page, n).await?;
    if !owner.is_empty() {
        return Ok(ids);
    }
    ids.into_iter().map(instance_page_id).collect()
}

/// [`fresh_page_ids`] for one key.
///
/// # Errors
///
/// As [`fresh_page_ids`].
pub async fn fresh_page_id<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    owner: &str,
) -> Result<u64, IngestError> {
    let id = store.next_id(cx, owner, &Sequence::Page).await?;
    if owner.is_empty() {
        instance_page_id(id)
    } else {
        Ok(id)
    }
}

/// `n` from the instance's page sequence, in the instance's page range (0015 A70).
fn instance_page_id(n: u64) -> Result<u64, IngestError> {
    scatter_log::record::global_id(u64::from(scatter_providers::INSTANCE_PAGE_RANGE), n)
        .ok_or_else(|| IngestError::Store(format!("instance page ID {n} is past its range")))
}
