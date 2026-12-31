//! `Special:Jobs` and `Special:Jobs/{id}` (0010 §9; 0104 §9; 19 §3.10): the running and
//! recent jobs, and one job's page, from `GET /jobs` and `GET /jobs/{id}` (18 §3.2). A
//! job's page has the parts 19 §3.10 lists: the identity line with the Job chip, the ID
//! and the status; the header with the actor, the account it ran for, the times and the
//! mode; the counts; the rejects; where it came from. A queued job shows its place in
//! the queue, a running one the runner's progress. The actions (0104 §9): **Reject this
//! batch…** with a reason and, if asked, the revert in the same step; **Revert this
//! job…**; **Close** for a batch's submitter; each a form posting back here, which calls
//! the job routes of 18 §3.2 and returns to the page, or to the revert job's.
//!
//! implements 0104 §9

use std::collections::BTreeMap;

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use triplespace_client::settings::Saved;
use triplespace_client::{ClientError, JobInfo, RejectAsk};

use triplespace_ui_kit::Site;
use triplespace_ui_kit::changelist::job_href;
use triplespace_ui_kit::changelist::{clock, date};
use triplespace_ui_kit::codex::{Chip, ChipKind, ChipModel, MessageKind};
use triplespace_ui_kit::frame::{Page, title_url};
use triplespace_ui_kit::i18n::Messages;
use triplespace_ui_kit::pages::{self, Params, Peer};

const TITLE: &str = "Special:Jobs";

/// The statuses a job may be in, with their messages.
const STATUSES: &[(&str, &str)] = &[
    ("queued", "ts-job-status-queued"),
    ("running", "ts-job-status-running"),
    ("finished", "ts-job-status-finished"),
    ("failed", "ts-job-status-failed"),
    ("interrupted", "ts-job-status-interrupted"),
    ("reverted", "ts-job-status-reverted"),
    ("rejected", "ts-job-status-rejected"),
    ("closed", "ts-job-status-closed"),
    ("erased", "ts-job-status-erased"),
];

/// The count fields of a finished job, in the order shown.
const COUNTS: &[(&str, &str)] = &[
    ("created", "ts-job-count-created"),
    ("merged", "ts-job-count-merged"),
    ("unchanged", "ts-job-count-unchanged"),
    ("erased", "ts-job-count-passed-over"),
    ("rejected", "ts-job-count-rejected"),
    ("adopted", "ts-job-count-adopted"),
    ("tombstoned", "ts-job-count-tombstoned"),
    ("cleared", "ts-job-count-cleared"),
    ("other", "ts-job-count-other"),
];

/// An import's own counts, under `counts.import` (0008 §9).
const IMPORT_COUNTS: &[(&str, &str)] = &[
    ("revisions", "ts-job-count-revisions"),
    ("present", "ts-job-count-present"),
    ("erased", "ts-job-count-erased"),
    ("restored", "ts-job-count-restored"),
];

/// A link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    /// Where.
    pub href: String,
    /// The text.
    pub text: String,
}

/// A job's status as shown.
fn status_text(m: &Messages, status: &str) -> String {
    STATUSES
        .iter()
        .find(|(s, _)| *s == status)
        .map_or_else(|| status.to_string(), |(_, key)| m.get(key))
}

/// A time as shown: the clock and the date.
fn when(m: &Messages, iso: &str) -> String {
    format!("{}, {}", clock(iso), date(m, iso))
}

/// The actor, linked to their contributions, by name or else by key; the hidden marker
/// with no link for an account hidden from the reader, of whom the API says nothing (09
/// §9.9).
fn actor_link(m: &Messages, info: &JobInfo) -> Link {
    let Some(actor) = &info.actor else {
        return Link {
            href: String::new(),
            text: m.get("ts-changes-hidden-user"),
        };
    };
    let shown = actor.name.as_ref().unwrap_or(&actor.key);
    Link {
        href: format!("/wiki/Special:Contributions/{}", title_url(shown)),
        text: shown.clone(),
    }
}

