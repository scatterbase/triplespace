//! [`PgIngest`]: the ingest store over Postgres.

use std::collections::BTreeMap;
use std::future::Future;

use scatter_ingest::{Cursor, IngestError, IngestStore, Sequence};
use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log::store::{Appended, Draft, Slot};
use scatter_log_postgres::PgClient;
use scatter_log_postgres::ids::{from_db, partition_from_db, partition_to_db};
use scatter_log_postgres::{log, sequences};
use scatter_projection::{
    Backend, Budget, Pipeline, ProjectionError, QueueLag, Queued, Stored, Work,
};
use scatter_wikibase_changeset::{MatchKey, Operation};
use scatter_wikibase_fusion::key::value_key;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::value::{DataType, DataValue};
use triplespace_projections::common::Partitions;
use triplespace_projections::{PgBackend, PgCx};

/// The page ID a key's records carry, among a tenant's partitions and the shared ones
/// (`$1` the key, `$2` the tenant or `NULL`). `log.record` is partitioned by `partition`:
/// the lateral read is run once for each of those partitions, with the partition as its
/// parameter, so only their record tables are opened, where a plain join to
/// `log.partition` opens every tenant's (0013 A109).
pub const PAGE_ID_OF: &str = "SELECT x.page_id FROM log.partition p
     CROSS JOIN LATERAL (
       SELECT r.page_id FROM log.record r
       WHERE r.partition = p.partition AND r.key = $1 AND r.page_id IS NOT NULL
       LIMIT 1) x
     WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL
     LIMIT 1";

/// [`PAGE_ID_OF`] for several keys (`$1` an array): each key with a page ID it carries.
pub const PAGE_IDS_OF: &str = "SELECT DISTINCT ON (x.key) x.key, x.page_id FROM log.partition p
     CROSS JOIN LATERAL (
       SELECT r.key, r.page_id FROM log.record r
       WHERE r.partition = p.partition AND r.key = ANY($1) AND r.page_id IS NOT NULL
       OFFSET 0) x
     WHERE p.tenant IS NOT DISTINCT FROM $2 OR p.tenant IS NULL";

/// The store: the projections' backend plus the ingest reads.
#[derive(Clone)]
pub struct PgIngest {
    backend: PgBackend,
    /// The pipeline that composes after commit (03 §6.2; 0083 A9), where the process
    /// has given the store one ([`Self::compose_after_commit`]).
    composer: std::sync::Arc<std::sync::OnceLock<Composer>>,
    /// Who may attest what where: every append is judged by it before it is written
    /// (01 §1.4; 08 §8.1; 0046 A15).
    policy: std::sync::Arc<dyn scatter_log_postgres::check::AppendPolicy>,
}

/// Composes a partition with a store: the pipeline's [`Pipeline::compose`], its type
/// erased, since the store's commit calls it and it commits with the store.
type Composer = Box<
    dyn Fn(
            PgIngest,
            u64,
        )
            -> std::pin::Pin<Box<dyn Future<Output = Result<usize, ProjectionError>> + Send>>
        + Send
        + Sync,
>;

impl std::fmt::Debug for PgIngest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgIngest")
            .field("backend", &self.backend)
            .field("composes_after_commit", &self.composer.get().is_some())
            .field("policy", &self.policy)
            .finish()
    }
}

/// A cursor from a `view.entity_source` row whose columns from `at` are `offset`,
/// `upstream_version`, `content_hash`, `synced_at` and `size`.
fn cursor_from(r: &tokio_postgres::Row, at: usize) -> Result<Cursor, IngestError> {
    let hash: Vec<u8> = r.get(at + 2);
    let synced: std::time::SystemTime = r.get(at + 3);
    let synced_at = synced
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(store)?
        .as_micros();
    Ok(Cursor {
        offset: from_db(r.get(at))?,
        version: r.get(at + 1),
        content_hash: hash.try_into().map_err(|_| store("a 32-byte hash"))?,
        synced_at: u64::try_from(synced_at).map_err(store)?,
        size: u64::try_from(r.get::<_, i32>(at + 4)).map_err(store)?,
    })
}

