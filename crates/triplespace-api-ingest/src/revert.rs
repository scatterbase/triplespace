//! Reverting a job, record by record (0104 §3; 05 §3.3; 19 §3.10): a job of its own,
//! mode `revert`, naming the job it reverts, attributed to the holder of `ts-revertjob`
//! who asked for it. For each record the job wrote, newest first, the inverse: the state
//! before an entity record restored by the operations that take the current state back
//! to it ([`crate::diff`]), nothing where the wiki had said nothing of a mirror's entity;
//! a deletion for an entity or page whose record of the job's is its creation (A22); the
//! previous text as an `edit` for a page revision, with the content model it was written
//! under where the page has another now, by a person who may change it (A26); a move back
//! for a page move, where the title it left is free and nobody has moved it again, the
//! redirect the move left being displaced under `delete-redirect` (A19) where the page can
//! be moved back (A25, A27); an undeletion for a deletion of a page or an entity, by
//! a holder of `undelete` who reads what was deleted, where the page's title is still
//! free (A18). A record someone has changed since, whose key has a newer record that
//! neither the reverted job nor this revert wrote, is skipped and listed, as is a record
//! that has no inverse yet (a protection, a restore, a thread's rename) and one whose
//! previous text or state is erased or hidden from anyone, read under the lock the write
//! takes, since the inverse would publish it (A21; 0126 §2, A67), and as a move is whose
//! previous title is hidden (0126 A77). A post in a thread has no inverse and is hidden
//! instead, its text part put under a `record` ACL to the deletion group, whatever was
//! posted after it; where the person reverting may not hide a post it is listed (A14). A
//! thread the job began is deleted, as a page it created is. The revert's finish record
//! carries what was skipped and why, and a `job/revert` record under the reverted job's
//! key names the revert.
//!
//! Reverting a job again writes nothing: every key's newest record is then the revert's
//! own, so each record is skipped as changed since.
//!
//! Each inverse needs the right its act needs by itself, `edit`, `move`, `delete` and the
//! rest, held by the account now and left to it by the credential that asked for the revert;
//! where it is missing the record is listed with it (A23, A25, A26; 09 §9.5).
//!
//! implements 0104 §3 (A23)

use std::collections::BTreeMap;

use scatter_actors::acl::{Acl, READ, ReadKind, Target};
use scatter_ingest::IngestError;
use scatter_ingest::job::{Counts, Job};
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_ingest::write::{Attestation, RawRecord, Request, write_operation, write_raw};
use scatter_log::cbor::Value;
use scatter_pages::PageOp;
use scatter_projection::{Backend as _, Pipeline};
use scatter_providers::Registry;
use scatter_wikibase_changeset::apply::LocalState;
use scatter_wikibase_changeset::{JobHeader, Link, Mode, Operation};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use tokio_postgres::GenericClient;
use triplespace_projections::common::Partitions;
use triplespace_projections::common::{attested, content, operation, target_kind, to_jsonb};
use triplespace_projections::pages::PAYLOAD as PAYLOAD_PAGE;
use triplespace_projections::queries;
use triplespace_projections::queries::entities::{Earlier, PutBack};
use triplespace_projections::revision_state;

use crate::PgIngest;
use crate::acl::{AclWrite, AclWriteError, Over, write as write_acl};
use crate::diff::operations_from;

/// The part of a thread record that is a post's text (0019 §4).
const POST_TEXT: &str = "text";

/// A record the revert left as it was, and why.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Skipped {
    /// The record's partition.
    pub partition: u64,
    /// Its offset.
    pub offset: u64,
    /// What it was about: an entity ID or a page ID.
    pub target: String,
    /// Why.
    pub reason: String,
}

/// What a revert came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertReport {
    /// The revert job's ID.
    pub job_id: u64,
    /// The job reverted.
    pub reverts: u64,
    /// Records of the reverted job whose inverse was written.
    pub reverted: u64,
    /// Records written by the revert.
    pub records: u64,
    /// What was left as it was.
    pub skipped: Vec<Skipped>,
}

fn store_err(e: impl std::fmt::Display) -> IngestError {
    IngestError::Store(e.to_string())
}

/// One record of the reverted job, as the activity feed lists it.
struct JobRecord {
    partition: u64,
    offset: u64,
    kind: String,
    graph: String,
    target_kind: Option<i16>,
    target_id: Option<String>,
    log: Option<String>,
}

/// The job's records, newest first.
async fn records_of<C: GenericClient>(
    client: &C,
    tenant: &str,
    job: u64,
) -> Result<Vec<JobRecord>, IngestError> {
    let rows =
        queries::activity::job_records(client, tenant, i64::try_from(job).map_err(store_err)?)
            .await
            .map_err(store_err)?;
    Ok(rows
        .into_iter()
        .map(|r| JobRecord {
            partition: scatter_log_postgres::ids::partition_from_db(r.partition),
            offset: u64::try_from(r.offset).unwrap_or(0),
            kind: r.kind,
            graph: r.graph,
            target_kind: r.target_kind,
            target_id: r.target_id,
            log: r.log,
        })
        .collect())
}

/// The state a record's key held before it, as the inverse may write it again
/// ([`queries::entities::to_put_back`]). It is read under the partition's lock, which the
/// unit of work then holds until the inverse is written, so that no erasure or hiding
/// comes between (01 §5.1; 0126 A67); a key with no state from before the record is told
/// without it, since the inverse is then a deletion where the record created it, which
/// another partition takes.
async fn state_before(
    store: &PgIngest,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    key: &str,
    r: &JobRecord,
) -> Result<PutBack, IngestError> {
    let partition = scatter_log_postgres::ids::partition_to_db(r.partition);
    let offset = i64::try_from(r.offset).map_err(store_err)?;
    if !queries::entities::has_earlier(cx, tenant, key, partition, offset)
        .await
        .map_err(store_err)?
    {
        return Ok(PutBack::Absent);
    }
    store.lock_partition(cx, r.partition).await?;
    queries::entities::to_put_back(cx, tenant, key, partition, Earlier::Before(offset))
        .await
        .map_err(store_err)
}

