//! Writing an erasure (01 §5; 0006 §7, A38): the `erase` record appended to its targets'
//! partition, the targets' parts rewritten as `[null, leaf]` in the same unit of work, and
//! the views brought to what a rebuild would derive from them
//! ([`triplespace_projections::erasure::rederive`]).
//!
//! [`erase`] is the erase route's: the revisions of a tenant's `local` and `pages`
//! partitions, by offset, checked first ([`check`]). A change set loses any of its three
//! parts, all of them where none are named. A page record loses its `text`, `comment` or
//! `attestation`, those three where none are named, but not its `content`, the operation
//! that sets its title and model ([`triplespace_projections::erasure`]). A thread record,
//! which is in `pages` too, loses its `text` or `comment`, and its `attestation` unless
//! that holds what the server minted for the thread (14 §1.5; 0019 A43): a post's text
//! goes and the post keeps its place. An upload record, a file version, which is in
//! `pages` too, loses any of its three parts, all of them where none are named: its
//! `content` is the version's hash, not an operation, and erasing it takes the version's
//! bytes out of the views (12 §5.2; 0039 A23). [`erase_subject`] takes every revision of
//! an entity or a page, a file page's versions with it, or every record of a thread,
//! whose shell stays unless `content` is named
//! with the rest, which takes the thread whole (0006 A64). `append_erase` is the mechanism
//! alone, for a caller that erases its own kind of record and keeps its own views, as
//! unlinking an account does with its binding (`crate::accounts`).
//!
//! [`erase_mirror`] is an operator's takedown of a mirrored entity (01 §5.4; 0006 A66):
//! every record under its key in the provider's mirror partition, whole, and a `hold` on
//! the key, so that no sync writes it again until [`release_mirror`] lifts the hold.

use scatter_ingest::write::append_projected;
use scatter_log::body::{ATTESTATION, Body, COMMENT, CONTENT};
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log::store::{Draft, StoreError};
use scatter_projection::{Budget, Pipeline};
use scatter_threads::{PAYLOAD_THREAD, ThreadOp};
use scatter_wikibase_model::id::EntityId;
use triplespace_accounts::logins::PAYLOAD_LOGIN;
use triplespace_accounts::password::PAYLOAD_BINDING;
use triplespace_projections::PgCx;
use triplespace_projections::common::{
    PAYLOAD_CHANGESET, header_key_for, partition_info, partition_of,
};
use triplespace_projections::erasure::{
    Erase, PAYLOAD, REASONS, Rederived, Targets, clear_page, clear_thread, current_page_revision,
    part_index, reached, rederive, rederive_mirror,
};
use triplespace_projections::threads;

use crate::PgIngest;

/// The reason classes that may take a file version's bytes (12 §5.2; 0016 §6; 0039 A25):
/// the instance's own, `operational`, is reclamation's.
const BYTES_REASONS: [&str; 2] = ["legal", "privacy"];

/// The records at `offsets`, each of which must be a revision: in `pages` a page, thread
/// or upload record, elsewhere a change set.
async fn revisions(
    cx: &PgCx,
    partition: u64,
    pages: bool,
    offsets: &[u64],
) -> Result<Vec<(u64, Record)>, EraseError> {
    let mut records = Vec::with_capacity(offsets.len());
    for &offset in offsets {
        let slot = match scatter_log_postgres::log::read(cx, partition, offset).await {
            Ok(s) => s,
            Err(StoreError::NoOffset { .. } | StoreError::Compacted { .. }) => {
                return Err(EraseError::NoRecord(offset));
            }
            Err(e) => return Err(store_error(e)),
        };
        let Some(record) = slot.record() else {
            return Err(EraseError::NoRecord(offset));
        };
        let payload = record.header().payload_type.as_str();
        let revision = if pages {
            payload == scatter_pages::PAYLOAD_PAGE || payload == PAYLOAD_THREAD || payload == UPLOAD
        } else {
            payload == PAYLOAD_CHANGESET
        };
        if !revision {
            return Err(EraseError::NotRevision(offset));
        }
        records.push((offset, record.clone()));
    }
    Ok(records)
}

/// A version's bytes go for a reason class that may take them (12 §5.2): an erasure of
/// an upload record's content for any other is refused.
fn bytes_reason(parts: &[usize], reason: &str) -> Result<(), EraseError> {
    if parts.contains(&CONTENT) && !BYTES_REASONS.contains(&reason) {
        return Err(EraseError::Reason(reason.to_owned()));
    }
    Ok(())
}

/// An upload record's payload type: a file version, a revision of its file page.
const UPLOAD: &str = triplespace_projections::files::PAYLOAD;

