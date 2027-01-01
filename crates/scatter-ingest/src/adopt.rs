//! The adoption job (0035 §2–5, A12–A14): a frozen source wiki's history becomes the
//! tenant's `local` graph under the source's own IDs. The job checks its preconditions,
//! sets every sequence past what the source consumed, writes the source's accounts as
//! actor records, and writes one `adopt` record per source revision, in source-revision
//! order within each entity: the source's revision ID in header field 7, its page ID in
//! field 9, its edit summary as the comment part and its author as the attestation's
//! actor, minting a surrogate `actor:{n}` for an IP or imported author (0007 A27). On a
//! re-run it skips a revision already present with the same content and rejects one
//! present with different content, and it records the floors and counts on its finish.
//!
//! **A re-run brings nothing back that was erased here** (0035 A17). An erased record keeps
//! its header, and with it the source's revision ID, so its revision is present. A page or an
//! entity erased whole stays gone, whatever the dump has of it: each of its revisions is
//! passed over, those newer than what was here among them, and no author is minted for it.
//! An entity that lost a change set alone, though it had no other, stands, and gets the
//! revisions after that one. The counts say how many were passed over so. What stands is
//! read under the lock of the partition that the write takes, in each unit of work anew, so
//! an erasure that lands while the job runs either comes first and is seen, or finds the
//! revisions written before it.
//!
//! **A unit of work holds its locks while it writes and no longer** (03 §9.10): its revisions
//! are read from the source before it takes them, and the job's start and finish records are
//! in units of their own. A run that ends between two units, the last and the finish record
//! among them, leaves what it wrote, and the next completes it.
//!
//! With [`Adoption::history`] off (`--current-only`), it writes one `adopt` per entity,
//! of its newest revision, under a fresh revision ID and attributed to the job's
//! subsidiary, as before A12.
//!
//! **Pages** come in the same job (0035 A13): each revision of a document page the
//! tenant's namespaces accept is an [`AdoptedPage`], whose record the caller encodes
//! (`scatter:v0/page`, in a crate this one does not depend on). It is written to the
//! tenant's `pages` partition under the source's page ID and revision ID, with the same
//! attribution as an entity revision, and skipped on a re-run when present.

use std::collections::{BTreeMap, BTreeSet};

use scatter_log::cbor;
use scatter_log::store::Draft;
use scatter_projection::{Budget, Pipeline, par_map};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{
    Context, Graph, JobHeader, Mode, Operation, ProviderOrder, validate,
};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::hash::{HashMismatches, Hasher};
use scatter_wikibase_model::id::{EntityId, Subject};
use scatter_wikibase_model::value::DataType;
use serde::{Deserialize, Serialize};

use crate::IngestError;
use crate::adopt_again::{
    Adoptions, Drawn, Here, Said, SourceIds, Standing, Wanted, refuse_given_out,
};
use crate::job::{Counts, Job, Reject};
use crate::store::{EarlierAdoption, IngestStore, Sequence};
use crate::write::{
    Attestation, BlockEntry, BlockPayload, RawRecord, Request, append_projected,
    append_projected_many, with_statement_ids, write_many,
};

/// The actor payload type (payloads-actors.md), for the surrogates the job mints.
pub const PAYLOAD_ACTOR: &str = "scatter:v0/actor";

/// The source's consumed counters (0035 §4), from its `wb_id_counters` and highest IDs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Floors {
    /// Per minted entity type: `item` → the last item number.
    #[serde(default)]
    pub entity: BTreeMap<String, u64>,
    /// The highest page ID.
    #[serde(default)]
    pub page: u64,
    /// The highest revision ID.
    #[serde(default)]
    pub revision: u64,
    /// The highest log ID.
    #[serde(default)]
    pub log: u64,
    /// The highest user ID.
    #[serde(default)]
    pub user: u64,
}

/// Who made an adopted revision (0035 §3, A12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Author {
    /// The job's subsidiary: a `--current-only` adoption's own revision.
    Job,
    /// An actor key: an adopted account, `{issuer}:{n}`.
    Actor(String),
    /// An author with no stable ID, by surrogate kind (`anonymous` for an IP, `imported`
    /// for `imported>Name`) and raw value; the job mints `actor:{n}` for it, once per raw
    /// value and tenant (0007 §5, A27).
    Surrogate {
        /// `anonymous` or `imported`.
        kind: String,
        /// The IP or the imported name.
        raw: String,
    },
    /// The source hid the user: no actor, and the `hidden` marker (0035 A14).
    Hidden,
}

