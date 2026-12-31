//! The export job (21 §4.2; 0104 A9) and `GET /export/{id}`: an export over
//! `export.sync_revisions`, queued for the runner, its file kept in the blob store for
//! the account that asked.
//!
//! **Queuing** (`queue`). `POST /export` hands a selection over the limit here. Where
//! the caller is signed in and this server keeps a blob store, the request is submitted
//! as an `export` job, its `params` the request body with `format` written out, and the
//! answer is `202` with `{"job", "status": "queued", "url"}`, `url` being where the file
//! is fetched from. An anonymous caller has nobody to keep a file for, and a server
//! without a blob store nowhere to keep it: both are still refused `413
//! export-too-large`.
//!
//! **Running** ([`ExportWork`], which the process gives its runner for
//! [`Kind::Export`]). The job reads the
//! stored request again with the rights its submitter holds when it runs, not those held
//! when it was queued, narrowed by what the credential and the address of the request left
//! ([`triplespace_api_ingest::authority`]), and with no revision limit; `export.history`,
//! `export.max_history` and the other export settings hold as they do in place. MediaWiki XML is streamed into
//! the blob store at `{tenant}/job/{job_id}/export.xml` while it is written, a chunk at a
//! time, the document never held in memory; the `records` format, which is one CBOR
//! value, is built and written at `{tenant}/job/{job_id}/export.cbor`. The job's finish
//! record names the file: `export: {format, file, bytes, missing, notices}`. Beside the file
//! stands what it was made with, at `{tenant}/job/{job_id}/reader.json`. A failure leaves
//! neither.
//!
//! **Keeping** (`export.keep_days`). Each export job first removes every object under the
//! tenant's `job/` prefix written more than `export.keep_days` days ago, and
//! `GET /export/{id}` treats a file of that age as gone, removing it, so that a wiki
//! where no further export runs still forgets its files.
//!
//! **Erasure** (03 §9.9; 0126 A20, A25). An erasure on the tenant takes its kept files
//! with it. The job reads the tenant's export epoch before it reads anything else and its
//! finish record keeps it (`export.epoch`); an erasure moves the epoch in its unit of
//! work; and `GET /export/{id}` treats a file whose job read another epoch as gone,
//! removing it. The blob worker removes such files without being asked
//! (`triplespace_api_action::blob_worker::void_exports`), and so does each export job.
//!
//! **Fetching** ([`get`]). Only the account that asked may fetch the file, or learn that
//! the job exists: any other caller, an anonymous one included, is answered `404
//! export-not-found`, as for an ID that is no export job. The submitter is answered `202`
//! with the status while the job waits or runs, `200` with `status: "failed"` and the
//! error where it failed, `200` with the file where it finished, and `410 export-expired`
//! once the file is gone. A request that reads less than the file was made with, by the
//! grants of its key or by a block, is refused it (`403 export-reads-more`; 0126 A78).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use futures_util::StreamExt as _;
use scatter_actors::Effective;
use scatter_actors::evaluate::{Narrowing, Reading};
use scatter_blob::{BlobError, BlobStore, Key, Prefix, Scope};
use scatter_ingest::IngestError;
use scatter_ingest::job::{Counts, Job};
use scatter_ingest::write::Attestation;
use scatter_log::Lost;
use scatter_projection::Backend as _;
use scatter_wikibase_changeset::job::JobHeader;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::auth::Caller;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::mediawiki_xml::Planned;
use triplespace_api_action::tenant::Tenant;
use triplespace_api_ingest::authority::Authority;
use triplespace_api_ingest::jobs::{self, Claimed, Kind, Outcome, Submission, Work, WorkFuture};
use triplespace_projections::EntityProjection;
use triplespace_rdf::records::{BuildError, MEDIA_TYPE};

use crate::entity_route::{error, internal};
use crate::export::{For, Prepared, format_of, prepare, setting_usize, too_large};
use crate::settings::{check_token, prelude};

