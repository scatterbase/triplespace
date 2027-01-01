//! Rollback (0117 §1; 09 §6.7): takes a document page or a local entity back to the state
//! its latest record by another actor left, undoing every consecutive record the latest
//! actor wrote since, in one unit of work. An entity gets the operations that take its
//! local graph from the current state to that one (`revert::operations_back_to`,
//! as a job revert computes an inverse); a page gets one `edit` carrying the earlier text.
//! Every record written carries the `mw-rollback` tag (0117 §3) and the summary.
//!
//! The partition is locked first, before anything is read, and until the rollback is
//! written, so no edit lands while it is computed: one that was first is seen, and one
//! that comes after finds the rollback. Who wrote what is taken from the log wherever
//! `view.activity`, which is written after a record has committed, has yet to read it
//! ([`activity::History`]), so an edit is never written over unseen (A8); where the view
//! has read past a revision and has no row of it, nothing is rolled back
//! ([`RollbackError::ViewShort`]). A revision whose author is hidden or erased is nobody's:
//! it ends a run, and its author is named nowhere (09 §6.7).
//!
//! The state to go back to is read under the same lock: one that is erased, or hidden from
//! anyone, is not put back, whoever asks and whenever it went (0126 §2, A67). A mirror's
//! records are upstream's and are never rolled back: only the tenant's `local` and `pages`
//! partitions are read. A thread has no rollback and is refused (0117 §2): a post has no
//! inverse, and hiding one is its own action. A file's uploads are records under its page's
//! key and not revisions of its text: one is neither undone nor in the way.
//!
//! The first record names the run it reverts ([`REVERTS`]), from which the activity view
//! marks those rows `mw-reverted`, and bot edits where the rollback is one (`markbot`).
//!
//! implements 0117 §1 (A8)
//! implements 0117 §2 (A1)

use scatter_ingest::IngestError;
use scatter_ingest::IngestStore as _;
use scatter_ingest::sitelinks::{Taken, taken};
use scatter_ingest::write::{Attestation, RawRecord, Request, write_operation, write_raw};
use scatter_log::cbor::Value;
use scatter_pages::PageOp;
use scatter_projection::{Backend as _, Pipeline};
use scatter_providers::Registry;
use triplespace_projections::common::{Partitions, content, target_kind, to_jsonb};
use triplespace_projections::files::PAYLOAD as PAYLOAD_UPLOAD;
use triplespace_projections::pages::PAYLOAD as PAYLOAD_PAGE;
use triplespace_projections::queries::activity::{self, SubjectRevision};
use triplespace_projections::queries::entities::{self, Earlier, PutBack};

use crate::PgIngest;

/// The change tag every record of a rollback carries (0117 §3), MediaWiki's own.
pub const TAG: &str = "mw-rollback";

/// The attestation key under which a record names what it takes back: the first and
/// last offsets, under the record's own key, of the run of records it reverts
/// (payloads.md §2.3). A rollback's first record carries it (0117 §1), and so does the
/// first record of each inverse a job revert writes (0104 §3).
pub const REVERTS: &str = "reverts";

/// The [`REVERTS`] value for a run of records under a key.
#[must_use]
pub fn reverts(first: u64, last: u64) -> (String, scatter_ingest::write::MintedValue) {
    (
        REVERTS.into(),
        scatter_ingest::write::MintedValue::Ids(vec![first, last]),
    )
}

/// What is rolled back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// A local entity, by ID: its records in the tenant's `local` graph.
    Entity(String),
    /// A document page, by page ID: its records in the tenant's `pages` graph.
    Page(u64),
}

impl Subject {
    /// Its graph, its kind of target ([`target_kind`]) and its key.
    fn place(&self) -> (&'static str, i16, String) {
        match self {
            Self::Entity(id) => ("local", target_kind::ENTITY, id.clone()),
            Self::Page(id) => ("pages", target_kind::PAGE, id.to_string()),
        }
    }
}