/// Why an erasure was refused, or failed.
#[derive(Debug, thiserror::Error)]
pub enum EraseError {
    /// The partition is not one of the tenant's that the route reaches.
    #[error("the erase route reaches the revisions of the tenant's local and pages partitions")]
    Partition,
    /// No record is at the offset, or it was compacted away.
    #[error("no record is at offset {0}")]
    NoRecord(u64),
    /// The record is not a revision.
    #[error("the record at offset {0} is not a revision of a page or an entity")]
    NotRevision(u64),
    /// The text of a page's latest revision, which the page is drawn from.
    #[error("the record at offset {0} is its page's latest revision; edit the page, then erase")]
    CurrentRevision(u64),
    /// A page record's content: the operation that sets its title and model.
    #[error(
        "the content of the page record at offset {0} sets its title and model; erase its text"
    )]
    Structural(u64),
    /// A thread record's attestation, where it holds what the server minted for the
    /// thread: its title, or the talk page it is on (14 §1.5).
    #[error(
        "the attestation of the thread record at offset {0} holds its thread's title or talk page; hide its author instead"
    )]
    Minted(u64),
    /// A thread's content, by subject, without the rest of it: the thread would be gone
    /// and what its posts said would stay in the log.
    #[error(
        "a thread's content goes only with its text, comment and attestation, so that the thread is gone; name all four, or name no parts and its shell stays"
    )]
    ThreadContent,
    /// A part this payload does not have.
    #[error("this record has no part named {0}")]
    Part(String),
    /// A reason class that is not one.
    #[error(
        "no reason class is named {0}; the classes are legal, privacy, upstream and operational, and those the site setting `erasure.reasons` adds"
    )]
    Reason(String),
    /// A key target given to the route that erases by offset: erasing by key is
    /// [`erase_subject`]'s, which finds the key's records (01 §5.2).
    #[error("this route erases by offset; an erasure by key is an erasure by subject")]
    KeyTarget,
    /// Nothing named.
    #[error("an erasure names at least one offset and one part")]
    Empty,
    /// No entity or page to erase, or none with revisions in the tenant's partitions.
    #[error("there is no such entity or page here, or it has no revisions")]
    NoSubject,
    /// A keyed entity, whose records are filed under its surrogate.
    #[error("erasing a keyed entity by subject is not supported yet")]
    Keyed,
    /// Not an entity of a provider this instance mirrors.
    #[error("`{0}` is not an entity of a provider this instance mirrors")]
    NotMirrored(String),
    /// A release of a key that is not held.
    #[error("`{0}` is not held")]
    NotHeld(String),
    /// Parts named for a takedown, which takes every part.
    #[error("a takedown of a mirrored entity takes every part of its records; name no parts")]
    MirrorParts,
    /// Some parts but not only comments and attestations, which would leave a subject
    /// standing without its content or text.
    #[error("by subject, name no parts to erase everything, or only comment and attestation")]
    SubjectParts,
    /// The store's or a projection's.
    #[error("{0}")]
    Store(String),
}

fn store_error(e: impl std::fmt::Display) -> EraseError {
    EraseError::Store(e.to_string())
}

/// What an erasure wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Erased {
    /// The `erase` record's offset in the targets' partition.
    pub offset: u64,
    /// The parts it erased, by name.
    pub parts: Vec<String>,
    /// What the views were brought to.
    pub rederived: Rederived,
}

/// The parts' indices that `erase` names: the core parts where it names none.
fn indices(erase: &Erase) -> Result<Vec<usize>, EraseError> {
    match &erase.parts {
        None => Ok(vec![CONTENT, COMMENT, ATTESTATION]),
        Some(names) => names
            .iter()
            .map(|n| part_index(n).ok_or_else(|| EraseError::Part(n.clone())))
            .collect(),
    }
}

/// The reason classes `tenant` may name (01 §5.1; 0016 §6): the four every instance has,
/// and those its `site` setting `erasure.reasons` adds, else the instance's default.
///
/// # Errors
///
/// The database's.
pub async fn reasons(cx: &PgCx, tenant: &str) -> Result<Vec<String>, EraseError> {
    let added = crate::shallow::site_value(cx.conn(), tenant, "erasure.reasons")
        .await
        .map_err(|e| EraseError::Store(e.to_string()))?;
    Ok(known_reasons(added.as_ref()))
}

/// The four built-in reason classes and those `added` lists, a JSON array of strings;
/// anything else in it is ignored.
fn known_reasons(added: Option<&serde_json::Value>) -> Vec<String> {
    let mut out: Vec<String> = REASONS.iter().map(|r| (*r).to_string()).collect();
    for r in added
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
    {
        if !out.iter().any(|o| o == r) {
            out.push(r.to_string());
        }
    }
    out
}

/// The parts a page record loses where none are named: all but its `content`.
const PAGE_PARTS: [&str; 3] = ["text", "comment", "attestation"];