/// The registry default of `export.keep_days`.
const KEEP_DAYS: usize = 7;

/// How many chunks may wait for the blob store: the export's writer stops reading the
/// database while this many are unwritten.
const WAITING_CHUNKS: usize = 2;

/// The media type of the XML file.
const XML_TYPE: &str = "application/xml; charset=utf-8";

fn failed(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// What stands beside a job's file: the [`Reading`] it was made with, which decides who is
/// given it (21 §4.2). It is not in the job's records, since anyone reads those and nothing
/// about a key is one (07 §5.1).
const READER: &str = "reader.json";

/// The name of a job's file, by format.
fn file_name(format: &str) -> &'static str {
    if format == "records" {
        "export.cbor"
    } else {
        "export.xml"
    }
}

/// Where a job's file is fetched from.
fn url_of(tenant: &Tenant, job: u64) -> String {
    format!(
        "{}{}/export/{job}",
        tenant.public_base.trim_end_matches('/'),
        crate::BASES[0]
    )
}

fn json_answer(status: StatusCode, body: &Value) -> Response {
    triplespace_api_action::http_cache::no_store((
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body.to_string(),
    ))
}

/// How many export jobs one account may have queued or running on a tenant at once.
pub const MAX_QUEUED: i64 = 5;

/// Answers a selection over `export.sync_revisions`: queued as an export job for a
/// signed-in caller where this server keeps a blob store, refused otherwise.
pub(crate) async fn queue(
    app: &App,
    tenant: &Tenant,
    caller: &Caller,
    headers: &HeaderMap,
    mut request: Value,
    over: &BuildError,
) -> Response {
    let Some(actor) = caller.identity.actor_key.clone() else {
        return too_large(
            over,
            "sign in and an export this large is queued as a job, or narrow the selection",
        );
    };
    if app.blobs().is_none() {
        return too_large(
            over,
            "this server keeps no job output, so an export this large cannot be queued: narrow the selection",
        );
    }
    // Queuing a job is a write, where an export answered in place is a read: with a
    // session it needs the session's CSRF token, as every write does (0104 A10).
    let no_fields = serde_json::Map::new();
    if let Err(refused) = check_token(
        app,
        caller,
        headers,
        request.as_object().unwrap_or(&no_fields),
    ) {
        return refused;
    }
    // The token is the request's, not the job's: it is not kept in the queue.
    if let Some(object) = request.as_object_mut() {
        object.remove("token");
    }
    // The format written out, so that the job's record and a reader of the queue need
    // not know the default.
    let format = format_of(&request).unwrap_or("xml");
    if let Some(object) = request.as_object_mut() {
        object.insert("format".into(), format.into());
    }
    // No more than a few at once for one account: queuing an export costs its
    // submitter nothing, and each is a long read of the database. The count is taken in
    // the transaction that queues, so requests at once cannot all pass it.
    let submitted = jobs::submit_within(
        app.store(),
        &Submission {
            tenant: tenant.slug.clone(),
            kind: Kind::Export,
            params: request,
            payload: None,
            actor,
            authority: Authority::of(&caller.narrowing, "read"),
        },
        MAX_QUEUED,
    )
    .await;
    let job = match submitted {
        Ok(Some(id)) => id,
        Ok(None) => {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "export-queue-full",
                format!(
                    "{MAX_QUEUED} of your exports are already queued or running; wait for one to finish"
                ),
            );
        }
        Err(e) => return internal(&e),
    };
    let url = url_of(tenant, job);
    let mut r = json_answer(
        StatusCode::ACCEPTED,
        &json!({"job": job, "status": "queued", "url": url}),
    );
    if let Ok(v) = header::HeaderValue::from_str(&url) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

/// The work of an export job: what a runner is given for
/// [`Kind::Export`].
#[derive(Clone)]
pub struct ExportWork {
    app: App,
}

