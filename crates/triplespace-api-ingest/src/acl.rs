//! The one writer of ACL records (0023 §3; 0016 §4; 0056 §4; 09 §4.3, §4.5): protection,
//! deletion, hiding and suppression, and their undoing, shared by the Action API's
//! moderation modules, `/acl` and the CLI.
//!
//! [`write()`] appends a `scatter:v0/acl` record keyed by the target key, with the reason in
//! the comment part, to the partition the target belongs in (the tenant `log`, its
//! `config` for graphs and the tenant, the instance `log` for blobs), with a log ID, since
//! every ACL record projects as a log event, and runs the inline projections in the
//! caller's unit of work. `None` retires the target's ACL. What a `read` restriction hides
//! leaves the update stream there too (`withdraw`), and does not wait for the stream's
//! worker.
//!
//! **Who may write it.** The right [`Acl::required_right`] names for the new ACL, and for
//! the ACL it replaces or retires, so that undoing a suppression needs what doing it
//! needed. A confidential `read` restriction may name only a group the writer is in
//! (0056 §4).
//!
//! **What it is written over.** A record is the target's whole ACL, so a writer that changed
//! a part of the one it read says which that was ([`AclWrite::over`]); [`write()`] takes the
//! lock of the target's partition, reads again and refuses where another was written since
//! (0023 A29). One that holds the unit of work already reads under that lock
//! ([`current_to_write`]). A page's ACL is written under the lock of `pages` as well
//! ([`lock()`]).
//!
//! **A suppression is marked** `suppress: true` in the record's attestation map: the ACL
//! written, or for a retirement the one retired, restricts to the tenant's suppression
//! group. The writer resolves that group from settings; the projections that draw the
//! suppressed bit and the `suppress/…` log events read the mark instead.
//!
//! **A reserved title** (09 §4.8): [`AclWrite::reserve`] takes a page ID from the
//! sequence for a title that has no page, and the ACL, keyed by that ID, carries the
//! namespace and title, so a `create` there takes the ID.

use scatter_actors::acl::ReservedTitle;
use scatter_actors::evaluate::Effective;
use scatter_actors::{Acl, AclPartition, Target, Timestamp};
use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_ingest::write::append_projected;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log::store::Draft;
use scatter_projection::{Budget, Pipeline};
use triplespace_projections::PgCx;
use triplespace_projections::actors::payload;
use triplespace_projections::common::Partitions;
use triplespace_projections::{acl_read, queries};

use crate::PgIngest;

/// Why an ACL write was refused. The caller rolls back.
#[derive(Debug, thiserror::Error)]
pub enum AclWriteError {
    /// The writer lacks the right the ACL needs.
    #[error("this needs the \"{0}\" right")]
    Denied(&'static str),
    /// The ACL is malformed.
    #[error("{0}")]
    Invalid(String),
    /// A confidential restriction names a group the writer is not in, or the write changes
    /// or lifts one whose group the writer is not in (09 §4.5; 0056 A18).
    #[error("a confidential restriction may be set, changed or lifted only by a member of `{0}`")]
    LockedOut(String),
    /// The tenancy policy does not allow the confidential restriction
    /// (`security.restrictions`, 0056 §11): `ts-policy`.
    #[error("{0}")]
    Policy(String),
    /// There is no ACL to retire.
    #[error("{0} has no ACL")]
    NothingToRetire(String),
    /// The target's ACL is no longer the one the new one was made from ([`Over::Read`]).
    #[error("the restrictions of {0} were changed meanwhile")]
    Changed(String),
    /// A page or another reservation has taken the title to be reserved
    /// ([`AclWrite::reserve`]; 09 §4.8; 0023 A33), or the one an undeleted page comes back
    /// to (09 §6.2), since the writer read that it was free.
    #[error("the title was taken meanwhile")]
    TitleTaken,
    /// The store refused.
    #[error("store: {0}")]
    Store(String),
}

fn store_err(e: impl std::fmt::Display) -> AclWriteError {
    AclWriteError::Store(e.to_string())
}

/// What a new ACL is written over. An ACL record is the target's whole ACL, so one made
/// from the ACL its writer read, a part hidden beside those hidden already, a deletion
/// that keeps the confidential group, an undeletion that puts that group back, would lift
/// whatever another writer had restricted since.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Over {
    /// Whatever stands: the new ACL is whole in itself, or was made from the one read
    /// under the partition's lock ([`current_to_write`]).
    #[default]
    Any,
    /// The ACL the writer read, or none. Another by the time of the write refuses it
    /// ([`AclWriteError::Changed`]; 0126 A67).
    Read(Option<Box<Acl>>),
}