/// Checks an erasure the route asks for (0006 A38), and returns the one to write: the
/// partition is the tenant's `local` or `pages`, the reason class is a known one, every
/// offset holds a revision there with the parts named (a file version's upload record
/// is one), a page record's content is not among them, and a page's latest revision
/// keeps its text. A page record's parts are written out where none were named, since an
/// `erase` that names none erases all; an erasure of upload records alone names none.
///
/// # Errors
///
/// The refusal, or the database's.
pub async fn check(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    erase: &Erase,
) -> Result<Erase, EraseError> {
    let info = partition_info(cx, partition)
        .await
        .map_err(|_| EraseError::Partition)?;
    if info.tenant != tenant || !reached(&info.name) {
        return Err(EraseError::Partition);
    }
    if !reasons(cx, tenant).await?.contains(&erase.reason) {
        return Err(EraseError::Reason(erase.reason.clone()));
    }
    if matches!(erase.targets, Targets::Key(_)) {
        return Err(EraseError::KeyTarget);
    }
    let pages = info.name == "pages";
    let offsets = erase.offsets();
    if offsets.is_empty() {
        return Err(EraseError::Empty);
    }
    let records = revisions(cx, partition, pages, &offsets).await?;
    let thread = |r: &Record| r.header().payload_type == PAYLOAD_THREAD;
    let upload = |r: &Record| r.header().payload_type == UPLOAD;
    let mut erase = erase.clone();
    if pages && erase.parts.is_none() && !records.iter().all(|(_, r)| upload(r)) {
        // A thread record loses what it holds of these, and keeps an attestation that
        // holds what the server minted.
        let held = records
            .iter()
            .filter(|(_, r)| thread(r))
            .map(|(_, r)| r.body().parts().len())
            .min();
        let minted = records.iter().any(|(_, r)| thread(r) && mints(r));
        erase.parts = Some(
            PAGE_PARTS
                .iter()
                .filter(|n| !(minted && **n == "attestation"))
                .filter(|n| held.is_none_or(|h| part_index(n).is_some_and(|p| p < h)))
                .map(|n| (*n).to_string())
                .collect(),
        );
    }
    let parts = indices(&erase)?;
    if parts.is_empty() {
        return Err(EraseError::Empty);
    }
    for (offset, record) in &records {
        let offset = *offset;
        let h = record.header();
        let held = record.body().parts().len();
        if let Some(&p) = parts.iter().find(|&&p| p >= held) {
            let name = erase
                .part_names()
                .into_iter()
                .find(|n| part_index(n) == Some(p))
                .unwrap_or_default();
            return Err(EraseError::Part(name));
        }
        if upload(record) {
            bytes_reason(&parts, &erase.reason)?;
            continue;
        }
        if pages && parts.contains(&CONTENT) {
            return Err(EraseError::Structural(offset));
        }
        if thread(record) {
            if parts.contains(&ATTESTATION) && mints(record) {
                return Err(EraseError::Minted(offset));
            }
            continue;
        }
        if pages
            && parts.contains(&scatter_pages::TEXT_PART)
            && let Some(page) = h.page_id
            && current_page_revision(cx, tenant, page, offset)
                .await
                .map_err(store_error)?
        {
            return Err(EraseError::CurrentRevision(offset));
        }
    }
    Ok(erase)
}

/// Whether a thread record's attestation holds what the server minted for the thread (14
/// §1.5): every operation's but a `post`'s and an `edit`'s, which mint nothing. Erasing it
/// would take the thread's title or its place on a talk page with it (0019 A43).
fn mints(record: &Record) -> bool {
    match threads::read_record(record) {
        Ok(Some(r)) => !matches!(r.op, ThreadOp::Post { .. } | ThreadOp::Edit { .. }),
        _ => threads::minted(record) != scatter_threads::Minted::default(),
    }
}

/// An `erase` record to append, and what it erases.
#[derive(Debug, Clone, Copy)]
pub struct Append<'a> {
    /// The targets' partition, which the `erase` record goes into.
    pub partition: u64,
    /// Its content.
    pub erase: &'a Erase,
    /// Each target's offset, with the parts erased in it.
    pub targets: &'a [(u64, Vec<usize>)],
    /// Header field 9: the page whose revisions it takes, when it takes a page's (0006 A39).
    pub page_id: Option<u64>,
    /// Its public reason, which its comment part holds.
    pub comment: Option<&'a str>,
    /// Who erases, which its attestation holds.
    pub actor: &'a str,
    /// Microseconds since the epoch.
    pub now: u64,
}

/// Appends an `erase` record and erases its targets' parts, recording the `erase` record
/// as what erased them (01 §5.2). The record carries no key, even when it names one: a
/// key's newest record is what an edit's base offset is checked against (0006 §8), which
/// an erasure must not move (0006 A39). The views are the caller's, and the caller is one
/// of this module's entry points: nothing outside it appends an `erase` record (03 §9.10).
///
/// # Errors
///
/// The store's.
// 0126 §2 (A6): private to this module.
async fn append_erase(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    a: Append<'_>,
) -> Result<u64, EraseError> {
    let d = Draft {
        appended_at: a.now,
        payload_type: PAYLOAD.into(),
        key: None,
        revid: None,
        logid: None,
        page_id: a.page_id,
        body: Body::core(
            &Value::from_json(&a.erase.to_json()),
            &a.comment.map_or(Value::Null, Value::text),
            &Value::map(vec![(Value::text("actor"), Value::text(a.actor))]),
        )
        .map_err(store_error)?,
    };
    let (record, _) = append_projected(store, pipeline, cx, a.partition, d, Budget::NONE)
        .await
        .map_err(store_error)?;
    let at = record.header().offset;
    for (offset, parts) in a.targets {
        scatter_log_postgres::log::erase_parts(cx.conn(), a.partition, *offset, parts, Some(at))
            .await
            .map_err(store_error)?;
    }
    Ok(at)
}