/// The operations that take an entity's local graph from its current state back to an
/// earlier one, `before`, as `view.entity_revision` holds it; `None` where neither state
/// names the entity. Both are read in the unit of work that writes the operations, under
/// the partition's lock. Shared with rollback ([`crate::rollback`]).
pub(crate) async fn operations_back_to(
    cx: &triplespace_projections::PgCx,
    tenant: &str,
    key: &str,
    before: &[u8],
) -> Result<Option<Vec<scatter_wikibase_changeset::Operation>>, IngestError> {
    let before = revision_state::decode(before).map_err(store_err)?;
    let current = revision_state::graph_state(cx, tenant, key, "local")
        .await
        .map_err(store_err)?
        .map_or_else(LocalState::new, |(s, _, _)| s);
    let id = EntityId::parse(key).map_err(|e| store_err(e.to_string()))?;
    let as_entity = |s: &LocalState, other: Option<&Entity>| -> Option<Entity> {
        s.entity
            .clone()
            .or_else(|| other.map(|o| Entity::new(id.clone(), o.entity_type.clone())))
    };
    let was = as_entity(&current, before.entity.as_ref());
    let after = as_entity(&before, current.entity.as_ref());
    // Whether the ID was an alias then and is now: a merge is taken back with its redirect,
    // and what put an alias back in its own right, with that (04 §4.10).
    let moved = (current.redirect_to != before.redirect_to).then(|| match before.redirect_to {
        Some(to) => Operation::Redirect {
            from: id.clone(),
            to,
            upstream: None,
        },
        None => Operation::Remove {
            id: Some(id.clone()),
            page: None,
            statements: Vec::new(),
            labels: Vec::new(),
            descriptions: Vec::new(),
            aliases: BTreeMap::new(),
            sitelinks: Vec::new(),
            references: BTreeMap::new(),
            qualifiers: BTreeMap::new(),
            link: current.redirect_to.map(|to| Link::Redirect {
                from: id.clone(),
                to,
            }),
        },
    });
    let mut ops = match (was, after) {
        (Some(was), Some(after)) => {
            let local: Vec<_> = was.all_statements().filter_map(|s| s.id.clone()).collect();
            operations_from(&was, &local, &after)
        }
        _ if moved.is_some() => Vec::new(),
        _ => return Ok(None),
    };
    ops.extend(moved);
    Ok(Some(ops))
}

/// The tenant's deletion and suppression groups (09 §6.2).
pub(crate) async fn groups<C: GenericClient>(
    client: &C,
    tenant: &str,
) -> Result<(String, String), IngestError> {
    let (s, _) = triplespace_accounts::settings::load(client, Some(tenant))
        .await
        .map_err(store_err)?;
    let get = |k: &str, d: &str| {
        s.value(k)
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| d.to_string())
    };
    Ok((
        get("moderation.delete_group", "sysop"),
        get("moderation.suppress_group", "suppress"),
    ))
}

/// How a deletion or a hiding ended, short of the store failing to read.
pub(crate) enum Moderated {
    /// Written.
    Done,
    /// It was deleted, or hidden, already: nothing was written.
    Already,
    /// The actor lacks the right named.
    Denied(&'static str),
    /// The write failed.
    Failed(IngestError),
}

/// Hides the text of the post a thread record is (0104 §3, A14, A15), as revision
/// deletion hides one: its `text` part goes under a `record` ACL to the deletion group,
/// and what is already hidden of the record stays hidden.
///
/// # Errors
///
/// The store's, reading the record's current ACL.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn hide_post(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    actor: &str,
    who: &scatter_actors::evaluate::Effective,
    partition: u64,
    offset: u64,
    groups: &(String, String),
    reason: &str,
    job: u64,
    now: u64,
) -> Result<Moderated, IngestError> {
    hide_part(
        store, pipeline, cx, tenant, actor, who, partition, offset, POST_TEXT, groups, reason, job,
        now,
    )
    .await
}

/// Hides one part of a record (`text`, or `comment` for an edit summary; 0023 §5): the
/// part goes under a `record` ACL to the deletion group, and what is already hidden of
/// the record stays hidden.
///
/// # Errors
///
/// The store's, reading the record's current ACL.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn hide_part(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    actor: &str,
    who: &scatter_actors::evaluate::Effective,
    partition: u64,
    offset: u64,
    part: &str,
    groups: &(String, String),
    reason: &str,
    job: u64,
    now: u64,
) -> Result<Moderated, IngestError> {
    let target = Target::Record { partition, offset };
    let existing = crate::acl::current_to_write(store, cx, tenant, &target)
        .await
        .map_err(store_err)?;
    let whole = existing.as_ref().is_some_and(|a| a.parts.is_empty());
    let mut parts = existing
        .as_ref()
        .map(|a| a.parts.clone())
        .unwrap_or_default();
    if whole || parts.iter().any(|p| p == part) {
        return Ok(Moderated::Already);
    }
    parts.push(part.into());
    parts.sort();
    let group = existing
        .as_ref()
        .and_then(|a| a.restrictions.get(scatter_actors::acl::READ))
        .and_then(|r| r.group.clone())
        .unwrap_or_else(|| groups.0.clone());
    let mut acl = Acl::read(target.clone(), ReadKind::Moderation, &group, None);
    acl.parts = parts;
    let enclosing = crate::acl::enclosing(&*cx, tenant, who, &target)
        .await
        .map_err(store_err)?;
    let wrote = write_acl(
        store,
        pipeline,
        cx,
        tenant,
        actor,
        who,
        AclWrite {
            target,
            acl: Some(acl),
            over: Over::Any,
            reason: reason.to_string(),
            suppress_group: groups.1.clone(),
            reserve: None,
            enclosing,
            job: Some(job),
        },
        now,
    )
    .await;
    Ok(match wrote {
        Ok(_) => Moderated::Done,
        Err(AclWriteError::Denied(right)) => Moderated::Denied(right),
        Err(e) => Moderated::Failed(store_err(e.to_string())),
    })
}