/// One source revision of an entity to adopt, as the adapter reads it from the frozen
/// source.
#[derive(Debug, Clone, PartialEq)]
pub struct Adopted {
    /// The entity's ID, in local form.
    pub id: EntityId,
    /// The state, IDs in home form (0035 §3); absent for a redirect or a withheld text.
    pub entity: Option<Entity>,
    /// The redirect target, for a revision that made the page a redirect.
    pub redirect: Option<EntityId>,
    /// The source's revision ID.
    pub source_revid: u64,
    /// The source revision it followed, when that one is adopted too.
    pub source_parentid: Option<u64>,
    /// The source's timestamp, its own string.
    pub source_time: String,
    /// The entity's page ID on the source.
    pub source_pageid: u64,
    /// The source's minor-edit flag.
    pub minor: bool,
    /// The parts the source hid: `content`, `comment`, `attestation` (0035 A14).
    pub withheld: Vec<String>,
    /// The edit summary.
    pub comment: Option<String>,
    /// The author.
    pub author: Author,
}

impl Adopted {
    /// A `--current-only` adoption of a state: the job's own revision, with none of the
    /// history fields (0035 §3).
    #[must_use]
    pub fn current(
        entity: Entity,
        source_revid: u64,
        source_time: &str,
        source_pageid: u64,
    ) -> Self {
        Self {
            id: entity.id.clone(),
            entity: Some(entity),
            redirect: None,
            source_revid,
            source_parentid: None,
            source_time: source_time.to_string(),
            source_pageid,
            minor: false,
            withheld: Vec::new(),
            comment: None,
            author: Author::Job,
        }
    }
}

/// One source revision of a document page to adopt (0035 A13). The adapter encodes the
/// record's content and text parts.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptedPage {
    /// The page's ID on the source, which the page keeps: the record's key and header
    /// field 9.
    pub page_id: u64,
    /// The payload type.
    pub payload_type: String,
    /// The content part.
    pub content: serde_json::Value,
    /// The parts after the three standard ones (the text), in order.
    pub extra: Vec<scatter_log::cbor::Value>,
    /// The source's revision ID.
    pub source_revid: u64,
    /// The edit summary.
    pub comment: Option<String>,
    /// The author.
    pub author: Author,
}

/// One revision an adoption writes: an entity's or a document page's.
// Items stream through one at a time, so the variants' size difference costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum AdoptedItem {
    /// An entity revision, to `local`.
    Entity(Adopted),
    /// A document page revision, to `pages`.
    Page(AdoptedPage),
}

impl From<Adopted> for AdoptedItem {
    fn from(a: Adopted) -> Self {
        AdoptedItem::Entity(a)
    }
}

impl From<AdoptedPage> for AdoptedItem {
    fn from(p: AdoptedPage) -> Self {
        AdoptedItem::Page(p)
    }
}

/// An adoption.
// Each flag is a separate answer of the operator's or the dump's, not states of one thing.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct Adoption {
    /// The source's base URL.
    pub source: String,
    /// The issuer code of the adopting tenant, which its accounts carry (0079 §6): the
    /// source's user 42 is `{issuer}:42`.
    pub issuer: String,
    /// The dump's identity, the source version.
    pub version: String,
    /// The adapter version.
    pub adapter_version: Option<String>,
    /// The operator has declared the source frozen (0035 §2, precondition 1).
    pub frozen: bool,
    /// Every revision is adopted under its own ID (0035 A12); off for `--current-only`.
    pub history: bool,
    /// The dump holds one revision per page while revisions name parents: a
    /// current-state export, which a history adoption refuses (0035 §2, precondition 6).
    pub current_state_dump: bool,
    /// The floors.
    pub floors: Floors,
    /// The source's numbers that this adoption writes, which are checked against those the
    /// tenant gave out itself (0035 §4, A20). Ones left out are not.
    pub ids: SourceIds,
    /// The source's accounts as actor-record drafts, keyed by actor key, for the tenant's
    /// `actors` partition; one already present is left alone (0035 §5).
    pub accounts: Vec<Draft>,
    /// The source's property types, for validation: the dump's own properties (the
    /// adapter's survey collects them). Empty means snaks are checked against their own
    /// `datatype` only.
    pub property_types: BTreeMap<EntityId, DataType>,
    /// The job ID a queue minted at submission (0104 §4), under which the start record is
    /// written; `None` mints one at the start.
    pub job_id: Option<u64>,
    /// Whether a hash that differs from the source's fails the adoption rather than being
    /// kept (0006 §2, A48): the tenant's `ingest.hash_mismatch`.
    pub fail_on_hash_mismatch: bool,
}