/// Takes the entities an erasure composed again out of the tenant's update stream, in
/// the erasure's unit of work (02 §6.3; 03 §9.10): what the stream stored of them held
/// what was erased.
async fn withdraw(cx: &PgCx, tenant: &str, rederived: &Rederived) -> Result<(), EraseError> {
    triplespace_rdf::updates::erased(cx, tenant, &rederived.recomposed)
        .await
        .map_err(EraseError::Store)?;
    // The stream's rows went after the re-derivation queued its tables (01 §5.2).
    triplespace_projections::erasure::vacuum(cx)
        .await
        .map_err(EraseError::Store)?;
    Ok(())
}

/// Erases one record whole, for the service that wrote it: an account's binding, a link
/// or a login's record, which their holder removes (03 §9.10; 0126 §2). No route's checks apply, since the
/// record is the caller's own to take; the `erase` record is appended, the record's three
/// core parts are erased, and the views are brought to what a rebuild would derive
/// ([`rederive`]), with the purges and the VACUUM an edit's erasure queues, in the
/// caller's unit of work. The row the service keeps for the record goes with it, and the
/// caller deletes nothing: a link's row of `view.account_link` in the re-derivation, and
/// a binding's of `private.binding` and a login's of `private.login` here
/// ([`triplespace_accounts::bindings::erased`], [`triplespace_accounts::logins::erased`]),
/// which is why those are erased on a connection that may write `private`.
///
/// # Errors
///
/// The store's or a projection's; the caller rolls back.
pub async fn erase_own_record(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    record: (u64, u64),
    authority: &str,
    actor: &str,
    now: u64,
) -> Result<Erased, EraseError> {
    let (partition, target) = record;
    let erase = Erase {
        targets: Targets::Offsets(vec![target]),
        parts: None,
        reason: "privacy".into(),
        authority: authority.into(),
    };
    let offset = append_erase(
        store,
        pipeline,
        cx,
        Append {
            partition,
            erase: &erase,
            targets: &[(target, vec![CONTENT, COMMENT, ATTESTATION])],
            page_id: None,
            comment: None,
            actor,
            now,
        },
    )
    .await?;
    let tenant = partition_info(&*cx, partition)
        .await
        .map_err(EraseError::Store)?
        .tenant;
    // Boxed: the re-derivation's future is large, and this one is held by every future
    // that can remove a link or a binding, which is most of the write path's.
    let rederived = Box::pin(rederive(cx, &tenant, partition, &[target], offset))
        .await
        .map_err(EraseError::Store)?;
    // The handler of `private.binding` (0126 §2): the row that pointed at the record. It
    // is asked for a binding record alone, since a link's erasure runs on a connection
    // that may not touch `private`.
    let slot = scatter_log_postgres::log::read(&*cx, partition, target)
        .await
        .map_err(store_error)?;
    let kind = slot.record().map(|r| r.header().payload_type.clone());
    if kind.as_deref() == Some(PAYLOAD_BINDING) {
        triplespace_accounts::bindings::erased(cx.conn(), partition, target)
            .await
            .map_err(store_error)?;
    }
    // And of `private.login` (0089 A9): the row goes with the newest record of its login.
    if kind.as_deref() == Some(PAYLOAD_LOGIN) {
        triplespace_accounts::logins::erased(cx.conn(), partition, target)
            .await
            .map_err(store_error)?;
    }
    Ok(Erased {
        offset,
        parts: erase.part_names(),
        rederived,
    })
}

/// Erases what `erase` names in `partition` of `tenant`, as the erase route asks
/// ([`check`], then `append_erase`), and brings the views to what a rebuild would derive
/// ([`rederive`]), all in the caller's unit of work.
///
/// # Errors
///
/// The refusal, or the store's or a projection's error; the caller rolls back.
#[allow(clippy::too_many_arguments)]
pub async fn erase(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    erase: &Erase,
    comment: Option<&str>,
    actor: &str,
    now: u64,
) -> Result<Erased, EraseError> {
    let erase = check(cx, tenant, partition, erase).await?;
    let parts = indices(&erase)?;
    let targets: Vec<(u64, Vec<usize>)> = erase
        .offsets()
        .into_iter()
        .map(|o| (o, parts.clone()))
        .collect();
    let offset = append_erase(
        store,
        pipeline,
        cx,
        Append {
            partition,
            erase: &erase,
            targets: &targets,
            page_id: None,
            comment,
            actor,
            now,
        },
    )
    .await?;
    let rederived = rederive(cx, tenant, partition, &erase.offsets(), offset)
        .await
        .map_err(EraseError::Store)?;
    withdraw(cx, tenant, &rederived).await?;
    Ok(Erased {
        offset,
        parts: erase.part_names(),
        rederived,
    })
}

/// What an erasure by subject takes (0006 A39): every revision of one entity or page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// A local entity: every change set under its key in the tenant's `local` partition.
    Entity(EntityId),
    /// A page, by page ID: every revision of it in the tenant's `pages` partition, its
    /// first, which carries no key, included; or, for a thread, every record of it.
    Page(u64),
}