/// The export job's work over `app`, whose blob store ([`App::set_blobs`]) the files go
/// to: `Runner::with_work(Kind::Export, export_work(app))`.
#[must_use]
pub fn export_work(app: App) -> Arc<dyn Work> {
    Arc::new(ExportWork { app })
}

impl Work for ExportWork {
    fn run<'a>(&'a self, job: &'a Claimed, now: fn() -> u64) -> WorkFuture<'a> {
        Box::pin(run(&self.app, job, now))
    }
}

/// `export.keep_days` of a tenant, as a duration.
async fn keep(client: &tokio_postgres::Client, tenant: &str) -> Result<Duration, String> {
    let (snap, _) = triplespace_accounts::settings::load(client, Some(tenant))
        .await
        .map_err(|e| e.to_string())?;
    let days = u64::try_from(setting_usize(&snap, "export.keep_days", KEEP_DAYS)).unwrap_or(0);
    Ok(Duration::from_hours(days.saturating_mul(24)))
}

/// Whether an object written at `written` is past its keeping.
fn expired(written: SystemTime, keep: Duration) -> bool {
    SystemTime::now()
        .duration_since(written)
        .is_ok_and(|age| age > keep)
}

/// The retention sweep (0104 A9): removes every job output of the scope written more
/// than `keep` ago. Returns how many it removed.
///
/// # Errors
///
/// The blob store's.
pub async fn sweep(blobs: &BlobStore, scope: &Scope, keep: Duration) -> Result<u64, BlobError> {
    let mut listing = blobs.list(&Prefix::jobs(scope));
    let mut old = Vec::new();
    while let Some(entry) = listing.next().await {
        let entry = entry?;
        if expired(entry.meta.last_modified, keep)
            && let Some(key) = entry.key
        {
            old.push(key);
        }
    }
    for key in &old {
        blobs.delete(key).await?;
    }
    Ok(old.len() as u64)
}

/// Where a streamed file's writer puts its chunks.
type ChunkTx = tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>;

/// Streams what `write` produces into the blob store at `key`, a few chunks in memory at
/// a time, and answers how many bytes were stored. A document that fails part-way fails
/// the write, and so does a store that stops taking it: either way nothing is left at
/// the key (0039 A16).
async fn store_stream<W, Fut>(blobs: &BlobStore, key: &Key, write: W) -> Result<u64, IngestError>
where
    W: FnOnce(ChunkTx) -> Fut,
    Fut: Future<Output = Result<(), BuildError>>,
{
    let (tx, rx) = tokio::sync::mpsc::channel(WAITING_CHUNKS);
    let source = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    let failing = tx.clone();
    let writing = async move {
        let written = write(tx).await;
        if let Err(e) = &written {
            let _ = failing
                .send(Err(std::io::Error::other(e.to_string())))
                .await;
        }
        written
        // Both senders are dropped here, which ends the stream.
    };
    let (written, stored) = tokio::join!(writing, blobs.put_stream_at(key, source));
    match (written, stored) {
        (Ok(()), Ok(bytes)) => Ok(bytes),
        // The store's own failure is the cause where the writer only saw it stop.
        (_, Err(e)) if !matches!(e, BlobError::Source(_)) => Err(failed(e)),
        (Err(e), _) => Err(failed(e)),
        (Ok(()), Err(e)) => Err(failed(e)),
    }
}

/// Hands the stream its next chunk, waiting while the store has not taken the ones before.
async fn send_chunk(tx: &ChunkTx, chunk: Vec<u8>) -> Result<(), BuildError> {
    tx.send(Ok(Bytes::from(chunk)))
        .await
        .map_err(|_| BuildError::Io("the blob store stopped taking the export".into()))
}

/// The planned XML export, streamed to `key` as it is written.
async fn store_xml(
    blobs: &BlobStore,
    key: &Key,
    client: &tokio_postgres::Client,
    order: &EntityProjection,
    planned: &Planned,
) -> Result<u64, IngestError> {
    store_stream(blobs, key, |tx| async move {
        planned
            .write_chunks(client, order, |chunk| {
                let tx = tx.clone();
                async move { send_chunk(&tx, chunk).await }
            })
            .await
    })
    .await
}

