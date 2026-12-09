//! Rollback (0117 §1; 09 §6.7): takes a document page or a local entity back to the state
//! its latest record by another actor left, undoing every consecutive record the latest
//! actor wrote since, in one unit of work. An entity gets the operations that take its
//! local graph from the current state to that one (`revert::operations_back_to`,
//! as a job revert computes an inverse); a page gets one `edit` carrying the earlier text.
//! Every record written carries the `mw-rollback` tag (0117 §3) and the summary.
//!
//! The write is checked against the newest record under the key, so an edit that lands
//! while the rollback is computed refuses it rather than being rolled back unseen. A
//! mirror's records are upstream's and are never rolled back: only the tenant's `local`
//! and `pages` partitions are read. A thread has no rollback and is refused (0117 §2): a
//! post has no inverse, and hiding one is its own action.
//!
//! The first record names the run it reverts ([`REVERTS`]), from which the activity view
//! marks those rows `mw-reverted`, and bot edits where the rollback is one (`markbot`).
//!
//! implements 0117 §1 (A1)
//! implements 0117 §2 (A1)

use scatter_ingest::IngestError;
use scatter_ingest::IngestStore as _;
use scatter_ingest::write::{Attestation, RawRecord, Request, write_operation, write_raw};
use scatter_log::cbor::Value;
use scatter_pages::PageOp;
use scatter_projection::{Backend as _, Pipeline};
use scatter_providers::Registry;
use tokio_postgres::GenericClient;
use triplespace_projections::common::Partitions;
use triplespace_projections::common::{content, target_kind, to_jsonb};
use triplespace_projections::pages::PAYLOAD as PAYLOAD_PAGE;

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
    /// The latest record is not `from`'s: someone else edited, or rolled back, first.
    #[error("the latest revision is by someone else")]
    AlreadyRolled {
        /// The latest record's actor, where it is known.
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
    /// The earlier state cannot be restored, for the reason given.
    #[error("{0}")]
    NoState(String),
    /// A record landed under the key while the rollback ran.
    #[error("the subject changed while the rollback ran")]
    Conflict,
    /// The store's.
    #[error(transparent)]
    Store(#[from] IngestError),
}

fn store_err(e: impl std::fmt::Display) -> RollbackError {
    RollbackError::Store(IngestError::Store(e.to_string()))
}

/// The subject's revisions under its key: the conditions every read of them shares.
const REVISIONS: &str = "SELECT \"offset\", revid, actor_key FROM view.activity
     WHERE tenant = $1 AND target_kind = $2 AND target_id = $3 AND partition = $4
       AND kind IN ('edit', 'erased')";

/// One row of the subject's history.
struct Row {
    offset: u64,
    revid: Option<u64>,
    actor: Option<String>,
}

fn row(r: &tokio_postgres::Row) -> Row {
    Row {
        offset: u64::try_from(r.get::<_, i64>(0)).unwrap_or(0),
        revid: r
            .get::<_, Option<i64>>(1)
            .and_then(|v| u64::try_from(v).ok()),
        actor: r.get(2),
    }
}

/// Rolls back, writing through `store` and `pipeline` in one unit of work.
///
/// # Errors
///
/// [`RollbackError`]: the refusals, and the store's own.
#[allow(clippy::too_many_lines)]
pub async fn rollback<C: GenericClient + Partitions>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    request: &Rollback<'_>,
    registry: &Registry,
    now: u64,
) -> Result<RolledBack, RollbackError> {
    let (graph, kind, key) = match &request.subject {
        Subject::Entity(id) => ("local", target_kind::ENTITY, id.clone()),
        Subject::Page(id) => ("pages", target_kind::PAGE, id.to_string()),
    };
    let mut cx = store.begin().await.map_err(IngestError::from)?;
    let done = run(
        store, pipeline, client, &mut cx, request, registry, now, graph, kind, &key,
    )
    .await;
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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run<C: GenericClient + Partitions>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    cx: &mut triplespace_projections::PgCx,
    request: &Rollback<'_>,
    registry: &Registry,
    now: u64,
    graph: &str,
    kind: i16,
    key: &str,
) -> Result<RolledBack, RollbackError> {
    let tenant = request.tenant;
    let Some(partition) = store.partition(cx, tenant, graph).await? else {
        return Err(RollbackError::Missing);
    };
    let Some((latest_offset, header)) = store.latest_for_key(cx, partition, key).await? else {
        return Err(RollbackError::Missing);
    };
    if graph == "pages" && header.payload_type != PAYLOAD_PAGE {
        return Err(RollbackError::Thread);
    }
    let db_partition = scatter_log_postgres::ids::partition_to_db(partition);
    // The subject's revisions, newest first: the latest, then the latest that is not
    // `from`'s. A record whose actor is hidden or erased is nobody's run.
    let top = GenericClient::query_opt(
        client,
        &format!("{REVISIONS} ORDER BY \"offset\" DESC LIMIT 1"),
        &[&tenant, &kind, &key, &db_partition],
    )
    .await
    .map_err(store_err)?
    .map(|r| row(&r))
    .ok_or(RollbackError::Missing)?;
    if !top.actor.as_ref().is_some_and(|a| request.from.contains(a)) {
        return Err(RollbackError::AlreadyRolled {
            current: top.actor,
            revid: top.revid,
        });
    }
    let last = GenericClient::query_opt(
        client,
        &format!("{REVISIONS} AND (actor_key IS NULL OR actor_key <> ALL($5)) ORDER BY \"offset\" DESC LIMIT 1"),
        &[&tenant, &kind, &key, &db_partition, &request.from],
    )
    .await
    .map_err(store_err)?
    .map(|r| row(&r))
    .ok_or(RollbackError::OnlyAuthor)?;
    let run: Vec<u64> = GenericClient::query(
        client,
        &format!("{REVISIONS} AND \"offset\" > $5 ORDER BY \"offset\""),
        &[
            &tenant,
            &kind,
            &key,
            &db_partition,
            &i64::try_from(last.offset).map_err(store_err)?,
        ],
    )
    .await
    .map_err(store_err)?
    .iter()
    .map(|r| row(r).offset)
    .collect();
    // The state that revision left: the newest stored state at or below it.
    let state: Option<Vec<u8>> = GenericClient::query_opt(
        client,
        "SELECT state FROM view.entity_revision
         WHERE tenant = $1 AND entity_id = $2 AND partition = $3 AND \"offset\" <= $4
         ORDER BY \"offset\" DESC LIMIT 1",
        &[
            &tenant,
            &key,
            &db_partition,
            &i64::try_from(last.offset).map_err(store_err)?,
        ],
    )
    .await
    .map_err(store_err)?
    .map(|r| r.get(0));
    let Some(state) = state else {
        return Err(RollbackError::NoState(
            "the earlier revision's content is not stored".into(),
        ));
    };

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
            let Some(ops) = crate::revert::operations_back_to(client, tenant, key, &state).await?
            else {
                return Err(RollbackError::NoState(
                    "the entity's states could not be read".into(),
                ));
            };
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
            let current: Option<Vec<u8>> = GenericClient::query_opt(
                client,
                "SELECT state FROM view.entity_revision
                 WHERE tenant = $1 AND entity_id = $2 AND partition = $3
                 ORDER BY \"offset\" DESC LIMIT 1",
                &[&tenant, &key, &db_partition],
            )
            .await
            .map_err(store_err)?
            .map(|r| r.get(0));
            if current.as_deref() != Some(text.as_bytes()) {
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