/// One row of `Special:Jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobRow {
    /// The job's page.
    pub job: Link,
    /// The status.
    pub status: String,
    /// The status's class suffix.
    pub status_class: String,
    /// The mode or kind.
    pub mode: String,
    /// The source and its version.
    pub source: String,
    /// The actor.
    pub actor: Link,
    /// When it was submitted or started.
    pub started: String,
    /// When it ended.
    pub finished: String,
    /// A queued job's place, or a running job's progress.
    pub note: Option<String>,
}

/// `Special:Jobs` as Plain's `special/jobs.html` draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobsPage {
    /// What the page lists.
    pub intro: String,
    /// Said where there are none.
    pub nothing: Option<String>,
    /// The column headings.
    pub columns: Vec<String>,
    /// The rows.
    pub rows: Vec<JobRow>,
}

/// The running job's progress, as said.
fn progress_text(m: &Messages, info: &JobInfo) -> Option<String> {
    let p = info.progress.as_ref()?;
    let stage = p.get("stage").and_then(|s| s.as_str())?;
    let stage = m.get(&format!("ts-job-stage-{stage}"));
    let pages = p
        .get("pages")
        .and_then(serde_json::Value::as_u64)
        .map(|n| n.to_string())
        .unwrap_or_default();
    Some(m.with("ts-job-progress", &[&stage, &pages]))
}

fn source_text(info: &JobInfo) -> String {
    match (&info.source, &info.version) {
        (Some(s), Some(v)) if !v.is_empty() => format!("{s} ({v})"),
        (Some(s), _) => s.clone(),
        (None, _) => String::new(),
    }
}

fn row_model(m: &Messages, info: &JobInfo) -> JobRow {
    let note = match info.status.as_str() {
        "queued" => info
            .position
            .map(|p| m.with("ts-job-position", &[&p.to_string()])),
        "running" => progress_text(m, info),
        _ => None,
    };
    JobRow {
        job: Link {
            href: job_href(info.id),
            text: m.with("ts-changes-job", &[&info.id.to_string()]),
        },
        status: status_text(m, &info.status),
        status_class: info.status.clone(),
        mode: info
            .mode
            .clone()
            .or_else(|| info.kind.clone())
            .unwrap_or_default(),
        source: source_text(info),
        actor: actor_link(m, info),
        started: info
            .started
            .as_deref()
            .or(info.submitted.as_deref())
            .map(|t| when(m, t))
            .unwrap_or_default(),
        finished: info
            .finished
            .as_deref()
            .map(|t| when(m, t))
            .unwrap_or_default(),
        note,
    }
}

/// The list's model.
#[must_use]
pub fn list_model(m: &Messages, jobs: &[JobInfo]) -> JobsPage {
    JobsPage {
        intro: m.get("ts-jobs-intro"),
        nothing: jobs.is_empty().then(|| m.get("ts-jobs-none")),
        columns: [
            "ts-jobs-col-job",
            "ts-jobs-col-status",
            "ts-jobs-col-mode",
            "ts-jobs-col-source",
            "ts-jobs-col-actor",
            "ts-jobs-col-started",
            "ts-jobs-col-finished",
        ]
        .iter()
        .map(|k| m.get(k))
        .collect(),
        rows: jobs.iter().map(|j| row_model(m, j)).collect(),
    }
}

/// A fact on the job page: a label and its value, the value a link where it is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fact {
    /// The label.
    pub label: String,
    /// The value.
    pub value: String,
    /// Where the value links.
    pub href: Option<String>,
    /// Shown in monospace.
    pub mono: bool,
}

/// One reject as shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectRow {
    /// The line.
    pub line: String,
    /// The match key.
    pub key: String,
    /// The reason.
    pub reason: String,
}