/// What an adoption produced.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptionOutcome {
    /// The job ID.
    pub job_id: u64,
    /// The counts.
    pub counts: Counts,
    /// Of the rejects, the revisions that are here with something other in them, or whose
    /// place here was taken by a change made here (0035 §3): a source that changed.
    pub conflicts: u64,
    /// Accounts written (those not already present).
    pub accounts: u64,
    /// The rejects.
    pub rejects: Vec<Reject>,
}

/// What is refused before the tenant's records are looked at (0035 §2).
fn preconditions(
    tenant: &str,
    adoption: &Adoption,
    earlier: &[EarlierAdoption],
) -> Result<(), IngestError> {
    if !adoption.frozen {
        return Err(IngestError::AdoptionRefused(
            "the source is not declared frozen".into(),
        ));
    }
    if adoption.history && adoption.current_state_dump {
        return Err(IngestError::AdoptionRefused(
            "the dump is a current-state export and carries no history; take a full-history dump (dumpBackup.php --full) or adopt with --current-only".into(),
        ));
    }
    let prefix = format!("{}:", adoption.issuer);
    if let Some(a) = adoption
        .accounts
        .iter()
        .find(|d| !d.key.as_deref().is_some_and(|k| k.starts_with(&prefix)))
    {
        return Err(IngestError::AdoptionRefused(format!(
            "account `{}` is not under the tenant's issuer `{}` (`{tenant}`)",
            a.key.as_deref().unwrap_or("?"),
            adoption.issuer
        )));
    }
    if let Some(other) = earlier.iter().find(|e| e.source != adoption.source) {
        return Err(IngestError::AdoptionRefused(format!(
            "the tenant was adopted from `{}`, not `{}`",
            other.source, adoption.source
        )));
    }
    Ok(())
}

async fn set_floors<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    floors: &Floors,
) -> Result<(), IngestError> {
    for (t, n) in &floors.entity {
        store
            .floor(cx, tenant, &Sequence::Entity(t.clone()), *n)
            .await?;
    }
    store
        .floor(cx, tenant, &Sequence::Page, floors.page)
        .await?;
    store
        .floor(cx, tenant, &Sequence::Revision, floors.revision)
        .await?;
    store.floor(cx, tenant, &Sequence::Log, floors.log).await?;
    store
        .floor(cx, tenant, &Sequence::User, floors.user)
        .await?;
    Ok(())
}

/// Runs an adoption, `batch` revisions per unit of work. The revisions of an entity come
/// in source-revision order. Re-running it against the same dump skips what is present
/// and so completes a partial adoption (0035 §3).
///
/// A unit's revisions are written as blocks ([`write_many`]; 0013 A88): the entity
/// revisions that follow one another as one block, the page revisions likewise, each
/// decided as it arrives and written when the unit ends or the other kind begins. The
/// records are those of writing each revision as it is decided.
#[allow(clippy::too_many_arguments)]
pub async fn run_adoption<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    tenant: &str,
    attestation: Attestation,
    adoption: Adoption,
    items: impl IntoIterator<Item = impl Into<AdoptedItem>>,
    registry: &Registry,
    now: u64,
    batch: usize,
) -> Result<AdoptionOutcome, IngestError> {
    // Boxed: too large a future for a caller to hold in its own.
    Box::pin(run_adoption_then(
        store,
        pipeline,
        tenant,
        attestation,
        adoption,
        items,
        registry,
        now,
        batch,
        async |_| Ok(serde_json::Map::new()),
    ))
    .await
}