/// One rollback, as asked.
#[derive(Debug, Clone)]
pub struct Rollback<'a> {
    /// The tenant.
    pub tenant: &'a str,
    /// Who rolls back: the actor key the records are attributed to.
    pub actor: &'a str,
    /// What.
    pub subject: Subject,
    /// The actor keys whose run of latest records is undone: one account, or an account
    /// with its subsidiaries (0047 §7). A rollback names them so that a page someone else
    /// has edited since the link was drawn is left alone.
    pub from: &'a [String],
    /// The attestation the records carry, where it is not plainly `actor`'s: a job's
    /// (0047 §7), which names the job.
    pub attestation: Option<Attestation>,
    /// The summary, where one was given.
    pub summary: Option<&'a str>,
    /// The revision the summary says is gone back to, where it names its author, as
    /// [`goes_back_to`] read it. Where another turns out to be the one, or its author is
    /// gone since, the rollback is refused ([`RollbackError::Conflict`]): the log would
    /// keep a summary that is not so.
    pub names: Option<SubjectRevision>,
    /// Further change tags, beside [`TAG`].
    pub tags: Vec<String>,
}

/// What a rollback did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolledBack {
    /// The revision that was the latest, by `from`.
    pub old_revid: Option<u64>,
    /// The revision whose state was restored, and the offset of its record.
    pub last_revid: Option<u64>,
    /// Who wrote that revision; `None` where its actor is hidden or erased.
    pub last_actor: Option<String>,
    /// The latest revision now: the rollback's last record, or `old_revid` where the
    /// state was already the one to restore and nothing was written.
    pub revid: Option<u64>,
    /// How many of `from`'s records were undone.
    pub undone: u64,
    /// How many records the rollback wrote.
    pub records: u64,
}

/// Why a rollback was refused.
#[derive(Debug, thiserror::Error)]
pub enum RollbackError {
    /// The subject has no record to roll back.
    #[error("there is nothing to roll back")]
    Missing,
    /// The latest record is not `from`'s: someone else edited, or rolled back, first; or
    /// its author is hidden, and whose it is is not told.
    #[error("the latest revision is by someone else")]
    AlreadyRolled {
        /// The latest record's actor; `None` where it is hidden or erased.
        current: Option<String>,
        /// The latest revision.
        revid: Option<u64>,
    },
    /// Every record is `from`'s: there is no earlier state by another actor.
    #[error("the only author has no earlier revision to roll back to")]
    OnlyAuthor,
    /// The subject is a thread (0117 §2).
    #[error("a thread cannot be rolled back")]
    Thread,
    /// The earlier state is hidden (09 §6.3): written again it would be public under the
    /// rollback's own revision (0126 A67).
    #[error("the revision to go back to is hidden")]
    Hidden,
    /// The earlier state links a page that another item has now (06 §4.2; 0026 A14). The
    /// text names neither, since a job keeps it (`crate::nuke`).
    #[error("a page the earlier revision was linked to is another item's now")]
    Taken(Taken),
    /// The earlier state cannot be restored, for the reason given.
    #[error("{0}")]
    NoState(String),
    /// A record landed under the key while the rollback ran, or the revision to go back to
    /// is not the one the summary names ([`Rollback::names`]).
    #[error("the subject changed while the rollback ran")]
    Conflict,
    /// The activity view has read past the subject's revision at this offset and has no row
    /// of it ([`activity::History::missed`]): who wrote what since cannot be told, and
    /// waiting does not change that.
    #[error(
        "the activity view is short of the log: it has no row for the revision at offset {0}, \
         so who wrote what cannot be told. Nothing was written. `triplespace rebuild` repairs \
         the view"
    )]
    ViewShort(u64),
    /// The store's.
    #[error(transparent)]
    Store(#[from] IngestError),
}

fn store_err(e: impl std::fmt::Display) -> RollbackError {
    RollbackError::Store(IngestError::Store(e.to_string()))
}

