//! Writing an erasure (01 §5; 0006 §7, A38): the `erase` record appended to its targets'
//! partition, the targets' parts rewritten as `[null, leaf]` in the same unit of work, and
//! the views brought to what a rebuild would derive from them, by the handlers the
//! registries name for an erasure ([`triplespace_projections::erasure::dispatch`];
//! 03 §9.10). Every entry point here goes through `apply` once it has appended.
//!
//! [`erase`] is the erase route's, by offset, checked first ([`check`]): the revisions of
//! a tenant's `local` and `pages` partitions, and the parts that the records of its
//! `actors`, `log` and `config` partitions may lose (03 §9.10; 0126 A29).
//! A change set loses any of its three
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
//! with the rest, which takes the thread whole (0006 A64). [`erase_own_record`] takes one
//! record whole for the service that wrote it: an account's binding, a link or a login's
//! record, which their holder removes. `append_erase` is what each of these does first,
//! and nothing outside this module appends an `erase` record.
//!
//! [`erase_mirror`] is a takedown of a mirrored entity (01 §5.4; 0006 A66; 0126 A64):
//! every record under its key in the provider's mirror partition, or in the partition of
//! one of the tenant's own entity sources, whole, and a `hold` on the key, so that
//! nothing writes it again until [`release_mirror`] lifts the hold.