/// [`run_adoption`], with work of the job's that follows its revisions and comes before its
/// finish record, as for an import ([`crate::import::run_import_then`]; 0104 A8): `after`
/// is given the job's ID, and what it returns goes into the finish record beside the
/// counts. If it fails, the job fails. A host's talk-page conversion runs here, so that
/// all a job wrote lies between its start record and its finish record in time, which is
/// how its threads are told once they are erased (0035 A18).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn run_adoption_then<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    tenant: &str,
    attestation: Attestation,
    adoption: Adoption,
    items: impl IntoIterator<Item = impl Into<AdoptedItem>>,
    registry: &Registry,
    now: u64,
    batch: usize,
    after: impl AsyncFnOnce(u64) -> Result<serde_json::Map<String, serde_json::Value>, IngestError>,
) -> Result<AdoptionOutcome, IngestError> {
    let mut adoption = adoption;
    adoption.ids.sort();
    let adoption = adoption;
    // Each round but the last follows an adoption that began while this one waited.
    let (mut cx, drawn) = loop {
        let mut cx = store.begin().await?;
        let local = store
            .partition(&mut cx, tenant, "local")
            .await?
            .ok_or_else(|| IngestError::NoPartition {
                tenant: tenant.to_string(),
                graph: "local".into(),
            })?;
        let drawn = Drawn {
            actors: store.partition(&mut cx, tenant, "actors").await?,
            log: store.partition(&mut cx, tenant, "log").await?,
            local,
            pages: store.partition(&mut cx, tenant, "pages").await?,
        };
        let earlier = store.adoptions(&mut cx, tenant).await?;
        preconditions(tenant, &adoption, &earlier)?;
        let adoptions = Adoptions::of(earlier.clone());
        // Takes the locks that the numbers are drawn under, which this unit holds until the
        // floors are raised: a number drawn after it is above the dump's (0035 §4, A20).
        if refuse_given_out(
            store, &mut cx, tenant, &adoption, &earlier, &adoptions, &drawn,
        )
        .await?
        {
            break (cx, drawn);
        }
        store.rollback(cx).await?;
    };
    let Drawn {
        actors,
        local,
        pages,
        ..
    } = drawn;
    if !store.only_adoptions(&mut cx, local).await? {
        return Err(IngestError::AdoptionRefused(
            "the local partition holds entity records that are not adoptions".into(),
        ));
    }

    let mut header = JobHeader::local(&adoption.source);
    header.version = Some(adoption.version.clone());
    header.mode = Some(Mode::Adopt);
    header.adapter_version.clone_from(&adoption.adapter_version);
    header.job_id = adoption.job_id;
    header.fail_on_hash_mismatch = adoption.fail_on_hash_mismatch;
    header.params.insert(
        "floors".into(),
        serde_json::to_value(&adoption.floors).map_err(|e| e.to_string())?,
    );
    header
        .params
        .insert("history".into(), history_name(adoption.history).into());
    let mut job = Job::start(store, pipeline, &mut cx, tenant, header, attestation, now).await?;
    // Besides its graph, an adoption writes the tenant's pages and actors (0006 A36).
    for (partition, graph) in [(pages, "pages"), (actors, "actors")] {
        if let Some(p) = partition {
            job.wrote(p, graph);
        }
    }
    set_floors(store, &mut cx, tenant, &adoption.floors).await?;
    // With the start, under the lock their names were compared under (0035 §5).
    let accounts = write_accounts(store, pipeline, &mut cx, tenant, actors, &adoption).await?;
    store.commit(cx).await?;

    let job_attestation = job.record_attestation();
    let mut counts = Counts::default();
    let mut conflicts = 0u64;
    let mut rejects = Vec::new();
    let mut progress = Progress::default();
    let mut surrogates: BTreeMap<(String, String), String> = BTreeMap::new();
    let unit = AdoptionUnit {
        tenant,
        adoption: &adoption,
        actors,
        local,
        pages,
        registry,
    };
    let mut items = items.into_iter().enumerate();
    loop {
        // A unit's revisions are read from the source before its locks are taken: a dump can
        // be slow to read, and every other write to the wiki waits for the locks.
        let taken: Vec<(usize, AdoptedItem)> = items
            .by_ref()
            .take(batch.max(1))
            .map(|(i, item)| (i + 1, item.into()))
            .collect();
        if taken.is_empty() {
            break;
        }
        let mut cx = store.begin().await?;
        // An erasure may have come between two units, and waits for this one from here
        // on (0035 A17): what stands is read again under the locks.
        unit.lock(store, &mut cx).await?;
        // So may another adoption have begun, whose records are the source's and no change
        // made here. Its start was committed before the first of them (0035 A22).
        let adoptions = Adoptions::of(store.adoptions(&mut cx, tenant).await?);
        progress.queued.clear();
        let wanted = taken
            .iter()
            .map(|(_, item)| unit.wanted(item))
            .collect::<Result<Vec<_>, _>>()?;
        let here = Here::read(store, &mut cx, tenant, &adoption, &adoptions, &wanted).await?;
        // Each revision is set against what is here on every core: the two are encoded, and
        // where they differ decoded.
        let revisions: Vec<_> = taken.into_iter().zip(wanted).collect();
        let judged = par_map(revisions, |((line, item), wanted)| {
            judge(line, item, wanted, &here, &unit)
        });
        for revision in judged {
            let mut revision = revision?;
            if matches!(revision.standing, Standing::New { .. }) {
                progress
                    .among_queued(store, pipeline, &mut cx, &unit, &adoptions, &mut revision)
                    .await?;
            }
            let reason = match (&revision.standing, revision.problems.take()) {
                (Standing::Same, _) => {
                    counts.unchanged += 1;
                    continue;
                }
                (Standing::Erased, _) => {
                    counts.unchanged += 1;
                    counts.erased += 1;
                    continue;
                }
                (Standing::New { .. }, None) => None,
                (Standing::New { .. } | Standing::Changed | Standing::Behind, Some(problems)) => {
                    Some(format!("{}: {problems}", revision.name()))
                }
                (Standing::Behind, None) => Some(format!(
                    "{} is not here, and cannot be put in front of a later one that is",
                    revision.name()
                )),
                (standing, _) => standing.conflict().map(|conflict| {
                    conflicts += 1;
                    format!("{} {conflict} (ts-adopt-conflict)", revision.name())
                }),
            };
            if let Some(reason) = reason {
                counts.rejected += 1;
                let r = Reject {
                    line: revision.line,
                    match_key: None,
                    reason,
                };
                job.reject(r.clone());
                rejects.push(r);
                continue;
            }
            let (author, comment, mismatches) = revision.said.taken();
            let actor = match &author {
                Author::Job => Some(job_attestation.actor.clone()),
                Author::Actor(key) => Some(key.clone()),
                Author::Hidden => None,
                Author::Surrogate { kind, raw } => Some(
                    surrogate(
                        store,
                        pipeline,
                        &mut cx,
                        tenant,
                        (kind, raw),
                        &mut surrogates,
                        &job_attestation,
                        now,
                    )
                    .await?,
                ),
            };
            if let Err(e) = job.reconciled(&revision.wanted.1, &mismatches) {
                return Err(job.abort(store, pipeline, cx, e, now).await);
            }
            let mut request = Request::new(tenant, job_attestation.as_actor(actor.as_deref()), now);
            request.budget = Budget::NONE;
            if adoption.history {
                request.revid = Some(revision.wanted.2);
                request.comment = comment.filter(|c| !c.is_empty());
            }
            progress
                .push(store, pipeline, &mut cx, &unit, revision, request)
                .await?;
            counts.adopted += 1;
        }
        progress.flush(store, pipeline, &mut cx, &unit).await?;
        store.commit(cx).await?;
    }
    let mut extra = match after(job.id).await {
        Ok(extra) => extra,
        Err(e) => {
            if let Ok(mut cx) = store.begin().await {
                let _ = job
                    .fail(store, pipeline, &mut cx, &e.to_string(), now)
                    .await;
                let _ = store.commit(cx).await;
            }
            return Err(e);
        }
    };
    extra.insert(
        "floors".into(),
        serde_json::to_value(&adoption.floors).map_err(|e| e.to_string())?,
    );
    extra.insert("accounts".into(), accounts.into());
    extra.insert("history".into(), history_name(adoption.history).into());
    extra.insert("entities".into(), progress.new_entities.into());
    if conflicts > 0 {
        extra.insert("conflicts".into(), conflicts.into());
    }
    if progress.new_pages > 0 {
        extra.insert("pages".into(), progress.new_pages.into());
    }
    extra.insert("surrogates".into(), (surrogates.len() as u64).into());
    // The finish record is written once the last revisions are committed and their partitions
    // free: `log` comes before them in the order every writer takes (03 §9.10).
    let mut cx = store.begin().await?;
    job.finish(store, pipeline, &mut cx, &counts, extra, now)
        .await?;
    store.commit(cx).await?;
    Ok(AdoptionOutcome {
        job_id: job.id,
        counts,
        conflicts,
        accounts,
        rejects,
    })
}

