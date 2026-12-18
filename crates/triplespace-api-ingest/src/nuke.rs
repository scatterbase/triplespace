//! `Special:Nuke`'s job (0047 §7; 21 §4.1): what one account, with its subsidiaries, or
//! one change tag did on a tenant inside a window, listed by kind ([`candidates`]) and
//! then undone as one job, mode `nuke` ([`run`]):
//!
//! - a page, a thread or a local entity the target created is **deleted**: a `read` ACL
//!   naming the deletion group (0023 §4);
//! - a page or a local entity others created, where the target's edits are the latest, is
//!   **rolled back** to the state the previous other actor left ([`crate::rollback`]);
//!   where someone else has edited since it is listed and left alone;
//! - a post in someone else's thread is **hidden**: its `text` part goes under a `record`
//!   ACL (0023 §5);
//! - with `deletetalk`, a deleted page's talk page goes with it, and with
//!   `hide_summaries`, the edit summary of each of the target's records under the
//!   selection is hidden, its `comment` part under a `record` ACL, which needs
//!   `deleterevision`.
//!
//! Every record the job writes carries the job ID, so recent changes shows one row for
//! it, and each deletion is its own `delete/delete` event. The candidates are computed
//! again when the job runs, and only those of the selection that are still candidates
//! are acted on; whatever is left alone is listed in the job's finish record with the
//! reason.
//!
//! A mirror's records are upstream's: only the tenant's `local` and `pages` partitions
//! are read, so a foreign entity is never deleted (0023 §1).
// not built yet (0047 §7): files (a first upload deleted, a new version reverted), which
// wait on removing files (0039 §8–§9); rolling back the edits of a change-tag
// target, which are listed and left alone; and the inverse of a change set that others
// have edited over.

use std::collections::{BTreeMap, BTreeSet};

use scatter_actors::acl::{ReadKind, Target};
use scatter_actors::evaluate::Effective;
use scatter_actors::{ReadDecision, Timestamp, read_decision};
use scatter_ingest::IngestError;
use scatter_ingest::job::{Counts, Job};
use scatter_ingest::write::Attestation;
use scatter_log_postgres::ids::partition_from_db;
use scatter_projection::{Backend as _, Pipeline};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{JobHeader, Mode};
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;
use triplespace_projections::acl_read;
use triplespace_projections::common::Partitions;

use crate::PgIngest;
use crate::revert::{Moderated, delete_target, groups, hide_post};
use crate::rollback::{Rollback, RollbackError, Subject, rollback};

/// The window where the request names none and the tenant's `rc.max_age` cannot be read:
/// ninety days, the setting's default.
const DEFAULT_WINDOW_DAYS: u64 = 90;

const fn yes() -> bool {
    true
}

/// What to nuke: the target, the window, the filters and the selection. It is the body of
/// `POST /nuke` and the job's parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NukeRequest {
    /// The account, by actor key. Exactly one of `target` and `tag` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The change tag, where the target is one (`oauth:{slug}` cleans up after a tool).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Whether an account's subsidiaries go with it; they do by default.
    #[serde(default = "yes")]
    pub subsidiaries: bool,
    /// The start of the window, in microseconds; `rc.max_age` ago by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// The end of the window, in microseconds; now by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// A title pattern, as SQL's `LIKE` reads one (`%` and `_`), matched against a page's
    /// title without its namespace, a thread's subject and an entity's ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// A namespace: only its pages, and the threads whose own page is in it. Entities
    /// are left out when one is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<i32>,
    /// The candidates to act on, by [`Candidate::id`]; all of them where it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Vec<String>>,
    /// The reason, for the records' comments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether a deleted page's talk page goes with it, as `action=delete`'s
    /// `deletetalk` has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deletetalk: bool,
    /// Whether the edit summaries of the target's records under the selection are
    /// hidden. Needs `deleterevision`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_summaries: bool,
}

/// The kinds of contribution, in the order the preview lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    /// A page the target created: deleted.
    CreatedPage,
    /// A thread the target began: deleted.
    CreatedThread,
    /// A local entity the target created: deleted.
    CreatedEntity,
    /// Text edits to someone else's page: rolled back.
    EditedPage,
    /// Change sets on someone else's entity: rolled back.
    EditedEntity,
    /// A post in someone else's thread: hidden.
    Post,
}

