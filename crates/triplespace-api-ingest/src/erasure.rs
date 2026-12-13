//! Writing an erasure (01 §5; 0006 §7, A16): the `erase` record appended to its targets'
//! partition, the targets' parts rewritten as `[null, leaf]` in the same unit of work, and
//! the views brought to what a rebuild would derive from them
//! ([`triplespace_projections::erasure::rederive`]).
//!
//! [`erase`] is the erase route's: the revisions of a tenant's `local` and `pages`
//! partitions, by offset, checked first ([`check`]). A change set loses any of its three
//! parts, all of them where none are named. A page record loses its `text`, `comment` or
//! `attestation`, those three where none are named, but not its `content`, the operation
//! that sets its title and model ([`triplespace_projections::erasure`]). [`append_erase`] is the mechanism
//! alone, for a caller that erases its own kind of record and keeps its own views, as
//! unlinking an account does with its binding (`crate::accounts`).

use scatter_ingest::write::append_projected;
use scatter_log::body::{ATTESTATION, Body, COMMENT, CONTENT};
use scatter_log::cbor::Value;
use scatter_log::store::{Draft, StoreError};
use scatter_projection::{Budget, Pipeline};
use triplespace_projections::PgCx;
use triplespace_projections::common::{PAYLOAD_CHANGESET, partition_info};
use triplespace_projections::erasure::{
    Erase, PAYLOAD, REASONS, Rederived, Targets, current_page_revision, part_index, reached,
    rederive,
};

use crate::PgIngest;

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
    /// A part this payload does not have.
    #[error("this record has no part named {0}")]
    Part(String),
    /// A reason class that is not one.
    #[error(
        "no reason class is named {0}; the classes are legal, privacy, upstream and operational"
    )]
    Reason(String),
    /// Nothing named.
    #[error("an erasure names at least one offset and one part")]
    Empty,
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

/// The parts a page record loses where none are named: all but its `content`.
const PAGE_PARTS: [&str; 3] = ["text", "comment", "attestation"];

/// Checks an erasure the route asks for (0006 A38), and returns the one to write: the
/// partition is the tenant's `local` or `pages`, the reason class is a known one, every
/// offset holds a revision there with the parts named, a page record's content is not
/// among them, and a page's latest revision keeps its text. A page record's parts are
/// written out where none were named, since an `erase` that names none erases all.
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
    if !REASONS.contains(&erase.reason.as_str()) {
        return Err(EraseError::Reason(erase.reason.clone()));
    }
    let pages = info.name == "pages";
    let mut erase = erase.clone();
    if pages && erase.parts.is_none() {
        erase.parts = Some(PAGE_PARTS.map(String::from).to_vec());
    }
    let parts = indices(&erase)?;
    let offsets = erase.offsets();
    if offsets.is_empty() || parts.is_empty() {
        return Err(EraseError::Empty);
    }
    let want = if pages {
        scatter_pages::PAYLOAD_PAGE
    } else {
        PAYLOAD_CHANGESET
    };
    for offset in offsets {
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
        let h = record.header();
        if h.payload_type != want {
            return Err(EraseError::NotRevision(offset));
        }
        let held = record.body().parts().len();
        if let Some(&p) = parts.iter().find(|&&p| p >= held) {
            let name = erase
                .part_names()
                .into_iter()
                .find(|n| part_index(n) == Some(p))
                .unwrap_or_default();
            return Err(EraseError::Part(name));
        }
        if pages && parts.contains(&CONTENT) {
            return Err(EraseError::Structural(offset));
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

/// Appends `erase` to `partition`, attested by `actor` with `comment` as its public
/// reason, and erases the parts it names in each record it names by offset, recording the
/// `erase` record as what erased them (01 §5.2). The views are the caller's.
///
/// # Errors
///
/// A part it does not name, or the store's.
#[allow(clippy::too_many_arguments)]
pub async fn append_erase(
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut PgCx,
    partition: u64,
    erase: &Erase,
    comment: Option<&str>,
    actor: &str,
    now: u64,
) -> Result<u64, EraseError> {
    let parts = indices(erase)?;
    let key = match &erase.targets {
        Targets::Key(k) => Some(k.clone()),
        Targets::Offsets(_) => None,
    };
    let d = Draft {
        appended_at: now,
        payload_type: PAYLOAD.into(),
        key,
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(
            &Value::from_json(&erase.to_json()),
            &comment.map_or(Value::Null, Value::text),
            &Value::map(vec![(Value::text("actor"), Value::text(actor))]),
        )
        .map_err(store_error)?,
    };
    let (record, _) = append_projected(store, pipeline, cx, partition, d, Budget::NONE)
        .await
        .map_err(store_error)?;
    let at = record.header().offset;
    for offset in erase.offsets() {
        scatter_log_postgres::log::erase_parts(cx.conn(), partition, offset, &parts, Some(at))
            .await
            .map_err(store_error)?;
    }
    Ok(at)
}

/// Erases what `erase` names in `partition` of `tenant`, as the erase route asks
/// ([`check`], then [`append_erase`]), and brings the views to what a rebuild would derive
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
    let offset = append_erase(store, pipeline, cx, partition, &erase, comment, actor, now).await?;
    let rederived = rederive(cx, tenant, partition, &erase.offsets(), offset)
        .await
        .map_err(EraseError::Store)?;
    Ok(Erased {
        offset,
        parts: erase.part_names(),
        rederived,
    })
}