fn store(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// A Postgres error, with the server's message rather than the driver's "db error".
#[allow(clippy::needless_pass_by_value)]
fn db(e: tokio_postgres::Error) -> IngestError {
    IngestError::Store(scatter_log_postgres::describe(&e))
}

fn sequence(s: &Sequence) -> sequences::Sequence {
    match s {
        Sequence::Revision => sequences::Sequence::Revision,
        Sequence::Log => sequences::Sequence::Log,
        Sequence::Page => sequences::Sequence::Page,
        Sequence::Entity(t) => sequences::Sequence::Entity(t.clone()),
        Sequence::Surrogate(t) => sequences::Sequence::Surrogate(t.clone()),
        Sequence::Job => sequences::Sequence::Job,
        Sequence::User => sequences::Sequence::User,
        Sequence::ActorSurrogate => sequences::Sequence::ActorSurrogate,
    }
}

impl PgIngest {
    /// Over the projections' backend.
    #[must_use]
    pub fn new(backend: PgBackend) -> Self {
        Self {
            backend,
            composer: std::sync::Arc::default(),
            policy: crate::policy::Attestors::shared(),
        }
    }

    /// Makes this store, and every clone of it, split a write in two (03 §6.2; 0083 §1,
    /// §2, A9): a record applied inline has only its in-lock projections applied in the
    /// appending transaction, and when that transaction commits, [`Backend::commit`]
    /// composes the rest with `pipeline` in a unit of work of its own before it returns,
    /// so that whoever committed reads what it wrote. A composition that fails is
    /// reported on standard error and left for the next write to the partition or the
    /// server's sweep; the record is committed either way. The first pipeline given stays.
    pub fn compose_after_commit(&self, pipeline: Pipeline<PgIngest>) {
        let pipeline = std::sync::Arc::new(pipeline);
        let _ = self.composer.set(Box::new(move |store, partition| {
            let pipeline = pipeline.clone();
            Box::pin(async move { pipeline.compose(&store, partition, Budget::default()).await })
        }));
    }

    /// Composes whatever `partition` holds uncomposed, as the commit of a write does. A
    /// projection that fails on a record stops the partition there (0083 A11): the
    /// failure is noted in `ops.composition_failure` and printed the first time it is
    /// met, and returned.
    ///
    /// # Errors
    ///
    /// The store's or a projection's; nothing is composed without a pipeline.
    pub async fn compose(&self, partition: u64) -> Result<usize, ProjectionError> {
        let Some(compose) = self.composer.get() else {
            return Ok(0);
        };
        let out = compose(self.clone(), partition).await;
        if let Err(e) = &out {
            self.note_failure(partition, e).await;
        }
        out
    }

    /// Notes a failed composition and prints it, once per projection and record (0083 A11);
    /// an error that names no record is the store's, and is printed every time.
    async fn note_failure(&self, partition: u64, e: &ProjectionError) {
        let noted = async {
            let cx = self.backend.begin().await?;
            let attempts = crate::composition::note(cx.conn(), partition, e)
                .await
                .map_err(|e| ProjectionError::Backend(e.to_string()));
            match attempts {
                Ok(a) => {
                    self.backend.commit(cx).await?;
                    Ok(a)
                }
                Err(err) => {
                    self.backend.rollback(cx).await?;
                    Err(err)
                }
            }
        }
        .await;
        match noted {
            Ok(Some(1)) => eprintln!(
                "composition of partition {partition:#x} stopped: {e}; it is tried again with \
                 backoff and reported by GET /version and `triplespace worker status` until it passes"
            ),
            Ok(Some(_)) => {}
            Ok(None) => eprintln!("composition of partition {partition:#x}: {e}"),
            Err(n) => eprintln!(
                "composition of partition {partition:#x}: {e} (and noting it failed: {n})"
            ),
        }
    }

    /// The backend.
    #[must_use]
    pub fn backend(&self) -> &PgBackend {
        &self.backend
    }

    /// Creates the instance's sequences and a tenant's, if missing (0013 §6).
    pub async fn create_sequences(
        client: &tokio_postgres::Client,
        tenant: &str,
        entity_types: &[&str],
        keyed_types: &[&str],
    ) -> Result<(), IngestError> {
        sequences::create_instance(client, keyed_types).await?;
        sequences::create(client, tenant, entity_types).await?;
        Ok(())
    }

    /// The keyed types whose surrogate counters an instance holds: every type of the
    /// embedded registry, so that a type added to it needs no list kept beside it
    /// (0009 §7; 0110 A8).
    #[must_use]
    pub fn keyed_type_names() -> Vec<&'static str> {
        scatter_keyed::KeyedRegistry::default_registry()
            .types()
            .iter()
            .map(|t| t.name.as_str())
            .collect()
    }

    /// Creates the surrogate counter of every registered keyed type that an existing
    /// instance lacks, and names those it made: a type registered after the instance was
    /// created, as `remote` was (0110 A8). Nothing on a database with no instance
    /// yet, whose counters `instance create` makes. Needs the right to create in `log`, so
    /// it runs with `triplespace migrate`, not in the server.
    pub async fn ensure_keyed_sequences(
        client: &tokio_postgres::Client,
    ) -> Result<Vec<String>, IngestError> {
        let exists = |name: String| async move {
            client
                .query_one("SELECT to_regclass($1) IS NOT NULL", &[&name])
                .await
                .map(|r| r.get::<_, bool>(0))
                .map_err(db)
        };
        let seq = |kind: &str| format!("log.\"{}.{kind}\"", sequences::INSTANCE);
        if !exists(seq("job_id")).await? {
            return Ok(Vec::new());
        }
        let mut made = Vec::new();
        for t in Self::keyed_type_names() {
            if !exists(seq(&format!("{t}_surrogate"))).await? {
                sequences::ensure(client, "", &sequences::Sequence::Surrogate(t.to_string()))
                    .await?;
                made.push(t.to_string());
            }
        }
        Ok(made)
    }

    /// A property's data type from the resolved view.
    async fn property_datatype(
        cx: &PgCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Option<DataType>, IngestError> {
        Ok(Self::property_state(cx, tenant, property)
            .await?
            .and_then(|e| e.datatype))
    }

    /// The key schemes a property's statements give it (04 §3.9; 0110 A7): the values of
    /// its statements with a property the tenant binds to `key-scheme`. None where the
    /// tenant binds no property to the role.
    async fn property_key_schemes(
        cx: &PgCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Vec<String>, IngestError> {
        let bound = triplespace_projections::roles::bound(
            cx.conn(),
            tenant,
            triplespace_projections::roles::KEY_SCHEME,
        )
        .await
        .map_err(db)?;
        if bound.is_empty() {
            return Ok(Vec::new());
        }
        Ok(Self::property_state(cx, tenant, property)
            .await?
            .map(|e| triplespace_projections::roles::key_schemes_of(&e, &bound))
            .unwrap_or_default())
    }

    /// A property's state from the resolved view: the materialized JSON, or the
    /// whole-state record its cursor names.
    async fn property_state(
        cx: &PgCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Option<scatter_wikibase_model::entity::Entity>, IngestError> {
        let row = cx.query_opt(
                "SELECT tenant, resolved FROM view.entity WHERE id = $1 AND (tenant = $2 OR tenant = '') AND type = 'property'
                 ORDER BY tenant DESC LIMIT 1",
                &[&property.as_str(), &tenant],
            )
            .await
            .map_err(db)?;
        let Some(row) = row else {
            return Ok(None);
        };
        if let Some(bytes) = row.get::<_, Option<Vec<u8>>>(1) {
            let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(store)?;
            // The data type is read on its own, so that a state this crate cannot read in
            // full still has one.
            let datatype = v
                .get("datatype")
                .and_then(|d| d.as_str())
                .map(DataType::parse);
            let mut entity = scatter_wikibase_model::entity::Entity::from_value(v).map_or_else(
                |_| {
                    scatter_wikibase_model::entity::Entity::new(
                        property.clone(),
                        scatter_wikibase_model::entity::EntityType::Property,
                    )
                },
                |p| p.entity,
            );
            entity.datatype = datatype;
            return Ok(Some(entity));
        }
        let owner: String = row.get(0);
        let source = cx.query_opt(
                "SELECT graph, \"offset\" FROM view.entity_source WHERE entity_id = $1 AND (tenant = $2 OR tenant = '')
                 ORDER BY tenant DESC LIMIT 1",
                &[&property.as_str(), &owner],
            )
            .await
            .map_err(db)?;
        let Some(source) = source else {
            return Ok(None);
        };
        let graph: String = source.get(0);
        let offset = from_db(source.get(1))?;
        let partition_owner = if graph.starts_with("mirror/") {
            ""
        } else {
            owner.as_str()
        };
        let Some(partition) = partition_lookup(cx, partition_owner, &graph).await? else {
            return Ok(None);
        };
        let Slot::Record(record) = log::read(cx, partition, offset).await? else {
            return Ok(None);
        };
        let Some(content) = record.body().content().value().map_err(store)? else {
            return Ok(None);
        };
        let op: Operation = scatter_log::cbor::from_value(content).map_err(store)?;
        Ok(op.entity().cloned())
    }
}

async fn partition_lookup(
    cx: &PgCx,
    tenant: &str,
    graph: &str,
) -> Result<Option<u64>, IngestError> {
    cx.partition_of(tenant, graph)
        .await
        .map_err(IngestError::Store)
}

impl Backend for PgIngest {
    type Cx = PgCx;

    async fn begin(&self) -> Result<PgCx, ProjectionError> {
        self.backend.begin().await
    }

    async fn commit(&self, mut cx: PgCx) -> Result<(), ProjectionError> {
        let deferred = cx.take_deferred();
        self.backend.commit(cx).await?;
        // Tier 2, after commit and with no lock on the partition held: the written
        // records are composed before the writer is answered. The composition's own
        // units of work defer nothing, so this does not recur.
        // A failure does not fail the write, which has committed: `compose` notes and
        // reports it (0083 A11), and the server's sweep tries it again.
        if self.composer.get().is_some() {
            for partition in deferred {
                let _ = self.compose(partition).await;
            }
        }
        Ok(())
    }

    fn defers(&self, _cx: &PgCx) -> bool {
        self.composer.get().is_some()
    }

    fn defer(&self, cx: &mut PgCx, partition: u64) {
        cx.defer(partition);
    }

    async fn lock_composition(&self, cx: &mut PgCx, partition: u64) -> Result<(), ProjectionError> {
        self.backend.lock_composition(cx, partition).await
    }

    async fn read_record(
        &self,
        cx: &mut PgCx,
        partition: u64,
        offset: u64,
    ) -> Result<Stored, ProjectionError> {
        self.backend.read_record(cx, partition, offset).await
    }

    async fn rollback(&self, cx: PgCx) -> Result<(), ProjectionError> {
        self.backend.rollback(cx).await
    }

    async fn applied(
        &self,
        cx: &mut PgCx,
        projection: &str,
        partition: u64,
    ) -> Result<u64, ProjectionError> {
        self.backend.applied(cx, projection, partition).await
    }

    async fn set_applied(
        &self,
        cx: &mut PgCx,
        projection: &str,
        partition: u64,
        applied: u64,
    ) -> Result<(), ProjectionError> {
        self.backend
            .set_applied(cx, projection, partition, applied)
            .await
    }

    async fn queue(&self, cx: &mut PgCx, work: &[Work]) -> Result<(), ProjectionError> {
        self.backend.queue(cx, work).await
    }

    async fn tenants_waiting(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        max_attempts: u32,
    ) -> Result<Vec<String>, ProjectionError> {
        self.backend
            .tenants_waiting(cx, consumer, max_attempts)
            .await
    }

    async fn lock_tenant(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        tenant: &str,
    ) -> Result<bool, ProjectionError> {
        self.backend.lock_tenant(cx, consumer, tenant).await
    }

    async fn claim(
        &self,
        cx: &mut PgCx,
        consumer: &str,
        tenant: &str,
        limit: usize,
        max_attempts: u32,
    ) -> Result<Vec<Queued>, ProjectionError> {
        self.backend
            .claim(cx, consumer, tenant, limit, max_attempts)
            .await
    }

    async fn finish(&self, cx: &mut PgCx, ids: &[u64]) -> Result<(), ProjectionError> {
        self.backend.finish(cx, ids).await
    }

    async fn fail(&self, cx: &mut PgCx, ids: &[u64], error: &str) -> Result<(), ProjectionError> {
        self.backend.fail(cx, ids, error).await
    }

    async fn queue_lag(
        &self,
        cx: &mut PgCx,
        max_attempts: u32,
    ) -> Result<Vec<QueueLag>, ProjectionError> {
        self.backend.queue_lag(cx, max_attempts).await
    }
}

/// A session advisory lock on a connection taken out of the pool: dropping it closes the
/// connection, which releases the lock, as the process's death does (0011 A37).
pub struct PgLoadLock {
    _client: deadpool_postgres::ClientWrapper,
}

impl IngestStore for PgIngest {
    type LoadLock = PgLoadLock;

    async fn lock_load(
        &self,
        tenant: &str,
        source: &str,
        graph: &str,
        wait: Option<std::time::Duration>,
    ) -> Result<PgLoadLock, IngestError> {
        let client =
            deadpool_postgres::Object::take(self.backend.pool().get().await.map_err(store)?);
        let timeout = wait.map_or(0, |w| w.as_millis());
        client
            .batch_execute(&format!("SET lock_timeout = {timeout}"))
            .await
            .map_err(db)?;
        let key = format!("ts-load\u{1f}{tenant}\u{1f}{source}\u{1f}{graph}");
        match client
            .execute("SELECT pg_advisory_lock(hashtextextended($1, 0))", &[&key])
            .await
        {
            Ok(_) => {}
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) => {
                return Err(IngestError::LoadRunning {
                    source_name: source.to_string(),
                    graph: graph.to_string(),
                });
            }
            Err(e) => return Err(db(e)),
        }
        client
            .batch_execute("SET lock_timeout = 0")
            .await
            .map_err(db)?;
        Ok(PgLoadLock { _client: client })
    }

    async fn append(
        &self,
        cx: &mut PgCx,
        partition: u64,
        draft: Draft,
    ) -> Result<Appended, IngestError> {
        let draft = cx.attested(draft).map_err(IngestError::Store)?;
        let (conn, frontiers) = cx.for_append();
        Ok(log::append_with(conn, partition, draft, frontiers, &*self.policy).await?)
    }

    async fn append_sealed(
        &self,
        cx: &mut PgCx,
        partition: u64,
        draft: Draft,
    ) -> Result<(Appended, Record), IngestError> {
        let draft = cx.attested(draft).map_err(IngestError::Store)?;
        let (conn, frontiers) = cx.for_append();
        Ok(log::append_sealed_with(conn, partition, draft, frontiers, &*self.policy).await?)
    }

    fn encoded(&self, body: &scatter_log::body::Body, op: scatter_wikibase_changeset::Operation) {
        triplespace_projections::common::remember_encoded(body, op);
    }

    /// Against the actor's keys in `view.signing_key`, read in the write's unit of work,
    /// so a revocation that committed first refuses the write (01 §2.4; 07 §5.4;
    /// 0015 §1; 0024 §4).
    async fn verify_signature(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        actor: &str,
        signature: &scatter_ingest::write::ClientSignature,
        preimage: &scatter_log::hash::Hash,
        at: u64,
    ) -> Result<(), IngestError> {
        crate::signing_keys::verify(cx.conn(), tenant, actor, signature, preimage, at).await
    }

    /// `ANALYZE` of every table in the `log` and `view` schemas: those a load writes, and
    /// the only ones its statements read.
    async fn refresh_statistics(&self, cx: &mut PgCx) -> Result<(), IngestError> {
        let row = cx
            .query_one(
                "SELECT string_agg(format('%I.%I', n.nspname, c.relname), ', ')
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname IN ('log', 'view') AND c.relkind IN ('r', 'p')",
                &[],
            )
            .await
            .map_err(db)?;
        let Some(tables) = row.get::<_, Option<String>>(0) else {
            return Ok(());
        };
        cx.batch_execute(&format!("ANALYZE {tables}"))
            .await
            .map_err(db)
    }

    /// `synchronous_commit` for this transaction only (`SET LOCAL`), so that a pooled
    /// connection does not keep it.
    async fn commit_waits_for_disk(&self, cx: &mut PgCx, wait: bool) -> Result<(), IngestError> {
        cx.batch_execute(if wait {
            "SET LOCAL synchronous_commit = on"
        } else {
            "SET LOCAL synchronous_commit = off"
        })
        .await
        .map_err(db)
    }

    async fn written_head(
        &self,
        cx: &mut PgCx,
        partition: u64,
    ) -> Result<scatter_ingest::WrittenHead, IngestError> {
        let (head, sealed) = log::written_head(&*cx, partition).await?;
        Ok(scatter_ingest::WrittenHead {
            size: head.size,
            root: head.root,
            sealed,
        })
    }

    async fn partition_size(&self, cx: &mut PgCx, partition: u64) -> Result<u64, IngestError> {
        Ok(log::head(&*cx, partition).await?.size)
    }

    async fn append_many(
        &self,
        cx: &mut PgCx,
        partition: u64,
        drafts: Vec<(Draft, scatter_log::hash::Hash)>,
    ) -> Result<Vec<Record>, IngestError> {
        let drafts = if cx.acting() {
            drafts
                .into_iter()
                .map(|(d, h)| {
                    let before = d.body.commitment();
                    let d = cx.attested(d).map_err(IngestError::Store)?;
                    // The hash is the body's commitment: a draft re-attested has a new one.
                    let h = if d.body.commitment() == before {
                        h
                    } else {
                        d.body.commitment()
                    };
                    Ok((d, h))
                })
                .collect::<Result<Vec<_>, IngestError>>()?
        } else {
            drafts
        };
        let (conn, frontiers) = cx.for_append();
        Ok(log::append_many(conn, partition, drafts, frontiers, &*self.policy).await?)
    }

    fn concurrent_blocks(&self) -> bool {
        true
    }

    async fn write_sealed(
        &self,
        cx: &mut PgCx,
        partition: u64,
        records: &[Record],
        nodes: &[(u32, u64, scatter_log::hash::Hash)],
    ) -> Result<(), IngestError> {
        Ok(log::write_sealed(cx, partition, records, nodes, &*self.policy).await?)
    }

    async fn advance_partition(
        &self,
        cx: &mut PgCx,
        partition: u64,
        start: u64,
        end: u64,
    ) -> Result<(), IngestError> {
        Ok(log::advance_next_offset(cx, partition, start, end).await?)
    }

    async fn read(
        &self,
        cx: &mut PgCx,
        partition: u64,
        offset: u64,
    ) -> Result<Option<Record>, IngestError> {
        match log::read(cx, partition, offset).await? {
            Slot::Record(r) => Ok(Some(r)),
            Slot::Compacted { .. } => Ok(None),
        }
    }

    async fn highest_revid(
        &self,
        cx: &mut PgCx,
        partition: u64,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        let row = cx
            .query_one(
                "SELECT max(revid) FROM log.record WHERE partition = $1 AND key = $2",
                &[&partition_to_db(partition), &key],
            )
            .await
            .map_err(db)?;
        let max: Option<i64> = row.get(0);
        max.map(from_db).transpose().map_err(store)
    }

    async fn lock_partition(&self, cx: &mut PgCx, partition: u64) -> Result<(), IngestError> {
        Ok(log::lock_partition(cx, partition).await?)
    }

    async fn offset_of_revid(
        &self,
        cx: &mut PgCx,
        partition: u64,
        key: &str,
        revid: u64,
    ) -> Result<Option<u64>, IngestError> {
        Ok(log::offset_of_revid(cx, partition, key, revid).await?)
    }

    async fn sources_of(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        entity_id: &EntityId,
    ) -> Result<Vec<(String, u64)>, IngestError> {
        triplespace_projections::queries::entities::sources_of(cx, tenant, entity_id.as_str())
            .await
            .map_err(db)?
            .into_iter()
            .map(|(graph, offset)| Ok((graph, from_db(offset).map_err(store)?)))
            .collect()
    }

    async fn projected_statement(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        entity_id: &EntityId,
        statement: &str,
    ) -> Result<bool, IngestError> {
        triplespace_projections::queries::entities::projected_statement(
            cx,
            tenant,
            entity_id.as_str(),
            statement,
        )
        .await
        .map_err(db)
    }

    async fn latest_for_key(
        &self,
        cx: &mut PgCx,
        partition: u64,
        key: &str,
    ) -> Result<Option<(u64, Header)>, IngestError> {
        let row = cx.query_opt(
                "SELECT \"offset\", header FROM log.record WHERE partition = $1 AND key = $2 ORDER BY \"offset\" DESC LIMIT 1",
                &[&partition_to_db(partition), &key],
            )
            .await
            .map_err(db)?;
        match row {
            Some(r) => Ok(Some((
                from_db(r.get(0))?,
                Header::decode(r.get(1)).map_err(store)?,
            ))),
            None => Ok(None),
        }
    }

    async fn page_id_of(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        let tenant = (!tenant.is_empty()).then_some(tenant);
        let row = cx
            .query_opt(PAGE_ID_OF, &[&key, &tenant])
            .await
            .map_err(db)?;
        row.map(|r| from_db(r.get(0)).map_err(IngestError::from))
            .transpose()
    }

    async fn partition(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        graph: &str,
    ) -> Result<Option<u64>, IngestError> {
        partition_lookup(cx, tenant, graph).await
    }

    async fn next_id(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        seq: &Sequence,
    ) -> Result<u64, IngestError> {
        if *seq == Sequence::ActorSurrogate {
            // Added after tenants existed (0007 A27): made on first use.
            sequences::ensure(cx, tenant, &sequence(seq)).await?;
        }
        Ok(sequences::next(cx, tenant, &sequence(seq)).await?)
    }

    async fn next_ids(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        seq: &Sequence,
        n: usize,
    ) -> Result<Vec<u64>, IngestError> {
        if *seq == Sequence::ActorSurrogate {
            sequences::ensure(cx, tenant, &sequence(seq)).await?;
        }
        Ok(sequences::next_n(cx, tenant, &sequence(seq), n).await?)
    }

    async fn floor(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        seq: &Sequence,
        consumed: u64,
    ) -> Result<(), IngestError> {
        Ok(sequences::floor(cx, tenant, &sequence(seq), consumed).await?)
    }

    async fn cursor(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        entity_id: &EntityId,
        graph: &str,
    ) -> Result<Option<Cursor>, IngestError> {
        let owner = if graph.starts_with("mirror/") {
            ""
        } else {
            tenant
        };
        let row = cx.query_opt(
                "SELECT \"offset\", upstream_version, content_hash, synced_at, size FROM view.entity_source
                 WHERE tenant = $1 AND entity_id = $2 AND graph = $3",
                &[&owner, &entity_id.as_str(), &graph],
            )
            .await
            .map_err(db)?;
        row.map(|r| cursor_from(&r, 0)).transpose()
    }

    async fn cursors(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        entity_ids: &[EntityId],
        graph: &str,
    ) -> Result<BTreeMap<EntityId, Cursor>, IngestError> {
        if entity_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let owner = if graph.starts_with("mirror/") {
            ""
        } else {
            tenant
        };
        let ids: Vec<&str> = entity_ids.iter().map(EntityId::as_str).collect();
        let rows = cx
            .query(
                "SELECT \"offset\", upstream_version, content_hash, synced_at, size, entity_id
                 FROM view.entity_source WHERE tenant = $1 AND entity_id = ANY($2) AND graph = $3",
                &[&owner, &ids, &graph],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                Ok((
                    EntityId::parse(r.get(5)).map_err(store)?,
                    cursor_from(r, 0)?,
                ))
            })
            .collect()
    }

    async fn read_many(
        &self,
        cx: &mut PgCx,
        partition: u64,
        offsets: &[u64],
    ) -> Result<BTreeMap<u64, Record>, IngestError> {
        Ok(log::read_many(cx, partition, offsets)
            .await?
            .into_iter()
            .collect())
    }

    async fn highest_revids(
        &self,
        cx: &mut PgCx,
        partition: u64,
        keys: &[String],
    ) -> Result<BTreeMap<String, u64>, IngestError> {
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows = cx
            .query(
                "SELECT key, max(revid) FROM log.record
                 WHERE partition = $1 AND key = ANY($2) AND revid IS NOT NULL GROUP BY key",
                &[&partition_to_db(partition), &keys],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| Ok((r.get::<_, String>(0), from_db(r.get(1)).map_err(store)?)))
            .collect()
    }

    async fn page_ids_of(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        keys: &[String],
    ) -> Result<BTreeMap<String, u64>, IngestError> {
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let tenant = (!tenant.is_empty()).then_some(tenant);
        let rows = cx.query(PAGE_IDS_OF, &[&keys, &tenant]).await.map_err(db)?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.get::<_, String>(0),
                    from_db(r.get(1)).map_err(IngestError::from)?,
                ))
            })
            .collect()
    }

    async fn entities_of_graph(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        graph: &str,
    ) -> Result<Vec<EntityId>, IngestError> {
        let owner = if graph.starts_with("mirror/") {
            ""
        } else {
            tenant
        };
        let rows = cx
            .query(
                "SELECT entity_id FROM view.entity_source WHERE tenant = $1 AND graph = $2",
                &[&owner, &graph],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| EntityId::parse(r.get(0)).map_err(store))
            .collect()
    }

    async fn keyed_owners(
        &self,
        cx: &mut PgCx,
        graph: &str,
    ) -> Result<BTreeMap<String, EntityId>, IngestError> {
        let Some(provider) = graph.strip_prefix("mirror/") else {
            return Ok(BTreeMap::new());
        };
        let rows = cx
            .query(
                "SELECT upstream_id, keyed_type || ':' || key FROM view.keyed_map
                 WHERE tenant = '' AND provider = $1 AND NOT alias",
                &[&provider],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| Ok((r.get(0), EntityId::parse(r.get(1)).map_err(store)?)))
            .collect()
    }

    async fn find_match(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        key: &MatchKey,
    ) -> Result<Option<EntityId>, IngestError> {
        match key {
            MatchKey::Identifier(m) => {
                for (property, value) in m {
                    let k = value_key(
                        &DataValue::String(value.clone()),
                        Some(&DataType::ExternalId),
                        property,
                        triplespace_projections::resolvers::bound(),
                    );
                    let row = cx
                        .query_opt(
                            "SELECT entity_id FROM view.identifier
                             WHERE (tenant = $1 OR tenant = '') AND property = $2 AND value_key = $3
                             ORDER BY tenant DESC LIMIT 1",
                            &[&tenant, &property.as_str(), &k.as_str()],
                        )
                        .await
                        .map_err(db)?;
                    if let Some(r) = row {
                        return Ok(Some(EntityId::parse(r.get(0)).map_err(store)?));
                    }
                }
                Ok(None)
            }
            MatchKey::Entity(id) => {
                let row = cx.query_opt(
                        "SELECT 1 FROM view.entity WHERE id = $1 AND (tenant = $2 OR tenant = '') LIMIT 1",
                        &[&id.as_str(), &tenant],
                    )
                    .await
                    .map_err(db)?;
                Ok(row.map(|_| id.clone()))
            }
        }
    }

    async fn surrogate(
        &self,
        cx: &mut PgCx,
        keyed_type: &str,
        key: &str,
    ) -> Result<Option<u64>, IngestError> {
        let row = cx.query_opt(
                "SELECT surrogate FROM view.keyed_surrogate WHERE tenant = '' AND keyed_type = $1 AND key = $2",
                &[&keyed_type, &key],
            )
            .await
            .map_err(db)?;
        row.map(|r| u64::try_from(r.get::<_, i64>(0)).map_err(store))
            .transpose()
    }

    async fn datatype(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Option<DataType>, IngestError> {
        Self::property_datatype(cx, tenant, property).await
    }

    async fn key_schemes(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        property: &EntityId,
    ) -> Result<Vec<String>, IngestError> {
        Self::property_key_schemes(cx, tenant, property).await
    }

    async fn only_adoptions(&self, cx: &mut PgCx, partition: u64) -> Result<bool, IngestError> {
        // The activity projection names every change set's operation and the job that
        // wrote it; the write path projects inline, so it is current for anything this
        // instance wrote. A row is an adoption when its operation is `adopt` (a
        // `--current-only` record) or an adoption job wrote it: a revision adopted with its
        // history shows the source's summary and names no operation (0035 A12).
        let row = cx.query_one(
                "SELECT NOT EXISTS (SELECT 1 FROM view.activity a WHERE a.partition = $1 AND a.kind IN ('edit', 'erased')
                                    AND a.summary_op IS DISTINCT FROM 'adopt'
                                    AND NOT EXISTS (SELECT 1 FROM view.job j
                                                    WHERE j.tenant = a.tenant AND j.job_id = a.job_id AND j.mode = 'adopt'))",
                &[&partition_to_db(partition)],
            )
            .await
            .map_err(db)?;
        Ok(row.get(0))
    }

    async fn surrogate_actor(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        kind: &str,
        raw: &str,
    ) -> Result<Option<String>, IngestError> {
        let row = cx
            .query_opt(
                "SELECT actor_key FROM view.actor
                 WHERE tenant = $1 AND issuer = 'actor' AND kind = $2 AND raw = $3
                 ORDER BY \"offset\" LIMIT 1",
                &[&tenant, &kind, &raw],
            )
            .await
            .map_err(db)?;
        Ok(row.map(|r| r.get(0)))
    }

    async fn adoption_sources(
        &self,
        cx: &mut PgCx,
        tenant: &str,
    ) -> Result<Vec<String>, IngestError> {
        let rows = cx
            .query(
                "SELECT DISTINCT source FROM view.job WHERE tenant = $1 AND mode = 'adopt'",
                &[&tenant],
            )
            .await
            .map_err(db)?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    async fn running_jobs(
        &self,
        cx: &mut PgCx,
        tenant: &str,
        source: &str,
        graph: &str,
        followers: bool,
    ) -> Result<Vec<u64>, IngestError> {
        let rows = cx
            .query(
                "SELECT job_id FROM view.job
                  WHERE tenant = $1 AND source = $2 AND graph = $3 AND status = 'running'
                    AND ($4 OR params->>'follow' IS DISTINCT FROM 'true')
                  ORDER BY job_id",
                &[&tenant, &source, &graph, &followers],
            )
            .await
            .map_err(db)?;
        Ok(rows.iter().map(|r| partition_from_db(r.get(0))).collect())
    }

    async fn compact_range(
        &self,
        cx: &mut PgCx,
        partition: u64,
        from: u64,
        to: u64,
    ) -> Result<u64, IngestError> {
        const PARTS: [usize; 3] = [CONTENT, COMMENT, ATTESTATION];
        let latest = cx
            .query_opt(
                "SELECT 1 FROM log.partition WHERE partition = $1 AND history = 'latest'",
                &[&partition_to_db(partition)],
            )
            .await
            .map_err(db)?
            .is_some();
        if !latest || from >= to {
            return Ok(0);
        }
        let (from, to) = (
            i64::try_from(from).map_err(store)?,
            i64::try_from(to).map_err(store)?,
        );
        let keys: Vec<String> = cx
            .query(
                "SELECT DISTINCT r.key FROM log.record r
                  WHERE r.partition = $1 AND r.\"offset\" >= $2 AND r.\"offset\" < $3
                    AND r.key IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM view.entity e
                                     WHERE e.id = r.key AND e.retention = 'retain')",
                &[&partition_to_db(partition), &from, &to],
            )
            .await
            .map_err(db)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        let removed = log::compact_keys(&*cx, partition, &keys).await?;
        // 0013 §3 (A112–A114): a tombstoned or redirected key keeps the record that claims its
        // highest revision ID, and nothing of what that record said.
        let all = log::erased_mask(PARTS);
        for (newest, claim, erased) in log::older_claims(&*cx, partition, &keys).await? {
            if erased & all == all {
                continue;
            }
            let Slot::Record(record) = log::read(&*cx, partition, newest).await? else {
                continue;
            };
            // A record that does not read as an operation is neither.
            let gone = record.header().payload_type
                == triplespace_projections::common::PAYLOAD_CHANGESET
                && matches!(
                    triplespace_projections::common::operation(&record)
                        .ok()
                        .flatten()
                        .as_deref(),
                    Some(Operation::Tombstone { .. } | Operation::Redirect { .. })
                );
            if gone {
                log::erase_parts(&*cx, partition, claim, &PARTS, None).await?;
            }
        }
        Ok(removed.len() as u64)
    }
}