/// One thing the target did, and what Nuke would do with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// Its name in a selection: `page:{id}`, `thread:{id}`, `entity:{id}` or
    /// `post:{partition}:{offset}`.
    pub id: String,
    /// The kind.
    pub group: Group,
    /// A page's title without its namespace, a thread's subject, an entity's ID.
    pub title: String,
    /// A page's namespace, and a thread's where its own page has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ns: Option<i32>,
    /// How many of the target's records in the window it stands for.
    pub records: u64,
    /// Why it will be left alone, where it will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
    /// Whether a confidential restriction covers it, so that what is written of it where
    /// everyone reads leaves its title out (09 §5.3). Never sent.
    #[serde(skip)]
    pub confidential: bool,
}

/// Something the job left as it was, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Left {
    /// The candidate's ID.
    pub id: String,
    /// Its title; empty for a target under a confidential restriction, since the finish
    /// record is read by everyone (09 §5.3).
    pub title: String,
    /// Why.
    pub reason: String,
}

/// What a Nuke job came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NukeReport {
    /// The job's ID.
    pub job_id: u64,
    /// Pages, threads and entities deleted.
    pub deleted: u64,
    /// Pages and entities rolled back.
    pub rolled_back: u64,
    /// Posts hidden.
    pub hidden: u64,
    /// Edit summaries hidden.
    pub summaries: u64,
    /// Records the job wrote.
    pub records: u64,
    /// What was left as it was.
    pub left: Vec<Left>,
}

fn store_err(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// Whether `text` matches a `LIKE` pattern: `%` is any run of characters, `_` any one,
/// and case counts, as MediaWiki's Nuke reads its `pattern`.
#[must_use]
pub fn like(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // The classic two-pointer match with one remembered `%`.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '_' || p[pi] == t[ti]) && p[pi] != '%' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '%' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '%')
}

/// The actor keys an account target stands for: itself and, with `subsidiaries`, the
/// actors it operates (0024 §1).
async fn actors_of<C: GenericClient>(
    client: &C,
    tenant: &str,
    request: &NukeRequest,
) -> Result<Vec<String>, IngestError> {
    let Some(target) = request.target.clone() else {
        return Ok(Vec::new());
    };
    let mut out = vec![target.clone()];
    if request.subsidiaries {
        let rows = client
            .query(
                "SELECT DISTINCT actor_key FROM view.actor
                 WHERE tenant IN ($1, '') AND operator = $2 AND actor_key <> $2",
                &[&tenant, &target],
            )
            .await
            .map_err(store_err)?;
        out.extend(rows.iter().map(|r| r.get::<_, String>(0)));
    }
    Ok(out)
}

/// The window, in microseconds: the request's, or the tenant's `rc.max_age` back from
/// `now` (0047 §7).
async fn window<C: GenericClient>(
    client: &C,
    tenant: &str,
    request: &NukeRequest,
    now: u64,
) -> Result<(i64, i64), IngestError> {
    let from = if let Some(from) = request.from {
        from
    } else {
        let (settings, _) = triplespace_accounts::settings::load(client, Some(tenant))
            .await
            .map_err(store_err)?;
        // The setting is an ISO 8601 duration; its day form is the one it takes.
        let days = settings
            .value("rc.max_age")
            .and_then(|v| v.as_str().map(str::to_string))
            .and_then(|s| s.strip_prefix('P')?.strip_suffix('D')?.parse::<u64>().ok())
            .unwrap_or(DEFAULT_WINDOW_DAYS);
        now.saturating_sub(days * 86_400 * 1_000_000)
    };
    let until = request.until.unwrap_or(now.saturating_add(1_000_000));
    Ok((
        i64::try_from(from).map_err(store_err)?,
        i64::try_from(until).map_err(store_err)?,
    ))
}

/// The condition that makes an activity row `a` the target's, over `$2` (the actor keys),
/// `$3` (the tag), `$4` and `$5` (the window).
const THEIRS: &str = "a.time >= to_timestamp($4::bigint / 1000000.0)
       AND a.time < to_timestamp($5::bigint / 1000000.0)
       AND (($3::text IS NULL AND a.actor_key = ANY($2))
            OR ($3::text IS NOT NULL AND a.tags @> ARRAY[$3::text]))";

/// One subject the target wrote to: a key in the `local` or `pages` partition.
struct Touched {
    partition: i64,
    graph: String,
    key: String,
    records: u64,
    first_theirs: i64,
}

/// The first or the last record under each of the keys, by `(partition, key)`.
async fn ends<C: GenericClient>(
    client: &C,
    tenant: &str,
    partitions: &[i64],
    keys: &[String],
    order: &str,
) -> Result<BTreeMap<(i64, String), (i64, Option<String>)>, IngestError> {
    let rows = client
        .query(
            &format!(
                "SELECT DISTINCT ON (a.partition, a.target_id)
                        a.partition, a.target_id, a.\"offset\", a.actor_key
                 FROM view.activity a
                 WHERE a.tenant = $1 AND a.kind IN ('edit', 'erased')
                   AND a.partition = ANY($2) AND a.target_id = ANY($3)
                 ORDER BY a.partition, a.target_id, a.\"offset\" {order}"
            ),
            &[&tenant, &partitions, &keys],
        )
        .await
        .map_err(store_err)?;
    Ok(rows
        .iter()
        .map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3))))
        .collect())
}