/// Deletes a page, a thread or a local entity: a `read` ACL naming the deletion group
/// (0023 §4), written under `job`. With `talk`, the talk page of a page or an entity goes
/// with it.
///
/// # Errors
///
/// The store's, reading the target's current ACL.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn delete_target(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    actor: &str,
    who: &scatter_actors::evaluate::Effective,
    target: Target,
    talk: bool,
    groups: &(String, String),
    reason: &str,
    job: u64,
    now: u64,
) -> Result<Moderated, IngestError> {
    let current = crate::acl::current_to_write(store, cx, tenant, &target)
        .await
        .map_err(store_err)?;
    if current
        .as_ref()
        .is_some_and(|a| crate::acl::deletes(a, now))
    {
        return Ok(Moderated::Already);
    }
    // The deletion is written over the target's ACL as it stands, as `action=delete`
    // writes it: its other restrictions stay, and a confidential one is kept beside the
    // deletion group, so the deleted target stays absent outside its group (09 §5.2; 0047 §7, A44).
    let mut acl =
        current.unwrap_or_else(|| Acl::read(target.clone(), ReadKind::Moderation, &groups.0, None));
    if acl.read_kind == Some(ReadKind::Confidential) {
        acl.confidential = acl.restrictions.remove(scatter_actors::acl::READ);
        acl.confidential_talk = acl.talk;
    }
    acl.restrictions.insert(
        scatter_actors::acl::READ.into(),
        scatter_actors::acl::Restriction::to_group(&groups.0, None),
    );
    acl.read_kind = Some(ReadKind::Moderation);
    acl.talk = talk;
    let enclosing = crate::acl::enclosing(&*cx, tenant, who, &target)
        .await
        .map_err(store_err)?;
    let wrote = write_acl(
        store,
        pipeline,
        cx,
        tenant,
        actor,
        who,
        AclWrite {
            target,
            acl: Some(acl),
            over: Over::Any,
            reason: reason.to_string(),
            suppress_group: groups.1.clone(),
            reserve: None,
            enclosing,
            job: Some(job),
        },
        now,
    )
    .await;
    Ok(match wrote {
        Ok(_) => Moderated::Done,
        Err(AclWriteError::Denied(right)) => Moderated::Denied(right),
        Err(e) => Moderated::Failed(store_err(e.to_string())),
    })
}

/// What the revert does with one record.
enum Inverse {
    /// Operations on an entity, against the base offset given.
    Operations(Vec<scatter_wikibase_changeset::Operation>, u64),
    /// A page's text restored, against the base offset given, with the content model
    /// to put back where the record changed it.
    PageText(u64, String, u64, Option<String>),
    /// A page moved back to the namespace and title given, against the base offset.
    MoveBack(u64, i32, String, u64),
    /// A deletion lifted: the target's ACL as it is to stand, or `None` to retire it.
    Undelete(Target, Option<Box<Acl>>),
    /// Delete what the record created; `true` where it is the redirect a move of the
    /// job left, which `delete-redirect` is enough to displace (A19).
    Delete(Target, bool),
    /// Hide the text of the post the record is.
    HidePost,
    /// Nothing: left as it is, for the reason given.
    Skip(String),
}

impl Inverse {
    /// The inverse, where `who` may write it by itself, and otherwise left as it is with the
    /// right that is missing (09 §9.5; 0104 A23): an edit for an entity's state or a page's
    /// text, a deletion for what the job created. A move back (0104 A25), an undeletion and a
    /// hiding are tested where they are made. `target` is what the record was about.
    async fn allowed<C: GenericClient + Partitions>(
        self,
        client: &C,
        tenant: &str,
        who: &scatter_actors::evaluate::Effective,
        target: &str,
        now: u64,
    ) -> Result<Self, IngestError> {
        use crate::authority::{lacks_on, lacks_to_edit};
        use crate::rollback::Subject;
        let lacks = match &self {
            Self::Operations(..) => {
                let subject = Subject::Entity(target.to_string());
                lacks_to_edit(client, tenant, who, &subject, &[], now).await?
            }
            // One that gives the page another content model changes it, as an edit does (A26).
            Self::PageText(page, _, _, model) => {
                let also: &[&str] = match model {
                    Some(_) => &["editcontentmodel"],
                    None => &[],
                };
                lacks_to_edit(client, tenant, who, &Subject::Page(*page), also, now).await?
            }
            Self::Delete(target, own_redirect) => {
                let as_mover = own_redirect.then(|| crate::acl::displacing(who));
                let who = as_mover.as_ref().unwrap_or(who);
                lacks_on(client, tenant, who, target, "delete", now).await?
            }
            Self::MoveBack(..) | Self::Undelete(..) | Self::HidePost | Self::Skip(_) => None,
        };
        Ok(match lacks {
            Some(why) => Self::Skip(format!("taking it back {why}")),
            None => self,
        })
    }
}