/// `Special:Jobs/{id}` as Plain's `special/job.html` draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobPage {
    /// The Job chip.
    pub chip: ChipModel,
    /// "Job n".
    pub name: String,
    /// The status.
    pub status: String,
    /// The status's class suffix.
    pub status_class: String,
    /// A failed job's error, an interrupted job's note, a queued job's place or a running
    /// job's progress, as a message.
    pub notice: Option<String>,
    /// A running job's progress bar (0034 §4): Codex's, indeterminate, since a job says
    /// what it has done and not how much is left; named by the progress the notice says.
    pub progress: Option<triplespace_ui_kit::codex::ProgressModel>,
    /// The header's facts.
    pub header: Vec<Fact>,
    /// The counts heading.
    pub counts_heading: String,
    /// The counts.
    pub counts: Vec<Fact>,
    /// The rejects heading.
    pub rejects_heading: String,
    /// The reject columns.
    pub reject_columns: Vec<String>,
    /// The rejects.
    pub rejects: Vec<RejectRow>,
    /// The origin heading.
    pub origin_heading: String,
    /// Where it came from.
    pub origin: Vec<Fact>,
    /// The link to the job's changes.
    pub changes: Link,
    /// Back to the list.
    pub list: Link,
    /// The actions the viewer may take (0104 §9).
    pub actions: Option<Actions>,
    /// What was skipped by a revert, as listed on its page.
    pub skipped_heading: String,
    /// The skipped columns.
    pub skipped_columns: Vec<String>,
    /// The records skipped.
    pub skipped: Vec<SkippedRow>,
}

/// One record a revert left as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedRow {
    /// The target.
    pub target: String,
    /// The record.
    pub record: String,
    /// Why.
    pub reason: String,
}

/// The forms on a job page (19 §3.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Actions {
    /// Where they post.
    pub action: String,
    /// The CSRF token.
    pub token: String,
    /// **Reject this batch…**: a running job, for a holder of `ts-revertjob`.
    pub reject: Option<RejectForm>,
    /// **Revert this job…**: a finished job, for a holder of `ts-revertjob`.
    pub revert: Option<RevertForm>,
    /// **Close**: a running batch, for its submitter.
    pub close: Option<String>,
}

/// The reject form's texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectForm {
    /// The legend.
    pub legend: String,
    /// The reason's label.
    pub reason_label: String,
    /// The checkbox's label.
    pub revert_label: String,
    /// The button.
    pub submit: String,
}

/// The revert form's texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RevertForm {
    /// The legend.
    pub legend: String,
    /// What it does.
    pub note: String,
    /// The reason's label.
    pub reason_label: String,
    /// The button.
    pub submit: String,
}

/// Who the viewer is to a job: what the forms depend on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Viewer {
    /// The viewer's name, when signed in.
    pub name: Option<String>,
    /// Whether they hold `ts-revertjob`.
    pub reverts: bool,
    /// The CSRF token.
    pub token: String,
}

/// The forms a viewer gets on a job.
#[must_use]
pub fn actions_model(m: &Messages, info: &JobInfo, viewer: &Viewer) -> Option<Actions> {
    viewer.name.as_ref()?;
    let running = info.status == "running";
    let batch = info.mode.as_deref() == Some("batch");
    let own = viewer.name.is_some()
        && viewer.name.as_ref() == info.actor.as_ref().and_then(|a| a.name.as_ref());
    let reject = (viewer.reverts && running).then(|| RejectForm {
        legend: m.get("ts-job-reject"),
        reason_label: m.get("ts-job-reject-reason"),
        revert_label: m.get("ts-job-reject-revert"),
        submit: m.get("ts-job-reject-submit"),
    });
    let revert = (viewer.reverts
        && !running
        && info.status != "queued"
        && info.mode.as_deref() != Some("revert"))
    .then(|| RevertForm {
        legend: m.get("ts-job-revert"),
        note: m.get("ts-job-revert-note"),
        reason_label: m.get("ts-job-reject-reason"),
        submit: m.get("ts-job-revert-submit"),
    });
    let close = (batch && running && (own || viewer.reverts)).then(|| m.get("ts-job-close"));
    if reject.is_none() && revert.is_none() && close.is_none() {
        return None;
    }
    Some(Actions {
        action: job_href(info.id),
        token: viewer.token.clone(),
        reject,
        revert,
        close,
    })
}