/// One ACL write.
#[derive(Debug, Clone)]
pub struct AclWrite {
    /// The target.
    pub target: Target,
    /// The new ACL, or `None` to retire the current one.
    pub acl: Option<Acl>,
    /// What it is written over.
    pub over: Over,
    /// The reason, for the comment part.
    pub reason: String,
    /// The tenant's suppression group, `moderation.suppress_group`.
    pub suppress_group: String,
    /// Reserve this title under a new page ID (create-protection): `target` and the
    /// ACL's target are replaced by `acl:page:{new ID}`.
    pub reserve: Option<ReservedTitle>,
    /// The namespaces and sets enclosing the target, against which a scoped group's
    /// rights are tested (09 §3.4); empty counts unscoped rights only.
    pub enclosing: Vec<Target>,
    /// The job whose run writes the record (a batch, 0104 §1; a revert, 0104 §3).
    pub job: Option<u64>,
}

/// The target's current ACL.
pub async fn current(cx: &PgCx, tenant: &str, target: &Target) -> Result<Option<Acl>, String> {
    Ok(
        triplespace_projections::acl_read::current(cx, tenant, std::slice::from_ref(target))
            .await?
            .pop(),
    )
}

/// The namespaces and sets enclosing a target, for a writer whose rights some scoped group
/// grants (09 §3.4), which [`AclWrite::enclosing`] takes; nothing for anyone else, whose
/// rights hold everywhere or nowhere. A record's are those of the page it was written to.
/// Every writer that acts for a person asks here, a request and a job alike, so that a job
/// may write what the same act may when it is made by itself (0104 A24, A27).
///
/// # Errors
///
/// The database's, as text.
pub async fn enclosing<C: Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    target: &Target,
) -> Result<Vec<Target>, String> {
    if who.scoped.is_empty() {
        return Ok(Vec::new());
    }
    match target {
        Target::Page(id) => acl_read::page_scope(client, tenant, *id).await,
        Target::Entity(id) => acl_read::entity_scope(client, tenant, id).await,
        Target::Namespace(_) | Target::Set(_) => Ok(vec![target.clone()]),
        Target::Record { partition, offset } => {
            let page = queries::activity::page_of_record(client, *partition, *offset)
                .await
                .map_err(|e| e.to_string())?;
            match page {
                Some(page) => acl_read::page_scope(client, tenant, page).await,
                None => Ok(Vec::new()),
            }
        }
        _ => Ok(Vec::new()),
    }
}

/// Where a target's ACL records are.
async fn partition_of(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    target: &Target,
) -> Result<u64, String> {
    let (owner, graph) = match target.partition() {
        AclPartition::TenantLog => (tenant, "log"),
        AclPartition::TenantConfig => (tenant, "config"),
        AclPartition::InstanceLog => ("", "log"),
    };
    store
        .partition(cx, owner, graph)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no `{graph}` partition for `{owner}`"))
}