/// What an erasure by subject asks for.
#[derive(Debug, Clone)]
pub struct Asked<'a> {
    /// The parts, by name: every part where `None`; else only `comment` and `attestation`.
    pub parts: Option<Vec<String>>,
    /// The reason class.
    pub reason: String,
    /// The reference to what the erasure answers.
    pub authority: String,
    /// The public reason.
    pub comment: Option<&'a str>,
    /// Who erases.
    pub actor: &'a str,
    /// Microseconds since the epoch.
    pub now: u64,
}

/// The parts an erasure by subject may name short of every part: the history's summaries
/// and authors, which leave the entity or page standing (0006 A39).
const KEPT_STANDING: [&str; 2] = ["comment", "attestation"];

/// Erases every revision of `subject` in `tenant` (0006 A39): with no parts named, all of
/// each, so that the entity or page is gone as a rebuild would leave it; or only their
/// comments, attestations or both, which leave it standing. Appends one `erase` record,
/// naming an entity by its key and a page's revisions by offset, erases the targets, and
/// brings the views to what a rebuild would derive, in the caller's unit of work.
///
/// # Errors
///
/// The refusal, or the store's or a projection's error; the caller rolls back.
pub async fn erase_subject(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    subject: &Subject,
    asked: &Asked<'_>,
) -> Result<Erased, EraseError> {
    if !reasons(cx, tenant).await?.contains(&asked.reason) {
        return Err(EraseError::Reason(asked.reason.clone()));
    }
    // A page's rule for the parts, which a thread, found below, does not follow.
    let names = subject_parts(subject, asked.parts.as_deref());
    let graph = match subject {
        Subject::Entity(_) => "local",
        Subject::Page(_) => "pages",
    };
    let Some(partition) = partition_of(cx, tenant, graph).await.map_err(store_error)? else {
        names?;
        return Err(EraseError::NoSubject);
    };
    if let Subject::Page(page) = subject {
        let records = thread_records(cx, partition, *page).await?;
        if !records.is_empty() {
            return erase_thread(
                store, pipeline, cx, tenant, partition, *page, &records, asked,
            )
            .await;
        }
    }
    let names = names?;
    let indices: Vec<usize> = names.iter().filter_map(|n| part_index(n)).collect();
    if let Subject::Page(page) = subject
        && indices.contains(&CONTENT)
        && !BYTES_REASONS.contains(&asked.reason.as_str())
        && triplespace_projections::files::holds_bytes(cx, tenant, *page)
            .await
            .map_err(EraseError::Store)?
    {
        return Err(EraseError::Reason(asked.reason.clone()));
    }
    let (targets, how) = subject_targets(cx, tenant, partition, subject, &indices).await?;
    if targets.is_empty() {
        return Err(EraseError::NoSubject);
    }
    let page_id = match subject {
        Subject::Page(page) => Some(*page),
        Subject::Entity(_) => None,
    };
    let erase = Erase {
        targets: how,
        parts: Some(names.clone()),
        reason: asked.reason.clone(),
        authority: asked.authority.clone(),
    };
    let offset = append_erase(
        store,
        pipeline,
        cx,
        Append {
            partition,
            erase: &erase,
            targets: &targets,
            page_id,
            comment: asked.comment,
            actor: asked.actor,
            now: asked.now,
        },
    )
    .await?;
    let offsets: Vec<u64> = targets.iter().map(|(o, _)| *o).collect();
    let rederived = rederive(cx, tenant, partition, &offsets, offset)
        .await
        .map_err(EraseError::Store)?;
    withdraw(cx, tenant, &rederived).await?;
    if let Some(page) = page_id
        && indices.contains(&CONTENT)
    {
        clear_page(cx, tenant, page)
            .await
            .map_err(EraseError::Store)?;
    }
    Ok(Erased {
        offset,
        parts: names,
        rederived,
    })
}

/// The mirror partition that holds `id`, a foreign entity of a registered provider, with
/// the entity's key there.
async fn mirror_of(
    cx: &PgCx,
    registry: &scatter_providers::Registry,
    id: &EntityId,
) -> Result<(u64, String), EraseError> {
    if triplespace_projections::erasure::keyed(id) {
        return Err(EraseError::Keyed);
    }
    let not_mirrored = || EraseError::NotMirrored(id.as_str().to_string());
    let foreign = registry
        .parse_foreign_id(id.as_str())
        .map_err(|_| not_mirrored())?;
    let partition = partition_of(cx, "", &format!("mirror/{}", foreign.provider().slug))
        .await
        .map_err(store_error)?
        .ok_or_else(not_mirrored)?;
    Ok((partition, id.as_str().to_string()))
}