/// How many accounts are appended as one block.
const ACCOUNTS: usize = 1000;

/// Writes the source's accounts that are not here yet as actor records, in the unit of work
/// that starts the job, which holds `actors`, and returns how many it wrote (0035 §5). One
/// already present is left alone, such as the owner `instance create --adopt` made.
async fn write_accounts<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    tenant: &str,
    actors: Option<u64>,
    adoption: &Adoption,
) -> Result<u64, IngestError> {
    if adoption.accounts.is_empty() {
        return Ok(0);
    }
    let actors = actors.ok_or_else(|| IngestError::NoPartition {
        tenant: tenant.to_string(),
        graph: "actors".into(),
    })?;
    // Asked before the first is written: the planner has no statistics on a partition that
    // this unit is filling, and a look for a key in it then reads all of it.
    let keys: Vec<String> = adoption
        .accounts
        .iter()
        .filter_map(|draft| draft.key.clone())
        .collect();
    let mut present = BTreeSet::new();
    for some in keys.chunks(ACCOUNTS) {
        present.extend(store.latest_for_keys(cx, actors, some).await?.into_keys());
    }
    let absent: Vec<&Draft> = adoption
        .accounts
        .iter()
        .filter(|draft| !draft.key.as_ref().is_some_and(|k| present.contains(k)))
        .collect();
    for some in absent.chunks(ACCOUNTS) {
        let mut logids = store
            .next_ids(cx, tenant, &Sequence::Log, some.len())
            .await?
            .into_iter();
        let block = some
            .iter()
            .map(|draft| {
                let logid = draft.logid.or_else(|| logids.next());
                let draft = Draft {
                    logid,
                    ..(*draft).clone()
                };
                let commitment = draft.body.commitment();
                (draft, commitment)
            })
            .collect();
        append_projected_many(store, pipeline, cx, actors, block, Budget::NONE).await?;
    }
    Ok(absent.len() as u64)
}

