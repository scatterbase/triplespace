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

use std::collections::BTreeMap;

use scatter_log::record::Record;
use scatter_log::store::Draft;
use scatter_projection::{Budget, Pipeline};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{
    Context, Graph, JobHeader, Mode, Operation, ProviderOrder, validate,
};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::value::DataType;
use serde::{Deserialize, Serialize};

use crate::IngestError;
use crate::job::{Counts, Job, Reject};
use crate::store::{IngestStore, Sequence};
use crate::write::{
    Attestation, BlockEntry, BlockPayload, RawRecord, Request, append_projected, write_many,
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
    /// Accounts written (those not already present).
    pub accounts: u64,
    /// The rejects.
    pub rejects: Vec<Reject>,
}

async fn preconditions<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    adoption: &Adoption,
    local: u64,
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
    if !store.only_adoptions(cx, local).await? {
        return Err(IngestError::AdoptionRefused(
            "the local partition holds entity records that are not adoptions".into(),
        ));
    }
    if let Some(other) = store
        .adoption_sources(cx, tenant)
        .await?
        .into_iter()
        .find(|s| *s != adoption.source)
    {
        return Err(IngestError::AdoptionRefused(format!(
            "the tenant was adopted from `{other}`, not `{}`",
            adoption.source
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
    run_adoption_then(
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
    )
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
    let mut cx = store.begin().await?;
    let local = store
        .partition(&mut cx, tenant, "local")
        .await?
        .ok_or_else(|| IngestError::NoPartition {
            tenant: tenant.to_string(),
            graph: "local".into(),
        })?;
    preconditions(store, &mut cx, tenant, &adoption, local).await?;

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
    let pages = store.partition(&mut cx, tenant, "pages").await?;
    let actors = store.partition(&mut cx, tenant, "actors").await?;
    // The accounts come before the `log` in the order every writer takes (03 §9.10).
    if !adoption.accounts.is_empty()
        && let Some(actors) = actors
    {
        store.lock_partition(&mut cx, actors).await?;
    }
    let mut job = Job::start(store, pipeline, &mut cx, tenant, header, attestation, now).await?;
    // Besides its graph, an adoption writes the tenant's pages and actors (0006 A36).
    for (partition, graph) in [(pages, "pages"), (actors, "actors")] {
        if let Some(p) = partition {
            job.wrote(p, graph);
        }
    }
    set_floors(store, &mut cx, tenant, &adoption.floors).await?;

    // Accounts (0035 §5): the source's users under the tenant's issuer, skipping any
    // already present, such as the owner `instance create --adopt` made.
    let mut accounts = 0u64;
    if !adoption.accounts.is_empty() {
        let actors = actors.ok_or_else(|| IngestError::NoPartition {
            tenant: tenant.to_string(),
            graph: "actors".into(),
        })?;
        for mut draft in adoption.accounts.clone() {
            let key = draft.key.clone().unwrap_or_default();
            if store.latest_for_key(&mut cx, actors, &key).await?.is_some() {
                continue;
            }
            if draft.logid.is_none() {
                draft.logid = Some(store.next_id(&mut cx, tenant, &Sequence::Log).await?);
            }
            append_projected(store, pipeline, &mut cx, actors, draft, Budget::NONE).await?;
            accounts += 1;
        }
    }
    store.commit(cx).await?;

    let order = ProviderOrder::default();
    let cx_v = Context {
        graph: Graph::Local,
        mode: Some(Mode::Adopt),
        order: &order,
        providers: registry,
        types: &adoption.property_types,
        strict_properties: false,
    };
    let job_attestation = job.record_attestation();
    // An adopted entity's IDs are the source's own, so its hashes are computed as a local
    // entity's are.
    let hasher = scatter_wikibase_model::hash::Hasher::local();
    let mut counts = Counts::default();
    let mut rejects = Vec::new();
    let mut progress = Progress::default();
    let mut surrogates: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut entities = 0u64;
    let unit = AdoptionUnit {
        tenant,
        adoption: &adoption,
        job_attestation: &job_attestation,
        now,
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
        progress.forget();
        for (line, item) in taken {
            let adopted = match item {
                AdoptedItem::Entity(a) => a,
                AdoptedItem::Page(page) => {
                    match adopt_page(
                        store,
                        pipeline,
                        &mut cx,
                        &unit,
                        page,
                        &mut progress,
                        &mut surrogates,
                    )
                    .await?
                    {
                        PageOutcome::Written => counts.adopted += 1,
                        PageOutcome::Present => counts.unchanged += 1,
                        PageOutcome::Erased => {
                            counts.unchanged += 1;
                            counts.erased += 1;
                        }
                        PageOutcome::Conflict(reason) => {
                            counts.rejected += 1;
                            let r = Reject {
                                line,
                                match_key: None,
                                reason,
                            };
                            job.reject(r.clone());
                            rejects.push(r);
                        }
                    }
                    continue;
                }
            };
            let id: EntityId = adopted.id.clone();
            // What stands of the entity comes before anything the revision says: a reject quotes
            // what is wrong with one, and of what was erased here nothing is written again, in
            // the job's own record either (0035 A17).
            let standing = progress
                .standing(
                    store,
                    pipeline,
                    &mut cx,
                    &unit,
                    (&Graph::Local, id.as_str()),
                    adopted.source_revid,
                )
                .await?;
            if standing == Standing::Erased {
                counts.unchanged += 1;
                counts.erased += 1;
                continue;
            }
            // The hash guard, as for a mirror (0006 §2, A48): the source's hashes come from
            // Wikibase's own code, so each is recomputed and dropped where it matches. Its
            // mismatches count, or fail the job, once the revision is to be written.
            let mut entity = adopted.entity;
            let mismatches = entity
                .as_mut()
                .map(|e| hasher.reconcile(e))
                .unwrap_or_default();
            let op = Operation::Adopt {
                id: id.clone(),
                entity,
                redirect: adopted.redirect,
                source_revid: adopted.source_revid,
                source_parentid: adopted.source_parentid,
                source_time: adopted.source_time,
                source_pageid: adopted.source_pageid,
                minor: adopted.minor,
                withheld: adopted.withheld,
            };
            let reject =
                |reason: String, counts: &mut Counts, job: &mut Job, rejects: &mut Vec<Reject>| {
                    counts.rejected += 1;
                    let r = Reject {
                        line,
                        match_key: None,
                        reason,
                    };
                    job.reject(r.clone());
                    rejects.push(r);
                };
            let problems = validate(&op, &cx_v);
            if !problems.is_empty() {
                reject(
                    format!(
                        "`{id}` revision {}: {}",
                        adopted.source_revid,
                        problems
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                    &mut counts,
                    &mut job,
                    &mut rejects,
                );
                continue;
            }
            // Idempotent resume (0035 §3): present with the same content is skipped,
            // present with other content is rejected.
            match standing {
                Standing::New { first } => entities += u64::from(first),
                Standing::Present | Standing::Erased => {
                    counts.unchanged += 1;
                    continue;
                }
                Standing::Holds(content_hash) => {
                    let content = serde_json::to_value(&op).map_err(|e| e.to_string())?;
                    if content_hash == Some(hash_of(&content)?) {
                        counts.unchanged += 1;
                    } else {
                        reject(
                            format!(
                                "`{id}` revision {} is present with other content (ts-adopt-conflict)",
                                adopted.source_revid
                            ),
                            &mut counts,
                            &mut job,
                            &mut rejects,
                        );
                    }
                    continue;
                }
            }
            let actor = match &adopted.author {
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
            if let Err(e) = job.reconciled(id.as_str(), &mismatches) {
                return Err(job.abort(store, pipeline, cx, e, now).await);
            }
            let mut request = Request::new(tenant, job_attestation.as_actor(actor.as_deref()), now);
            request.budget = Budget::NONE;
            if adoption.history {
                request.revid = Some(adopted.source_revid);
                request.comment = adopted.comment.filter(|c| !c.is_empty());
            }
            if !progress.block.takes(&Graph::Local) {
                progress.flush(store, pipeline, &mut cx, &unit).await?;
            }
            progress.entity.queued(id.as_str(), adopted.source_revid);
            progress.block.push(
                Graph::Local,
                id.as_str().to_string(),
                request,
                Queued::Entity(op),
            );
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
    extra.insert("entities".into(), entities.into());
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
        accounts,
        rejects,
    })
}

/// What an adopted page revision came to.
enum PageOutcome {
    Written,
    Present,
    /// Passed over: it, or the page it is of, was erased here.
    Erased,
    Conflict(String),
}

/// The job-wide inputs a revision's write needs.
struct AdoptionUnit<'a> {
    tenant: &'a str,
    adoption: &'a Adoption,
    job_attestation: &'a Attestation,
    now: u64,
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

    /// The partition of `graph`.
    fn partition(&self, graph: &Graph) -> Result<u64, IngestError> {
        match graph {
            Graph::Local => Ok(self.local),
            _ => self.pages.ok_or_else(|| IngestError::NoPartition {
                tenant: self.tenant.to_string(),
                graph: "pages".into(),
            }),
        }
    }
}

/// What a queued revision is written from.
// A block holds a unit of them at most, so the variants' size difference costs little.
#[allow(clippy::large_enum_variant)]
enum Queued {
    Entity(Operation),
    Page(RawRecord),
}

/// The revisions decided and not yet written: one graph's, in order (0013 A88).
#[derive(Default)]
struct Block {
    graph: Option<Graph>,
    items: Vec<(Request, Queued)>,
    keys: std::collections::BTreeSet<String>,
}

impl Block {
    /// Whether a revision of `graph` can join the block: it is empty or of that graph.
    /// Entity and page revisions are not mixed, so that the revision IDs a
    /// `--current-only` adoption mints are taken in the order the revisions come.
    fn takes(&self, graph: &Graph) -> bool {
        self.graph.as_ref().is_none_or(|g| g == graph)
    }

    /// Whether a record under `key` of `graph` waits in the block.
    fn holds(&self, graph: &Graph, key: &str) -> bool {
        self.graph.as_ref() == Some(graph) && self.keys.contains(key)
    }

    fn push(&mut self, graph: Graph, key: String, request: Request, queued: Queued) {
        self.graph = Some(graph);
        self.keys.insert(key);
        self.items.push((request, queued));
    }
}

/// Where the job is: the entity and the page it is on, and the block it is filling.
#[derive(Default)]
struct Progress {
    entity: Resume,
    page: Resume,
    /// Pages written to for the first time by this run.
    new_pages: u64,
    block: Block,
}

impl Progress {
    /// Forgets what stood of the entity and the page the job is on, to have it read again.
    fn forget(&mut self) {
        self.entity = Resume::default();
        self.page = Resume::default();
    }

    /// What is known of the subject the job is on in `graph`.
    fn resume(&mut self, graph: &Graph) -> &mut Resume {
        match graph {
            Graph::Local => &mut self.entity,
            _ => &mut self.page,
        }
    }

    /// How revision `revid` of the entity or page under `key` stands to what the tenant
    /// holds of it (0035 §3).
    async fn standing<S: IngestStore>(
        &mut self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        unit: &AdoptionUnit<'_>,
        (graph, key): (&Graph, &str),
        revid: u64,
    ) -> Result<Standing, IngestError> {
        let history = unit.adoption.history;
        if self.resume(graph).key.as_deref() != Some(key) {
            // One the job comes back to while its records wait in the block is read once
            // they are written.
            if self.block.holds(graph, key) {
                self.flush(store, pipeline, cx, unit).await?;
            }
            let newest = Present::read(store, cx, unit.partition(graph)?, key).await?;
            if history && let Some((_, record)) = &newest {
                refuse_behind_current(key, record)?;
            }
            *self.resume(graph) = Resume {
                key: Some(key.to_string()),
                newest: newest.map(|(present, _)| present),
            };
        }
        // The content of a record still in the block is known once it is written.
        if self
            .resume(graph)
            .newest
            .is_some_and(|p| p.held == Held::Unwritten && (!history || p.revid == revid))
        {
            self.flush(store, pipeline, cx, unit).await?;
        }
        let Some(present) = self.resume(graph).newest else {
            return Ok(Standing::New { first: true });
        };
        Ok(match present.held {
            Held::Gone => Standing::Erased,
            _ if history && revid < present.revid => Standing::Present,
            _ if history && revid > present.revid => Standing::New { first: false },
            Held::Erased => Standing::Erased,
            Held::Content(hash) => Standing::Holds(Some(hash)),
            Held::Other if history => Standing::Present,
            Held::Unwritten | Held::Other => Standing::Holds(None),
        })
    }

    /// Writes the block ([`write_many`]), and takes from the records written the content
    /// of the newest record of the entity or page the job is on, for the resume check.
    async fn flush<S: IngestStore>(
        &mut self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        unit: &AdoptionUnit<'_>,
    ) -> Result<(), IngestError> {
        let block = std::mem::take(&mut self.block);
        let Some(graph) = block.graph else {
            return Ok(());
        };
        let entries: Vec<BlockEntry<'_>> = block
            .items
            .iter()
            .map(|(request, queued)| BlockEntry {
                request,
                payload: match queued {
                    Queued::Entity(op) => BlockPayload::Operation(op),
                    Queued::Page(raw) => BlockPayload::Raw(raw),
                },
            })
            .collect();
        let records = write_many(
            store,
            pipeline,
            cx,
            unit.partition(&graph)?,
            &graph,
            &entries,
            Budget::NONE,
            unit.registry,
        )
        .await?;
        let resume = self.resume(&graph);
        if let (Some(key), Some(present)) = (&resume.key, &mut resume.newest)
            && present.held == Held::Unwritten
            && let Some(hash) = records
                .iter()
                .rev()
                .find(|r| r.header().key.as_deref() == Some(key))
                .and_then(|r| r.body().content().content_hash())
        {
            present.held = Held::Content(hash);
        }
        Ok(())
    }
}

/// Queues one adopted page revision for its block, or finds it present (0035 §3, A13).
async fn adopt_page<S: IngestStore>(
    store: &S,
    pipeline: &Pipeline<S>,
    cx: &mut S::Cx,
    unit: &AdoptionUnit<'_>,
    page: AdoptedPage,
    progress: &mut Progress,
    surrogates: &mut BTreeMap<(String, String), String>,
) -> Result<PageOutcome, IngestError> {
    let tenant = unit.tenant;
    let key = page.page_id.to_string();
    let standing = progress
        .standing(
            store,
            pipeline,
            cx,
            unit,
            (&Graph::Pages, &key),
            page.source_revid,
        )
        .await?;
    match standing {
        Standing::New { first } => progress.new_pages += u64::from(first),
        Standing::Present => return Ok(PageOutcome::Present),
        Standing::Erased => return Ok(PageOutcome::Erased),
        Standing::Holds(content_hash) => {
            return Ok(if content_hash == Some(hash_of(&page.content)?) {
                PageOutcome::Present
            } else {
                PageOutcome::Conflict(format!(
                    "page {} revision {} is present with other content (ts-adopt-conflict)",
                    page.page_id, page.source_revid
                ))
            });
        }
    }
    let actor = match &page.author {
        Author::Job => Some(unit.job_attestation.actor.clone()),
        Author::Actor(key) => Some(key.clone()),
        Author::Hidden => None,
        Author::Surrogate { kind, raw } => Some(
            surrogate(
                store,
                pipeline,
                cx,
                tenant,
                (kind, raw),
                surrogates,
                unit.job_attestation,
                unit.now,
            )
            .await?,
        ),
    };
    let mut request = Request::new(
        tenant,
        unit.job_attestation.as_actor(actor.as_deref()),
        unit.now,
    );
    request.budget = Budget::NONE;
    if unit.adoption.history {
        request.revid = Some(page.source_revid);
        request.comment = page.comment.filter(|c| !c.is_empty());
    }
    if !progress.block.takes(&Graph::Pages) {
        progress.flush(store, pipeline, cx, unit).await?;
    }
    progress.page.queued(&key, page.source_revid);
    progress.block.push(
        Graph::Pages,
        key.clone(),
        request,
        Queued::Page(RawRecord {
            graph: "pages".into(),
            payload_type: page.payload_type,
            key: Some(key),
            page_id: Some(page.page_id),
            content: scatter_log::cbor::Value::from_json(&page.content),
            extra: page.extra,
        }),
    );
    Ok(PageOutcome::Written)
}

fn history_name(history: bool) -> &'static str {
    if history { "full" } else { "current" }
}

/// The content hash of a record with this content part.
fn hash_of(content: &serde_json::Value) -> Result<[u8; 32], IngestError> {
    scatter_log::body::Part::of(&scatter_log::cbor::Value::from_json(content))
        .map_err(|e| e.to_string())?
        .content_hash()
        .ok_or_else(|| IngestError::Store("content present".into()))
}

/// How a revision of the source stands to what the tenant holds of its entity or page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Not here: it is to be written.
    New {
        /// Nothing of the entity or page is here.
        first: bool,
    },
    /// Here, behind the newest record.
    Present,
    /// Here, and the newest record's content has this hash; `None` where that record is no
    /// revision.
    Holds(Option<[u8; 32]>),
    /// Passed over: its content was erased here, or its whole entity or page was
    /// (0035 A17).
    Erased,
}

/// The newest record present for an entity or a page, for the resume check.
#[derive(Debug, Clone, Copy)]
struct Present {
    /// The ID of the newest revision.
    revid: u64,
    held: Held,
}

/// What the newest record present still says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// Its content, by its hash.
    Content([u8; 32]),
    /// It waits in the block: its content is known once it is written.
    Unwritten,
    /// Its content was erased, and the entity or page stands.
    Erased,
    /// The entity or page was erased whole (01 §5.3).
    Gone,
    /// Another record followed the newest revision, which has none of its own: a version
    /// of a file, under its page's key.
    Other,
}

impl Present {
    /// The newest record under `key`, and what it holds. An erased one is present: its
    /// header still has the source's revision ID (01 §5.3).
    async fn read<S: IngestStore>(
        store: &S,
        cx: &mut S::Cx,
        partition: u64,
        key: &str,
    ) -> Result<Option<(Self, Record)>, IngestError> {
        let Some((offset, header)) = store.latest_for_key(cx, partition, key).await? else {
            return Ok(None);
        };
        let record = store
            .read(cx, partition, offset)
            .await?
            .ok_or_else(|| IngestError::Store(format!("`{key}`'s newest record is compacted")))?;
        let held = match record.body().content().content_hash() {
            None if store.erased_whole(cx, partition, key).await?.is_some() => Held::Gone,
            _ if header.revid.is_none() => Held::Other,
            Some(hash) => Held::Content(hash),
            None => Held::Erased,
        };
        let revid = match header.revid {
            Some(revid) => revid,
            None => store.highest_revid(cx, partition, key).await?.unwrap_or(0),
        };
        Ok(Some((Self { revid, held }, record)))
    }
}

/// Refuses to adopt the history of an entity whose newest record a `--current-only`
/// adoption wrote: it took a fresh revision ID, and history can no longer go in front of it
/// (0035 §7).
fn refuse_behind_current(key: &str, record: &Record) -> Result<(), IngestError> {
    if let Some(Operation::Adopt { source_revid, .. }) = record
        .body()
        .content()
        .value()
        .ok()
        .flatten()
        .and_then(|v| v.to_json().ok())
        .and_then(|v| serde_json::from_value::<Operation>(v).ok())
        && record.header().revid != Some(source_revid)
    {
        return Err(IngestError::AdoptionRefused(format!(
            "`{key}` was adopted with --current-only, so its history cannot be adopted in front of it; it is backfilled instead (0035 §7)"
        )));
    }
    Ok(())
}

/// What the job knows of the entity or the page it is on: revisions come grouped by
/// subject, so one lookup answers the resume check for all of a subject's revisions in a
/// unit of work.
#[derive(Debug, Default)]
struct Resume {
    key: Option<String>,
    newest: Option<Present>,
}

impl Resume {
    /// A revision of the subject joined the block: it is the newest, its content known
    /// once the block is written ([`Progress::flush`]).
    fn queued(&mut self, key: &str, revid: u64) {
        self.key = Some(key.to_string());
        self.newest = Some(Present {
            revid,
            held: Held::Unwritten,
        });
    }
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