/// What the target did inside the window, by kind (0047 §7), with what would be left
/// alone marked; and the actor keys an account target stands for. What a confidential
/// restriction keeps from `reader` is no candidate (0047 §7, A44): it is not listed,
/// counted or acted on, as it is absent from every other read (09 §5.3).
///
/// # Errors
///
/// The store's; a request naming neither a target nor a tag, or both.
pub async fn candidates<C: GenericClient + Partitions>(
    client: &C,
    tenant: &str,
    request: &NukeRequest,
    reader: &Effective,
    now: u64,
) -> Result<(Vec<Candidate>, Vec<String>), IngestError> {
    let (found, actors, post_threads) = touched_by(client, tenant, request, now).await?;
    let found = visible(client, tenant, reader, found, &post_threads, now).await?;
    Ok((found, actors))
}

/// Every candidate of the request, whoever asks, with the actor keys and each post's
/// thread.
#[allow(clippy::too_many_lines)]
async fn touched_by<C: GenericClient>(
    client: &C,
    tenant: &str,
    request: &NukeRequest,
    now: u64,
) -> Result<(Vec<Candidate>, Vec<String>, BTreeMap<String, i64>), IngestError> {
    if request.target.is_some() == request.tag.is_some() {
        return Err(store_err(
            "a Nuke names an account or a change tag, one of them",
        ));
    }
    let actors = actors_of(client, tenant, request).await?;
    let (from, until) = window(client, tenant, request, now).await?;
    let p = scatter_log_postgres::registry::join("p", "a.partition");
    let rows = client
        .query(
            &format!(
                "SELECT a.partition, p.name, a.target_id, count(*)::bigint, min(a.\"offset\")
                 FROM view.activity a {p}
                 WHERE a.tenant = $1 AND a.kind = 'edit' AND a.target_id IS NOT NULL
                   AND ((a.target_kind = 1 AND p.name = 'local')
                        OR (a.target_kind = 2 AND p.name = 'pages'))
                   AND {THEIRS}
                 GROUP BY a.partition, p.name, a.target_id"
            ),
            &[&tenant, &actors, &request.tag, &from, &until],
        )
        .await
        .map_err(store_err)?;
    let touched: Vec<Touched> = rows
        .iter()
        .map(|r| Touched {
            partition: r.get(0),
            graph: r.get(1),
            key: r.get(2),
            records: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
            first_theirs: r.get(4),
        })
        .collect();
    if touched.is_empty() {
        return Ok((Vec::new(), actors, BTreeMap::new()));
    }
    let partitions: Vec<i64> = touched
        .iter()
        .map(|t| t.partition)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let keys: Vec<String> = touched.iter().map(|t| t.key.clone()).collect();
    let firsts = ends(client, tenant, &partitions, &keys, "ASC").await?;
    let lasts = ends(client, tenant, &partitions, &keys, "DESC").await?;

    // The pages' and threads' names.
    let page_ids: Vec<i64> = touched
        .iter()
        .filter(|t| t.graph == "pages")
        .filter_map(|t| t.key.parse().ok())
        .collect();
    let pages: BTreeMap<i64, (i32, String, bool)> = client
        .query(
            "SELECT page_id, ns, title, deleted FROM view.page
             WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &page_ids],
        )
        .await
        .map_err(store_err)?
        .iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect();
    let threads: BTreeMap<i64, String> = client
        .query(
            "SELECT page_id, subject FROM view.thread WHERE tenant = $1 AND page_id = ANY($2)",
            &[&tenant, &page_ids],
        )
        .await
        .map_err(store_err)?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();

    let mut out = Vec::new();
    let mut others_threads: Vec<i64> = Vec::new();
    let mut post_threads: BTreeMap<String, i64> = BTreeMap::new();
    for t in &touched {
        let at = (t.partition, t.key.clone());
        let created = firsts.get(&at).is_some_and(|(o, _)| *o == t.first_theirs);
        let latest_theirs = lasts
            .get(&at)
            .and_then(|(_, a)| a.as_ref())
            .is_some_and(|a| actors.contains(a));
        let edited_left = if request.tag.is_some() {
            Some("edits are rolled back for an account, not for a change tag".to_string())
        } else if latest_theirs {
            None
        } else {
            Some("edited since by someone else".to_string())
        };
        if t.graph == "local" {
            let (group, left) = if created {
                (Group::CreatedEntity, None)
            } else {
                (Group::EditedEntity, edited_left)
            };
            out.push(Candidate {
                id: format!("entity:{}", t.key),
                group,
                title: t.key.clone(),
                ns: None,
                records: t.records,
                left,
                confidential: false,
            });
            continue;
        }
        let Ok(id) = t.key.parse::<i64>() else {
            continue;
        };
        let page = pages.get(&id);
        let deleted = page.is_some_and(|p| p.2);
        if let Some(subject) = threads.get(&id) {
            if created {
                out.push(Candidate {
                    id: format!("thread:{id}"),
                    group: Group::CreatedThread,
                    title: subject.clone(),
                    ns: page.map(|p| p.0),
                    records: t.records,
                    left: deleted.then(|| "already deleted".to_string()),
                    confidential: false,
                });
            } else {
                others_threads.push(id);
            }
            continue;
        }
        let Some((ns, title, _)) = page else {
            continue;
        };
        let (group, left) = if created {
            (
                Group::CreatedPage,
                deleted.then(|| "already deleted".to_string()),
            )
        } else if deleted {
            (Group::EditedPage, Some("the page is deleted".to_string()))
        } else {
            (Group::EditedPage, edited_left)
        };
        out.push(Candidate {
            id: format!("page:{id}"),
            group,
            title: title.clone(),
            ns: Some(*ns),
            records: t.records,
            left,
            confidential: false,
        });
    }

    // The target's posts in threads others began.
    if !others_threads.is_empty() {
        let rows = client
            .query(
                &format!(
                    "SELECT a.partition, a.\"offset\", po.thread_id,
                            (po.hidden <> 0 OR a.visibility <> 0)
                     FROM view.post po
                     JOIN view.activity a ON a.tenant = po.tenant AND a.revid = po.revid
                     WHERE po.tenant = $1 AND po.thread_id = ANY($6) AND NOT po.erased
                       AND {THEIRS}
                     ORDER BY a.\"offset\""
                ),
                &[
                    &tenant,
                    &actors,
                    &request.tag,
                    &from,
                    &until,
                    &others_threads,
                ],
            )
            .await
            .map_err(store_err)?;
        for r in &rows {
            let thread: i64 = r.get(2);
            let hidden: bool = r.get(3);
            let id = format!(
                "post:{}:{}",
                partition_from_db(r.get(0)),
                r.get::<_, i64>(1)
            );
            post_threads.insert(id.clone(), thread);
            out.push(Candidate {
                id,
                group: Group::Post,
                title: threads.get(&thread).cloned().unwrap_or_default(),
                ns: pages.get(&thread).map(|p| p.0),
                records: 1,
                left: hidden.then(|| "already hidden".to_string()),
                confidential: false,
            });
        }
    }

    out.retain(|c| {
        request.namespace.is_none_or(|ns| c.ns == Some(ns))
            && request
                .pattern
                .as_deref()
                .filter(|p| !p.is_empty())
                .is_none_or(|p| like(p, &c.title))
    });
    out.sort_by(|a, b| (a.group, &a.title, &a.id).cmp(&(b.group, &b.title, &b.id)));
    Ok((out, actors, post_threads))
}