/// Runs a revert of job `reverts` as `actor`, with no more than `authority` leaves them,
/// under `job_id` where the runner minted one.
///
/// # Errors
///
/// The store's; a job that does not exist on the tenant.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn run_revert<C: GenericClient + Partitions>(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    client: &C,
    tenant: &str,
    actor: &str,
    authority: &crate::authority::Authority,
    reverts: u64,
    job_id: Option<u64>,
    reason: Option<&str>,
    registry: &Registry,
    now: fn() -> u64,
) -> Result<RevertReport, IngestError> {
    let reverted_row =
        queries::jobs::status(client, tenant, i64::try_from(reverts).map_err(store_err)?)
            .await
            .map_err(store_err)?;
    if reverted_row.is_none() {
        return Err(store_err(format!(
            "job {reverts} is not a job of `{tenant}`"
        )));
    }
    // A record of the job's that is not composed yet is in no list of them: it would stand,
    // and nothing would say so.
    let graphs = ["local", "pages", "log"];
    crate::composition::caught_up(store, pipeline, client, tenant, &graphs).await?;
    let records = records_of(client, tenant, reverts).await?;
    let groups = groups(client, tenant).await?;
    let who = crate::authority::submitter(client, tenant, actor, authority).await?;

    // The revert job's own record first, in its own unit of work.
    let mut cx = store.begin().await?;
    let mut header = JobHeader::local("revert");
    header.mode = Some(Mode::Revert);
    header
        .params
        .insert("reverts".into(), serde_json::json!(reverts));
    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        header.params.insert("reason".into(), r.into());
    }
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
    let comment = format!("Reverting job {reverts}");

    let mut skipped: Vec<Skipped> = Vec::new();
    let mut reverted = 0u64;
    let mut written = 0u64;
    // The targets that a record so far was left on.
    let mut left = std::collections::BTreeSet::new();
    let mut counted = 0;
    for r in &records {
        let target = r.target_id.clone().unwrap_or_default();
        left.extend(skipped[counted..].iter().map(|s| s.target.clone()));
        counted = skipped.len();
        let skip = |reason: String| Skipped {
            partition: r.partition,
            offset: r.offset,
            target: target.clone(),
            reason,
        };
        let deletion = r.kind == "log" && r.log.as_deref() == Some("delete/delete");
        if r.kind != "edit" && !deletion {
            skipped.push(skip(format!(
                "no inverse for a {} record yet",
                r.log.as_deref().unwrap_or(&r.kind)
            )));
            continue;
        }
        let mut cx = store.begin().await?;
        let inverse = match inverse_of(
            store,
            client,
            &mut cx,
            tenant,
            &who,
            r,
            left.contains(&target),
            reverts,
            job.id,
            registry,
            now(),
        )
        .await
        {
            Ok(i) => i,
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(e);
            }
        };
        let inverse = match inverse.allowed(client, tenant, &who, &target, now()).await {
            Ok(i) => i,
            Err(e) => {
                let _ = store.rollback(cx).await;
                return Err(e);
            }
        };
        let mut request = Request::new(tenant, job.record_attestation(), now());
        request.comment = Some(comment.clone());
        // The first record of an inverse names the record it takes back, so that the
        // activity view marks that row reverted (0104 §3; 09 §6.7).
        if matches!(
            inverse,
            Inverse::Operations(..) | Inverse::PageText(..) | Inverse::MoveBack(..)
        ) {
            request
                .attestation
                .minted
                .push(crate::rollback::reverts(r.offset, r.offset));
        }
        let outcome: Result<u64, IngestError> = match inverse {
            Inverse::Skip(reason) => {
                let _ = store.rollback(cx).await;
                skipped.push(skip(reason));
                continue;
            }
            Inverse::Operations(ops, base) => {
                request.base_offset = Some(base);
                let mut n = 0;
                let mut out = Ok(0);
                for op in &ops {
                    match write_operation(store, pipeline, &mut cx, &request, op, registry).await {
                        Ok(w) => {
                            request.base_offset = Some(w.offset());
                            request
                                .attestation
                                .minted
                                .retain(|(k, _)| k != crate::rollback::REVERTS);
                            n += 1;
                        }
                        Err(e) => {
                            out = Err(e);
                            break;
                        }
                    }
                }
                out.map(|_| n)
            }
            Inverse::PageText(page_id, text, base, model) => {
                request.base_offset = Some(base);
                let op = PageOp::Edit {
                    model,
                    minor: false,
                    source: None,
                };
                let raw = RawRecord {
                    graph: "pages".into(),
                    payload_type: PAYLOAD_PAGE.into(),
                    key: Some(page_id.to_string()),
                    page_id: Some(page_id),
                    content: Value::from_json(&op.to_json()),
                    extra: vec![Value::text(&text)],
                };
                write_raw(store, pipeline, &mut cx, &request, raw)
                    .await
                    .map(|_| 1)
            }
            Inverse::MoveBack(page_id, ns, title, base) => {
                request.base_offset = Some(base);
                // A move is also a log event (10 §2.5), so its record takes a log ID.
                match store.next_id(&mut cx, tenant, &Sequence::Log).await {
                    Ok(id) => request.logid = Some(id),
                    Err(e) => {
                        let _ = store.rollback(cx).await;
                        return Err(e);
                    }
                }
                let op = PageOp::Move {
                    ns,
                    title,
                    redirect: None,
                    displaced: None,
                };
                let raw = RawRecord {
                    graph: "pages".into(),
                    payload_type: PAYLOAD_PAGE.into(),
                    key: Some(page_id.to_string()),
                    page_id: Some(page_id),
                    content: Value::from_json(&op.to_json()),
                    extra: Vec::new(),
                };
                write_raw(store, pipeline, &mut cx, &request, raw)
                    .await
                    .map(|_| 1)
            }
            Inverse::Undelete(target, acl) => {
                match crate::acl::enclosing(&cx, tenant, &who, &target).await {
                    Ok(enclosing) => write_acl(
                        store,
                        pipeline,
                        &mut cx,
                        tenant,
                        actor,
                        &who,
                        AclWrite {
                            target,
                            acl: acl.map(|a| *a),
                            // Made from the ACL read under the partition's lock.
                            over: Over::Any,
                            reason: comment.clone(),
                            suppress_group: groups.1.clone(),
                            reserve: None,
                            enclosing,
                            job: Some(job.id),
                        },
                        now(),
                    )
                    .await
                    .map(|_| 1)
                    .map_err(|e| store_err(e.to_string())),
                    Err(e) => Err(store_err(e)),
                }
            }
            Inverse::HidePost => {
                let hid = hide_post(
                    store,
                    pipeline,
                    &mut cx,
                    tenant,
                    actor,
                    &who,
                    r.partition,
                    r.offset,
                    &groups,
                    &comment,
                    job.id,
                    now(),
                )
                .await;
                match hid {
                    Ok(Moderated::Done) => Ok(1),
                    Ok(Moderated::Already) => {
                        let _ = store.rollback(cx).await;
                        skipped.push(skip("the post is already hidden".into()));
                        continue;
                    }
                    Ok(Moderated::Denied(right)) => {
                        let _ = store.rollback(cx).await;
                        skipped.push(skip(format!("hiding a post needs the \"{right}\" right")));
                        continue;
                    }
                    Ok(Moderated::Failed(e)) => Err(e),
                    Err(e) => {
                        let _ = store.rollback(cx).await;
                        return Err(e);
                    }
                }
            }
            Inverse::Delete(target, own_redirect) => {
                let as_mover = crate::acl::displacing(&who);
                let deleted = delete_target(
                    store,
                    pipeline,
                    &mut cx,
                    tenant,
                    actor,
                    if own_redirect { &as_mover } else { &who },
                    target,
                    false,
                    &groups,
                    &comment,
                    job.id,
                    now(),
                )
                .await;
                match deleted {
                    Ok(Moderated::Done) => Ok(1),
                    // 0104 §3 (A15): what is deleted already is listed, so that a second
                    // revert writes nothing.
                    Ok(Moderated::Already) => {
                        let _ = store.rollback(cx).await;
                        skipped.push(skip("already deleted".into()));
                        continue;
                    }
                    Ok(Moderated::Denied(right)) => {
                        Err(store_err(AclWriteError::Denied(right).to_string()))
                    }
                    Ok(Moderated::Failed(e)) => Err(e),
                    Err(e) => {
                        let _ = store.rollback(cx).await;
                        return Err(e);
                    }
                }
            }
        };
        match outcome {
            Ok(n) => {
                store.commit(cx).await?;
                reverted += 1;
                written += n;
            }
            Err(IngestError::Conflict { .. }) => {
                let _ = store.rollback(cx).await;
                skipped.push(skip("changed while the revert ran".into()));
            }
            Err(e) => {
                let _ = store.rollback(cx).await;
                skipped.push(skip(format!("the inverse could not be written: {e}")));
            }
        }
    }

    // The finish record, and the reverted job's own `job/revert`.
    let mut cx = store.begin().await?;
    let counts = Counts {
        other: written,
        ..Counts::default()
    };
    let mut extra = serde_json::Map::new();
    extra.insert("reverts".into(), serde_json::json!(reverts));
    extra.insert("reverted".into(), serde_json::json!(reverted));
    extra.insert(
        "skipped".into(),
        serde_json::to_value(&skipped).map_err(store_err)?,
    );
    job.finish(store, pipeline, &mut cx, &counts, extra, now())
        .await?;
    let handle = Job::handle(store, &mut cx, tenant, reverts, Attestation::by(actor)).await?;
    handle
        .reverted(
            store,
            pipeline,
            &mut cx,
            job.id,
            u64::try_from(skipped.len()).unwrap_or(u64::MAX),
            now(),
        )
        .await?;
    store.commit(cx).await?;
    Ok(RevertReport {
        job_id: job.id,
        reverts,
        reverted,
        records: written,
        skipped,
    })
}