/// Appends a `hold` operation about `id` to its mirror partition (01 §5.4; 0006 A66), or
/// with `release` the one that lifts it. The record carries no key: it is about the key,
/// and moves no cursor. Returns its offset.
#[allow(clippy::too_many_arguments)]
async fn append_hold(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    partition: u64,
    id: &EntityId,
    release: bool,
    comment: Option<&str>,
    actor: &str,
    now: u64,
) -> Result<u64, EraseError> {
    let op = scatter_wikibase_changeset::Operation::Hold {
        id: id.clone(),
        release,
    };
    let d = Draft {
        appended_at: now,
        payload_type: PAYLOAD_CHANGESET.into(),
        key: None,
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(
            &Value::from_json(&serde_json::to_value(&op).map_err(store_error)?),
            &comment.map_or(Value::Null, Value::text),
            &Value::map(vec![(Value::text("actor"), Value::text(actor))]),
        )
        .map_err(store_error)?,
    };
    let (record, _) = append_projected(store, pipeline, cx, partition, d, Budget::NONE)
        .await
        .map_err(store_error)?;
    Ok(record.header().offset)
}

/// What a takedown of a mirrored entity wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenDown {
    /// The mirror partition.
    pub partition: u64,
    /// The erasure; `None` where the entity had no record there and only the hold was
    /// written.
    pub erased: Option<Erased>,
    /// The `hold` record's offset.
    pub hold: u64,
}

/// An operator's takedown of a mirrored entity (01 §5.4; 0006 A66): every part of every
/// record under `id`'s key in its provider's mirror partition is erased, by one `erase`
/// record that names the key, the views are brought to what a rebuild derives, for the
/// shared rows and for every tenant that overlays the entity, and a `hold` is written, so
/// that no sync writes the key until it is released ([`release_mirror`]). An entity with
/// no record there is held all the same: a takedown may come before the first sync.
/// `tenant` is the one the operator acts from, whose reason classes apply; that it is the
/// primary tenant is the caller's to check.
///
/// # Errors
///
/// The refusal, or the store's or a projection's error; the caller rolls back.
pub async fn erase_mirror(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    registry: &scatter_providers::Registry,
    tenant: &str,
    id: &EntityId,
    asked: &Asked<'_>,
) -> Result<TakenDown, EraseError> {
    if !reasons(cx, tenant).await?.contains(&asked.reason) {
        return Err(EraseError::Reason(asked.reason.clone()));
    }
    if asked.parts.is_some() {
        return Err(EraseError::MirrorParts);
    }
    let (partition, key) = mirror_of(cx, registry, id).await?;
    // Every other append waits: a sync either wrote the key before this, and its records
    // are read and erased here, or checks the hold after it.
    scatter_log_postgres::log::lock_partition(cx, partition)
        .await
        .map_err(store_error)?;
    let records = scatter_log_postgres::log::read_by_key(cx, partition, &key)
        .await
        .map_err(store_error)?;
    let targets: Vec<(u64, Vec<usize>)> = held(
        records
            .iter()
            .filter(|(_, r)| r.header().payload_type == PAYLOAD_CHANGESET)
            .map(|(o, r)| (*o, r)),
        &[CONTENT, COMMENT, ATTESTATION],
    );
    let erased = if targets.is_empty() {
        None
    } else {
        let erase = Erase {
            targets: Targets::Key(key),
            parts: None,
            reason: asked.reason.clone(),
            authority: asked.authority.clone(),
        };
        let offset = append_erase(
            store,
            pipeline,
            cx,
            Append {
                partition,
                erase: &erase,
                targets: &targets,
                page_id: None,
                comment: asked.comment,
                actor: asked.actor,
                now: asked.now,
            },
        )
        .await?;
        let offsets: Vec<u64> = targets.iter().map(|(o, _)| *o).collect();
        let rederived = rederive_mirror(cx, partition, id, &offsets, offset)
            .await
            .map_err(EraseError::Store)?;
        // The shared stream and each tenant's that showed the entity (02 §6.3), and so
        // for every shared entity the takedown composed again: a partner of its cluster
        // and a target of its rules held its content (0126 A22).
        let mut shared = vec![id.as_str().to_string()];
        for other in &rederived.recomposed {
            if !shared.contains(other) {
                shared.push(other.clone());
            }
        }
        for sid in &shared {
            triplespace_rdf::updates::erased_shared(cx, sid)
                .await
                .map_err(EraseError::Store)?;
        }
        // And a tenant's own entities that were in a cluster of the tenant's with it.
        for (tenant, ids) in &rederived.partners {
            triplespace_rdf::updates::erased(cx, tenant, ids)
                .await
                .map_err(EraseError::Store)?;
        }
        triplespace_projections::erasure::vacuum(cx)
            .await
            .map_err(EraseError::Store)?;
        Some(Erased {
            offset,
            parts: erase.part_names(),
            rederived,
        })
    };
    let hold = append_hold(
        store,
        pipeline,
        cx,
        partition,
        id,
        false,
        asked.comment,
        asked.actor,
        asked.now,
    )
    .await?;
    Ok(TakenDown {
        partition,
        erased,
        hold,
    })
}