/// A revision of the dump as the job would write it, and how it stands to what is here.
struct Judged {
    /// Where it is in the dump.
    line: usize,
    wanted: Wanted,
    standing: Standing,
    /// What is wrong with it, where it would have to be written.
    problems: Option<String>,
    said: Revision,
}

/// What a revision of the dump is written from.
// A unit holds so many of them at most, so the variants' size difference costs little.
#[allow(clippy::large_enum_variant)]
enum Revision {
    Entity {
        op: Operation,
        /// The hashes that differ from the source's (0006 A48).
        mismatches: HashMismatches,
        comment: Option<String>,
        author: Author,
    },
    Page(AdoptedPage),
}

impl Revision {
    fn said(&self) -> (Said<'_>, Option<&str>) {
        match self {
            Self::Entity { op, comment, .. } => (Said::Entity(op), comment.as_deref()),
            Self::Page(page) => (Said::Page(page), page.comment.as_deref()),
        }
    }

    /// Whether what it would be written as holds a null character ([`crate::null`]).
    fn holds_null(&self) -> bool {
        use crate::null::holds;
        let (said, comment) = self.said();
        let author = match self {
            Self::Entity { author, .. } => author,
            Self::Page(page) => &page.author,
        };
        let author = match author {
            Author::Actor(text) | Author::Surrogate { raw: text, .. } => Some(text),
            Author::Job | Author::Hidden => None,
        };
        let content = match said {
            Said::Entity(op) => holds(op),
            Said::Page(page) => {
                let text = |v: &cbor::Value| v.encode().is_ok_and(|v| cbor::holds_null(&v));
                holds(&page.content) || page.extra.iter().any(text)
            }
        };
        content || holds(&(comment, author))
    }

    /// The author, the comment and the mismatches, for the write.
    fn taken(&mut self) -> (Author, Option<String>, HashMismatches) {
        match self {
            Self::Entity {
                mismatches,
                comment,
                author,
                ..
            } => (author.clone(), comment.take(), std::mem::take(mismatches)),
            Self::Page(page) => (
                page.author.clone(),
                page.comment.take(),
                HashMismatches::default(),
            ),
        }
    }
}

impl Judged {
    /// The revision as a reject names it.
    fn name(&self) -> String {
        let (_, key, revid) = &self.wanted;
        match self.said {
            Revision::Entity { .. } => format!("`{key}` revision {revid}"),
            Revision::Page(_) => format!("page {key} revision {revid}"),
        }
    }
}

/// Sets a revision against what is here (0035 §3). Of what was erased here nothing is said,
/// in the job's own record either, as a reject would quote what is wrong with it (A17); and
/// what is here already is not checked again.
fn judge(
    line: usize,
    item: AdoptedItem,
    wanted: Wanted,
    here: &Here,
    unit: &AdoptionUnit<'_>,
) -> Result<Judged, IngestError> {
    let said = match item {
        AdoptedItem::Entity(adopted) => {
            // The hash guard, as for a mirror (0006 §2, A48): the source's hashes come from
            // Wikibase's own code, so each is recomputed and dropped where it matches. Its
            // mismatches count, or fail the job, once the revision is to be written. An
            // adopted entity's IDs are the source's own, so its hashes are computed as a
            // local entity's are.
            let mut entity = adopted.entity;
            let mismatches = entity
                .as_mut()
                .map(|e| Hasher::local().reconcile(e))
                .unwrap_or_default();
            let op = Operation::Adopt {
                id: adopted.id,
                entity,
                redirect: adopted.redirect,
                source_revid: adopted.source_revid,
                source_parentid: adopted.source_parentid,
                source_time: adopted.source_time,
                source_pageid: adopted.source_pageid,
                minor: adopted.minor,
                withheld: adopted.withheld,
            };
            Revision::Entity {
                op: with_ids(op),
                mismatches,
                comment: adopted.comment,
                author: adopted.author,
            }
        }
        AdoptedItem::Page(page) => Revision::Page(page),
    };
    let (what, comment) = said.said();
    let standing = here.standing(&wanted, what, comment, unit.adoption.history)?;
    let problems = match (&said, &standing) {
        (
            Revision::Entity { op, .. },
            Standing::New { .. } | Standing::Changed | Standing::Behind,
        ) => {
            let cx = Context {
                graph: Graph::Local,
                mode: Some(Mode::Adopt),
                order: &ProviderOrder::default(),
                providers: unit.registry,
                types: &unit.adoption.property_types,
                strict_properties: false,
            };
            let problems: Vec<String> = validate(op, &cx).iter().map(ToString::to_string).collect();
            (!problems.is_empty()).then(|| problems.join("; "))
        }
        _ => None,
    };
    let to_write = matches!(
        standing,
        Standing::New { .. } | Standing::Changed | Standing::Behind
    );
    let problems = if to_write && said.holds_null() {
        Some(crate::null::REASON.to_string())
    } else {
        problems
    };
    Ok(Judged {
        line,
        wanted,
        standing,
        problems,
        said,
    })
}

