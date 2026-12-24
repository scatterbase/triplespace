//! `GET /jobs` and `GET /jobs/{id}` (0012 §5; 0104 §6; 18 §3.2; 0010 §9): the tenant's
//! jobs, running and recent, and one job's page: its record from `view.job` (0011 §6.3),
//! its first rejects, and, while it waits for or runs under the runner, its row in
//! `ops.job_queue` (0104 §4), which is where a `queued` job and a running job's progress
//! come from. `status=` narrows the list; `status=queued` is what waits, in order.
//! Reading needs `read`; a job's actor is shown as the feed shows actors, by key and name,
//! and not by a name its reader may not see. What everyone reads is the job's public form:
//! its kind, status, times, counts and actor. Its parameters, its error and its rejects can
//! name a target their reader may not read, so they go to the job's own actor and to
//! holders of `ts-viewrejects`, and `withheld` names them for everyone else (0118 A5;
//! 09 §9.5).

use std::collections::BTreeMap;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use triplespace_api_action::App;
use triplespace_api_action::forwarded::Origin;
use triplespace_api_action::http_cache::{self, Class};
use triplespace_api_ingest::jobs::{QueuedJob, queued_one_shown, queued_shown};
use triplespace_projections::queries::{self, jobs::Job as JobRecord};
use triplespace_projections::read::iso8601;
use triplespace_projections::shown::ShownActor;

use crate::entity_route::{error, internal};
use crate::settings::prelude_inside;

/// How many jobs a listing holds at most.
const LIMIT: i64 = 200;

fn ok(headers: &HeaderMap, body: &Value) -> Response {
    http_cache::respond(
        headers,
        StatusCode::OK,
        "application/json; charset=utf-8",
        body.to_string(),
        Class::Private,
        &[],
    )
}