fn fact(label: String, value: String) -> Fact {
    Fact {
        label,
        value,
        href: None,
        mono: false,
    }
}

/// The job page's model.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn job_model(m: &Messages, info: &JobInfo, viewer: &Viewer) -> JobPage {
    let actor = actor_link(m, info);
    let mut header = vec![Fact {
        label: m.get("ts-job-actor"),
        value: actor.text,
        href: (!actor.href.is_empty()).then_some(actor.href),
        mono: false,
    }];
    if let Some(r) = &info.requested_by {
        header.push(Fact {
            label: m.get("ts-job-requested-by"),
            value: r.shown().to_string(),
            href: Some(format!(
                "/wiki/Special:Contributions/{}",
                title_url(r.shown())
            )),
            mono: false,
        });
    }
    if let Some(t) = &info.submitted {
        header.push(fact(m.get("ts-job-submitted"), when(m, t)));
    }
    if let Some(t) = &info.started {
        header.push(fact(m.get("ts-job-started"), when(m, t)));
    }
    if let Some(t) = &info.finished {
        header.push(fact(m.get("ts-job-finished"), when(m, t)));
    }
    if let Some(mode) = info.mode.as_ref().or(info.kind.as_ref()) {
        header.push(Fact {
            label: m.get("ts-job-mode"),
            value: mode.clone(),
            href: None,
            mono: true,
        });
    }
    if let Some(a) = info.attempts.filter(|a| *a > 1) {
        header.push(fact(m.get("ts-job-attempts"), a.to_string()));
    }
    // A batch: its hash, never its value, and the operator it is keyed by (0104 §1).
    if let Some(b) = &info.batch {
        header.push(Fact {
            label: m.get("ts-job-batch"),
            value: b.clone(),
            href: None,
            mono: true,
        });
        if let Some(o) = &info.operator {
            header.push(Fact {
                label: m.get("ts-job-operator"),
                value: o.shown().to_string(),
                href: Some(format!(
                    "/wiki/Special:Contributions/{}",
                    title_url(o.shown())
                )),
                mono: false,
            });
        }
    }
    // A revert: the job it reverts; a reverted job: the revert.
    if let Some(r) = info
        .params
        .get("reverts")
        .and_then(serde_json::Value::as_u64)
    {
        header.push(Fact {
            label: m.get("ts-job-reverts"),
            value: m.with("ts-changes-job", &[&r.to_string()]),
            href: Some(job_href(r)),
            mono: false,
        });
    }
    if let Some(r) = info.reverted_by {
        header.push(Fact {
            label: m.get("ts-job-reverted-by"),
            value: m.with("ts-changes-job", &[&r.to_string()]),
            href: Some(job_href(r)),
            mono: false,
        });
    }
    if let Some(r) = info.revert {
        header.push(Fact {
            label: m.get("ts-job-revert-started"),
            value: m.with("ts-changes-job", &[&r.to_string()]),
            href: Some(job_href(r)),
            mono: false,
        });
    }
    let notice = match info.status.as_str() {
        "failed" => Some(m.with("ts-job-error", &[info.error.as_deref().unwrap_or_default()])),
        "interrupted" => Some(match info.interrupted_by {
            Some(by) => m.with("ts-job-interrupted-by", &[&by.to_string()]),
            None => m.get("ts-job-interrupted"),
        }),
        "queued" => info
            .position
            .map(|p| m.with("ts-job-position", &[&p.to_string()])),
        "running" => progress_text(m, info),
        "rejected" => Some(m.with(
            "ts-job-rejected-reason",
            &[info.reason.as_deref().unwrap_or_default()],
        )),
        _ => None,
    };
    let skipped: Vec<SkippedRow> = info
        .counts
        .as_ref()
        .and_then(|c| c.get("skipped"))
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|s| SkippedRow {
                    target: s["target"].as_str().unwrap_or_default().to_string(),
                    record: format!(
                        "{}:{}",
                        s["partition"].as_u64().unwrap_or(0),
                        s["offset"].as_u64().unwrap_or(0)
                    ),
                    reason: s["reason"].as_str().unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let counted = |fields: &[(&str, &str)], c: &serde_json::Map<String, serde_json::Value>| {
        fields
            .iter()
            .filter_map(|(field, key)| {
                c.get(*field)
                    .and_then(serde_json::Value::as_u64)
                    .map(|n| fact(m.get(key), n.to_string()))
            })
            .collect::<Vec<_>>()
    };
    let mut counts: Vec<Fact> = info
        .counts
        .as_ref()
        .and_then(|c| c.as_object())
        .map(|c| counted(COUNTS, c))
        .unwrap_or_default();
    if let Some(i) = info
        .counts
        .as_ref()
        .and_then(|c| c.get("import"))
        .and_then(|c| c.as_object())
    {
        counts.extend(counted(IMPORT_COUNTS, i));
    }
    let mut origin = Vec::new();
    if let Some(s) = &info.source {
        origin.push(fact(m.get("ts-job-source"), s.clone()));
    }
    if let Some(v) = info.version.as_ref().filter(|v| !v.is_empty()) {
        origin.push(fact(m.get("ts-job-version"), v.clone()));
    }
    if let Some(a) = &info.adapter {
        origin.push(fact(m.get("ts-job-adapter"), a.clone()));
    }
    if let Some(g) = &info.graph {
        origin.push(Fact {
            label: m.get("ts-job-graph"),
            value: g.clone(),
            href: None,
            mono: true,
        });
    }
    if let Some(n) = info.checkpoint_size {
        origin.push(fact(m.get("ts-job-checkpoint"), n.to_string()));
    }
    JobPage {
        chip: Chip::new(ChipKind::Job, &m.get("ts-changes-chip-job")).model(),
        // The identity line names the kind of page; the title, "Job 12", names this one
        // (19 §1.3), so the line does not say it again.
        name: info
            .mode
            .as_ref()
            .or(info.kind.as_ref())
            .map(|mode| m.with("ts-job-identity", &[mode]))
            .unwrap_or_default(),
        status: status_text(m, &info.status),
        status_class: info.status.clone(),
        progress: (info.status == "running").then(|| {
            triplespace_ui_kit::codex::ProgressBar {
                label: notice.as_deref().unwrap_or(&m.get("ts-job-status-running")),
                inline: true,
            }
            .model()
        }),
        notice,
        header,
        counts_heading: m.get("ts-job-counts"),
        counts,
        rejects_heading: m.get("ts-job-rejects"),
        reject_columns: [
            "ts-job-rejects-col-line",
            "ts-job-rejects-col-match",
            "ts-job-rejects-col-reason",
        ]
        .iter()
        .map(|k| m.get(k))
        .collect(),
        rejects: info
            .rejects
            .iter()
            .map(|r| RejectRow {
                line: r.line.to_string(),
                key: r
                    .r#match
                    .as_ref()
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default(),
                reason: r.reason.clone(),
            })
            .collect(),
        origin_heading: m.get("ts-job-origin"),
        origin,
        changes: Link {
            href: format!(
                "/w/index.php?title=Special:RecentChanges&filtered=1&tag=job%3A{}&bots=1&days=30",
                info.id
            ),
            text: m.get("ts-job-changes"),
        },
        list: Link {
            href: "/wiki/Special:Jobs".into(),
            text: m.get("ts-jobs-title"),
        },
        actions: actions_model(m, info, viewer),
        skipped_heading: m.get("ts-job-skipped"),
        skipped_columns: [
            "ts-job-skipped-col-target",
            "ts-job-skipped-col-record",
            "ts-job-skipped-col-reason",
        ]
        .iter()
        .map(|k| m.get(k))
        .collect(),
        skipped,
    }
}