/// Releases a held key of a mirror (01 §5.4; 0006 A66): a `hold` operation with `release`,
/// after which syncs write the entity again, at upstream's next change to it or the next
/// full sync. Nothing erased comes back by the release itself. Returns the mirror
/// partition and the record's offset.
///
/// # Errors
///
/// [`EraseError::NotHeld`] for a key that is not held; the store's or a projection's.
#[allow(clippy::too_many_arguments)]
pub async fn release_mirror(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    registry: &scatter_providers::Registry,
    id: &EntityId,
    comment: Option<&str>,
    actor: &str,
    now: u64,
) -> Result<(u64, u64), EraseError> {
    let (partition, key) = mirror_of(cx, registry, id).await?;
    scatter_log_postgres::log::lock_partition(cx, partition)
        .await
        .map_err(store_error)?;
    let held = triplespace_projections::queries::entities::held(
        &*cx,
        scatter_log_postgres::ids::partition_to_db(partition),
        std::slice::from_ref(&key),
    )
    .await
    .map_err(store_error)?;
    if held.is_empty() {
        return Err(EraseError::NotHeld(key));
    }
    let offset = append_hold(
        store, pipeline, cx, partition, id, true, comment, actor, now,
    )
    .await?;
    Ok((partition, offset))
}

/// A thread's records, in order: those under its page ID's key that are thread records of
/// that page. Empty for any other page.
async fn thread_records(
    cx: &PgCx,
    partition: u64,
    page: u64,
) -> Result<Vec<(u64, Record)>, EraseError> {
    Ok(
        scatter_log_postgres::log::read_by_key(cx, partition, &page.to_string())
            .await
            .map_err(store_error)?
            .into_iter()
            .filter(|(_, r)| {
                r.header().payload_type == PAYLOAD_THREAD && r.header().page_id == Some(page)
            })
            .collect(),
    )
}

/// The parts a thread loses by subject, which leave its shell (0019 A43): what its posts
/// said, their summaries and their authors. Its `content`, the operations that give it
/// its subject and its tree, stays.
const THREAD_PARTS: [&str; 3] = ["text", "comment", "attestation"];

/// Every part of a thread record: the parts that take the thread whole (0006 A64).
const THREAD_WHOLE: [&str; 4] = ["content", "text", "comment", "attestation"];

/// The parts an erasure of a thread by subject takes, by name: the three of
/// [`THREAD_PARTS`] where none are named, else those of them that are; or, where
/// `content` is named with all three, the four of [`THREAD_WHOLE`], and the thread is
/// gone. `content` with fewer is refused: the thread would be gone from every view while
/// the log kept what it said.
fn thread_parts(wanted: Option<&[String]>) -> Result<Vec<String>, EraseError> {
    let Some(wanted) = wanted else {
        return Ok(THREAD_PARTS.map(String::from).to_vec());
    };
    if THREAD_WHOLE.iter().all(|n| wanted.iter().any(|w| w == n))
        && wanted.iter().all(|w| THREAD_WHOLE.contains(&w.as_str()))
    {
        return Ok(THREAD_WHOLE.map(String::from).to_vec());
    }
    if let Some(bad) = wanted
        .iter()
        .find(|n| *n != "content" && !THREAD_PARTS.contains(&n.as_str()))
    {
        return Err(EraseError::Part(bad.clone()));
    }
    if wanted.is_empty() {
        return Err(EraseError::Empty);
    }
    if wanted.iter().any(|n| n == "content") {
        return Err(EraseError::ThreadContent);
    }
    Ok(THREAD_PARTS
        .iter()
        .filter(|n| wanted.iter().any(|w| w == *n))
        .map(|n| (*n).to_string())
        .collect())
}

/// Erases a thread by subject (0019 A43; 01 §5.1): the parts asked for, of every record
/// of the thread that holds them, in one `erase` record that names the records by offset
/// and the thread in its header. A record whose attestation holds what the server minted
/// keeps it ([`mints`]), so the thread keeps its title and its place; with its content it
/// is the shell that stays. Where `content` is asked for with the rest (0006 A64), every
/// record loses every part it holds, the minted attestations included, and the thread's
/// rows go with them ([`clear_thread`]): it is gone, as a page erased whole is.
#[allow(clippy::too_many_arguments)]
async fn erase_thread(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    page: u64,
    records: &[(u64, Record)],
    asked: &Asked<'_>,
) -> Result<Erased, EraseError> {
    let names = thread_parts(asked.parts.as_deref())?;
    let indices: Vec<usize> = names.iter().filter_map(|n| part_index(n)).collect();
    let whole = indices.contains(&CONTENT);
    let targets: Vec<(u64, Vec<usize>)> = records
        .iter()
        .map(|(o, r)| {
            let held = r.body().parts().len();
            let kept = !whole && mints(r);
            let parts: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&p| p < held && !(kept && p == ATTESTATION))
                .collect();
            (*o, parts)
        })
        .filter(|(_, parts)| !parts.is_empty())
        .collect();
    if targets.is_empty() {
        return Err(EraseError::NoSubject);
    }
    let offsets: Vec<u64> = targets.iter().map(|(o, _)| *o).collect();
    let erase = Erase {
        targets: Targets::Offsets(offsets.clone()),
        parts: Some(names.clone()),
        reason: asked.reason.clone(),
        authority: asked.authority.clone(),
    };
    let offset = append_erase(
        store,
        pipeline,
        cx,
        Append {
            partition,
            erase: &erase,
            targets: &targets,
            page_id: Some(page),
            comment: asked.comment,
            actor: asked.actor,
            now: asked.now,
        },
    )
    .await?;
    let mut rederived = rederive(cx, tenant, partition, &offsets, offset)
        .await
        .map_err(EraseError::Store)?;
    if whole {
        let talks = clear_thread(cx, tenant, partition, page, offset)
            .await
            .map_err(EraseError::Store)?;
        for tag in talks {
            if !rederived.tags.contains(&tag) {
                rederived.tags.push(tag);
            }
        }
    }
    Ok(Erased {
        offset,
        parts: names,
        rederived,
    })
}