fn micros(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

/// A `view.job` row as the API shows it.
fn job_json(r: &JobRecord) -> Value {
    let JobRecord {
        job_id,
        actor: _,
        own: _,
        operator,
        requested_by,
        source,
        source_version: version,
        adapter_version: adapter,
        mode,
        graph,
        params,
        status,
        started,
        finished,
        counts,
        checkpoint_size,
        sweep_count,
        sweep_threshold,
    } = r.clone();
    // The accounts a job's parameters name are written beside them, as the reader may see
    // them, and not in the parameters, where they are bare keys (09 §9.9; 0128 A9).
    let mut told = params.clone();
    if let Some(m) = told.as_object_mut() {
        m.remove("requested_by");
        if m.contains_key("batch") {
            m.remove("operator");
        }
    }
    let mut v = json!({
        "id": job_id,
        "status": status,
        "mode": mode,
        "source": source,
        "version": version,
        "adapter": adapter,
        "graph": graph,
        "params": told,
        "requested_by": requested_by.as_ref().map_or(Value::Null, crate::actor::actor_json),
        "started": iso8601(micros(started)),
        "finished": finished.map(|t| iso8601(micros(t))),
        "links": {"page": format!("/wiki/Special:Jobs/{job_id}")},
    });
    match status.as_str() {
        "finished" => {
            v["counts"] = counts.unwrap_or(Value::Null);
            if let Some(n) = checkpoint_size {
                v["checkpoint_size"] = json!(n);
            }
            if let (Some(c), Some(t)) = (sweep_count, sweep_threshold) {
                v["sweep"] = json!({"count": c, "threshold": t});
            }
        }
        "failed" => {
            v["error"] = counts
                .as_ref()
                .and_then(|c| c.get("error"))
                .cloned()
                .unwrap_or(Value::Null);
        }
        "interrupted" => {
            v["interrupted_by"] = counts
                .as_ref()
                .and_then(|c| c.get("by"))
                .cloned()
                .unwrap_or(Value::Null);
        }
        "rejected" => {
            v["reason"] = counts
                .as_ref()
                .and_then(|c| c.get("reason"))
                .cloned()
                .unwrap_or(Value::Null);
            v["revert"] = counts
                .as_ref()
                .and_then(|c| c.get("revert"))
                .cloned()
                .unwrap_or(Value::Null);
        }
        "reverted" => {
            v["reverted_by"] = counts
                .as_ref()
                .and_then(|c| c.get("reverted_by"))
                .cloned()
                .unwrap_or(Value::Null);
        }
        _ => {}
    }
    // A batch's hash and operator, never its value (0104 §1): the operator as the reader
    // may see them, as any actor is written (09 §9.9).
    if let Some(b) = params.get("batch") {
        v["batch"] = b.clone();
        v["operator"] = operator
            .as_ref()
            .map_or(Value::Null, crate::actor::actor_json);
    }
    v
}

/// A job's row for its reader: the account that ran it as the reader may see it, whether
/// the job is the reader's own, and whether it waits for or runs under the runner. The
/// reads that take the viewer gave the first two with the row, which holds no key (09
/// §9.9; 0128 §1).
struct Listed {
    actor: ShownActor,
    own: bool,
    queued: bool,
    row: Value,
}

/// Who reads a job: whether a row that is not their own is theirs to read whole.
struct Reader {
    view_rejects: bool,
}

impl Reader {
    fn of(caller: &triplespace_api_action::auth::Caller) -> Self {
        Self {
            view_rejects: caller.require("ts-viewrejects").is_ok(),
        }
    }

    /// Whether a job is this reader's to read whole (0118 A5). A job that waits or runs
    /// under the runner is its submitter's alone: its parameters are the request as it was
    /// made (0104 A20).
    fn whole(&self, job: &Listed) -> bool {
        job.own || (self.view_rejects && !job.queued)
    }

    /// The public form of a job's row (0118 A5): without what can name a target its reader
    /// may not read, and with the account as the reader may see it, `null` where its name
    /// is hidden from them (09 §6.3, §9.9).
    fn shown(&self, job: Listed) -> Value {
        let whole = self.whole(&job);
        let mut v = job.row;
        v["actor"] = crate::actor::actor_json(&job.actor);
        if !whole {
            v["params"] = Value::Null;
            if let Some(m) = v.as_object_mut() {
                m.remove("rejects");
                if m.contains_key("error") {
                    m.insert("error".into(), Value::Null);
                }
            }
            v["withheld"] = json!(["params", "error", "rejects"]);
        }
        v
    }
}

/// A queue row as the API shows it: a job that waits, or the running side of one. Its
/// parameters are the request as its submitter made it, which may name what only they
/// read (an export's pages); [`Reader::shown`] withholds them (0104 §6, A20; 0118 A5), and
/// writes the account that submitted it.
fn queued_json(q: &QueuedJob<ShownActor>) -> Value {
    let mut v = json!({
        "id": q.job_id,
        "status": if q.running { "running" } else { "queued" },
        "mode": q.kind,
        "kind": q.kind,
        "source": q.params.get("source").cloned().unwrap_or(Value::Null),
        "version": q.params.get("version").cloned().unwrap_or(Value::Null),
        "graph": "pages",
        "params": q.params.clone(),
        "submitted": iso8601(q.submitted),
        "attempts": q.attempts,
        "links": {"page": format!("/wiki/Special:Jobs/{}", q.job_id)},
    });
    if let Some(p) = q.position {
        v["position"] = json!(p);
    }
    if let Some(p) = &q.progress {
        v["progress"] = p.clone();
    }
    v
}

/// `GET /jobs`.
pub async fn list(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let client = match triplespace_api_action::lease::get(app.pool()).await {
        Ok(c) => c,
        Err(e) => return internal(&e),
    };
    let (tenant, caller) = match prelude_inside(&app, &client, &origin, &headers).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if caller.require("read").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading jobs needs the \"read\" right",
        );
    }
    let status = q
        .get("status")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let limit = q
        .get("limit")
        .and_then(|l| l.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, LIMIT);
    let viewer = match triplespace_api_action::pages::viewer_of(
        &app,
        &client,
        &tenant.slug,
        &caller.effective,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return internal(&e),
    };
    let own = caller.identity.actor_key.as_deref();
    let mut jobs: Vec<Listed> = Vec::new();
    // What waits for the runner, and what runs under it, oldest first.
    if status.is_none_or(|s| s == "queued" || s == "running") {
        let rows = match queued_shown(&**client, &viewer, own).await {
            Ok(r) => r,
            Err(e) => return internal(&e),
        };
        for (r, own) in rows {
            if status.is_none_or(|s| (s == "running") == r.running) {
                jobs.push(Listed {
                    row: queued_json(&r),
                    actor: r.actor,
                    own,
                    queued: true,
                });
            }
        }
    }
    // The rows so far are the queue's, the rest the finished jobs' records.
    if status != Some("queued") {
        let rows = match queries::jobs::list(&**client, &viewer, own, status, limit).await {
            Ok(r) => r,
            Err(e) => return internal(&e),
        };
        // A running job the runner holds is already listed from its queue row, with its
        // progress; its record adds the start time.
        let held: BTreeMap<u64, usize> = jobs
            .iter()
            .enumerate()
            .filter_map(|(i, j)| j.row["id"].as_u64().map(|id| (id, i)))
            .collect();
        for r in rows {
            let v = job_json(&r);
            if let Some(&i) = v["id"].as_u64().and_then(|id| held.get(&id)) {
                jobs[i].row["started"] = v["started"].clone();
                jobs[i].row["graph"] = v["graph"].clone();
            } else {
                jobs.push(Listed {
                    row: v,
                    actor: r.actor,
                    own: r.own,
                    queued: false,
                });
            }
        }
    }
    let reader = Reader::of(&caller);
    let jobs: Vec<Value> = jobs.into_iter().map(|j| reader.shown(j)).collect();
    ok(&headers, &json!({"jobs": jobs}))
}