use scatter_ingest::write::append_projected;
use scatter_log::body::{ATTESTATION, Body, COMMENT, CONTENT};
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log::store::{Draft, StoreError};
use scatter_projection::{Backend as _, Budget, Pipeline};
use scatter_threads::{PAYLOAD_THREAD, ThreadOp};
use scatter_wikibase_model::id::EntityId;
use triplespace_accounts::logins::PAYLOAD_LOGIN;
use triplespace_accounts::password::PAYLOAD_BINDING;
use triplespace_projections::PgCx;
use triplespace_projections::common::{
    PAYLOAD_CHANGESET, header_key_for, is_keyed, partition_info, partition_of,
};
use triplespace_projections::erasure::{
    Above, Erase, Gone, PAYLOAD, REASONS, Rederived, Targets, current_page_revision, dispatch,
    part_index, reached, rederive_mirror,
};
use triplespace_projections::gone::Stood;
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
    #[error(
        "the erase route reaches the records of this wiki's local, pages, actors, log and config partitions; a mirrored entity is taken down by its ID"
    )]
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
    /// An account's actor record, whose name leaves by vanishing alone (0010 A6).
    #[error(
        "the record at offset {0} is an account's; an account's name leaves by vanishing, not by erasure"
    )]
    Actor(u64),
    /// The attestation of a surrogate's actor record, which says which import minted it.
    #[error(
        "the attestation of the actor record at offset {0} says which import made the actor, and stands; erase its content, which holds the name or address"
    )]
    Surrogate(u64),
    /// More than the comment of a record that stands whole: a block, a membership, an ACL,
    /// a group, a signing key or another act, which a rebuild must still read.
    #[error(
        "the record at offset {0} is an act, which stands whole so that a rebuild reads who it blocked, grouped or restricted; only its comment is erased"
    )]
    Act(u64),
    /// The content of a config record the instance set on the tenant, a template or a lock.
    #[error(
        "the config record at offset {0} was set by the instance on this wiki; its content is not erased here"
    )]
    InstanceAct(u64),
    /// A config record's attestation without its content: the entry would keep its value
    /// and lose who set it and by what authority.
    #[error("the attestation of the config record at offset {0} goes only with its content")]
    Authority(u64),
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
    /// Not an entity of a provider this instance mirrors, nor of an entity source of the
    /// tenant's.
    #[error(
        "`{0}` is not an entity of a provider this instance mirrors, or of an entity source of this wiki"
    )]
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
    /// The records that lost parts with a target, or parts of a target that none named:
    /// the creation of a description page whose first upload was erased (0126 A29), the
    /// events of the log that quote an erased setting (0126 A59), and the content of a
    /// job's start that holds the reason its comment holds today (0126 A60).
    pub also: Vec<Also>,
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
/// partition is one of the tenant's that the route reaches and the reason class is a
/// known one. In `local` and `pages` every offset holds a revision with the parts named (a
/// file version's upload record is one), a page record's content is not among them, and a
/// page's latest revision keeps its text. A page record's parts are written out where
/// none were named, since an `erase` that names none erases all; an erasure of upload
/// records alone names none. In `actors`, `log` and `config` each record may lose the
/// parts 03 §9.10 says its kind may (0126 A29, A32).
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
    let acts = matches!(info.name.as_str(), "actors" | "log" | "config");
    if info.tenant != tenant || !(reached(&info.name) || acts) {
        return Err(EraseError::Partition);
    }
    if !reasons(cx, tenant).await?.contains(&erase.reason) {
        return Err(EraseError::Reason(erase.reason.clone()));
    }
    if matches!(erase.targets, Targets::Key(_)) {
        return Err(EraseError::KeyTarget);
    }
    if acts {
        return check_acts(cx, partition, erase).await;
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

/// Whether a record is a config record an erasure may take the content of: any but a
/// group's, which is an act.
fn setting(record: &Record) -> bool {
    let h = record.header();
    h.payload_type == scatter_log::registry::PAYLOAD_CONFIG
        && !h.key.as_deref().is_some_and(|k| k.starts_with("group:"))
}

/// [`check`] for the tenant's `actors`, `log` and `config` partitions, whose records
/// are accounts, acts and settings (03 §9.10; 0126 A29). An account's actor record is
/// refused: its name leaves by vanishing. A surrogate's, whose raw value no account
/// could ask to vanish, may lose its content and its comment, both where no part is
/// named, and keeps its attestation (0126 A61); the two are told apart from the record
/// ([`triplespace_projections::actors::is_surrogate`]). A config record other than a
/// group's may lose its content, and its entry then falls back to the newest record
/// that survives; one the instance set on the tenant keeps its content, and its
/// attestation goes only with its content. Every other record stands whole, a block, a
/// membership, an ACL, a group, a signing key, a job's event, and may lose its comment
/// alone; where no part is named and a target is such a record, the comment is what
/// goes. A job's event that carries rejected lines may lose its content as well (0126
/// A32): the event of the lines alone, or an older finish that held them, whose job
/// then stays closed with no counts.
async fn check_acts(cx: &PgCx, partition: u64, erase: &Erase) -> Result<Erase, EraseError> {
    use triplespace_projections::actors::is_surrogate;
    let offsets = erase.offsets();
    if offsets.is_empty() {
        return Err(EraseError::Empty);
    }
    let mut records = Vec::with_capacity(offsets.len());
    for &offset in &offsets {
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
        if record.header().payload_type == triplespace_projections::actors::payload::ACTOR
            && !is_surrogate(record)
        {
            return Err(EraseError::Actor(offset));
        }
        records.push((offset, record.clone()));
    }
    let mut erase = erase.clone();
    if erase.parts.is_none() {
        if records.iter().all(|(_, r)| is_surrogate(r)) {
            erase.parts = Some(vec!["content".to_string(), "comment".to_string()]);
        } else if !records.iter().all(|(_, r)| setting(r)) {
            erase.parts = Some(vec!["comment".to_string()]);
        }
    }
    let parts = indices(&erase)?;
    if parts.is_empty() {
        return Err(EraseError::Empty);
    }
    // No record here has a text. The fourth part of an `erase` record is its basis, which
    // no erasure takes (01 §5.1).
    if parts.contains(&scatter_pages::TEXT_PART) {
        return Err(EraseError::Part("text".into()));
    }
    for (offset, record) in &records {
        let offset = *offset;
        if is_surrogate(record) {
            if parts.contains(&ATTESTATION) {
                return Err(EraseError::Surrogate(offset));
            }
            continue;
        }
        if !setting(record) {
            // A job's event that carries rejected lines may lose its content too, and
            // nothing else stands on its attestation's absence (0126 A29, A32).
            let lines = triplespace_projections::jobs::carries_rejects(record);
            if parts
                .iter()
                .any(|p| *p != COMMENT && !(lines && *p == CONTENT))
            {
                return Err(EraseError::Act(offset));
            }
            continue;
        }
        if parts.contains(&CONTENT) && triplespace_projections::registry::instance_act(record) {
            return Err(EraseError::InstanceAct(offset));
        }
        if parts.contains(&ATTESTATION) && !parts.contains(&CONTENT) {
            return Err(EraseError::Authority(offset));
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
        Ok(None) | Err(_) => threads::minted(record) != scatter_threads::Minted::default(),
    }
}

/// An `erase` record to append, and what it erases.
#[derive(Debug, Clone, Copy)]
pub struct Append<'a> {
    /// The targets' partition, which the `erase` record goes into.
    pub partition: u64,
    /// What it says: the targets and their parts, and its basis.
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
/// as what erased them (01 §5.2). The reason class and the authority go into the record's
/// `basis` part ([`Erase::body`]; 0006 A80), which only a holder of `ts-viewerasures` is
/// given. The record carries no key, even when it names one: a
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
        body: a
            .erase
            .body(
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

/// Takes `partition` for an erasure of its records, until the unit of work ends: its lock,
/// as an append takes it, and then the right to compose it (03 §6.2, §9.10; 0126 A82).
///
/// An erasure writes the rows of the views itself, those that are composed among them, and
/// not after its commit as the edits beside it do. The edit before it may still be composed
/// when it gets the partition: that composition writes an entity's rows and then its
/// record's in the change lists, the erasure the other way round, and each would wait for
/// the other. So every entry point calls this before it writes a row, and one that comes to
/// two partitions, for both. A composition holds this right and no partition, and asks for
/// none, so what waits here is let through.
async fn hold(store: &PgIngest, cx: &mut PgCx, partition: u64) -> Result<(), EraseError> {
    scatter_log_postgres::log::lock_partition(&*cx, partition)
        .await
        .map_err(store_error)?;
    store
        .lock_composition(cx, partition)
        .await
        .map_err(store_error)
}

/// What an erasure took, which decides what its views are brought to ([`apply`]).
#[derive(Debug, Clone, Copy)]
enum Took<'a> {
    /// Records of a partition of the tenant's, an entity source's among them; and where
    /// they were every record of a page or a thread, that one, which is gone with them.
    Records(Option<Gone>),
    /// Every record of this entity in a provider's mirror, which every tenant reads.
    Mirrored(&'a EntityId),
}

/// Applies the erasure that the `erase` record at `at` of `partition` has just made of
/// the targets at `offsets`: the one path every entry point of this module takes after
/// `append_erase`, a takedown's included (03 §9.10; 0126 §2, A65). The dispatch of
/// `triplespace-projections` calls the handlers the registries name for an erasure and
/// brings the views to what a rebuild would derive, with the bumps, the purges and the
/// VACUUM that follow from what they changed ([`dispatch`]), for a takedown in a mirror
/// on every tenant that reads it ([`rederive_mirror`]). The handlers of the crates above
/// it, which it names as due, are called here, in the same unit of work; the match has no
/// catch-all arm, so a handler added to the list does not compile until this calls it:
///
/// - the update stream's ([`triplespace_rdf::updates::erased`]; 02 §6.3) takes the
///   entities composed again out of the tenant's stream, which stored what was erased; a
///   mirror's are taken out of the shared stream and of each tenant's that showed them
///   ([`triplespace_rdf::updates::erased_shared`]), and with them the entities of a
///   tenant's own that were in a cluster with one (0126 A22);
/// - the accounts service's ([`triplespace_accounts::bindings::erased`],
///   [`triplespace_accounts::logins::erased`]) delete the row of `private.binding` or of
///   `private.login` that pointed at an erased record. Each is called for a record of its
///   table's kind alone, which is why a binding or a login is erased on a connection
///   that may write `private`, and anything else on one that may not.
///
/// `tenant` is the one whose partition it is, `""` for a mirror's.
async fn apply(
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
    at: u64,
    took: Took<'_>,
) -> Result<Rederived, EraseError> {
    // Boxed: the dispatch's future is large, and this one is held by every future that
    // can remove a link or a binding, which is most of the write path's.
    let rederived = match took {
        Took::Records(gone) => Box::pin(dispatch(cx, tenant, partition, offsets, at, gone)).await,
        Took::Mirrored(id) => Box::pin(rederive_mirror(cx, partition, id, offsets, at)).await,
    }
    .map_err(EraseError::Store)?;
    for handler in &rederived.above {
        match handler {
            Above::Updates => {
                match took {
                    Took::Records(_) => {
                        triplespace_rdf::updates::erased(cx, tenant, &rederived.recomposed)
                            .await
                            .map_err(EraseError::Store)?;
                    }
                    Took::Mirrored(_) => {
                        for id in &rederived.recomposed {
                            triplespace_rdf::updates::erased_shared(cx, id)
                                .await
                                .map_err(EraseError::Store)?;
                        }
                    }
                }
                for (tenant, ids) in &rederived.partners {
                    triplespace_rdf::updates::erased(cx, tenant, ids)
                        .await
                        .map_err(EraseError::Store)?;
                }
            }
            Above::Bindings => {
                for (offset, kind) in &rederived.targets {
                    if kind == PAYLOAD_BINDING {
                        triplespace_accounts::bindings::erased(cx.conn(), partition, *offset)
                            .await
                            .map_err(store_error)?;
                    }
                }
            }
            Above::Logins => {
                for (offset, kind) in &rederived.targets {
                    if kind == PAYLOAD_LOGIN {
                        triplespace_accounts::logins::erased(cx.conn(), partition, *offset)
                            .await
                            .map_err(store_error)?;
                    }
                }
            }
        }
    }
    // What those took went after the dispatch queued its tables (01 §5.2).
    triplespace_projections::erasure::vacuum(cx)
        .await
        .map_err(EraseError::Store)?;
    Ok(rederived)
}

/// Erases one record whole, for the service that wrote it: an account's binding, a link
/// or a login's record, which their holder removes (03 §9.10; 0126 §2). No route's checks apply, since the
/// record is the caller's own to take; the `erase` record is appended, the record's three
/// core parts are erased, and the views are brought to what a rebuild would derive
/// (`apply`), with the purges and the VACUUM an edit's erasure queues, in the
/// caller's unit of work. The row the service keeps for the record goes with it, and the
/// caller deletes nothing: a link's row of `view.account_link`, a binding's of
/// `private.binding` and a login's of `private.login` are deleted by the handlers the
/// registries name for them, which is why a binding and a login are erased on a
/// connection that may write `private`.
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
    hold(store, cx, partition).await?;
    let erase = Erase {
        targets: Targets::Offsets(vec![target]),
        parts: None,
        reason: "privacy".into(),
        authority: authority.into(),
        stood: Vec::new(),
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
    let took = Took::Records(None);
    let rederived = apply(cx, &tenant, partition, &[target], offset, took).await?;
    Ok(Erased {
        offset,
        parts: erase.part_names(),
        rederived,
        also: Vec::new(),
    })
}

/// Erases what `erase` names in `partition` of `tenant`, as the erase route asks
/// ([`check`], then `append_erase`), and brings the views to what a rebuild would derive
/// (`apply`), all in the caller's unit of work.
///
/// Erasing a record of the `config` partition takes the events of the `log` partition
/// that quote it as well (`setting_events`). It holds the lock a save of the settings
/// holds, so that no save writes such an event meanwhile, and then the two partitions in
/// the order a save takes them, before anything else: what an erasure does to the
/// followers' rows comes after the `log` partition there, as it does where a follower
/// closes its day (0126 §2).
///
/// # Errors
///
/// The refusal, or the store's or a projection's error; the caller rolls back.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
    let info = partition_info(&*cx, partition)
        .await
        .map_err(|_| EraseError::Partition)?;
    let log = if info.tenant == tenant && info.name == "config" {
        crate::settings::lock(cx).await.map_err(store_error)?;
        hold(store, cx, partition).await?;
        let log = partition_of(&*cx, tenant, "log")
            .await
            .map_err(EraseError::Store)?;
        if let Some(log) = log {
            hold(store, cx, log).await?;
        }
        log
    } else {
        None
    };
    let erase = check(cx, tenant, partition, erase).await?;
    // Once it is known to be a partition of the tenant's: held already where it is `config`.
    hold(store, cx, partition).await?;
    let parts = indices(&erase)?;
    // Read before the parts are gone: what quotes them is found by what they say.
    let mut also = match log {
        Some(log) => setting_events(cx, partition, log, &erase.offsets(), &parts).await?,
        None => Vec::new(),
    };
    if info.name == "log" && parts.contains(&COMMENT) {
        also.extend(reasons_in_content(cx, partition, &erase.offsets(), &parts).await?);
    }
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
    let mut rederived = apply(
        cx,
        tenant,
        partition,
        &erase.offsets(),
        offset,
        Took::Records(None),
    )
    .await?;
    // A first upload wrote its comment into the page's creation record too (12 §3.1):
    // that record's comment goes with the version's, and its text where the text is the
    // comment (0126 A29, A36).
    if parts.contains(&COMMENT) {
        also.extend(creations(cx, tenant, partition, &erase.offsets()).await?);
    }
    for with in &also {
        let own = Erase {
            targets: Targets::Offsets(vec![with.offset]),
            parts: Some(with.parts.iter().map(|p| (*p).to_string()).collect()),
            reason: erase.reason.clone(),
            authority: erase.authority.clone(),
            stood: Vec::new(),
        };
        let targets = [(with.offset, indices(&own)?)];
        let at = append_erase(
            store,
            pipeline,
            cx,
            Append {
                partition: with.partition,
                erase: &own,
                targets: &targets,
                page_id: None,
                comment,
                actor,
                now,
            },
        )
        .await?;
        let more = apply(
            cx,
            tenant,
            with.partition,
            &[with.offset],
            at,
            Took::Records(None),
        )
        .await?;
        rederived.tags.extend(more.tags);
        rederived.recomposed.extend(more.recomposed);
        rederived.partners.extend(more.partners);
    }
    Ok(Erased {
        offset,
        parts: erase.part_names(),
        rederived,
        also,
    })
}

/// A record that loses parts with an erasure's target, by an `erase` record of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Also {
    /// Its partition: the target's, or the tenant's `log` for an event that quotes a
    /// setting.
    pub partition: u64,
    /// Its offset there.
    pub offset: u64,
    /// The parts it lost, by name.
    pub parts: Vec<&'static str>,
    /// Parts that hold the same words and stay, by name: the text of the page's latest
    /// revision, which is erased once the page is edited (01 §5.1).
    pub kept: Vec<&'static str>,
}

/// A setting's change as a `settings/change` event tells it: the setting, the value it had
/// and the value it was given.
fn changes_of(event: &Record) -> Vec<(String, serde_json::Value, serde_json::Value)> {
    let Ok(Some(content)) = event.body().content().value() else {
        return Vec::new();
    };
    let content = triplespace_projections::common::to_jsonb(&content);
    content["params"]["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some((
                c["key"].as_str()?.to_string(),
                c["old"].clone(),
                c["new"].clone(),
            ))
        })
        .collect()
}

