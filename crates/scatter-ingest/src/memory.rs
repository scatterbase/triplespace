//! An in-memory [`IngestStore`] with transactional units of work, for tests: a copy of the
//! state is taken on `begin` and swapped in on `commit`. It keeps the indexes a job reads
//! (cursors, surrogates, match keys, adoption sources) up to date from the records it
//! appends, as the projections would.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log::cbor::Value;
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::{Appended, Draft, check_appendable};
use scatter_projection::memory::WorkQueue;
use scatter_projection::{Backend, ProjectionError, QueueLag, Queued, Work};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{MatchKey, Operation};
use scatter_wikibase_ids::IdForm;
use scatter_wikibase_model::entity::Sitelink;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::sites::SiteRegistry;
use scatter_wikibase_model::statement::SnakKind;
use scatter_wikibase_model::value::{DataType, DataValue};

use crate::IngestError;
use crate::adopt::PAYLOAD_ACTOR;
use crate::job::PAYLOAD_LOGEVENT;
use crate::store::{
    Cursor, EarlierAdoption, IngestStore, Numbered, PageHolder, RevisionAt, Sequence, Span,
};
use crate::write::{PAYLOAD_CHANGESET, PAYLOAD_KEYED_SURROGATE};
use scatter_wikibase_ids::TriplespaceId as _;

/// The payload type of the record an erasure leaves (payloads.md §6).
const PAYLOAD_ERASE: &str = "scatter:v0/erase";

/// A partition.
#[derive(Debug, Clone, Default)]
pub struct Partition {
    /// The tenant, `""` for an instance partition.
    pub tenant: String,
    /// The graph name.
    pub graph: String,
    /// The records, by offset, compacted ones included.
    pub records: Vec<Record>,
    /// The offsets compaction removed (0013 §3).
    pub compacted: BTreeSet<u64>,
}

impl Partition {
    /// The records compaction has not removed, by offset.
    pub fn live(&self) -> impl DoubleEndedIterator<Item = &Record> {
        self.records
            .iter()
            .filter(|r| !self.compacted.contains(&r.header().offset))
    }
}

/// The committed state.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// Projection positions.
    pub positions: BTreeMap<(String, u64), u64>,
    /// Queued fan-out.
    pub work: WorkQueue,
    /// Partitions by ID.
    pub partitions: BTreeMap<u64, Partition>,
    /// The latest time any record was appended at, in any partition.
    pub newest: u64,
    /// Sequences' last values.
    pub sequences: BTreeMap<(String, Sequence), u64>,
    /// `(tenant, entity, graph)` → cursor.
    pub cursors: BTreeMap<(String, String, String), Cursor>,
    /// `(keyed type, key)` → surrogate.
    pub surrogates: BTreeMap<(String, String), u64>,
    /// `(mirror graph, upstream item ID)` → the keyed entity it owns (0009 §9).
    pub keyed_owners: BTreeMap<(String, String), EntityId>,
    /// `(tenant, property, value)` → entity, for identifier match keys.
    pub identifiers: BTreeMap<(String, String, String), EntityId>,
    /// `(tenant, link's site, title)` → the entities that hold it, as the resolved view has
    /// them.
    pub sitelinks: BTreeMap<(String, String, String), Vec<PageHolder>>,
    /// The hosts items may not link to, each with the setting that says so.
    pub denied_hosts: BTreeMap<String, String>,
    /// The tenant's own site aliases, as its setting has them.
    pub site_aliases: serde_json::Value,
    /// The clusters, by tenant.
    pub clusters: Vec<(String, Vec<String>)>,
    /// `(tenant, property)` → data type.
    pub datatypes: BTreeMap<(String, String), DataType>,
    /// The adoption jobs started, by tenant.
    pub adoptions: Vec<(String, EarlierAdoption)>,
    /// `(tenant, job ID)` → `(source, graph)` of the jobs started and not yet closed.
    pub running: BTreeMap<(String, u64), (String, String, bool)>,
    /// Rows test projections write: `(table, key)` → value.
    pub rows: BTreeMap<(String, String), String>,
}