/// The operation with the IDs its write gives to statements that have none, as its record
/// has them.
fn with_ids(op: Operation) -> Operation {
    let Operation::Adopt {
        id,
        entity: Some(entity),
        ..
    } = &op
    else {
        return op;
    };
    if entity.all_statements().all(|s| s.id.is_some()) {
        return op;
    }
    let subject = Subject::Entity(id.clone());
    with_statement_ids(&op, &subject)
}

/// The job-wide inputs a revision's write needs.
struct AdoptionUnit<'a> {
    tenant: &'a str,
    adoption: &'a Adoption,
    /// The tenant's `actors` partition, which takes the surrogates of unnamed authors.
    actors: Option<u64>,
    local: u64,
    /// The tenant's `pages` partition; a tenant without one takes no page.
    pages: Option<u64>,
    registry: &'a Registry,
}

impl AdoptionUnit<'_> {
    /// Locks the partitions a unit of work writes to, before what they hold is read: an
    /// erasure by subject takes the same lock before it looks for its records (0006 A71), so
    /// none comes between what the job finds and what it writes. They are taken in the order
    /// of 03 §9.10, whatever the unit then writes: a surrogate is minted in the middle of it.
    async fn lock<S: IngestStore>(&self, store: &S, cx: &mut S::Cx) -> Result<(), IngestError> {
        for partition in [self.actors, Some(self.local), self.pages]
            .into_iter()
            .flatten()
        {
            store.lock_partition(cx, partition).await?;
        }
        Ok(())
    }

    /// The partition a revision goes to, its key there and its revision ID.
    fn wanted(&self, item: &AdoptedItem) -> Result<Wanted, IngestError> {
        Ok(match item {
            AdoptedItem::Entity(a) => (self.local, a.id.as_str().to_string(), a.source_revid),
            AdoptedItem::Page(p) => {
                let pages = self.pages.ok_or_else(|| IngestError::NoPartition {
                    tenant: self.tenant.to_string(),
                    graph: "pages".into(),
                })?;
                (pages, p.page_id.to_string(), p.source_revid)
            }
        })
    }
}

/// What a queued revision is written from.
// A block holds a unit of them at most, so the variants' size difference costs little.
#[allow(clippy::large_enum_variant)]
enum Queued {
    Entity(Operation),
    Page(RawRecord),
}

/// The revisions of the unit that are to be written: those that wait as a block, one
/// graph's, in order (0013 A88), and how far the unit has come.
#[derive(Default)]
struct Progress {
    graph: Option<Graph>,
    block: Vec<(Request, Queued)>,
    /// The newest revision the unit writes of each entity and page, by partition and key.
    queued: BTreeMap<(u64, String), u64>,
    /// Entities written to for the first time by this run.
    new_entities: u64,
    /// Pages, likewise.
    new_pages: u64,
}

impl Progress {
    /// Settles how a revision that was not here when the unit began stands to those the unit
    /// has queued since. One that a dump repeats is set against the first, once that is
    /// written.
    async fn among_queued<S: IngestStore>(
        &mut self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        unit: &AdoptionUnit<'_>,
        adoptions: &Adoptions,
        revision: &mut Judged,
    ) -> Result<(), IngestError> {
        let (partition, key, revid) = &revision.wanted;
        let Some(&newest) = self.queued.get(&(*partition, key.clone())) else {
            return Ok(());
        };
        if unit.adoption.history && *revid > newest {
            revision.standing = Standing::New { first: false };
            return Ok(());
        }
        self.flush(store, pipeline, cx, unit).await?;
        let here = Here::read(
            store,
            cx,
            unit.tenant,
            unit.adoption,
            adoptions,
            std::slice::from_ref(&revision.wanted),
        )
        .await?;
        let (said, comment) = revision.said.said();
        revision.standing =
            here.standing(&revision.wanted, said, comment, unit.adoption.history)?;
        Ok(())
    }