/// `GET Special:Jobs` and `GET Special:Jobs/{id}`.
pub async fn serve(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    title: &str,
    params: &Params,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let mut cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let subpage = title.split_once('/').map(|(_, s)| s.trim());
    if let Some(sub) = subpage.filter(|s| !s.is_empty()) {
        let Ok(id) = sub.parse::<u64>() else {
            return not_found(&cx, headers, sub);
        };
        return match site.client().job(&incoming, id).await {
            Ok(found) => {
                cx.inputs.push(found.cache);
                let mut viewer = Viewer {
                    name: cx.user.clone(),
                    reverts: cx.rights.iter().any(|r| r == "ts-revertjob"),
                    token: String::new(),
                };
                if viewer.name.is_some() {
                    match site.client().token(&incoming, "csrf").await {
                        Ok(t) => {
                            cx.inputs.push(t.value.cache.clone());
                            viewer.token = t.value.value;
                        }
                        Err(e) => return pages::api_failed(&cx, headers, &e),
                    }
                }
                let notice = params
                    .map
                    .get("done")
                    .filter(|d| matches!(d.as_str(), "rejected" | "reverted" | "closed"))
                    .map(|d| cx.m.get(&format!("ts-job-done-{d}")))
                    .map(|t| cx.message(MessageKind::Success, &t))
                    .unwrap_or_default();
                let model = job_model(&cx.m, &found.value, &viewer);
                let body = format!("{notice}{}", cx.draw("special/job.html", &model));
                pages::respond(&cx, headers, StatusCode::OK, |m| Page {
                    title: m.with("ts-job-title", &[&id.to_string()]),
                    returnto: Some(format!("{TITLE}/{id}")),
                    body,
                    ..Page::default()
                })
            }
            Err(ClientError::Api { code, .. }) if code == "job-not-found" => {
                not_found(&cx, headers, sub)
            }
            Err(e) => pages::api_failed(&cx, headers, &e),
        };
    }
    let status = params
        .map
        .get("status")
        .map(String::as_str)
        .filter(|s| STATUSES.iter().any(|(k, _)| k == s));
    match site.client().jobs(&incoming, status).await {
        Ok(found) => {
            cx.inputs.push(found.cache);
            let model = list_model(&cx.m, &found.value);
            let body = cx.draw("special/jobs.html", &model);
            pages::respond(&cx, headers, StatusCode::OK, |m| Page {
                title: m.get("ts-jobs-title"),
                returnto: Some(TITLE.to_string()),
                body,
                ..Page::default()
            })
        }
        Err(e) => pages::api_failed(&cx, headers, &e),
    }
}