/// The candidates `reader` may know of, each marked where a confidential restriction
/// covers it: one whose chain reads as absent to them is dropped (0047 §7, A44).
async fn visible<C: Partitions>(
    client: &C,
    tenant: &str,
    reader: &Effective,
    found: Vec<Candidate>,
    post_threads: &BTreeMap<String, i64>,
    now: u64,
) -> Result<Vec<Candidate>, IngestError> {
    let at = Timestamp(now);
    let mut out = Vec::with_capacity(found.len());
    for mut c in found {
        let (kind, rest) = c.id.split_once(':').unwrap_or((c.id.as_str(), ""));
        let page = match kind {
            "post" => post_threads.get(&c.id).copied(),
            _ => rest.parse::<i64>().ok(),
        }
        .and_then(|id| u64::try_from(id).ok());
        let chain = match (kind, page) {
            ("entity", _) => acl_read::held_entity_chain(client, tenant, rest).await,
            ("thread" | "post", Some(id)) => acl_read::thread_chain(client, tenant, id)
                .await
                .map(Option::unwrap_or_default),
            (_, Some(id)) => acl_read::page_chain(client, tenant, id).await,
            _ => Ok(Vec::new()),
        }
        .map_err(store_err)?;
        if read_decision(reader, &chain, at) == ReadDecision::Absent {
            continue;
        }
        c.confidential = chain.iter().any(|a| {
            a.read_restrictions_at(at)
                .any(|(k, _)| k == ReadKind::Confidential)
        });
        out.push(c);
    }
    Ok(out)
}