    /// Queues a revision. Entity and page revisions are not mixed in a block, so that the
    /// revision IDs a `--current-only` adoption mints are taken in the order the revisions
    /// come.
    async fn push<S: IngestStore>(
        &mut self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        unit: &AdoptionUnit<'_>,
        revision: Judged,
        request: Request,
    ) -> Result<(), IngestError> {
        let first = u64::from(revision.standing == Standing::New { first: true });
        let (partition, key, revid) = revision.wanted;
        let (graph, queued) = match revision.said {
            Revision::Entity { op, .. } => {
                self.new_entities += first;
                (Graph::Local, Queued::Entity(op))
            }
            Revision::Page(page) => {
                self.new_pages += first;
                let raw = RawRecord {
                    graph: "pages".into(),
                    payload_type: page.payload_type,
                    key: Some(key.clone()),
                    page_id: Some(page.page_id),
                    content: scatter_log::cbor::Value::from_json(&page.content),
                    extra: page.extra,
                };
                (Graph::Pages, Queued::Page(raw))
            }
        };
        if self.graph.as_ref().is_some_and(|g| *g != graph) {
            self.flush(store, pipeline, cx, unit).await?;
        }
        self.graph = Some(graph);
        self.block.push((request, queued));
        self.queued.insert((partition, key), revid);
        Ok(())
    }

    /// Writes the block ([`write_many`]).
    async fn flush<S: IngestStore>(
        &mut self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        unit: &AdoptionUnit<'_>,
    ) -> Result<(), IngestError> {
        let Some(graph) = self.graph.take() else {
            return Ok(());
        };
        let partition = match graph {
            Graph::Local => unit.local,
            _ => unit.pages.unwrap_or(unit.local),
        };
        let block = std::mem::take(&mut self.block);
        let entries: Vec<BlockEntry<'_>> = block
            .iter()
            .map(|(request, queued)| BlockEntry {
                request,
                payload: match queued {
                    Queued::Entity(op) => BlockPayload::Operation(op),
                    Queued::Page(raw) => BlockPayload::Raw(raw),
                },
            })
            .collect();
        write_many(
            store,
            pipeline,
            cx,
            partition,
            &graph,
            &entries,
            Budget::NONE,
            unit.registry,
        )
        .await?;
        Ok(())
    }
}

fn history_name(history: bool) -> &'static str {
    if history { "full" } else { "current" }
}

/// The surrogate `actor:{n}` for a raw value, minted with its actor record in the
/// tenant's `actors` partition the first time the tenant sees it (0007 §5, A27).
#[allow(clippy::too_many_arguments)]
pub async fn surrogate<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    tenant: &str,
    (kind, raw): (&str, &str),
    known: &mut BTreeMap<(String, String), String>,
    attestation: &Attestation,
    now: u64,
) -> Result<String, IngestError> {
    let k = (kind.to_string(), raw.to_string());
    if let Some(key) = known.get(&k) {
        return Ok(key.clone());
    }
    if let Some(key) = store.surrogate_actor(cx, tenant, kind, raw).await? {
        known.insert(k, key.clone());
        return Ok(key);
    }
    let actors = store
        .partition(cx, tenant, "actors")
        .await?
        .ok_or_else(|| IngestError::NoPartition {
            tenant: tenant.to_string(),
            graph: "actors".into(),
        })?;
    let n = store.next_id(cx, tenant, &Sequence::ActorSurrogate).await?;
    let key = format!("actor:{n}");
    let content = serde_json::json!({"kind": kind, "status": "active", "raw": raw});
    let draft = Draft {
        appended_at: now,
        payload_type: PAYLOAD_ACTOR.into(),
        key: Some(key.clone()),
        revid: None,
        logid: Some(store.next_id(cx, tenant, &Sequence::Log).await?),
        page_id: None,
        body: scatter_log::body::Body::core(
            &scatter_log::cbor::Value::from_json(&content),
            &scatter_log::cbor::Value::Null,
            &attestation.to_value(),
        )
        .map_err(|e| e.to_string())?,
    };
    append_projected(store, pipeline, cx, actors, draft, Budget::NONE).await?;
    known.insert(k, key.clone());
    Ok(key)
}