/// The tenant's registered base and what the job's submitter may do now, under what the
/// request had (09 §9.5): an account since removed, or one that may no longer read, gets no
/// export. A job whose row does not say what the request had reads what every credential
/// does, nothing hidden: a key may have asked for it (0118 §6, A36).
async fn submitter(
    client: &tokio_postgres::Client,
    tenant: &str,
    job: &Claimed,
) -> Result<(String, Effective), IngestError> {
    let base = triplespace_api_action::tenant::registered(client)
        .await
        .map_err(failed)?
        .into_iter()
        .find(|t| t.slug == tenant)
        .map(|t| t.base)
        .ok_or_else(|| failed(format!("no tenant `{tenant}`")))?;
    let narrowing = job
        .authority
        .as_ref()
        .map_or_else(Narrowing::least, |a| a.narrowing.clone());
    let actor = job.actor.as_str();
    let effective =
        triplespace_accounts::identity::effective_under(client, tenant, actor, &narrowing)
            .await
            .map_err(failed)?
            .ok_or_else(|| {
                failed(format!(
                    "the account that asked for the export, `{actor}`, is no longer an account here"
                ))
            })?;
    if !effective.holds("read") {
        return Err(failed(
            "the account that asked for the export may no longer read this wiki",
        ));
    }
    Ok((base, effective))
}

/// Writes what the export was made with beside its file, then the file: a file with nothing
/// beside it would be refused to some who may have it. Gives the file's size, how many titles
/// it left out and what it has to say.
async fn store_file(
    blobs: &BlobStore,
    key: &Key,
    (beside, reading): (&Key, Vec<u8>),
    client: &tokio_postgres::Client,
    order: &EntityProjection,
    prepared: Prepared,
) -> Result<(u64, usize, Vec<String>), IngestError> {
    blobs
        .put_at(beside, Bytes::from(reading))
        .await
        .map_err(failed)?;
    Ok(match prepared {
        Prepared::Xml { plan, missing } => {
            let bytes = Box::pin(store_xml(blobs, key, client, order, &plan)).await?;
            (bytes, missing.len(), plan.plan.notices)
        }
        Prepared::Records(export) => {
            let encoded = export.encode();
            let bytes = encoded.len() as u64;
            blobs
                .put_at(key, Bytes::from(encoded))
                .await
                .map_err(failed)?;
            (bytes, export.missing.len(), Vec::new())
        }
    })
}

/// Prepares a job's export ([`prepare`]), of any length, and refuses one that would be
/// written without records the log has lost, since a file that lacks them says nothing of it
/// (01 §8.3; 0006 A83).
async fn prepare_whole(
    app: &App,
    client: &tokio_postgres::Client,
    who: For<'_>,
    params: &Value,
    now: u64,
) -> Result<Prepared, IngestError> {
    let limit = Some(usize::MAX);
    let prepared = Box::pin(prepare(app, client, who, params, limit, now))
        .await
        .map_err(failed)?;
    let sources = match &prepared {
        Prepared::Xml { plan, .. } => plan.plan.sources(),
        Prepared::Records(export) => export
            .partitions
            .iter()
            .map(|p| {
                let offsets = p.entries.iter().map(|e| e.offset);
                (
                    p.partition,
                    Some(offsets.chain(p.pending.clone()).collect()),
                )
            })
            .collect(),
    };
    let lost = triplespace_rdf::bundle::lost_among(client, &sources)
        .await
        .map_err(failed)?;
    if lost.is_empty() {
        return Ok(prepared);
    }
    Err(failed(format!(
        "the log has lost records the export would hold, and no file was written: {}",
        Lost::list(&lost)
    )))
}