/// Runs a Nuke as `actor`, under `job_id` where the runner minted one: the candidates of
/// the request as they stand now, those of the selection acted on one unit of work each.
///
/// # Errors
///
/// The store's; an actor without an account on the tenant, or without `nuke`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn run<C: GenericClient + Partitions>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    tenant: &str,
    actor: &str,
    request: &NukeRequest,
    job_id: Option<u64>,
    registry: &Registry,
    now: fn() -> u64,
) -> Result<NukeReport, IngestError> {
    let who = triplespace_accounts::identity::effective_of(client, tenant, actor)
        .await
        .map_err(store_err)?
        .ok_or_else(|| store_err(format!("`{actor}` has no account on `{tenant}`")))?;
    if !who.holds("nuke") {
        return Err(store_err(format!("`{actor}` may not nuke on `{tenant}`")));
    }
    let (all, actors) = candidates(client, tenant, request, &who, now()).await?;
    let groups = groups(client, tenant).await?;
    let selected: Option<BTreeSet<&str>> = request
        .select
        .as_ref()
        .map(|s| s.iter().map(String::as_str).collect());
    let chosen: Vec<&Candidate> = all
        .iter()
        .filter(|c| selected.as_ref().is_none_or(|s| s.contains(c.id.as_str())))
        .collect();

    // The job's own record first, in its own unit of work.
    let mut cx = store.begin().await?;
    let mut header = JobHeader::local("nuke");
    header.mode = Some(Mode::Nuke);
    for (name, value) in [
        ("target", request.target.as_deref()),
        ("tag", request.tag.as_deref()),
        ("reason", request.reason.as_deref()),
        ("pattern", request.pattern.as_deref()),
    ] {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            header.params.insert(name.into(), v.into());
        }
    }
    header
        .params
        .insert("candidates".into(), serde_json::json!(chosen.len()));
    let attestation = Attestation::by(actor);
    let job = match job_id {
        Some(id) => {
            Job::start_as(
                store,
                pipeline,
                &mut cx,
                tenant,
                id,
                header,
                attestation,
                now(),
            )
            .await?
        }
        None => Job::start(store, pipeline, &mut cx, tenant, header, attestation, now()).await?,
    };
    store.commit(cx).await?;
    let comment = request
        .reason
        .clone()
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "Nuke".to_string());

    let mut report = NukeReport {
        job_id: job.id,
        deleted: 0,
        rolled_back: 0,
        hidden: 0,
        summaries: 0,
        records: 0,
        left: Vec::new(),
    };
    for c in &chosen {
        let leave = |reason: String| Left {
            id: c.id.clone(),
            title: if c.confidential {
                String::new()
            } else {
                c.title.clone()
            },
            reason,
        };
        if let Some(why) = &c.left {
            report.left.push(leave(why.clone()));
            continue;
        }
        let (kind, rest) = c.id.split_once(':').unwrap_or((c.id.as_str(), ""));
        match c.group {
            Group::CreatedPage | Group::CreatedThread | Group::CreatedEntity => {
                let target = if kind == "entity" {
                    Target::Entity(rest.to_string())
                } else {
                    match rest.parse() {
                        Ok(id) => Target::Page(id),
                        Err(_) => continue,
                    }
                };
                let mut cx = store.begin().await?;
                let done = delete_target(
                    store,
                    pipeline,
                    &mut cx,
                    tenant,
                    actor,
                    &who,
                    target,
                    request.deletetalk && c.group == Group::CreatedPage,
                    &groups,
                    &comment,
                    job.id,
                    now(),
                )
                .await;
                match done {
                    Ok(Moderated::Done) => {
                        store.commit(cx).await?;
                        report.deleted += 1;
                        report.records += 1;
                    }
                    other => {
                        let _ = store.rollback(cx).await;
                        report.left.push(leave(match other {
                            Ok(Moderated::Already) => "already deleted".into(),
                            Ok(Moderated::Denied(right)) => {
                                format!("deleting it needs the \"{right}\" right")
                            }
                            Ok(Moderated::Failed(e)) | Err(e) => {
                                format!("the deletion could not be written: {e}")
                            }
                            Ok(Moderated::Done) => unreachable!(),
                        }));
                    }
                }
            }
            Group::EditedPage | Group::EditedEntity => {
                let subject = if kind == "entity" {
                    Subject::Entity(rest.to_string())
                } else {
                    match rest.parse() {
                        Ok(id) => Subject::Page(id),
                        Err(_) => continue,
                    }
                };
                let done = rollback(
                    store,
                    pipeline,
                    client,
                    &Rollback {
                        tenant,
                        actor,
                        subject,
                        from: &actors,
                        attestation: Some(job.record_attestation()),
                        summary: Some(&comment),
                        tags: Vec::new(),
                    },
                    registry,
                    now(),
                )
                .await;
                match done {
                    Ok(d) => {
                        report.rolled_back += 1;
                        report.records += d.records;
                    }
                    Err(RollbackError::AlreadyRolled { .. } | RollbackError::Conflict) => {
                        report
                            .left
                            .push(leave("edited since by someone else".into()));
                    }
                    Err(e) => report.left.push(leave(e.to_string())),
                }
            }
            Group::Post => {
                let Some((partition, offset)) = rest
                    .split_once(':')
                    .and_then(|(p, o)| Some((p.parse::<u64>().ok()?, o.parse::<u64>().ok()?)))
                else {
                    continue;
                };
                let mut cx = store.begin().await?;
                let done = hide_post(
                    store,
                    pipeline,
                    &mut cx,
                    tenant,
                    actor,
                    &who,
                    partition,
                    offset,
                    &groups,
                    &comment,
                    job.id,
                    now(),
                )
                .await;
                match done {
                    Ok(Moderated::Done) => {
                        store.commit(cx).await?;
                        report.hidden += 1;
                        report.records += 1;
                    }
                    other => {
                        let _ = store.rollback(cx).await;
                        report.left.push(leave(match other {
                            Ok(Moderated::Already) => "already hidden".into(),
                            Ok(Moderated::Denied(right)) => {
                                format!("hiding a post needs the \"{right}\" right")
                            }
                            Ok(Moderated::Failed(e)) | Err(e) => {
                                format!("the post could not be hidden: {e}")
                            }
                            Ok(Moderated::Done) => unreachable!(),
                        }));
                    }
                }
            }
        }
    }

    if request.hide_summaries {
        hide_summaries(
            store,
            pipeline,
            client,
            tenant,
            actor,
            &who,
            request,
            &actors,
            &chosen,
            &groups,
            &comment,
            job.id,
            &mut report,
            now,
        )
        .await?;
    }

    let mut cx = store.begin().await?;
    let counts = Counts {
        other: report.records,
        ..Counts::default()
    };
    let mut extra = serde_json::Map::new();
    extra.insert(
        "nuke".into(),
        serde_json::json!({
            "deleted": report.deleted,
            "rolled_back": report.rolled_back,
            "hidden": report.hidden,
            "summaries": report.summaries,
            "left": report.left,
        }),
    );
    job.finish(store, pipeline, &mut cx, &counts, extra, now())
        .await?;
    store.commit(cx).await?;
    Ok(report)
}