/// `POST Special:Jobs/{id}`: `wpAction` is `reject`, `revert` or `close`, with
/// `wpReason` and, for a reject, `wpRevert`; back to the page, or to the revert job's.
pub async fn post(
    site: &Site,
    headers: &HeaderMap,
    peer: Peer,
    title: &str,
    _query: &BTreeMap<String, String>,
    params: &Params,
) -> Response {
    let incoming = pages::incoming(headers, peer);
    let cx = match pages::context(site, &incoming, &params.map).await {
        Ok(cx) => cx,
        Err(r) => return r,
    };
    let form = &params.map;
    let Some(id) = title
        .split_once('/')
        .and_then(|(_, s)| s.trim().parse::<u64>().ok())
    else {
        return not_found(&cx, headers, title);
    };
    let token = form.get("wpEditToken").map_or("", String::as_str);
    let reason = form.get("wpReason").map_or("", String::as_str).trim();
    let action = form.get("wpAction").map_or("", String::as_str);
    let outcome = match action {
        "reject" => site
            .client()
            .reject_job(
                &incoming,
                id,
                &RejectAsk {
                    reason: reason.to_string(),
                    revert: form.get("wpRevert").is_some_and(|v| v == "1"),
                    token: token.to_string(),
                },
            )
            .await
            .map(|s| (s, "rejected")),
        "revert" => site
            .client()
            .revert_job(&incoming, id, reason, token)
            .await
            .map(|s| (s, "reverted")),
        "close" => site
            .client()
            .close_job(&incoming, id, token)
            .await
            .map(|s| (s, "closed")),
        _ => return pages::see_other(&job_href(id), &[]),
    };
    match outcome {
        Ok((Saved::Ok(v), done)) => {
            // A revert started goes to the revert job's page, where its outcome shows.
            let to = v
                .get("job")
                .or_else(|| v.get("revert"))
                .and_then(serde_json::Value::as_u64)
                .map_or_else(|| job_href(id), job_href);
            pages::see_other(&format!("{to}?done={done}"), &[])
        }
        Ok((Saved::Refused(r), _)) => {
            let text = r
                .iter()
                .map(|x| x.message.clone())
                .collect::<Vec<_>>()
                .join(" ");
            pages::respond(&cx, headers, StatusCode::BAD_REQUEST, |m| Page {
                title: m.with("ts-job-title", &[&id.to_string()]),
                returnto: Some(format!("{TITLE}/{id}")),
                body: cx.message(MessageKind::Error, &text),
                ..Page::default()
            })
        }
        Err(e) => pages::api_failed(&cx, headers, &e),
    }
}