/// `GET /jobs/{id}`.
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
    let (tenant, caller) = match prelude_inside(&app, &client, &origin, &headers).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if caller.require("read").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reading jobs needs the \"read\" right",
        );
    }
    let Ok(job_id) = id.parse::<u64>() else {
        return error(
            StatusCode::NOT_FOUND,
            "job-not-found",
            format!("`{id}` is not a job ID"),
        );
    };
    let Ok(id_db) = i64::try_from(job_id) else {
        return error(
            StatusCode::NOT_FOUND,
            "job-not-found",
            format!("`{id}` is not a job ID"),
        );
    };
    let viewer = match triplespace_api_action::pages::viewer_of(
        &app,
        &client,
        &tenant.slug,
        &caller.effective,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return internal(&e),
    };
    let own = caller.identity.actor_key.as_deref();
    let record = match queries::jobs::get(&**client, &viewer, own, id_db).await {
        Ok(r) => r,
        Err(e) => return internal(&e),
    };
    let in_queue = match queued_one_shown(&**client, &viewer, own, job_id).await {
        Ok(q) => q,
        Err(e) => return internal(&e),
    };
    let mut job = match (record, in_queue) {
        (Some(r), None) => Listed {
            row: job_json(&r),
            actor: r.actor,
            own: r.own,
            queued: false,
        },
        (record, Some((q, own))) => {
            let mut v = queued_json(&q);
            if let Some(r) = record {
                let j = job_json(&r);
                v["started"] = j["started"].clone();
                v["graph"] = j["graph"].clone();
                v["mode"] = j["mode"].clone();
            }
            Listed {
                row: v,
                actor: q.actor,
                own,
                queued: true,
            }
        }
        (None, None) => {
            return error(
                StatusCode::NOT_FOUND,
                "job-not-found",
                format!("no job {job_id} on this wiki"),
            );
        }
    };
    let rejects = match queries::jobs::rejects(&**client, &tenant.slug, id_db).await {
        Ok(rows) => rows
            .into_iter()
            .map(|(line, key, reason)| {
                json!({
                    "line": line,
                    "match": key.and_then(|k| serde_json::from_str::<Value>(&k).ok()),
                    "reason": reason,
                })
            })
            .collect::<Vec<_>>(),
        Err(e) => return internal(&e),
    };
    job.row["rejects"] = Value::Array(rejects);
    ok(&headers, &Reader::of(&caller).shown(job))
}