/// The parts an erasure by subject takes, by name, in the payload's order: every part
/// where none are named; else those named, which must be only `comment` and
/// `attestation` short of every part.
fn subject_parts(subject: &Subject, wanted: Option<&[String]>) -> Result<Vec<String>, EraseError> {
    let every: &[&str] = match subject {
        Subject::Entity(_) => &["content", "comment", "attestation"],
        Subject::Page(_) => &["content", "text", "comment", "attestation"],
    };
    let Some(wanted) = wanted else {
        return Ok(every.iter().map(|n| (*n).to_string()).collect());
    };
    if let Some(bad) = wanted.iter().find(|n| !every.contains(&n.as_str())) {
        return Err(EraseError::Part(bad.clone()));
    }
    let chosen: Vec<String> = every
        .iter()
        .filter(|n| wanted.iter().any(|w| w == *n))
        .map(|n| (*n).to_string())
        .collect();
    if chosen.is_empty() {
        return Err(EraseError::Empty);
    }
    if chosen.len() < every.len() && chosen.iter().any(|n| !KEPT_STANDING.contains(&n.as_str())) {
        return Err(EraseError::SubjectParts);
    }
    Ok(chosen)
}

/// The records an erasure by subject takes, each with the parts of `indices` it holds,
/// and how the `erase` record names them: an entity's change sets under its key, by the
/// key; a page's revisions, from its history and its key, each checked against its header
/// since its first carries no key, by offset.
async fn subject_targets(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    subject: &Subject,
    indices: &[usize],
) -> Result<(Vec<(u64, Vec<usize>)>, Targets), EraseError> {
    match subject {
        Subject::Entity(id) => {
            if triplespace_projections::erasure::keyed(id) {
                return Err(EraseError::Keyed);
            }
            let key = header_key_for(cx, id)
                .await
                .map_err(store_error)?
                .ok_or(EraseError::NoSubject)?;
            let records = scatter_log_postgres::log::read_by_key(cx, partition, &key)
                .await
                .map_err(store_error)?;
            let targets = held(
                records
                    .iter()
                    .filter(|(_, r)| r.header().payload_type == PAYLOAD_CHANGESET)
                    .map(|(o, r)| (*o, r)),
                indices,
            );
            Ok((targets, Targets::Key(key)))
        }
        Subject::Page(page) => {
            let mut offsets: Vec<u64> =
                triplespace_projections::queries::activity::page_revisions(cx, tenant, *page)
                    .await
                    .map_err(store_error)?
                    .into_iter()
                    .filter(|r| r.partition == partition)
                    .map(|r| r.offset)
                    .collect();
            offsets.extend(
                scatter_log_postgres::log::read_by_key(cx, partition, &page.to_string())
                    .await
                    .map_err(store_error)?
                    .into_iter()
                    .map(|(o, _)| o),
            );
            offsets.sort_unstable();
            offsets.dedup();
            let mut records = Vec::new();
            for offset in offsets {
                let slot = scatter_log_postgres::log::read(cx, partition, offset)
                    .await
                    .map_err(store_error)?;
                // A file page's versions are its revisions too (12 §5.2; 0039 A23).
                if let Some(record) = slot.record()
                    && (record.header().payload_type == scatter_pages::PAYLOAD_PAGE
                        || record.header().payload_type == UPLOAD)
                    && record.header().page_id == Some(*page)
                {
                    records.push((offset, record.clone()));
                }
            }
            let targets = held(records.iter().map(|(o, r)| (*o, r)), indices);
            let offsets = targets.iter().map(|(o, _)| *o).collect();
            Ok((targets, Targets::Offsets(offsets)))
        }
    }
}

/// Each record with the parts of `indices` it holds: an imported revision whose source
/// withheld its text has no text part to erase.
fn held<'r>(
    records: impl Iterator<Item = (u64, &'r scatter_log::record::Record)>,
    indices: &[usize],
) -> Vec<(u64, Vec<usize>)> {
    records
        .map(|(o, r)| {
            let n = r.body().parts().len();
            (o, indices.iter().copied().filter(|&p| p < n).collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 01 §5.1: the four classes, and those the site adds, once each; anything that is not
    // a name is ignored.
    #[test]
    fn a_site_adds_reason_classes() {
        assert_eq!(known_reasons(None), REASONS.map(String::from).to_vec());
        let added = serde_json::json!(["retention", "legal", 7, "retention"]);
        assert_eq!(
            known_reasons(Some(&added)),
            ["legal", "privacy", "upstream", "operational", "retention"].map(String::from)
        );
    }
}