/// The inverse of one record, or why there is none. `left` is whether a later record of
/// the job on the same target was left as it is.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn inverse_of<C: GenericClient + Partitions>(
    store: &PgIngest,
    client: &C,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    who: &scatter_actors::evaluate::Effective,
    r: &JobRecord,
    left: bool,
    reverts: u64,
    revert_job: u64,
    registry: &Registry,
    now: u64,
) -> Result<Inverse, IngestError> {
    if r.kind == "log" {
        return undeletion_of(store, client, cx, tenant, who, r, reverts, revert_job, now).await;
    }
    let Some(key) = r.target_id.clone() else {
        return Ok(Inverse::Skip("the record names no target".into()));
    };
    // A revert reaches no further than its actor reads (0104 §3, A20): what a
    // confidential restriction keeps from them is left as it is, as an undeletion is.
    let chain = match (r.graph.as_str(), key.parse::<u64>()) {
        ("pages", Ok(id)) => {
            match triplespace_projections::acl_read::thread_chain(client, tenant, id).await {
                Ok(Some(chain)) => Ok(chain),
                Ok(None) => triplespace_projections::acl_read::page_chain(client, tenant, id).await,
                Err(e) => Err(e),
            }
        }
        ("pages", Err(_)) => Ok(Vec::new()),
        _ => triplespace_projections::acl_read::held_entity_chain(client, tenant, &key).await,
    }
    .map_err(store_err)?;
    if scatter_actors::acl::read_decision(who, &chain, scatter_actors::time::Timestamp(now))
        == scatter_actors::acl::ReadDecision::Absent
    {
        return Ok(Inverse::Skip(
            "taking it back is for those who can read it".into(),
        ));
    }
    // A thread's records share its key, and a post stands apart from the posts after
    // it: it is hidden whatever came since.
    let mut thread_begun = false;
    if r.graph == "pages"
        && let Some(record) = store.read(cx, r.partition, r.offset).await?
        && record.header().payload_type == scatter_threads::PAYLOAD_THREAD
    {
        use scatter_threads::ThreadOp;
        let Some(read) =
            triplespace_projections::threads::read_record(&record).map_err(store_err)?
        else {
            return Ok(Inverse::Skip("the record's content is erased".into()));
        };
        match read.op {
            ThreadOp::Post { .. } => return Ok(Inverse::HidePost),
            ThreadOp::Create { .. } => thread_begun = true,
            other => {
                return Ok(Inverse::Skip(format!(
                    "no inverse for a thread's `{}` yet",
                    other.name()
                )));
            }
        }
    }
    // Changed since: a newer record under the key that neither job wrote.
    let Some((latest_offset, _)) = store.latest_for_key(cx, r.partition, &key).await? else {
        return Ok(Inverse::Skip("the key has no record".into()));
    };
    let changed = changed_since(store, cx, r, latest_offset, reverts, revert_job).await?;
    let Some(record) = store.read(cx, r.partition, r.offset).await? else {
        return Ok(Inverse::Skip("the record was compacted away".into()));
    };
    // A move is held back only by a later move: an edit to the page since does not
    // touch its title (A18).
    let is_move = !thread_begun
        && record.header().payload_type == PAYLOAD_PAGE
        && content(&record)?
            .and_then(|c| PageOp::from_json(to_jsonb(&c)).ok())
            .is_some_and(|op| matches!(op, PageOp::Move { .. }));
    if changed && !is_move {
        return Ok(Inverse::Skip("changed since the job".into()));
    }
    match (r.graph.as_str(), r.target_kind) {
        ("pages", Some(target_kind::PAGE)) if thread_begun => match key.parse::<u64>() {
            Ok(page_id) => Ok(Inverse::Delete(Target::Page(page_id), false)),
            Err(_) => Ok(Inverse::Skip("the thread's ID could not be read".into())),
        },
        ("local", Some(target_kind::ENTITY)) => {
            let before = match state_before(store, cx, tenant, &key, r).await? {
                PutBack::Shown(state) => state,
                PutBack::Hidden => {
                    return Ok(Inverse::Skip("the previous state is hidden".into()));
                }
                // No state is held from before the record, which has three reasons.
                PutBack::Absent => {
                    match operation(&record).map_err(store_err)?.as_deref() {
                        None => {
                            return Ok(Inverse::Skip("the record's content is erased".into()));
                        }
                        // The job created the entity: the inverse is its deletion.
                        Some(Operation::Create { .. } | Operation::Adopt { .. }) => {
                            return Ok(Inverse::Delete(Target::Entity(key), false));
                        }
                        Some(_) => {}
                    }
                    // The entity was there, and every change set before the job's is
                    // erased.
                    let earlier = scatter_log_postgres::reads::keys_before(
                        cx,
                        r.partition,
                        &[key.as_str()],
                        r.offset,
                    )
                    .await
                    .map_err(store_err)?;
                    if !earlier.is_empty() {
                        return Ok(Inverse::Skip("the previous state is erased".into()));
                    }
                    // The wiki had said nothing of an entity it has from elsewhere: a
                    // mirror's, or a source's.
                    store.lock_partition(cx, r.partition).await?;
                    revision_state::encode(&LocalState::new())
                }
                PutBack::NotHeld => {
                    return Ok(Inverse::Skip("the previous state could not be read".into()));
                }
            };
            let Some(ops) = operations_back_to(cx, tenant, &key, &before).await? else {
                return Ok(Inverse::Skip(
                    "the entity's states could not be read".into(),
                ));
            };
            if ops.is_empty() {
                return Ok(Inverse::Skip("nothing to take back".into()));
            }
            // As an edit that gave the entity the link would be refused (06 §4.2). The job's
            // record keeps the reason, so it names neither the page nor the item.
            if scatter_ingest::sitelinks::taken(store, cx, tenant, registry, &ops)
                .await?
                .is_some()
            {
                return Ok(Inverse::Skip(
                    "a page it was linked to is another item's now".into(),
                ));
            }
            Ok(Inverse::Operations(ops, latest_offset))
        }
        ("pages", Some(target_kind::PAGE)) => {
            let Ok(page_id) = key.parse::<u64>() else {
                return Ok(Inverse::Skip("the page ID could not be read".into()));
            };
            let Some(c) = content(&record)? else {
                return Ok(Inverse::Skip("the record's content is erased".into()));
            };
            let op = PageOp::from_json(to_jsonb(&c)).map_err(store_err)?;
            match op {
                PageOp::Create { .. } => {
                    let moved = if latest_offset == r.offset {
                        moves_redirect(
                            client,
                            cx,
                            tenant,
                            r.partition,
                            page_id,
                            reverts,
                            revert_job,
                        )
                        .await?
                    } else {
                        None
                    };
                    // It goes so that the page can come back. Where the page stays where it
                    // is, so does the redirect, or the title it left would lead nowhere
                    // (A25, A27).
                    if let Some((moved, at)) = moved {
                        // The deletion is written to the tenant's `log`, as a hiding is, and
                        // takes that partition before the move's row, as a hiding does.
                        if let Some(log) = store.partition(cx, tenant, "log").await? {
                            store.lock_partition(cx, log).await?;
                        }
                        let back =
                            way_back(client, cx, tenant, who, r.partition, moved, at, now).await?;
                        if let Err(stays) = back {
                            return Ok(Inverse::Skip(match stays {
                                Stays::Lacks(why) => {
                                    format!("taking back the move that left it {why}")
                                }
                                Stays::Untold(why) => {
                                    format!("the move that left it is not taken back: {why}")
                                }
                            }));
                        }
                    }
                    Ok(Inverse::Delete(Target::Page(page_id), moved.is_some()))
                }
                PageOp::Edit { model, .. } => {
                    // The text goes back under the content model it was written under. The
                    // page has another where this record changed it, or a later one of the
                    // job that was left.
                    let back = if model.is_some() || left {
                        model_back(cx, r.partition, &key, r.offset).await?
                    } else {
                        ModelBack::Stays
                    };
                    let model = match back {
                        ModelBack::Stays => None,
                        ModelBack::Was(m) => Some(m),
                        ModelBack::Unread => {
                            return Ok(Inverse::Skip(
                                "the previous content model could not be read".into(),
                            ));
                        }
                    };
                    // Neither hidden nor erased, and not while this waits to write it
                    // (0126 A67).
                    let text = match state_before(store, cx, tenant, &key, r).await? {
                        PutBack::Shown(text) => text,
                        PutBack::Hidden => {
                            return Ok(Inverse::Skip("the previous text is hidden".into()));
                        }
                        PutBack::Absent | PutBack::NotHeld => {
                            return Ok(Inverse::Skip("the previous text could not be read".into()));
                        }
                    };
                    Ok(Inverse::PageText(
                        page_id,
                        String::from_utf8_lossy(&text).into_owned(),
                        latest_offset,
                        model,
                    ))
                }
                PageOp::Move { .. } => {
                    if moved_since(cx, r.partition, r.offset, &key, reverts, revert_job).await? {
                        return Ok(Inverse::Skip("moved again since the job".into()));
                    }
                    // As a text is (0126 A67, A77): the move hidden, the log keeps both
                    // its titles, and the inverse would be a new move that names them.
                    store.lock_partition(cx, r.partition).await?;
                    let back =
                        way_back(client, cx, tenant, who, r.partition, page_id, r.offset, now)
                            .await?;
                    let (ns, title) = match back {
                        Ok(to) => to,
                        Err(Stays::Lacks(why)) => {
                            return Ok(Inverse::Skip(format!("taking it back {why}")));
                        }
                        Err(Stays::Untold(why)) => return Ok(Inverse::Skip(why.into())),
                    };
                    if title_taken(client, tenant, ns, &title, page_id).await? {
                        return Ok(Inverse::Skip("the title it was moved from is taken".into()));
                    }
                    Ok(Inverse::MoveBack(page_id, ns, title, latest_offset))
                }
            }
        }
        _ => Ok(Inverse::Skip(format!(
            "no inverse for a record in `{}` yet",
            r.graph
        ))),
    }
}