// ---------------------------------------------------------------------------------------
// The actions (0104 §2, §3, §6): reject, revert, close.
// implements 0104 §5
// implements 0104 §7
// ---------------------------------------------------------------------------------------

use axum::body::Bytes;
use scatter_ingest::job::Job;
use scatter_ingest::write::Attestation;
use scatter_projection::Backend as _;
use triplespace_api_action::edit::now_micros;
use triplespace_api_ingest::jobs::{self, Kind, Submission};

/// A job's row, as the actions need it.
struct JobRow {
    status: String,
    mode: Option<String>,
    actor: String,
    operator: Option<String>,
}

async fn job_row<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    id: u64,
) -> Result<Option<JobRow>, tokio_postgres::Error> {
    let row = queries::jobs::held(client, tenant, i64::try_from(id).unwrap_or(i64::MAX)).await?;
    Ok(row.map(|r| JobRow {
        operator: r
            .params
            .get("operator")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: r.status,
        mode: r.mode,
        actor: r.actor_key,
    }))
}

/// A job ID from the path, or the `job-not-found` answer.
fn parse_id(id: &str) -> Result<u64, Box<Response>> {
    id.parse::<u64>().map_err(|_| {
        Box::new(error(
            StatusCode::NOT_FOUND,
            "job-not-found",
            format!("`{id}` is not a job ID"),
        ))
    })
}

/// The job's row, or the answer for a job that is not there.
async fn find_job<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    job_id: u64,
) -> Result<JobRow, Box<Response>> {
    match job_row(client, tenant, job_id).await {
        Ok(Some(r)) => Ok(r),
        Ok(None) => Err(Box::new(error(
            StatusCode::NOT_FOUND,
            "job-not-found",
            format!("no job {job_id} on this wiki"),
        ))),
        Err(e) => Err(Box::new(internal(&e))),
    }
}

/// Queues a revert of `reverts` as `actor`; the revert job's ID.
async fn queue_revert(
    app: &App,
    tenant: &str,
    actor: &str,
    reverts: u64,
    reason: Option<&str>,
) -> Result<u64, Box<Response>> {
    let mut params = json!({"reverts": reverts});
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        params["reason"] = json!(r);
    }
    jobs::submit(
        app.store(),
        &Submission {
            tenant: tenant.to_string(),
            kind: Kind::Revert,
            params,
            payload: None,
            actor: actor.to_string(),
        },
    )
    .await
    .map_err(|e| Box::new(internal(&e)))
}

/// `POST /jobs/{id}/reject`: `{reason, revert?}`; needs `ts-revertjob`.
pub async fn reject(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let ctx = match crate::acl::context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let object = match crate::acl::write_body(&app, &ctx, &headers, &body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if ctx.caller.require("ts-revertjob").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "rejecting a job needs the \"ts-revertjob\" right",
        );
    }
    let Some(actor) = ctx.caller.identity.actor_key.clone() else {
        return error(StatusCode::FORBIDDEN, "notloggedin", "an account is needed");
    };
    let job_id = match parse_id(&id) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    let reason = object
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if reason.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "ts-reason-required",
            "a reason is required",
        );
    }
    let revert = object
        .get("revert")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tenant = ctx.tenant.slug.clone();
    let row = match find_job(ctx.db(), &tenant, job_id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    if row.status != "running" {
        return error(
            StatusCode::CONFLICT,
            "job-not-running",
            format!(
                "job {job_id} is {}; only a running job is rejected",
                row.status
            ),
        );
    }
    let revert_job = if revert {
        match queue_revert(&app, &tenant, &actor, job_id, Some(&reason)).await {
            Ok(j) => Some(j),
            Err(r) => return *r,
        }
    } else {
        None
    };
    let store = app.store();
    let mut cx = match store.begin().await {
        Ok(cx) => cx,
        Err(e) => return internal(&e),
    };
    let written = async {
        let handle = Job::handle(store, &mut cx, &tenant, job_id, Attestation::by(&actor)).await?;
        handle
            .reject_job(
                store,
                app.pipeline(),
                &mut cx,
                &reason,
                revert_job,
                now_micros(),
            )
            .await
    }
    .await;
    if let Err(e) = written {
        let _ = store.rollback(cx).await;
        return internal(&e);
    }
    if let Err(e) = store.commit(cx).await {
        return internal(&e);
    }
    let mut v = json!({"id": job_id, "status": "rejected", "reason": reason});
    if let Some(r) = revert_job {
        v["revert"] = json!(r);
    }
    ok(&headers, &v)
}