/// The value a setting's config record holds; `None` where its content is erased, or where
/// it takes the setting back.
fn value_of(record: &Record) -> Option<serde_json::Value> {
    let content = record.body().content().value().ok()??;
    Some(triplespace_projections::common::to_jsonb(
        content.get("value")?,
    ))
}

/// The `settings/change` events of the `log` partition that quote what an erasure takes of
/// the settings at `offsets` of the `config` partition (16 §2.3).
///
/// A save writes one record for each setting it changes and then one event, at the same
/// time, with each setting's old and new value. Where the erasure takes a record's
/// content, the event of its own save loses its content, and so does every later event
/// that gives the value as the one it replaced, unless the record that stands before that
/// event's own still holds the same value, whose words those then are. An event is one
/// content part: one that changed several settings at once loses the values of all of
/// them. Where the erasure takes the record's comment, the event of its save, which holds
/// the same comment, loses it too.
///
/// A record whose content an erasure took before this took events is asked for again: its
/// value is then read from the event of its save, where that still holds it.
///
/// 0126 §2 (A59).
async fn setting_events(
    cx: &PgCx,
    config: u64,
    log: u64,
    offsets: &[u64],
    parts: &[usize],
) -> Result<Vec<Also>, EraseError> {
    let mut out: std::collections::BTreeMap<u64, Vec<&'static str>> =
        std::collections::BTreeMap::new();
    let events: Vec<(u64, Record, Vec<_>)> =
        scatter_log_postgres::log::read_by_key(cx, log, crate::settings::EVENT_KEY)
            .await
            .map_err(store_error)?
            .into_iter()
            .map(|(offset, record)| {
                let changes = changes_of(&record);
                (offset, record, changes)
            })
            .collect();
    for &offset in offsets {
        let slot = scatter_log_postgres::log::read(cx, config, offset)
            .await
            .map_err(store_error)?;
        let Some(record) = slot.record().filter(|r| setting(r)) else {
            continue;
        };
        let Some(key) = record.header().key.as_deref() else {
            continue;
        };
        let Some(name) = key.strip_prefix("site:") else {
            continue;
        };
        let saved_with = |e: &Record| e.header().appended_at == record.header().appended_at;
        let own = events.iter().find(|(_, e, _)| saved_with(e));
        if parts.contains(&COMMENT)
            && let Some((at, event, _)) = own
            && let Ok(Some(words)) = record.body().comment().value()
            && !matches!(words, Value::Null)
            && event.body().comment().value().ok().flatten() == Some(words)
        {
            let taken = out.entry(*at).or_default();
            if !taken.contains(&"comment") {
                taken.push("comment");
            }
        }
        if !parts.contains(&CONTENT) {
            continue;
        }
        let Some(value) = value_of(record).or_else(|| {
            let (_, _, changes) = own?;
            let (_, _, new) = changes.iter().find(|(k, _, _)| k == name)?;
            Some(new.clone())
        }) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let records = scatter_log_postgres::log::read_by_key(cx, config, key)
            .await
            .map_err(store_error)?;
        // What the setting was before an event's save: the newest record before that
        // save's own that has its content and keeps it.
        let before = |event: &Record| -> Option<serde_json::Value> {
            let at = records
                .iter()
                .position(|(_, r)| r.header().appended_at == event.header().appended_at)?;
            records[..at]
                .iter()
                .rev()
                .find(|(o, r)| !offsets.contains(o) && !r.body().content().is_erased())
                .and_then(|(_, r)| value_of(r))
        };
        for (at, event, changes) in &events {
            let quotes = changes.iter().any(|(k, old, new)| {
                k == name
                    && ((*new == value && saved_with(event))
                        || (*old == value && before(event).as_ref() != Some(&value)))
            });
            if quotes {
                let taken = out.entry(*at).or_default();
                if !taken.contains(&"content") {
                    taken.insert(0, "content");
                }
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|(offset, parts)| Also {
            partition: log,
            offset,
            parts,
            kept: Vec::new(),
        })
        .collect())
}

/// The starts among `offsets` of a `log` partition that hold in their content the reason
/// their job's submitter gave, as every start written before the reason was the comment
/// part does: an erasure of the comment, which is where the words are today, takes that
/// content as well, by an `erase` record of its own (0118 §6). The content is one part, so
/// the job's source, graph, mode and other parameters go with the reason, and the job is
/// shown without them.
///
/// 0126 §2 (A60).
async fn reasons_in_content(
    cx: &PgCx,
    partition: u64,
    offsets: &[u64],
    parts: &[usize],
) -> Result<Vec<Also>, EraseError> {
    let mut out = Vec::new();
    if parts.contains(&CONTENT) {
        return Ok(out);
    }
    for &offset in offsets {
        let slot = scatter_log_postgres::log::read(cx, partition, offset)
            .await
            .map_err(store_error)?;
        if slot
            .record()
            .is_some_and(triplespace_projections::jobs::reason_in_content)
        {
            out.push(Also {
                partition,
                offset,
                parts: vec!["content"],
                kept: Vec::new(),
            });
        }
    }
    Ok(out)
}

/// The creation records whose comment is the comment of a first upload among `offsets`
/// (0126 A29; 12 §3.1): for each upload record that is the first under its page's key,
/// the page record written just before it in the same request, where that record still
/// has a comment. A page created before its first upload has a comment of its own, which
/// stays. Where the upload gave no `text` the comment is the record's text as well: that
/// goes too (0126 A36), unless it is the text of the page's latest revision, which no
/// erasure takes (`ts-erase-current`) and which is then named as kept.
///
/// 0126 §2 (A35, A36).
async fn creations(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
) -> Result<Vec<Also>, EraseError> {
    let mut out: Vec<Also> = Vec::new();
    for &offset in offsets {
        let slot = scatter_log_postgres::log::read(cx, partition, offset)
            .await
            .map_err(store_error)?;
        let Some(record) = slot.record() else {
            continue;
        };
        let h = record.header();
        if h.payload_type != UPLOAD {
            continue;
        }
        let Some(key) = h.key.as_deref() else {
            continue;
        };
        let records = scatter_log_postgres::log::read_by_key(cx, partition, key)
            .await
            .map_err(store_error)?;
        if records.len() < 2 || records[1].0 != offset {
            continue;
        }
        let (before, creation) = &records[0];
        let c = creation.header();
        let comment = creation.body().comment();
        if c.payload_type != scatter_pages::PAYLOAD_PAGE
            || c.appended_at != h.appended_at
            || comment.is_erased()
            || offsets.contains(before)
            || out.iter().any(|a| a.offset == *before)
        {
            continue;
        }
        let mut also = Also {
            partition,
            offset: *before,
            parts: vec!["comment"],
            kept: Vec::new(),
        };
        let same_text = creation
            .body()
            .parts()
            .get(scatter_pages::TEXT_PART)
            .is_some_and(|text| {
                matches!(
                    (text.value(), comment.value()),
                    (Ok(Some(t)), Ok(Some(c))) if t.as_text().is_some() && t == c
                )
            });
        if same_text {
            let current = match c.page_id {
                Some(page) => current_page_revision(cx, tenant, page, *before)
                    .await
                    .map_err(store_error)?,
                None => false,
            };
            if current {
                also.kept.push("text");
            } else {
                also.parts.insert(0, "text");
            }
        }
        out.push(also);
    }
    Ok(out)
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
/// brings the views to what a rebuild would derive, in the caller's unit of work. The
/// partition is locked before the targets are read (0006 A71), so that every revision
/// before the `erase` record is one of them.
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
    // Every other append waits: an edit in progress either committed before this, and its
    // record is read and erased here, or is written after the `erase` record.
    hold(store, cx, partition).await?;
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
    // Where it stands, before it is gone: what was hidden there stays hidden (0126 A83).
    let stood = if indices.contains(&CONTENT) {
        match subject {
            // Its talk page's title goes with it, and the threads there stay (0126 A85).
            Subject::Page(page) => match Stood::of_page(&*cx, tenant, *page).await {
                Ok(stood) => Stood::of_talk(&*cx, tenant, *page)
                    .await
                    .map(|talk| stood.into_iter().chain(talk).collect()),
                Err(e) => Err(e),
            },
            Subject::Entity(id) => Stood::of_entity(&*cx, tenant, id.as_str())
                .await
                .map(|s| vec![s]),
        }
        .map_err(EraseError::Store)?
    } else {
        Vec::new()
    };
    let erase = Erase {
        targets: how,
        parts: Some(names.clone()),
        reason: asked.reason.clone(),
        authority: asked.authority.clone(),
        stood,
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
    // A page whose every record lost its content is gone with them (0006 A39).
    let gone = page_id
        .filter(|_| indices.contains(&CONTENT))
        .map(Gone::Page);
    let took = Took::Records(gone);
    let rederived = apply(cx, tenant, partition, &offsets, offset, took).await?;
    Ok(Erased {
        offset,
        parts: names,
        rederived,
        also: Vec::new(),
    })
}

/// Where a mirrored entity's records are ([`mirror_of`]).
struct Mirror {
    /// Whose partition it is: `""` for a provider's mirror, which is the instance's, and
    /// the tenant for one of its entity sources (0078 §4).
    owner: String,
    partition: u64,
    /// The entity's key there, its ID.
    key: String,
}

/// The partition that mirrors `id`, by `registry`, the table of names of `tenant`
/// (0078 §3): the mirror of a registered provider, or the partition of the tenant's own
/// entity source, which another tenant of the instance does not have (0126 A64). A keyed
/// entity, whose records are filed under its surrogate, is refused.
async fn mirror_of(
    cx: &PgCx,
    registry: &scatter_providers::Registry,
    tenant: &str,
    id: &EntityId,
) -> Result<Mirror, EraseError> {
    if is_keyed(id) {
        return Err(EraseError::Keyed);
    }
    let not_mirrored = || EraseError::NotMirrored(id.as_str().to_string());
    let foreign = registry
        .parse_foreign_id(id.as_str())
        .map_err(|_| not_mirrored())?;
    let provider = foreign.provider();
    let (owner, name) = if provider.source {
        (tenant, format!("source/{}", provider.slug))
    } else {
        ("", format!("mirror/{}", provider.slug))
    };
    let partition = partition_of(cx, owner, &name)
        .await
        .map_err(store_error)?
        .ok_or_else(not_mirrored)?;
    Ok(Mirror {
        owner: owner.to_string(),
        partition,
        key: id.as_str().to_string(),
    })
}

/// Appends a `hold` operation about `id` to the partition that mirrors it (01 §5.4; 0006
/// A66), or with `release` the one that lifts it. The record carries no key: it is about the key,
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
    /// The partition that mirrors it.
    pub partition: u64,
    /// The erasure; `None` where the entity had no record there and only the hold was
    /// written.
    pub erased: Option<Erased>,
    /// The `hold` record's offset.
    pub hold: u64,
}

/// A takedown of a mirrored entity (01 §5.4; 0006 A66; 0126 A64): every part of every
/// record under `id`'s key in the partition that mirrors it is erased, by one `erase`
/// record that names the key, the views are brought to what a rebuild derives, and a
/// `hold` is written, so that nothing writes the key until it is released
/// ([`release_mirror`]). The partition is that of `id`'s registered provider, whose rows
/// are shared, so the views are those of every tenant that overlays the entity; or, for
/// an item of an entity source of `tenant`'s own, that source's, and the views are the
/// tenant's. An entity with no record there is held all the same: a takedown may come
/// before the first sync. `tenant` is the one the takedown is asked at, whose reason
/// classes apply and whose table of names `registry` is; that a provider's is asked at
/// the primary tenant is the caller's to check.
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
    let Mirror {
        owner,
        partition,
        key,
    } = mirror_of(cx, registry, tenant, id).await?;
    // Every other append waits: a sync either wrote the key before this, and its records
    // are read and erased here, or checks the hold after it.
    hold(store, cx, partition).await?;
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
            stood: vec![
                Stood::of_entity(&*cx, &owner, id.as_str())
                    .await
                    .map_err(EraseError::Store)?,
            ],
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
        // A source's rows are its tenant's alone, as its `local` partition's are.
        let took = if owner.is_empty() {
            Took::Mirrored(id)
        } else {
            Took::Records(None)
        };
        let rederived = apply(cx, &owner, partition, &offsets, offset, took).await?;
        Some(Erased {
            offset,
            parts: erase.part_names(),
            rederived,
            also: Vec::new(),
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
    // What the provider's or the source's follower refused today can quote the entity,
    // whether or not the partition held it (0126 §2): the row's rejects go, last, since a
    // batch that is being written holds the partition when it comes to the row.
    let mirror = partition_info(&*cx, partition)
        .await
        .map_err(EraseError::Store)?
        .name;
    if let Some((_, followed)) = mirror.split_once('/') {
        triplespace_projections::jobs::take_rejects(cx, &owner, Some(followed))
            .await
            .map_err(EraseError::Store)?;
    }
    Ok(TakenDown {
        partition,
        erased,
        hold,
    })
}

/// Releases a held key of a mirror, or of an entity source of `tenant`'s (01 §5.4; 0006
/// A66; 0126 A64): a `hold` operation with `release`, after which syncs write the entity
/// again, at upstream's next change to it or the next full sync. Nothing erased comes back
/// by the release itself. Returns the partition and the record's offset.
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
    tenant: &str,
    id: &EntityId,
    comment: Option<&str>,
    actor: &str,
    now: u64,
) -> Result<(u64, u64), EraseError> {
    let Mirror { partition, key, .. } = mirror_of(cx, registry, tenant, id).await?;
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
/// rows go with them ([`Gone::Thread`]): it is gone, as a page erased whole is.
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
    let stood = if whole {
        Stood::of_thread(&*cx, tenant, page, records)
            .await
            .map_err(EraseError::Store)?
    } else {
        Vec::new()
    };
    let erase = Erase {
        targets: Targets::Offsets(offsets.clone()),
        parts: Some(names.clone()),
        reason: asked.reason.clone(),
        authority: asked.authority.clone(),
        stood,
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
    let took = Took::Records(whole.then_some(Gone::Thread(page)));
    let rederived = apply(cx, tenant, partition, &offsets, offset, took).await?;
    Ok(Erased {
        offset,
        parts: names,
        rederived,
        also: Vec::new(),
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
            // An item of an entity source of the tenant's is not keyed: what the tenant
            // itself says of one is filed under its ID (0078 §2; 0126 A64).
            if is_keyed(id) {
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