/// Runs a claimed export job.
async fn run(app: &App, job: &Claimed, now: fn() -> u64) -> Result<Outcome, IngestError> {
    let blobs = app
        .blobs()
        .ok_or_else(|| failed("this server keeps no blob store for an export's file"))?;
    let client = triplespace_api_action::lease::get(app.pool())
        .await
        .map_err(failed)?;
    let client: &tokio_postgres::Client = &client;
    let tenant = job.tenant.as_str();
    let (base, effective) = submitter(client, tenant, job).await?;
    let scope = Scope::tenant(tenant).map_err(failed)?;
    let format = format_of(&job.params).map_err(failed)?;

    let (store, pipeline) = (app.store(), app.pipeline());
    let mut header = JobHeader::local("export");
    header.graph = "pages".into();
    header.params.insert("format".into(), format.into());
    let mut cx = store.begin().await?;
    let record = Job::start_as(
        store,
        pipeline,
        &mut cx,
        tenant,
        job.job_id,
        header,
        Attestation::by(&job.actor),
        now(),
    )
    .await?;
    store.commit(cx).await?;

    // Retention first: what this tenant's earlier jobs left past `export.keep_days`.
    let keep = keep(client, tenant).await.map_err(failed)?;
    sweep(blobs, &scope, keep).await.map_err(failed)?;
    // And what an erasure since took: the files of jobs that read another epoch. The
    // epoch is read before anything the file is written from, so that an erasure which
    // commits while this job reads moves it away from the one the finish record keeps.
    // 0126 §1 (A20, A25)
    let epoch = triplespace_projections::export_epoch::current(client, tenant)
        .await
        .map_err(failed)?;
    triplespace_api_action::blob_worker::void_exports(blobs, client, tenant)
        .await
        .map_err(failed)?;

    let reading = serde_json::to_vec(&effective.reading()).map_err(failed)?;
    let who = For {
        tenant,
        base: &base,
        effective,
    };
    let prepared = prepare_whole(app, client, who, &job.params, now()).await?;
    let output = Prefix::job(&scope, job.job_id);
    let key = Key::job(scope.clone(), job.job_id, file_name(format)).map_err(failed)?;
    let beside = Key::job(scope, job.job_id, READER).map_err(failed)?;
    let stored = store_file(
        blobs,
        &key,
        (&beside, reading),
        client,
        app.order(),
        prepared,
    )
    .await;
    let (bytes, missing, notices) = match stored {
        Ok(s) => s,
        Err(e) => {
            let _ = blobs.delete_prefix(&output).await;
            return Err(e);
        }
    };

    let mut extra = serde_json::Map::new();
    extra.insert(
        "export".into(),
        json!({
            "format": format,
            "file": file_name(format),
            "bytes": bytes,
            "missing": missing,
            "notices": notices,
            "epoch": epoch,
        }),
    );
    let mut cx = store.begin().await?;
    let finished = record
        .finish(store, pipeline, &mut cx, &Counts::default(), extra, now())
        .await;
    if let Err(e) = finished {
        // No record names the file, so nothing would fetch it: it is not kept.
        let _ = blobs.delete_prefix(&output).await;
        return Err(e);
    }
    store.commit(cx).await?;
    // An erasure that landed while the job ran has moved the epoch the job read: the file
    // is refused already, and the sweep that follows an erasure passed before it was
    // written, so it is deleted here (03 §9.9; 0126 A25, A30).
    if let Ok(after) = triplespace_projections::export_epoch::current(client, tenant).await
        && after != epoch
    {
        let _ = blobs.delete_prefix(&output).await;
    }
    Ok(Outcome::Done)
}

fn not_found(id: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "export-not-found",
        format!("no export job `{id}` of yours on this wiki"),
    )
}

fn expired_answer(job: u64) -> Response {
    error(
        StatusCode::GONE,
        "export-expired",
        format!(
            "the file of export job {job} is no longer kept (`export.keep_days`, or an erasure or a restore since it was written); ask for the export again"
        ),
    )
}