/// The revision a rollback of `from`'s edits to a subject goes back to, as it stands now:
/// its latest by another actor. What a summary that names that author is written from,
/// ahead of the rollback, which decides it again under its lock and is given this to
/// compare ([`Rollback::names`]).
///
/// # Errors
///
/// The store's.
pub async fn goes_back_to<C: Partitions>(
    client: &C,
    tenant: &str,
    subject: &Subject,
    from: &[String],
) -> Result<Option<SubjectRevision>, IngestError> {
    let (graph, kind, key) = subject.place();
    let partition = client
        .partition_of(tenant, graph)
        .await
        .map_err(IngestError::Store)?;
    let Some(partition) = partition else {
        return Ok(None);
    };
    let subject = activity::Subject {
        tenant,
        kind,
        key: &key,
        partition,
    };
    let history = activity::History::read(client, subject)
        .await
        .map_err(IngestError::Store)?;
    history
        .newest(client, from)
        .await
        .map_err(IngestError::Store)
}

/// Rolls back, writing through `store` and `pipeline` in one unit of work.
///
/// # Errors
///
/// [`RollbackError`]: the refusals, and the store's own.
pub async fn rollback(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    request: &Rollback<'_>,
    registry: &Registry,
    now: u64,
) -> Result<RolledBack, RollbackError> {
    let mut cx = store.begin().await.map_err(IngestError::from)?;
    let done = run(store, pipeline, &mut cx, request, registry, now).await;
    match done {
        Ok(d) => {
            store.commit(cx).await.map_err(IngestError::from)?;
            Ok(d)
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            Err(e)
        }
    }
}