/// Takes the locks an ACL of `target` is written under: the partition its records are in,
/// and for a page the tenant's `pages` after it (03 §9.10). A page's ACL frees its title or
/// takes it, and so does what is written to `pages`; each is dated by its own unit of work
/// (03 §2.1), so the two must not run at once, or a page made at the title of one that is
/// being deleted would be dated before the deletion, and no rebuild could make it.
///
/// [`write()`] and [`current_to_write`] take them. A unit of work that appends anything
/// before it writes the ACL calls this first, since its first append dates all of it.
///
/// # Errors
///
/// The database's, or a target whose partition does not exist.
pub async fn lock(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    target: &Target,
) -> Result<u64, String> {
    let partition = partition_of(store, cx, tenant, target).await?;
    let pages = match target {
        Target::Page(_) => store
            .partition(cx, tenant, "pages")
            .await
            .map_err(|e| e.to_string())?,
        _ => None,
    };
    for p in [Some(partition), pages].into_iter().flatten() {
        store
            .lock_partition(cx, p)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(partition)
}

/// The target's current ACL, for a writer that makes the new one from it in this unit of
/// work: under the locks an ACL is written under ([`lock()`]), so that no other ACL of the
/// target is written before the unit commits.
///
/// # Errors
///
/// The database's, or a target whose partition does not exist.
pub async fn current_to_write(
    store: &PgIngest,
    cx: &mut PgCx,
    tenant: &str,
    target: &Target,
) -> Result<Option<Acl>, String> {
    lock(store, cx, tenant, target).await?;
    current(cx, tenant, target).await
}

/// Writes or retires an ACL (see the module documentation), and returns the record.
#[allow(clippy::too_many_arguments)]
///
/// # Errors
///
/// An [`AclWriteError`]; the caller rolls back.
#[allow(clippy::too_many_lines)]
pub async fn write(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    actor: &str,
    who: &Effective,
    mut w: AclWrite,
    now: u64,
) -> Result<Record, AclWriteError> {
    // A reservation and a new set draw their ID under the locks (0035 §4, A20).
    if w.reserve.is_some() || w.target == Target::Set(0) {
        lock(store, cx, tenant, &w.target)
            .await
            .map_err(AclWriteError::Store)?;
    }
    let mut reserved = None;
    if let Some(r) = w.reserve.take() {
        let Some(acl) = w.acl.as_mut() else {
            return Err(AclWriteError::Invalid(
                "a reserved title needs an ACL".into(),
            ));
        };
        let id = store
            .next_id(cx, tenant, &Sequence::Page)
            .await
            .map_err(store_err)?;
        w.target = Target::Page(id);
        acl.target = w.target.clone();
        let ns = i32::try_from(r.namespace).map_err(store_err)?;
        reserved = Some((ns, r.title.clone(), id));
        acl.reserved = Some(r);
    }
    // A new set takes its ID from the page-ID sequence, as a reservation does (09 §4.7).
    if w.target == Target::Set(0) {
        let id = store
            .next_id(cx, tenant, &Sequence::Page)
            .await
            .map_err(store_err)?;
        w.target = Target::Set(id);
        if let Some(acl) = w.acl.as_mut() {
            acl.target = w.target.clone();
        }
    }
    let partition = lock(store, cx, tenant, &w.target)
        .await
        .map_err(AclWriteError::Store)?;
    let existing = current(cx, tenant, &w.target)
        .await
        .map_err(AclWriteError::Store)?;
    if let Over::Read(read) = &w.over
        && read.as_deref() != existing.as_ref()
    {
        return Err(AclWriteError::Changed(w.target.key()));
    }
    let mut rights = Vec::new();
    if let Some(acl) = &w.acl {
        if acl.target != w.target {
            return Err(AclWriteError::Invalid(format!(
                "the ACL names {} under {}",
                acl.target, w.target
            )));
        }
        acl.validate()
            .map_err(|e| AclWriteError::Invalid(e.to_string()))?;
        rights.push(acl.required_right(&w.suppress_group));
    }
    check_confidential(cx, existing.as_ref(), &w, who).await?;
    match &existing {
        Some(old) => rights.push(old.required_right(&w.suppress_group)),
        None if w.acl.is_none() => {
            return Err(AclWriteError::NothingToRetire(w.target.key()));
        }
        None => {}
    }
    if let Some(r) = rights.into_iter().find(|r| !who.holds_on(r, &w.enclosing)) {
        return Err(AclWriteError::Denied(r));
    }

    let suppressed = w
        .acl
        .as_ref()
        .or(existing.as_ref())
        .is_some_and(|a| a.required_right(&w.suppress_group) == "suppressrevision");
    let content = match &w.acl {
        Some(acl) => Value::from_json(&serde_json::to_value(acl).map_err(store_err)?),
        None => Value::Null,
    };
    let logid = store
        .next_id(cx, tenant, &Sequence::Log)
        .await
        .map_err(store_err)?;
    let draft = Draft {
        appended_at: now,
        payload_type: payload::ACL.into(),
        key: Some(w.target.key()),
        revid: None,
        logid: Some(logid),
        page_id: None,
        body: Body::core(
            &content,
            &Value::text(&w.reason),
            &Value::map({
                let mut pairs = vec![(Value::text("actor"), Value::text(actor))];
                if let Some(j) = w.job {
                    pairs.push((Value::text("job"), Value::Int(i128::from(j))));
                }
                if suppressed {
                    pairs.push((Value::text("suppress"), Value::Bool(true)));
                }
                pairs
            }),
        )
        .map_err(store_err)?,
    };
    let (record, _) = append_projected(store, pipeline, cx, partition, draft, Budget::NONE)
        .await
        .map_err(|e| {
            // The index of live titles, which a page that comes back is in again.
            if e.to_string().contains("page_title") {
                AclWriteError::TitleTaken
            } else {
                store_err(e)
            }
        })?;
    // The reservation holds its title from here, or is not written. The log would otherwise
    // keep one that never held it, which a rebuild may meet before the page that did, by the
    // times of the two records, and could then not make that page (03 §6.1).
    if let Some((ns, title, id)) = &reserved
        && acl_read::reservation(cx, tenant, *ns, title)
            .await
            .map_err(AclWriteError::Store)?
            != Some(*id)
    {
        return Err(AclWriteError::TitleTaken);
    }
    withdraw(cx).await.map_err(AclWriteError::Store)?;
    Ok(record)
}

/// Takes what the `read` restrictions applied in this unit of work have hidden out of the
/// update stream ([`PgCx::leaves_stream`]), in the same unit of work (02 §6.3; 03 §9.10;
/// 0126 A51), as an erasure takes what it erased. [`write`] calls it for what a restriction
/// changes in the appending transaction, and the commit of a composition for what the
/// restriction changes there: a cluster, and so the body its members share (03 §6.2). Both
/// are over before the writer is answered.
///
/// The work the hiding's dispatch queued stays: the worker then brings the stream to what
/// is public, a target of an inverse rule or a member of a cluster that is not hidden
/// itself among it.
///
/// # Errors
///
/// The database's, as text; the caller rolls back.
pub(crate) async fn withdraw(cx: &mut PgCx) -> Result<(), String> {
    for (tenant, ids) in cx.take_leaving() {
        // More entities than a fill records in one unit of work, a large set's members: a
        // new epoch in place of a delta for each.
        if ids.len() > usize::try_from(triplespace_rdf::updates::FILL_BATCH).unwrap_or(0) {
            triplespace_projections::rdf_work::refill(cx, &tenant).await?;
        } else {
            let ids: Vec<String> = ids.into_iter().collect();
            triplespace_rdf::updates::erased(cx, &tenant, &ids).await?;
        }
    }
    Ok(())
}

/// The rules for a confidential restriction (09 §4.5; 0056 §11, A18): only its group's
/// members may set, change or lift one, and one this write sets or changes must be one
/// the instance's tenancy policy allows; one it keeps as it was is not re-examined.
async fn check_confidential(
    cx: &PgCx,
    existing: Option<&Acl>,
    w: &AclWrite,
    who: &Effective,
) -> Result<(), AclWriteError> {
    scatter_actors::check_lock_out_change(existing, w.acl.as_ref(), who).map_err(|e| match e {
        scatter_actors::AclError::LockedOut(g) => AclWriteError::LockedOut(g),
        other => AclWriteError::Invalid(other.to_string()),
    })?;
    let new_confidential = w.acl.as_ref().and_then(Acl::confidential_read);
    if new_confidential.is_some() && new_confidential != existing.and_then(Acl::confidential_read) {
        let switches = triplespace_projections::tenants::tenancy(cx.conn())
            .await
            .map_err(store_err)?;
        let policy = scatter_actors::TenancyPolicy {
            preset: None,
            switches,
        };
        policy
            .check_restriction(&w.target)
            .map_err(|e| AclWriteError::Policy(e.to_string()))?;
    }
    Ok(())
}

/// The person as an ACL write sees them when it displaces a redirect: the deletion of a
/// one-revision redirect that points at the page moving onto its title is a write
/// `delete-redirect` allows (10 §2.5), so for that write a holder of it passes the test of
/// `delete`. The caller has established that the redirect is such a one.
#[must_use]
pub fn displacing(who: &Effective) -> Effective {
    let mut who = who.clone();
    if who.holds("delete-redirect") {
        who.permissions.insert("delete".into());
    }
    who
}

/// Whether a deletion (a moderation `read` restriction) is in force on the ACL at `now`.
#[must_use]
pub fn deletes(acl: &Acl, now: u64) -> bool {
    acl.restriction_at(scatter_actors::acl::READ, Timestamp(now))
        .is_some()
        && acl.read_kind == Some(scatter_actors::ReadKind::Moderation)
}