/// The refusal of a file made with more than the caller reads.
fn reads_more(job: u64) -> Response {
    error(
        StatusCode::FORBIDDEN,
        "export-reads-more",
        format!(
            "the file of export job {job} was made with more than you may read as you ask for it now, by the grants of a key or a block: fetch it as you asked for it, or ask for the export again"
        ),
    )
}

/// Whether `caller`, whose the job is, reads at least what the job's file was made with
/// (21 §4.2; 0126 A78), so that a narrower credential of the account, or a block since, is
/// not got round by its files. A file with nothing beside it is one from before that was
/// kept, when a file was made with all the account's own rights: it is given to a caller
/// left as much as the account reads now.
async fn may_have(
    blobs: &BlobStore,
    beside: &Key,
    client: &tokio_postgres::Client,
    tenant: &str,
    caller: &Caller,
) -> Result<bool, String> {
    let made_with = match blobs.get(beside).await {
        Ok(bytes) => match serde_json::from_slice::<Reading>(&bytes) {
            Ok(reading) => reading,
            // It says something this version does not know: who may have the file is unknown.
            Err(_) => return Ok(false),
        },
        Err(e) if e.is_not_found() => {
            let actor = caller.identity.actor_key.as_deref().unwrap_or_default();
            match triplespace_accounts::identity::effective_of(client, tenant, actor)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(own) => own.reading(),
                None => return Ok(false),
            }
        }
        Err(e) => return Err(e.to_string()),
    };
    Ok(caller.effective.holds("read") && caller.effective.reading().covers(&made_with))
}

/// `GET /export/{id}`: an export job's state and, when it is ready, its file, for the
/// account that asked for it and nobody else, and the file only where the request is left
/// as much to read as the one that asked for it was.
pub async fn get(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude(&app, &client, &origin, &headers).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let client: &tokio_postgres::Client = &client;
    // Whatever is wrong, the answer is the same: only the submitter learns of the job.
    let (Some(blobs), Some(actor), Ok(job)) = (
        app.blobs(),
        caller.identity.actor_key.as_deref(),
        id.parse::<u64>(),
    ) else {
        return not_found(&id);
    };
    let Ok(id_db) = i64::try_from(job) else {
        return not_found(&id);
    };
    // While it waits or runs, the queue row says whose it is.
    match jobs::queued_one(client, &tenant.slug, job).await {
        Ok(Some(q)) => {
            if q.kind != Kind::Export.name() || q.actor != actor {
                return not_found(&id);
            }
            let status = if q.running { "running" } else { "queued" };
            return json_answer(StatusCode::ACCEPTED, &json!({"job": job, "status": status}));
        }
        Ok(None) => {}
        Err(e) => return internal(&e),
    }
    // Whose the job is, before anything of it is told: only its own account reads it.
    let row = match triplespace_projections::queries::jobs::held(client, &tenant.slug, id_db).await
    {
        Ok(r) => r,
        Err(e) => return internal(&e),
    };
    let Some(row) = row else {
        return not_found(&id);
    };
    let format = row
        .params
        .get("format")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (source, owner, status, counts) = (row.source, row.actor_key, row.status, row.counts);
    if source != Kind::Export.name() || owner != actor {
        return not_found(&id);
    }
    let detail = |field: &str| {
        counts
            .as_ref()
            .and_then(|c| c.get(field))
            .cloned()
            .unwrap_or(Value::Null)
    };
    match status.as_str() {
        "finished" => {}
        // Between its last record and its row's removal, or the reverse.
        "running" => {
            return json_answer(
                StatusCode::ACCEPTED,
                &json!({"job": job, "status": "running"}),
            );
        }
        "failed" => {
            return json_answer(
                StatusCode::OK,
                &json!({"job": job, "status": "failed", "error": detail("error")}),
            );
        }
        // A run whose runner died: the work goes on under the job named.
        "interrupted" => {
            let by = detail("by");
            let mut v = json!({"job": job, "status": "interrupted", "interrupted_by": by});
            if let Some(next) = by.as_u64() {
                v["url"] = json!(url_of(&tenant, next));
            }
            return json_answer(StatusCode::OK, &v);
        }
        other => return json_answer(StatusCode::OK, &json!({"job": job, "status": other})),
    }
    // The format is in the job's start record, which names the file.
    let format = if format.as_deref() == Some("records") {
        "records"
    } else {
        "xml"
    };
    // The epoch the job read; a job from before files said is at 0, where a tenant no
    // erasure has reached since still is.
    let epoch = detail("export")
        .get("epoch")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    file_answer(blobs, client, &caller, &tenant.slug, job, format, epoch).await
}