/// A unit of work.
#[derive(Debug)]
pub struct MemoryCx {
    /// The state as this unit sees it.
    pub state: State,
    /// The state as it stood at the last [`Backend::save`].
    saved: Option<State>,
}

impl MemoryCx {
    /// Writes a row, for a test projection.
    pub fn put(&mut self, table: &str, key: &str, value: &str) {
        self.state
            .rows
            .insert((table.into(), key.into()), value.into());
    }
}

/// The store.
#[derive(Debug, Clone, Default)]
pub struct MemoryIngest {
    state: Arc<Mutex<State>>,
    /// What the write path handed the projections ([`IngestStore::encoded`]): each body's
    /// content bytes and the operation it was encoded from, outside any unit of work.
    encoded: Arc<Mutex<Vec<Encoded>>>,
}

/// A body's content bytes and the operation the write path encoded into them.
type Encoded = (Vec<u8>, Operation);

impl MemoryIngest {
    /// Empty.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The content bytes and operations the write path handed over
    /// ([`IngestStore::encoded`]), in order.
    #[must_use]
    pub fn encoded_ops(&self) -> Vec<(Vec<u8>, Operation)> {
        self.encoded.lock().expect("not poisoned").clone()
    }

    /// The committed state.
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("not poisoned")
    }

    /// Registers a partition.
    pub fn create_partition(&self, partition: u64, tenant: &str, graph: &str) {
        self.state().partitions.insert(
            partition,
            Partition {
                tenant: tenant.into(),
                graph: graph.into(),
                records: Vec::new(),
                compacted: BTreeSet::new(),
            },
        );
    }

    /// Sets a property's data type for a tenant.
    pub fn set_datatype(&self, tenant: &str, property: &str, datatype: DataType) {
        self.state()
            .datatypes
            .insert((tenant.into(), property.into()), datatype);
    }

    /// The records of a partition.
    #[must_use]
    pub fn records(&self, partition: u64) -> Vec<Record> {
        self.state()
            .partitions
            .get(&partition)
            .map(|p| p.live().cloned().collect())
            .unwrap_or_default()
    }

    /// The operations of a partition's change-set records, in order.
    #[must_use]
    pub fn operations(&self, partition: u64) -> Vec<Operation> {
        self.records(partition)
            .iter()
            .filter(|r| r.header().payload_type == PAYLOAD_CHANGESET)
            .filter_map(|r| r.body().content().value().ok().flatten())
            .filter_map(|v| scatter_log::cbor::from_value(v).ok())
            .collect()
    }
}

fn store(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// The key-mapped owners, as `view.keyed_map` keeps them: the newest `put` under a key
/// decides who owns it (0009 A13).
fn index_keyed_owner(state: &mut State, graph: &str, id: &EntityId, op: &Operation) {
    let Operation::Put {
        upstream_id,
        upstream_aliases,
        ..
    } = op
    else {
        return;
    };
    if id.form() != IdForm::Keyed {
        return;
    }
    state.keyed_owners.retain(|(g, u), owned| {
        g != graph
            || (owned != id
                && upstream_id.as_deref() != Some(u.as_str())
                && !upstream_aliases.contains(u))
    });
    if let Some(u) = upstream_id {
        state
            .keyed_owners
            .insert((graph.to_string(), u.clone()), id.clone());
    }
}

/// Keeps the indexes in step with an appended record.
/// Which jobs are running (a `job/start` opens one, any other job event but its rejected
/// lines closes it), and
/// the sources of adoption jobs.
fn index_job(state: &mut State, partition: &Partition, content: &Value, appended_at: u64) {
    if content.get("type").is_some_and(|t| t.text_eq("job"))
        && let Some(action) = content.get("action").and_then(Value::as_text)
        && let Some(id) = content
            .get("target")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_u64)
    {
        let key = (partition.tenant.clone(), id);
        if action == "start" {
            let params = content.get("params");
            let field = |f: &str| {
                params
                    .and_then(|p| p.get(f))
                    .and_then(Value::as_text)
                    .unwrap_or_default()
                    .to_string()
            };
            let follow = params
                .and_then(|p| p.get("args"))
                .and_then(|a| a.get("follow"))
                .is_some_and(|f| matches!(f, Value::Bool(true)));
            state
                .running
                .insert(key, (field("source"), field("graph"), follow));
        } else if action != crate::job::REJECTED_LINES {
            state.running.remove(&key);
        }
    }
    if content.get("type").is_some_and(|t| t.text_eq("job"))
        && content.get("action").is_some_and(|a| a.text_eq("start"))
        && let Some(params) = content.get("params")
        && params.get("mode").is_some_and(|m| m.text_eq("adopt"))
        && let Some(source) = params.get("source").and_then(Value::as_text)
    {
        state.adoptions.push((
            partition.tenant.clone(),
            EarlierAdoption {
                job_id: content
                    .get("target")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_u64)
                    .unwrap_or_default(),
                source: source.to_string(),
                started: appended_at,
                floors: params
                    .get("args")
                    .and_then(|a| a.get("floors"))
                    .and_then(|f| f.to_json().ok())
                    .and_then(|f| serde_json::from_value(f).ok()),
            },
        ));
    }
}