/// Why a page stays where one of its moves put it.
enum Stays {
    /// The person lacks what the move back asks; the text follows what the act is.
    Lacks(String),
    /// Where it was cannot be told, or is not to be.
    Untold(&'static str),
}

/// Where a move back takes a page: the title it had before the move at `offset`, or why it
/// stays. Asked for the move itself, and before it for the redirect the move left, which a
/// revert comes to first and which goes only where the page then comes back (0104 A25, A27).
/// Whether another page has taken the title is left to the move: the redirect holds it.
#[allow(clippy::too_many_arguments)]
async fn way_back<C: GenericClient + Partitions>(
    client: &C,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    who: &scatter_actors::evaluate::Effective,
    partition: u64,
    page_id: u64,
    offset: u64,
    now: u64,
) -> Result<Result<(i32, String), Stays>, IngestError> {
    let before = page_before(cx, partition, &page_id.to_string(), offset).await?;
    let Some((ns, title)) = before.title else {
        return Ok(Err(Stays::Untold("the previous title could not be read")));
    };
    let mut tell = vec![i64::try_from(offset).map_err(store_err)?];
    if let Some(offset) = before.moved_at {
        tell.push(i64::try_from(offset).map_err(store_err)?);
    }
    let partition = scatter_log_postgres::ids::partition_to_db(partition);
    if queries::entities::content_hidden(cx, tenant, partition, &tell)
        .await
        .map_err(store_err)?
    {
        return Ok(Err(Stays::Untold("the previous title is hidden")));
    }
    // The right before the title, which the redirect the move left holds still where the
    // person may not move the page (A25).
    let lacks =
        crate::authority::lacks_to_move(client, tenant, who, page_id, (ns, &title), now).await?;
    Ok(match lacks {
        Some(why) => Err(Stays::Lacks(why)),
        None => Ok((ns, title)),
    })
}

/// Whether the key's newest record is one that neither the reverted job nor this revert
/// wrote.
async fn changed_since(
    store: &PgIngest,
    cx: &mut triplespace_projections::PgCx,
    r: &JobRecord,
    latest_offset: u64,
    reverts: u64,
    revert_job: u64,
) -> Result<bool, IngestError> {
    if latest_offset <= r.offset {
        return Ok(false);
    }
    let newer = store.read(cx, r.partition, latest_offset).await?;
    let by = newer.as_ref().and_then(|n| attested(n).job);
    Ok(by != Some(reverts) && by != Some(revert_job))
}

/// Whether a page has a move above the record that neither job wrote.
async fn moved_since(
    cx: &triplespace_projections::PgCx,
    partition: u64,
    offset: u64,
    key: &str,
    reverts: u64,
    revert_job: u64,
) -> Result<bool, IngestError> {
    let records = scatter_log_postgres::log::read_by_key(cx, partition, key)
        .await
        .map_err(store_err)?;
    for (o, record) in records {
        if o <= offset || record.header().payload_type != PAYLOAD_PAGE {
            continue;
        }
        let by = attested(&record).job;
        if by == Some(reverts) || by == Some(revert_job) {
            continue;
        }
        if let Some(c) = content(&record)?
            && matches!(PageOp::from_json(to_jsonb(&c)), Ok(PageOp::Move { .. }))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The page that moved and the offset of its move, where the page asked about is the
/// redirect a move of the reverted job left, still points at it, and that move is one the
/// revert takes back: nobody has moved the page again. The caller has found the redirect to
/// have its one revision only.
async fn moves_redirect<C: scatter_log_postgres::PgClient>(
    client: &C,
    cx: &triplespace_projections::PgCx,
    tenant: &str,
    partition: u64,
    redirect: u64,
    reverts: u64,
    revert_job: u64,
) -> Result<Option<(u64, u64)>, IngestError> {
    let Some(target) = queries::pages::redirect_target(
        client,
        tenant,
        i64::try_from(redirect).map_err(store_err)?,
    )
    .await
    .map_err(store_err)?
    else {
        return Ok(None);
    };
    let Some(moved) = target.and_then(|p| u64::try_from(p).ok()) else {
        return Ok(None);
    };
    let key = moved.to_string();
    let records = scatter_log_postgres::log::read_by_key(cx, partition, &key)
        .await
        .map_err(store_err)?;
    for (o, record) in records {
        if record.header().payload_type != PAYLOAD_PAGE || attested(&record).job != Some(reverts) {
            continue;
        }
        if let Some(c) = content(&record)?
            && let Ok(PageOp::Move {
                redirect: Some(left),
                ..
            }) = PageOp::from_json(to_jsonb(&c))
            && left == redirect
        {
            let again = moved_since(cx, partition, o, &key, reverts, revert_job).await?;
            return Ok((!again).then_some((moved, o)));
        }
    }
    Ok(None)
}

/// The content model a page's text goes back under.
enum ModelBack {
    /// The one the page has.
    Stays,
    /// Another, which the page had before the record.
    Was(String),
    /// Another than the page has, or not: the records that set it are erased.
    Unread,
}

/// The content model of the text before the record at `offset`, against the page's now:
/// the same again where the job changed the model and changed it back (0104 A26).
async fn model_back(
    cx: &triplespace_projections::PgCx,
    partition: u64,
    key: &str,
    offset: u64,
) -> Result<ModelBack, IngestError> {
    let records = scatter_log_postgres::log::read_by_key(cx, partition, key)
        .await
        .map_err(store_err)?;
    let (mut before, mut since) = (None, None);
    for (o, record) in records {
        if record.header().payload_type != PAYLOAD_PAGE {
            continue;
        }
        if let Some(c) = content(&record)?
            && let PageOp::Create { model, .. }
            | PageOp::Edit {
                model: Some(model), ..
            } = PageOp::from_json(to_jsonb(&c)).map_err(store_err)?
        {
            *(if o < offset { &mut before } else { &mut since }) = Some(model);
        }
    }
    Ok(match (before, since) {
        (_, None) => ModelBack::Stays,
        (Some(before), Some(now)) if before == now => ModelBack::Stays,
        (Some(before), Some(_)) => ModelBack::Was(before),
        (None, Some(_)) => ModelBack::Unread,
    })
}

/// A page as it stood before one of its moves. Its title is `None` where the records that
/// set it are erased.
#[derive(Default)]
struct PageBefore {
    /// Its namespace and title.
    title: Option<(i32, String)>,
    /// The offset of the move that gave it that title; `None` where its `create` did,
    /// whose hiding is that of its text and not of the title.
    moved_at: Option<u64>,
}

/// The page before the record at `offset`: what its `create` and moves below it set.
async fn page_before(
    cx: &triplespace_projections::PgCx,
    partition: u64,
    key: &str,
    offset: u64,
) -> Result<PageBefore, IngestError> {
    let earlier = scatter_log_postgres::log::read_by_key(cx, partition, key)
        .await
        .map_err(store_err)?;
    let mut before = PageBefore::default();
    for (o, record) in earlier {
        if o >= offset {
            break;
        }
        if record.header().payload_type != PAYLOAD_PAGE {
            continue;
        }
        let Some(c) = content(&record)? else {
            continue;
        };
        match PageOp::from_json(to_jsonb(&c)).map_err(store_err)? {
            PageOp::Create { ns, title, .. } => {
                before.title = Some((ns, title));
                before.moved_at = None;
            }
            PageOp::Edit { .. } => {}
            PageOp::Move { ns, title, .. } => {
                before.title = Some((ns, title));
                before.moved_at = Some(o);
            }
        }
    }
    Ok(before)
}

/// Whether a title is held by a page or a reservation other than `page_id`.
async fn title_taken<C: GenericClient>(
    client: &C,
    tenant: &str,
    ns: i32,
    title: &str,
    page_id: u64,
) -> Result<bool, IngestError> {
    queries::pages::title_held_by_other(
        client,
        tenant,
        ns,
        title,
        i64::try_from(page_id).map_err(store_err)?,
    )
    .await
    .map_err(store_err)
}

/// The inverse of a deletion the job wrote (`delete/delete` on a page or an entity): the
/// undeletion `action=undelete` writes (09 §4.3), which takes the moderation restriction
/// off the ACL, puts back a confidential one the deletion displaced, and retires the ACL
/// where nothing else is left on it. Skipped where the ACL has changed since, where the
/// target is no longer deleted, and where a page's title has been taken; and, as
/// `action=undelete` refuses, where the person reverting lacks `undelete` or cannot read
/// what was deleted.
#[allow(clippy::too_many_arguments)]
async fn undeletion_of<C: GenericClient + Partitions>(
    store: &PgIngest,
    client: &C,
    cx: &mut triplespace_projections::PgCx,
    tenant: &str,
    who: &scatter_actors::evaluate::Effective,
    r: &JobRecord,
    reverts: u64,
    revert_job: u64,
    now: u64,
) -> Result<Inverse, IngestError> {
    let Some(record) = store.read(cx, r.partition, r.offset).await? else {
        return Ok(Inverse::Skip("the record was compacted away".into()));
    };
    let Some(target) = record
        .header()
        .key
        .as_deref()
        .and_then(|k| Target::parse(k).ok())
        .filter(|t| matches!(t, Target::Page(_) | Target::Entity(_)))
    else {
        return Ok(Inverse::Skip(
            "no inverse for this deletion's target yet".into(),
        ));
    };
    // The undeletion is made from the ACL as it stands and written over it, and puts a page
    // back at its title, which nobody takes meanwhile.
    crate::acl::lock(store, cx, tenant, &target)
        .await
        .map_err(store_err)?;
    let Some((latest_offset, _)) = store.latest_for_key(cx, r.partition, &target.key()).await?
    else {
        return Ok(Inverse::Skip("the key has no record".into()));
    };
    if changed_since(store, cx, r, latest_offset, reverts, revert_job).await? {
        return Ok(Inverse::Skip("changed since the job".into()));
    }
    let Some(mut acl) = crate::acl::current(cx, tenant, &target)
        .await
        .map_err(store_err)?
        .filter(|a| a.read_kind == Some(ReadKind::Moderation))
    else {
        return Ok(Inverse::Skip("not deleted any more".into()));
    };
    // As `action=undelete` tests it (09 §5.3): the deleted target must be one the person
    // can read, and an entity's deletion group one they read in.
    let chain = match &target {
        Target::Page(id) => {
            triplespace_projections::acl_read::page_chain(client, tenant, *id).await
        }
        Target::Entity(id) => {
            triplespace_projections::acl_read::held_entity_chain(client, tenant, id).await
        }
        _ => Ok(Vec::new()),
    }
    .map_err(store_err)?;
    let at = scatter_actors::time::Timestamp(now);
    let outside_group = matches!(target, Target::Entity(_))
        && !acl
            .restrictions
            .get(READ)
            .and_then(|x| x.group.as_deref())
            .is_some_and(|g| who.reads_in(g));
    if outside_group
        || scatter_actors::acl::read_decision(who, &chain, at)
            == scatter_actors::acl::ReadDecision::Absent
    {
        return Ok(Inverse::Skip(
            "undeleting is for those who can read what was deleted".into(),
        ));
    }
    if let Some(why) =
        crate::authority::lacks_on(client, tenant, who, &target, "undelete", now).await?
    {
        return Ok(Inverse::Skip(format!("undeleting {why}")));
    }
    if let Target::Page(page_id) = &target {
        let name =
            queries::pages::name_of(client, tenant, i64::try_from(*page_id).map_err(store_err)?)
                .await
                .map_err(store_err)?;
        if let Some((ns, title)) = name
            && title_taken(client, tenant, ns, &title, *page_id).await?
        {
            return Ok(Inverse::Skip("the page's title is taken".into()));
        }
    }
    acl.restrictions.remove(READ);
    acl.read_kind = None;
    acl.talk = false;
    if let Some(c) = acl.confidential.take() {
        acl.restrictions.insert(READ.into(), c);
        acl.read_kind = Some(ReadKind::Confidential);
        acl.talk = std::mem::take(&mut acl.confidential_talk);
    }
    let acl = (!acl.restrictions.is_empty()).then(|| Box::new(acl));
    Ok(Inverse::Undelete(target, acl))
}