/// The file of a finished export job, or `410 export-expired` where it is no longer
/// kept: removed by a sweep, or past `export.keep_days` and removed here, or written at
/// `epoch` where an erasure has since moved the tenant's (03 §9.9; 0126 A25). Refused where
/// the caller reads less than the file was made with ([`may_have`]).
async fn file_answer(
    blobs: &BlobStore,
    client: &tokio_postgres::Client,
    caller: &Caller,
    tenant: &str,
    job: u64,
    format: &str,
    epoch: u64,
) -> Response {
    let Ok(scope) = Scope::tenant(tenant) else {
        return not_found(&job.to_string());
    };
    let output = Prefix::job(&scope, job);
    let (Ok(key), Ok(beside)) = (
        Key::job(scope.clone(), job, file_name(format)),
        Key::job(scope, job, READER),
    ) else {
        return not_found(&job.to_string());
    };
    // A file written before an erasure is gone, whether or not the worker has met it yet.
    match triplespace_projections::export_epoch::current(client, tenant).await {
        Ok(now) if now == epoch => {}
        Ok(_) => {
            let _ = blobs.delete_prefix(&output).await;
            return expired_answer(job);
        }
        Err(e) => return internal(&e),
    }
    // A file past `export.keep_days` is gone, whether or not a sweep has met it yet.
    let keep = match keep(client, tenant).await {
        Ok(k) => k,
        Err(e) => return internal(&e),
    };
    match blobs.head(&key).await {
        Ok(Some(meta)) if expired(meta.last_modified, keep) => {
            let _ = blobs.delete_prefix(&output).await;
            return expired_answer(job);
        }
        Ok(Some(_)) => {}
        Ok(None) => return expired_answer(job),
        Err(e) => return internal(&e),
    }
    match may_have(blobs, &beside, client, tenant, caller).await {
        Ok(true) => {}
        Ok(false) => return reads_more(job),
        Err(e) => return internal(&e),
    }
    let reader = match blobs.read(&key, None).await {
        Ok(r) => r,
        Err(e) if e.is_not_found() => return expired_answer(job),
        Err(e) => return internal(&e),
    };
    let (content_type, extension) = if format == "records" {
        (MEDIA_TYPE, "cbor")
    } else {
        (XML_TYPE, "xml")
    };
    let disposition = format!("attachment; filename=\"{tenant}-{job}.{extension}\"");
    let mut r = triplespace_api_action::http_cache::no_store(Response::new(Body::from_stream(
        reader.stream,
    )));
    let h = r.headers_mut();
    if let Ok(v) = header::HeaderValue::from_str(content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from(reader.size),
    );
    if let Ok(v) = header::HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0104 A9: a job's file is past its keeping once it is older than `export.keep_days`.
    #[test]
    fn a_file_expires_after_its_keeping() {
        let week = Duration::from_hours(7 * 24);
        let now = SystemTime::now();
        assert!(!expired(now, week));
        assert!(!expired(now - Duration::from_hours(6 * 24), week));
        assert!(expired(now - Duration::from_hours(8 * 24), week));
        // A clock that ran backwards expires nothing.
        assert!(!expired(now + Duration::from_mins(1), week));
    }

    fn store(name: &str) -> (BlobStore, std::path::PathBuf, Key) {
        let dir = std::env::temp_dir().join(format!("ts-export-job-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = Key::job(Scope::tenant("wiki").unwrap(), 7, "export.xml").unwrap();
        (BlobStore::filesystem(&dir).unwrap(), dir, key)
    }

    /// Every file under `dir`, the store's temporary ones included.
    fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return out;
        };
        for e in entries.flatten() {
            if e.path().is_dir() {
                out.extend(files(&e.path()));
            } else {
                out.push(e.path());
            }
        }
        out
    }

    // 0104 §4 (A9); 0039 §3 (A16): a file is stored whole or not at all.
    #[tokio::test]
    async fn a_stream_that_ends_is_stored() {
        let (blobs, dir, key) = store("whole");
        let bytes = store_stream(&blobs, &key, |tx| async move {
            for part in ["<mediawiki>", "<page/>", "</mediawiki>"] {
                send_chunk(&tx, part.as_bytes().to_vec()).await?;
            }
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(bytes, 30);
        assert_eq!(
            &blobs.get(&key).await.unwrap()[..],
            b"<mediawiki><page/></mediawiki>"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // The document fails part-way, as when the database is lost mid-export: the job
    // fails with the document's error, and neither the file nor a part of it is left.
    #[tokio::test]
    async fn a_document_that_fails_part_way_leaves_nothing() {
        let (blobs, dir, key) = store("writer");
        let e = store_stream(&blobs, &key, |tx| async move {
            send_chunk(&tx, vec![b'x'; 3 * 1024 * 1024]).await?;
            send_chunk(&tx, vec![b'y'; 3 * 1024 * 1024]).await?;
            Err(BuildError::Database("the connection was lost".into()))
        })
        .await
        .unwrap_err();
        assert!(e.to_string().contains("the connection was lost"), "{e}");
        assert!(!blobs.exists(&key).await.unwrap());
        assert_eq!(files(&dir), Vec::<std::path::PathBuf>::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    // The store fails part-way, as when its disk goes: here its directory is taken away
    // under the write. The job fails with the store's error, and nothing is left.
    #[tokio::test]
    async fn a_store_that_fails_part_way_leaves_nothing() {
        let (blobs, dir, key) = store("store");
        let gone = dir.clone();
        let e = store_stream(&blobs, &key, |tx| async move {
            // More than one part of a multipart write, so that some is on disk.
            for _ in 0..4 {
                send_chunk(&tx, vec![b'x'; 4 * 1024 * 1024]).await?;
            }
            std::fs::remove_dir_all(&gone).unwrap();
            send_chunk(&tx, vec![b'y'; 4 * 1024 * 1024]).await?;
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(!e.to_string().is_empty());
        assert!(!blobs.exists(&key).await.unwrap_or(false));
        assert_eq!(files(&dir), Vec::<std::path::PathBuf>::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    // The job is stopped part-way, as when its claim is lost (0104 A8): the write is
    // dropped, and no part of the file is left for anyone to find.
    #[tokio::test]
    async fn a_write_that_is_dropped_leaves_nothing() {
        let (blobs, dir, key) = store("dropped");
        let (reached, wait) = tokio::sync::oneshot::channel::<()>();
        let writing = store_stream(&blobs, &key, |tx| async move {
            for _ in 0..4 {
                send_chunk(&tx, vec![b'x'; 4 * 1024 * 1024]).await?;
            }
            let _ = reached.send(());
            std::future::pending::<()>().await;
            Ok(())
        });
        tokio::select! {
            _ = writing => unreachable!("the writer never ends"),
            () = async {
                let _ = wait.await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            } => {}
        }
        // The store's own cleanup of an abandoned write may run a moment later.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!blobs.exists(&key).await.unwrap());
        assert_eq!(files(&dir), Vec::<std::path::PathBuf>::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_file_is_named_by_format() {
        assert_eq!(file_name("xml"), "export.xml");
        assert_eq!(file_name("records"), "export.cbor");
    }
}