/// Hides the edit summary of each of the target's records in the window under the
/// chosen pages, threads and entities (0047 §7): the record's `comment` part goes under
/// a `record` ACL, one unit of work each. Without `deleterevision` nothing is hidden and
/// the report says so once.
#[allow(clippy::too_many_arguments)]
async fn hide_summaries<C: GenericClient>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    tenant: &str,
    actor: &str,
    who: &scatter_actors::evaluate::Effective,
    request: &NukeRequest,
    actors: &[String],
    chosen: &[&Candidate],
    groups: &(String, String),
    comment: &str,
    job: u64,
    report: &mut NukeReport,
    now: fn() -> u64,
) -> Result<(), IngestError> {
    let leave = |reason: String| Left {
        id: "summaries".into(),
        title: String::new(),
        reason,
    };
    if !who.holds("deleterevision") {
        report.left.push(leave(
            "hiding edit summaries needs the \"deleterevision\" right".into(),
        ));
        return Ok(());
    }
    let keys: Vec<String> = chosen
        .iter()
        .filter(|c| c.group != Group::Post)
        .filter_map(|c| c.id.split_once(':').map(|(_, key)| key.to_string()))
        .collect();
    let (from, until) = window(client, tenant, request, now()).await?;
    let p = scatter_log_postgres::registry::join("p", "a.partition");
    let rows = client
        .query(
            &format!(
                "SELECT a.partition, a.\"offset\"
                 FROM view.activity a {p}
                 WHERE a.tenant = $1 AND a.kind = 'edit' AND a.target_id = ANY($6)
                   AND p.name IN ('local', 'pages') AND coalesce(a.comment, '') <> ''
                   AND {THEIRS}
                 ORDER BY a.partition, a.\"offset\""
            ),
            &[&tenant, &actors, &request.tag, &from, &until, &keys],
        )
        .await
        .map_err(store_err)?;
    for r in &rows {
        let partition = partition_from_db(r.get(0));
        let offset = u64::try_from(r.get::<_, i64>(1)).unwrap_or(0);
        let mut cx = store.begin().await?;
        let done = crate::revert::hide_part(
            store,
            pipeline,
            &mut cx,
            tenant,
            actor,
            who,
            partition,
            offset,
            "comment",
            groups,
            comment,
            job,
            now(),
        )
        .await;
        match done {
            Ok(Moderated::Done) => {
                store.commit(cx).await?;
                report.summaries += 1;
                report.records += 1;
            }
            Ok(Moderated::Already) => {
                let _ = store.rollback(cx).await;
            }
            other => {
                let _ = store.rollback(cx).await;
                report.left.push(leave(match other {
                    Ok(Moderated::Denied(right)) => {
                        format!("hiding edit summaries needs the \"{right}\" right")
                    }
                    Ok(Moderated::Failed(e)) | Err(e) => {
                        format!("a summary could not be hidden: {e}")
                    }
                    Ok(Moderated::Done | Moderated::Already) => unreachable!(),
                }));
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0047 §7: `pattern` is a `LIKE` pattern, as MediaWiki's Nuke reads it.
    #[test]
    fn like_patterns() {
        assert!(like("Spam%", "Spam page"));
        assert!(like("%spam%", "Buy spam now"));
        assert!(like("S_am", "Spam"));
        assert!(like("%", ""));
        assert!(like("a%b%c", "aXXbYYc"));
        assert!(!like("Spam%", "A Spam page"));
        assert!(!like("spam", "Spam"));
        assert!(!like("S_am", "Spaam"));
        assert!(!like("a%b", "ab c"));
    }

    /// 0047 §7: an account's subsidiaries go with it unless the request says otherwise,
    /// and a request round-trips as the job's parameters.
    #[test]
    fn a_request_defaults_to_the_subsidiaries() {
        let r: NukeRequest = serde_json::from_str(r#"{"target":"local:7"}"#).unwrap();
        assert!(r.subsidiaries);
        assert_eq!(r.select, None);
        let back: NukeRequest = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }
}