fn index(state: &mut State, partition: &Partition, record: &Record) -> Result<(), IngestError> {
    let h = record.header();
    let Some(content) = record.body().content().value().map_err(store)? else {
        return Ok(());
    };
    match h.payload_type.as_str() {
        PAYLOAD_CHANGESET => {
            let op: Operation = scatter_log::cbor::from_value(content).map_err(store)?;
            let Some(id) = op.subject().and_then(|s| s.entity_id().cloned()) else {
                return Ok(());
            };
            let key = (
                partition.tenant.clone(),
                id.to_string(),
                partition.graph.clone(),
            );
            match &op {
                Operation::Tombstone { .. }
                | Operation::Redirect {
                    upstream: Some(_), ..
                } => {
                    state.cursors.remove(&key);
                }
                _ => {
                    let version = match &op {
                        Operation::Put { upstream, .. } => upstream
                            .revid
                            .map(|r| r.to_string())
                            .or_else(|| upstream.version.clone()),
                        Operation::Adopt { source_revid, .. } => Some(source_revid.to_string()),
                        _ => None,
                    };
                    let size = match &op {
                        Operation::Put { size: Some(s), .. } => *s,
                        _ => record
                            .body()
                            .content()
                            .bytes()
                            .map_or(0, |b| b.len() as u64),
                    };
                    state.cursors.insert(
                        key,
                        Cursor {
                            offset: h.offset,
                            version,
                            content_hash: record
                                .body()
                                .content_hash()
                                .ok_or_else(|| store("content present"))?,
                            synced_at: h.appended_at,
                            size,
                        },
                    );
                }
            }
            index_keyed_owner(state, &partition.graph, &id, &op);
            // Identifier values, for match keys: every external-id statement the
            // operation carries.
            for s in op.statements() {
                if let (Some(DataType::ExternalId), SnakKind::Value(DataValue::String(v))) =
                    (s.mainsnak.datatype.as_ref(), &s.mainsnak.kind)
                {
                    state.identifiers.insert(
                        (
                            partition.tenant.clone(),
                            s.mainsnak.property.to_string(),
                            v.clone(),
                        ),
                        id.clone(),
                    );
                }
            }
        }
        PAYLOAD_KEYED_SURROGATE => {
            let t = content
                .get("keyed_type")
                .and_then(Value::as_text)
                .ok_or_else(|| store("keyed_type"))?;
            let k = content
                .get("key")
                .and_then(Value::as_text)
                .ok_or_else(|| store("key"))?;
            let n = content
                .get("surrogate")
                .and_then(Value::as_u64)
                .ok_or_else(|| store("surrogate"))?;
            state.surrogates.insert((t.to_string(), k.to_string()), n);
        }
        PAYLOAD_LOGEVENT => {
            index_job(state, partition, &content, h.appended_at);
        }
        _ => {}
    }
    Ok(())
}