/// The rollback in its unit of work, everything it reads read there: nothing here waits
/// for another connection while the partition is held.
#[allow(clippy::too_many_lines)]
async fn run(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut triplespace_projections::PgCx,
    request: &Rollback<'_>,
    registry: &Registry,
    now: u64,
) -> Result<RolledBack, RollbackError> {
    let tenant = request.tenant;
    let (graph, kind, key) = request.subject.place();
    let key = key.as_str();
    let Some(partition) = store.partition(cx, tenant, graph).await? else {
        return Err(RollbackError::Missing);
    };
    // The lock the write takes, before anything is read: an edit or an erasure that was
    // first is seen, and one that comes after finds what was written.
    store.lock_partition(cx, partition).await?;
    let Some((latest_offset, header)) = store.latest_for_key(cx, partition, key).await? else {
        return Err(RollbackError::Missing);
    };
    if graph == "pages" && ![PAYLOAD_PAGE, PAYLOAD_UPLOAD].contains(&header.payload_type.as_str()) {
        return Err(RollbackError::Thread);
    }
    let db_partition = scatter_log_postgres::ids::partition_to_db(partition);
    // The subject's latest revision that is not `from`'s, and the run above it. A record
    // whose author is hidden or erased is nobody's: it is one to go back to, and ends a run.
    let subject = activity::Subject {
        tenant,
        kind,
        key,
        partition,
    };
    let history = activity::History::read(cx, subject)
        .await
        .map_err(store_err)?;
    // A hiding takes no lock of this partition's: the rows from the revision to go back to
    // on are held, and who wrote it and the run is asked again of what then stands.
    let first = history.newest(cx, request.from).await.map_err(store_err)?;
    history
        .hold(cx, first.as_ref().map(|r| r.offset))
        .await
        .map_err(store_err)?;
    let last = history.newest(cx, request.from).await.map_err(store_err)?;
    let above = last.as_ref().map(|r| r.offset);
    if let Some(offset) = history.missed(cx, above).await.map_err(store_err)? {
        return Err(RollbackError::ViewShort(offset));
    }
    let run = history.after(cx, above).await.map_err(store_err)?;
    let (top, last) = match (run.last().cloned(), last) {
        (Some(top), Some(last)) => (top, last),
        (Some(_), None) => return Err(RollbackError::OnlyAuthor),
        (None, Some(last)) => {
            return Err(RollbackError::AlreadyRolled {
                current: last.actor,
                revid: last.revid,
            });
        }
        (None, None) => return Err(RollbackError::Missing),
    };
    let run: Vec<u64> = run.into_iter().map(|r| r.offset).collect();
    // The state that revision left.
    let last_offset = i64::try_from(last.offset).map_err(store_err)?;
    let state = match entities::to_put_back(cx, tenant, key, db_partition, Earlier::At(last_offset))
        .await
        .map_err(store_err)?
    {
        PutBack::Shown(state) => state,
        PutBack::Hidden => return Err(RollbackError::Hidden),
        PutBack::Absent | PutBack::NotHeld => {
            return Err(RollbackError::NoState(
                "the earlier revision's content is not stored".into(),
            ));
        }
    };
    if request.names.as_ref().is_some_and(|named| *named != last) {
        return Err(RollbackError::Conflict);
    }

    let mut attestation = request
        .attestation
        .clone()
        .unwrap_or_else(|| Attestation::by(request.actor));
    attestation.tags.push(TAG.into());
    for t in &request.tags {
        if !attestation.tags.contains(t) {
            attestation.tags.push(t.clone());
        }
    }
    let mut write = Request::new(tenant, attestation, now);
    write.comment = request
        .summary
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    write.base_offset = Some(latest_offset);
    // The first record names the run it undoes, by its first and last offsets under the
    // key, so that the activity view can mark those rows reverted (0117 §1).
    if let (Some(first), Some(last)) = (run.first(), run.last()) {
        write.attestation.minted.push(reverts(*first, *last));
    }
    let conflict = |e: IngestError| match e {
        IngestError::Conflict { .. } => RollbackError::Conflict,
        e => RollbackError::Store(e),
    };
    let mut revid = top.revid;
    let mut records = 0u64;
    match &request.subject {
        Subject::Entity(_) => {
            let Some(ops) = crate::revert::operations_back_to(cx, tenant, key, &state).await?
            else {
                return Err(RollbackError::NoState(
                    "the entity's states could not be read".into(),
                ));
            };
            // A page the earlier state links may have been given to another item since (06
            // §4.2).
            if let Some(taken) = taken(store, cx, tenant, registry, &ops).await? {
                return Err(RollbackError::Taken(taken));
            }
            for op in &ops {
                let w = write_operation(store, pipeline, cx, &write, op, registry)
                    .await
                    .map_err(conflict)?;
                write.base_offset = Some(w.offset());
                write.attestation.minted.retain(|(k, _)| k != REVERTS);
                revid = w.record.header().revid.or(revid);
                records += 1;
            }
        }
        Subject::Page(page_id) => {
            // A run that changed the content model has no earlier text to put back under
            // the model the page now has.
            for offset in &run {
                let Some(record) = store.read(cx, partition, *offset).await? else {
                    continue;
                };
                let Some(c) = content(&record).map_err(store_err)? else {
                    continue;
                };
                if let Ok(PageOp::Edit { model: Some(_), .. }) = PageOp::from_json(to_jsonb(&c)) {
                    return Err(RollbackError::NoState(
                        "the edits to roll back changed the page's content model".into(),
                    ));
                }
            }
            let text = String::from_utf8_lossy(&state).into_owned();
            // A latest text that is hidden is written over even where it is the same: the
            // page shows none.
            let current = entities::to_put_back(cx, tenant, key, db_partition, Earlier::Newest)
                .await
                .map_err(store_err)?;
            if current != PutBack::Shown(state) {
                let op = PageOp::Edit {
                    model: None,
                    minor: true,
                    source: None,
                };
                let raw = RawRecord {
                    graph: "pages".into(),
                    payload_type: PAYLOAD_PAGE.into(),
                    key: Some(key.to_string()),
                    page_id: Some(*page_id),
                    content: Value::from_json(&op.to_json()),
                    extra: vec![Value::text(&text)],
                };
                let w = write_raw(store, pipeline, cx, &write, raw)
                    .await
                    .map_err(conflict)?;
                revid = w.record.header().revid.or(revid);
                records += 1;
            }
        }
    }
    Ok(RolledBack {
        old_revid: top.revid,
        last_revid: last.revid,
        last_actor: last.actor,
        revid,
        undone: run.len() as u64,
        records,
    })
}