/// No such job.
fn not_found(cx: &pages::Context, headers: &HeaderMap, id: &str) -> Response {
    let body = cx.message(MessageKind::Error, &cx.m.with("ts-job-not-found", &[id]));
    pages::respond(cx, headers, StatusCode::NOT_FOUND, |m| Page {
        title: m.get("ts-jobs-title"),
        returnto: Some(TITLE.to_string()),
        body,
        ..Page::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use triplespace_client::JobActor;

    fn job(status: &str) -> JobInfo {
        JobInfo {
            id: 12,
            status: status.into(),
            mode: Some("import".into()),
            source: Some("upload".into()),
            version: Some("pages.xml".into()),
            graph: Some("pages".into()),
            actor: Some(JobActor {
                key: "local:1".into(),
                name: Some("Owner".into()),
            }),
            started: Some("2026-11-08T10:00:00Z".into()),
            finished: (status == "finished").then(|| "2026-11-08T10:01:00Z".to_string()),
            counts: (status == "finished").then(
                || serde_json::json!({"created": 3, "merged": 1, "import": {"revisions": 9}}),
            ),
            position: (status == "queued").then_some(2),
            progress: (status == "running")
                .then(|| serde_json::json!({"stage": "pages", "pages": 39})),
            ..JobInfo::default()
        }
    }

    #[test]
    fn the_list_links_each_job_and_says_where_it_is() {
        let m = Messages::for_language("en");
        let plain = triplespace_ui_kit::skin::Skins::load(None);
        let plain = plain.get("plain").expect("plain");
        let html = plain
            .render(
                "special/jobs.html",
                &m,
                list_model(&m, &[job("queued"), job("running"), job("finished")]),
            )
            .unwrap();
        assert!(html.contains("href=\"/wiki/Special:Jobs/12\""), "{html}");
        assert!(html.contains("Queued"), "{html}");
        assert!(html.contains("2 in the queue"), "{html}");
        assert!(html.contains("39 pages"), "{html}");
        assert!(
            plain
                .render("special/jobs.html", &m, list_model(&m, &[]))
                .unwrap()
                .contains("ts-empty")
        );
    }

    #[test]
    fn the_page_shows_the_counts_and_the_origin() {
        let m = Messages::for_language("en");
        let plain = triplespace_ui_kit::skin::Skins::load(None);
        let plain = plain.get("plain").expect("plain");
        let html = plain
            .render(
                "special/job.html",
                &m,
                job_model(&m, &job("finished"), &Viewer::default()),
            )
            .unwrap();
        // 19 §1.3: the identity line names the kind of job; the title has its number.
        assert!(html.contains("<strong>import job</strong>"), "{html}");
        assert!(!html.contains("Job 12"), "{html}");
        assert!(html.contains("Finished"), "{html}");
        assert!(html.contains("Owner"), "{html}");
        assert!(html.contains("<code>pages</code>"), "{html}");
        assert!(html.contains("tag=job%3A12"), "{html}");
        let mut failed = job("failed");
        failed.error = Some("the file is not an export".into());
        let html = plain
            .render(
                "special/job.html",
                &m,
                job_model(&m, &failed, &Viewer::default()),
            )
            .unwrap();
        assert!(html.contains("the file is not an export"), "{html}");
        assert!(
            !html.contains("cdx-progress-bar"),
            "only a running job has one"
        );
        // 0034 §4: a running job has Codex's progress bar, named by what it is doing.
        let html = plain
            .render(
                "special/job.html",
                &m,
                job_model(&m, &job("running"), &Viewer::default()),
            )
            .unwrap();
        assert!(
            html.contains(
                "class=\"cdx-progress-bar cdx-progress-bar--inline\" role=\"progressbar\""
            ),
            "{html}"
        );
        assert!(html.contains("aria-label=\""), "{html}");
    }

    // 0128 §1; 09 §9.9: the API says nothing of an account hidden from the reader, so the
    // list and the job's page show the hidden marker, with no link to follow.
    #[test]
    fn a_hidden_account_is_shown_as_hidden() {
        let m = Messages::for_language("en");
        let plain = triplespace_ui_kit::skin::Skins::load(None);
        let plain = plain.get("plain").expect("plain");
        let mut hidden = job("finished");
        hidden.actor = None;
        let list = plain
            .render("special/jobs.html", &m, list_model(&m, &[hidden.clone()]))
            .unwrap();
        assert!(list.contains("<td>(username hidden)</td>"), "{list}");
        assert!(!list.contains("Special:Contributions"), "{list}");
        let page = plain
            .render(
                "special/job.html",
                &m,
                job_model(&m, &hidden, &Viewer::default()),
            )
            .unwrap();
        assert!(page.contains("<dd>(username hidden)</dd>"), "{page}");
        assert!(!page.contains("Special:Contributions"), "{page}");
        // Nobody is the submitter of a job whose account they may not see.
        let someone = Viewer {
            name: Some("Owner".into()),
            reverts: false,
            token: "t".into(),
        };
        let mut batch = hidden;
        batch.status = "running".into();
        batch.mode = Some("batch".into());
        assert!(
            actions_model(&m, &batch, &someone).is_none_or(|a| a.close.is_none()),
            "a hidden account's batch is nobody's to close"
        );
    }

    /// The actions depend on who looks (0104 §9): a holder of `ts-revertjob` rejects a
    /// running job and reverts a finished one; a batch's submitter closes it.
    #[test]
    fn the_actions_follow_the_viewer() {
        let m = Messages::for_language("en");
        let plain = triplespace_ui_kit::skin::Skins::load(None);
        let plain = plain.get("plain").expect("plain");
        let nobody = Viewer::default();
        assert!(actions_model(&m, &job("running"), &nobody).is_none());
        let moderator = Viewer {
            name: Some("Mod".into()),
            reverts: true,
            token: "t".into(),
        };
        let a = actions_model(&m, &job("running"), &moderator).unwrap();
        assert!(a.reject.is_some() && a.revert.is_none() && a.close.is_none());
        let a = actions_model(&m, &job("finished"), &moderator).unwrap();
        assert!(a.reject.is_none() && a.revert.is_some());
        let mut batch = job("running");
        batch.mode = Some("batch".into());
        let owner = Viewer {
            name: Some("Owner".into()),
            reverts: false,
            token: "t".into(),
        };
        let a = actions_model(&m, &batch, &owner).unwrap();
        assert!(a.reject.is_none() && a.close.is_some());
        let html = plain
            .render("special/job.html", &m, job_model(&m, &batch, &moderator))
            .unwrap();
        assert!(
            html.contains("name=\"wpAction\" value=\"reject\""),
            "{html}"
        );
        assert!(html.contains("name=\"wpRevert\""), "{html}");
        assert!(html.contains("name=\"wpAction\" value=\"close\""), "{html}");
    }
}