impl Backend for MemoryIngest {
    type Cx = MemoryCx;

    async fn begin(&self) -> Result<MemoryCx, ProjectionError> {
        Ok(MemoryCx {
            state: self.state().clone(),
            saved: None,
        })
    }

    async fn save(&self, cx: &mut MemoryCx) -> Result<(), ProjectionError> {
        cx.saved = Some(cx.state.clone());
        Ok(())
    }

    /// Every failure is the record's: memory has none of its own.
    async fn undo(&self, cx: &mut MemoryCx, _message: &str) -> Result<bool, ProjectionError> {
        if let Some(saved) = &cx.saved {
            cx.state = saved.clone();
        }
        Ok(true)
    }

    async fn commit(&self, cx: MemoryCx) -> Result<(), ProjectionError> {
        *self.state() = cx.state;
        Ok(())
    }

    async fn rollback(&self, _cx: MemoryCx) -> Result<(), ProjectionError> {
        Ok(())
    }

    async fn applied(
        &self,
        cx: &mut MemoryCx,
        projection: &str,
        partition: u64,
    ) -> Result<u64, ProjectionError> {
        Ok(cx
            .state
            .positions
            .get(&(projection.to_string(), partition))
            .copied()
            .unwrap_or(0))
    }

    async fn set_applied(
        &self,
        cx: &mut MemoryCx,
        projection: &str,
        partition: u64,
        applied: u64,
    ) -> Result<(), ProjectionError> {
        cx.state
            .positions
            .insert((projection.to_string(), partition), applied);
        Ok(())
    }

    async fn queue(&self, cx: &mut MemoryCx, work: &[Work]) -> Result<(), ProjectionError> {
        cx.state.work.queue(work);
        Ok(())
    }

    async fn tenants_waiting(
        &self,
        cx: &mut MemoryCx,
        consumer: &str,
        max_attempts: u32,
    ) -> Result<Vec<String>, ProjectionError> {
        Ok(cx.state.work.tenants_waiting(consumer, max_attempts))
    }

    async fn lock_tenant(
        &self,
        _cx: &mut MemoryCx,
        _consumer: &str,
        _tenant: &str,
    ) -> Result<bool, ProjectionError> {
        Ok(true)
    }

    async fn claim(
        &self,
        cx: &mut MemoryCx,
        consumer: &str,
        tenant: &str,
        limit: usize,
        max_attempts: u32,
    ) -> Result<Vec<Queued>, ProjectionError> {
        Ok(cx.state.work.claim(consumer, tenant, limit, max_attempts))
    }

    /// None: every item here may be given up.
    async fn claim_stalled(
        &self,
        _cx: &mut MemoryCx,
        _consumer: &str,
        _tenant: &str,
        _max_attempts: u32,
    ) -> Result<Vec<Queued>, ProjectionError> {
        Ok(Vec::new())
    }

    async fn finish(&self, cx: &mut MemoryCx, ids: &[u64]) -> Result<(), ProjectionError> {
        cx.state.work.finish(ids);
        Ok(())
    }

    async fn fail(
        &self,
        cx: &mut MemoryCx,
        ids: &[u64],
        _error: &str,
    ) -> Result<(), ProjectionError> {
        cx.state.work.fail(ids);
        Ok(())
    }

    async fn queue_lag(
        &self,
        cx: &mut MemoryCx,
        max_attempts: u32,
    ) -> Result<Vec<QueueLag>, ProjectionError> {
        Ok(cx.state.work.lag(max_attempts))
    }
}

impl IngestStore for MemoryIngest {
    /// One process holds the store, so there is no other load to keep out.
    type LoadLock = ();

    async fn lock_load(
        &self,
        _tenant: &str,
        _source: &str,
        _graph: &str,
        _wait: Option<std::time::Duration>,
    ) -> Result<(), IngestError> {
        Ok(())
    }