/// `POST /jobs/{id}/revert`: `{reason?}`; needs `ts-revertjob`. The revert runs under
/// the runner (0104 §4): the answer names the revert job, queued.
pub async fn revert(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let ctx = match crate::acl::context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let object = match crate::acl::write_body(&app, &ctx, &headers, &body) {
        Ok(o) => o,
        Err(r) => return r,
    };
    if ctx.caller.require("ts-revertjob").is_err() {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "reverting a job needs the \"ts-revertjob\" right",
        );
    }
    let Some(actor) = ctx.caller.identity.actor_key.clone() else {
        return error(StatusCode::FORBIDDEN, "notloggedin", "an account is needed");
    };
    let job_id = match parse_id(&id) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    let tenant = ctx.tenant.slug.clone();
    let row = match find_job(ctx.db(), &tenant, job_id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    if row.status == "running" {
        return error(
            StatusCode::CONFLICT,
            "job-running",
            format!("job {job_id} is running; reject or close it first"),
        );
    }
    let reason = object
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty());
    match queue_revert(&app, &tenant, &actor, job_id, reason).await {
        Ok(r) => ok(
            &headers,
            &json!({"job": r, "status": "queued", "reverts": job_id, "links": {"page": format!("/wiki/Special:Jobs/{r}")}}),
        ),
        Err(r) => *r,
    }
}

/// `POST /jobs/{id}/close`: the batch's submitter, their operator, or a holder of
/// `ts-revertjob` ends a running batch.
pub async fn close(
    State(app): State<App>,
    Extension(origin): Extension<Origin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let ctx = match crate::acl::context(&app, origin, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = crate::acl::write_body(&app, &ctx, &headers, &body) {
        return r;
    }
    let Some(actor) = ctx.caller.identity.actor_key.clone() else {
        return error(StatusCode::FORBIDDEN, "notloggedin", "an account is needed");
    };
    let job_id = match parse_id(&id) {
        Ok(j) => j,
        Err(r) => return *r,
    };
    let tenant = ctx.tenant.slug.clone();
    let row = match find_job(ctx.db(), &tenant, job_id).await {
        Ok(r) => r,
        Err(r) => return *r,
    };
    if row.mode.as_deref() != Some("batch") {
        return error(
            StatusCode::CONFLICT,
            "job-not-batch",
            format!("job {job_id} is not a batch; only a batch is closed"),
        );
    }
    if row.status != "running" {
        return error(
            StatusCode::CONFLICT,
            "job-not-running",
            format!("job {job_id} is {}", row.status),
        );
    }
    let own = row.actor == actor
        || row.operator.as_deref() == Some(actor.as_str())
        || ctx.caller.require("ts-revertjob").is_ok();
    if !own {
        return error(
            StatusCode::FORBIDDEN,
            "permissiondenied",
            "only the batch's submitter, their operator or a holder of \"ts-revertjob\" closes it",
        );
    }
    let store = app.store();
    let mut cx = match store.begin().await {
        Ok(cx) => cx,
        Err(e) => return internal(&e),
    };
    let written = async {
        let handle = Job::handle(store, &mut cx, &tenant, job_id, Attestation::by(&actor)).await?;
        handle
            .close(store, app.pipeline(), &mut cx, now_micros())
            .await
    }
    .await;
    if let Err(e) = written {
        let _ = store.rollback(cx).await;
        return internal(&e);
    }
    if let Err(e) = store.commit(cx).await {
        return internal(&e);
    }
    ok(&headers, &json!({"id": job_id, "status": "closed"}))
}