    fn encoded(&self, body: &scatter_log::body::Body, op: Operation) {
        if let Some(bytes) = body.content().bytes() {
            self.encoded
                .lock()
                .expect("not poisoned")
                .push((bytes.to_vec(), op));
        }
    }

    /// The size and root; the store keeps no integrity mode, so no sealed segment.
    async fn written_head(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
    ) -> Result<crate::store::WrittenHead, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        let leaves: Vec<_> = p.records.iter().map(Record::leaf).collect();
        Ok(crate::store::WrittenHead {
            size: leaves.len() as u64,
            root: scatter_log::tree::root_of(&leaves),
            sealed: None,
        })
    }

    async fn partition_size(&self, cx: &mut MemoryCx, partition: u64) -> Result<u64, IngestError> {
        cx.state
            .partitions
            .get(&partition)
            .map(|p| p.records.len() as u64)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))
    }

    /// The writer's clock, or the newest record's time where that is later.
    async fn time(&self, cx: &mut MemoryCx, asked: u64) -> Result<u64, IngestError> {
        Ok(asked.max(cx.state.newest))
    }

    async fn append(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        draft: Draft,
    ) -> Result<Appended, IngestError> {
        let at = self.time(cx, draft.appended_at).await?;
        let p = cx
            .state
            .partitions
            .get(&partition)
            .cloned()
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        check_appendable(&draft.payload_type, draft.key.as_deref(), &draft.body)?;
        let offset = p.records.len() as u64;
        let record = draft.dated(at).seal(partition, offset);
        let leaf = record.leaf();
        index(&mut cx.state, &p, &record)?;
        cx.state.newest = at;
        cx.state
            .partitions
            .get_mut(&partition)
            .expect("present")
            .records
            .push(record);
        Ok(Appended {
            offset,
            appended_at: Some(at),
            leaf,
            root: leaf,
        })
    }

    async fn read(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        offset: u64,
    ) -> Result<Option<Record>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        if p.compacted.contains(&offset) {
            return Ok(None);
        }
        Ok(p.records
            .get(usize::try_from(offset).map_err(store)?)
            .cloned())
    }

    async fn highest_revid(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        Ok(p.live()
            .filter(|r| r.header().key.as_deref() == Some(key))
            .filter_map(|r| r.header().revid)
            .max())
    }

    async fn offset_of_revid(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        key: &str,
        revid: u64,
    ) -> Result<Option<u64>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        Ok(p.live()
            .find(|r| r.header().revid == Some(revid) && r.header().key.as_deref() == Some(key))
            .map(|r| r.header().offset))
    }

    async fn sources_of(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        entity_id: &EntityId,
    ) -> Result<Vec<(String, u64)>, IngestError> {
        Ok(cx
            .state
            .cursors
            .iter()
            .filter(|((t, id, graph), _)| {
                (t == tenant || t.is_empty()) && id == entity_id.as_str() && graph != "local"
            })
            .map(|((_, _, graph), c)| (graph.clone(), c.offset))
            .collect())
    }

    async fn latest_for_key(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        key: &str,
    ) -> Result<Option<(u64, Header)>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        Ok(p.live()
            .rev()
            .find(|r| r.header().key.as_deref() == Some(key))
            .map(|r| (r.header().offset, r.header().clone())))
    }

    async fn erased_whole(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        let mut latest = None;
        for r in p.live().filter(|r| r.header().key.as_deref() == Some(key)) {
            if !r.body().content().is_erased() {
                return Ok(None);
            }
            latest = Some(r.header().offset);
        }
        // An erasure of an entity names it; one of a change set, the only one of an entity
        // among them, names an offset (payloads.md §6).
        if let Some(offset) = latest
            && EntityId::parse(key).is_ok()
        {
            let mut named = false;
            for r in p
                .live()
                .filter(|r| r.header().offset > offset && r.header().payload_type == PAYLOAD_ERASE)
            {
                let content = r.body().content().value().map_err(store)?;
                named |= content
                    .as_ref()
                    .and_then(|c| c.get("targets")?.get("key"))
                    .is_some_and(|k| k.text_eq(key));
            }
            if !named {
                return Ok(None);
            }
        }
        Ok(latest)
    }

    async fn page_id_of(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        Ok(cx
            .state
            .partitions
            .values()
            .filter(|p| p.tenant == tenant || p.tenant.is_empty())
            .flat_map(Partition::live)
            .find(|r| r.header().key.as_deref() == Some(key))
            .and_then(|r| r.header().page_id))
    }

    async fn partition(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        graph: &str,
    ) -> Result<Option<u64>, IngestError> {
        Ok(cx
            .state
            .partitions
            .iter()
            .find(|(_, p)| p.tenant == tenant && p.graph == graph)
            .map(|(id, _)| *id))
    }

    async fn next_id(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        sequence: &Sequence,
    ) -> Result<u64, IngestError> {
        let n = cx
            .state
            .sequences
            .entry((tenant.to_string(), sequence.clone()))
            .or_insert(0);
        *n += 1;
        Ok(*n)
    }

    async fn floor(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        sequence: &Sequence,
        consumed: u64,
    ) -> Result<(), IngestError> {
        let n = cx
            .state
            .sequences
            .entry((tenant.to_string(), sequence.clone()))
            .or_insert(0);
        *n = (*n).max(consumed);
        Ok(())
    }

    async fn cursor(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        entity_id: &EntityId,
        graph: &str,
    ) -> Result<Option<Cursor>, IngestError> {
        Ok(cx
            .state
            .cursors
            .get(&(tenant.to_string(), entity_id.to_string(), graph.to_string()))
            .cloned())
    }

    async fn entities_of_graph(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        graph: &str,
    ) -> Result<Vec<EntityId>, IngestError> {
        cx.state
            .cursors
            .keys()
            .filter(|(t, _, g)| t == tenant && g == graph)
            .map(|(_, id, _)| EntityId::parse(id).map_err(store))
            .collect()
    }

    async fn keyed_owners(
        &self,
        cx: &mut MemoryCx,
        graph: &str,
    ) -> Result<BTreeMap<String, EntityId>, IngestError> {
        Ok(cx
            .state
            .keyed_owners
            .iter()
            .filter(|((g, _), _)| g == graph)
            .map(|((_, u), id)| (u.clone(), id.clone()))
            .collect())
    }

    async fn find_match(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        key: &MatchKey,
    ) -> Result<Option<EntityId>, IngestError> {
        match key {
            MatchKey::Identifier(m) => Ok(m.iter().find_map(|(p, v)| {
                cx.state
                    .identifiers
                    .get(&(tenant.to_string(), p.to_string(), v.clone()))
                    .cloned()
            })),
            MatchKey::Entity(id) => {
                let present = cx
                    .state
                    .cursors
                    .keys()
                    .any(|(t, e, _)| (t == tenant || t.is_empty()) && e == id.as_str());
                Ok(present.then(|| id.clone()))
            }
        }
    }

    async fn surrogate(
        &self,
        cx: &mut MemoryCx,
        keyed_type: &str,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        Ok(cx
            .state
            .surrogates
            .get(&(keyed_type.to_string(), key.to_string()))
            .copied())
    }

    async fn sitelink_holders(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        _registry: &Registry,
        links: &[Sitelink],
    ) -> Result<Vec<Vec<PageHolder>>, IngestError> {
        Ok(links
            .iter()
            .map(|l| {
                let key = (tenant.to_string(), l.site.clone(), l.title.clone());
                cx.state.sitelinks.get(&key).cloned().unwrap_or_default()
            })
            .collect())
    }

    async fn denied_hosts(
        &self,
        cx: &mut MemoryCx,
        _tenant: &str,
        hosts: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, String>, IngestError> {
        let denied = cx.state.denied_hosts.iter();
        Ok(denied
            .filter(|(h, _)| hosts.contains(*h))
            .map(|(h, list)| (h.clone(), list.clone()))
            .collect())
    }

    async fn sites(&self, cx: &mut MemoryCx, _tenant: &str) -> Result<SiteRegistry, IngestError> {
        Ok(SiteRegistry::default_registry()
            .with_own(&cx.state.site_aliases)
            .0)
    }

    async fn own_pages(
        &self,
        _cx: &mut MemoryCx,
        _tenant: &str,
        links: Vec<Sitelink>,
    ) -> Result<Vec<Result<Sitelink, String>>, IngestError> {
        Ok(links.into_iter().map(Ok).collect())
    }

    async fn cluster_of(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        entity: &str,
    ) -> Result<Vec<String>, IngestError> {
        let of = |(t, members): &&(String, Vec<String>)| {
            t == tenant && members.iter().any(|m| m == entity)
        };
        let cluster = cx.state.clusters.iter().find(of);
        Ok(cluster.map(|(_, m)| m.clone()).unwrap_or_default())
    }

    async fn datatype(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Option<DataType>, IngestError> {
        Ok(cx
            .state
            .datatypes
            .get(&(tenant.to_string(), property.to_string()))
            .cloned())
    }

    async fn surrogate_actor(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        kind: &str,
        raw: &str,
    ) -> Result<Option<String>, IngestError> {
        let Some((_, p)) = cx
            .state
            .partitions
            .iter()
            .find(|(_, p)| p.tenant == tenant && p.graph == "actors")
        else {
            return Ok(None);
        };
        for r in p.live() {
            let Some(key) = r.header().key.as_deref() else {
                continue;
            };
            if !key.starts_with("actor:") {
                continue;
            }
            let Some(v) = r.body().content().value().map_err(store)? else {
                continue;
            };
            if v.get("kind").is_some_and(|k| k.text_eq(kind))
                && v.get("raw").is_some_and(|k| k.text_eq(raw))
            {
                return Ok(Some(key.to_string()));
            }
        }
        Ok(None)
    }

    async fn only_adoptions(&self, cx: &mut MemoryCx, partition: u64) -> Result<bool, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        for r in p
            .live()
            .filter(|r| r.header().payload_type == PAYLOAD_CHANGESET)
        {
            // An erased record no longer says what it was, and is not held against it.
            let Some(v) = r.body().content().value().map_err(store)? else {
                continue;
            };
            if !v.get("op").is_some_and(|o| o.text_eq("adopt")) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn adoptions(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
    ) -> Result<Vec<EarlierAdoption>, IngestError> {
        Ok(cx
            .state
            .adoptions
            .iter()
            .filter(|(t, _)| t == tenant)
            .map(|(_, a)| a.clone())
            .collect())
    }

    async fn named_accounts(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        keys: &[String],
        names: &[String],
    ) -> Result<Vec<(String, String)>, IngestError> {
        let mut newest = BTreeMap::new();
        for p in cx.state.partitions.values() {
            if p.tenant == tenant && p.graph == "actors" {
                for r in p.live() {
                    let h = r.header();
                    if h.payload_type == PAYLOAD_ACTOR
                        && let Some(key) = &h.key
                    {
                        newest.insert(key.clone(), r);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for (key, record) in newest {
            let Some(content) = record.body().content().value().map_err(store)? else {
                continue;
            };
            let Some(name) = content.get("name").and_then(Value::as_text) else {
                continue;
            };
            let vanished = content.get("status").is_some_and(|s| s.text_eq("vanished"));
            if names.iter().any(|n| n == name) || (!vanished && keys.contains(&key)) {
                out.push((key, name.to_owned()));
            }
        }
        Ok(out)
    }

    async fn numbered(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        from: u64,
        pages: Span,
        revisions: Span,
    ) -> Result<Vec<Numbered>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        Ok(p.live()
            .map(Record::header)
            .filter(|h| {
                h.offset >= from
                    && (h.page_id.is_some_and(|n| pages.holds(n))
                        || h.revid.is_some_and(|n| revisions.holds(n)))
            })
            .map(|h| Numbered {
                offset: h.offset,
                page_id: h.page_id,
                revid: h.revid,
            })
            .collect())
    }

    async fn revisions_at(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        revids: &[u64],
    ) -> Result<BTreeMap<u64, RevisionAt>, IngestError> {
        let wanted: BTreeSet<u64> = revids.iter().copied().collect();
        let mut out = BTreeMap::new();
        for (id, p) in &cx.state.partitions {
            if p.tenant != tenant || !matches!(p.graph.as_str(), "local" | "pages") {
                continue;
            }
            for h in p.live().map(Record::header) {
                if let (Some(revid), Some(key)) = (h.revid, &h.key)
                    && wanted.contains(&revid)
                {
                    out.insert(
                        revid,
                        RevisionAt {
                            partition: *id,
                            key: key.clone(),
                            offset: h.offset,
                        },
                    );
                }
            }
        }
        Ok(out)
    }

    async fn records_of_key(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        key: &str,
    ) -> Result<Vec<Record>, IngestError> {
        let p = cx
            .state
            .partitions
            .get(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        Ok(p.live()
            .filter(|r| r.header().key.as_deref() == Some(key))
            .cloned()
            .collect())
    }

    async fn running_jobs(
        &self,
        cx: &mut MemoryCx,
        tenant: &str,
        source: &str,
        graph: &str,
        followers: bool,
    ) -> Result<Vec<u64>, IngestError> {
        Ok(cx
            .state
            .running
            .iter()
            .filter(|((t, _), (s, g, f))| {
                t == tenant && s == source && g == graph && (followers || !f)
            })
            .map(|((_, id), _)| *id)
            .collect())
    }

    /// As the Postgres store's, without retention or history policies: every partition
    /// compacts and no key is retained.
    async fn compact_range(
        &self,
        cx: &mut MemoryCx,
        partition: u64,
        from: u64,
        to: u64,
    ) -> Result<u64, IngestError> {
        let p = cx
            .state
            .partitions
            .get_mut(&partition)
            .ok_or_else(|| store(format!("no partition {partition:#x}")))?;
        let keys: BTreeSet<String> = p
            .live()
            .filter(|r| (from..to).contains(&r.header().offset))
            .filter_map(|r| r.header().key.clone())
            .collect();
        // Per key: the newest record, and the one carrying the highest revision ID, by
        // offset; records come in offset order.
        let mut newest: BTreeMap<&str, u64> = BTreeMap::new();
        let mut claim: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
        for r in p.live() {
            let h = r.header();
            let Some(key) = h.key.as_deref().filter(|k| keys.contains(*k)) else {
                continue;
            };
            newest.insert(key, h.offset);
            if let Some(revid) = h.revid
                && claim.get(key).is_none_or(|(best, _)| revid >= *best)
            {
                claim.insert(key, (revid, h.offset));
            }
        }
        let gone: Vec<u64> = p
            .live()
            .filter_map(|r| {
                let h = r.header();
                let key = h.key.as_deref()?;
                let kept = newest.get(key)? == &h.offset
                    || claim.get(key).is_some_and(|(_, o)| *o == h.offset);
                (!kept).then_some(h.offset)
            })
            .collect();
        // A tombstoned or redirected key's older record, kept for its revision ID, loses
        // its parts (A112, A114).
        let forget: Vec<u64> = claim
            .iter()
            .filter(|(key, (_, at))| {
                newest.get(*key).is_some_and(|n| {
                    n > at
                        && p.records[usize::try_from(*n).unwrap_or(usize::MAX)]
                            .body()
                            .content()
                            .value()
                            .ok()
                            .flatten()
                            .and_then(|v| scatter_log::cbor::from_value::<Operation>(v).ok())
                            .is_some_and(|op| {
                                matches!(
                                    op,
                                    Operation::Tombstone { .. } | Operation::Redirect { .. }
                                )
                            })
                })
            })
            .map(|(_, (_, at))| *at)
            .collect();
        p.compacted.extend(gone.iter().copied());
        for at in forget {
            let body = p.records[usize::try_from(at).map_err(store)?].body_mut();
            for part in [CONTENT, COMMENT, ATTESTATION] {
                body.erase(part).map_err(store)?;
            }
        }
        Ok(gone.len() as u64)
    }
}
