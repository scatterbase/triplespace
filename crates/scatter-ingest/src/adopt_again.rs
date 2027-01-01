//! What an adoption asks of a wiki that holds something already (0035 §3, §4, A20).
//!
//! **No number twice.** An adopted page, revision, entity and account keep the source's
//! numbers, and everything made here takes the next ones of the same sequences, above the
//! floors the adoption set. A later dump can hold a number that was given out here since:
//! [`refuse_given_out`] finds those before the job writes anything, and refuses. It looks
//! again at what was written meanwhile under the locks of the partitions that numbers are
//! drawn under, and the job raises the floors before it lets go of them: a number drawn
//! later is above the dump's. An entity's number alone is drawn with no lock held; the
//! write of a `create` refuses one that is not above the floors by then, or that has a
//! record ([`crate::write::write_many`]).
//!
//! **No account twice.** The names of the dump's accounts are set against the tenant's
//! under the lock that an account is made and renamed under ([`name_clashes`]), and the job
//! writes its accounts before it lets go of it.
//!
//! **No change passed over in silence.** A revision of the dump that is here already is
//! set against its record ([`differs`]): its content, its text and its comment. What one of
//! the two does not have to show, because it was erased here or withheld by the source, is
//! not compared, nor is what follows from something other than the revision: the parent it
//! names depends on the revisions the dump has, a statement's hashes and its snaks' data
//! types are computed, and an earlier release kept hashes that this one drops.

use std::collections::BTreeMap;

use scatter_log::body::{Body, Part};
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::Snak;

use crate::IngestError;
use crate::adopt::{AdoptedPage, Adoption, Floors};
use crate::store::{EarlierAdoption, IngestStore, RevisionAt, Span};

/// The source's numbers that an adoption writes, as the pass over the dump that finds the
/// floors lists them, in any order. A dump's own list is never short: one that leaves a
/// number out is not refused for it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceIds {
    /// The page IDs: entities' pages and document pages.
    pub pages: Vec<u64>,
    /// The revision IDs; none under `--current-only`, whose records take fresh ones.
    pub revisions: Vec<u64>,
    /// The entities' numbers, by minted type, as [`Floors::entity`] has them.
    pub entities: BTreeMap<String, Vec<u64>>,
    /// The accounts: each user ID with its name.
    pub users: BTreeMap<u64, String>,
}

impl SourceIds {
    /// Puts each list in order, for [`Self::has`].
    pub(crate) fn sort(&mut self) {
        for list in [&mut self.pages, &mut self.revisions]
            .into_iter()
            .chain(self.entities.values_mut())
        {
            list.sort_unstable();
            list.dedup();
        }
    }

    fn has(list: &[u64], n: u64) -> bool {
        list.binary_search(&n).is_ok()
    }
}

/// Whose a record is, by its attestation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wrote {
    /// An adoption job's.
    Adoption(u64),
    /// Anything else's: an edit here, an import.
    Here,
    /// Its attestation was erased, and nothing says.
    Untold,
}

/// Who wrote a record.
fn wrote(record: &Record, adoptions: &BTreeMap<u64, Option<Floors>>) -> Wrote {
    match record.body().attestation().value() {
        Ok(Some(a)) => match a.get("job").and_then(Value::as_u64) {
            Some(job) if adoptions.contains_key(&job) => Wrote::Adoption(job),
            _ => Wrote::Here,
        },
        _ => Wrote::Untold,
    }
}

/// The tenant's adoptions, the running one last once it has begun.
#[derive(Debug, Default)]
pub(crate) struct Adoptions {
    jobs: BTreeMap<u64, Option<Floors>>,
    /// The lowest floors any set: nothing below them was given out here since the first.
    /// All are 0 before the first.
    low: Floors,
    /// The floors in force from each one's start on, by the time of its start record: the
    /// highest that were set by then, since none is ever lowered.
    raised: Vec<(u64, Floors)>,
}

impl Adoptions {
    pub(crate) fn of(mut earlier: Vec<EarlierAdoption>) -> Self {
        earlier.sort_by_key(|a| a.started);
        let mut adoptions = Self::default();
        let mut low: Option<Floors> = None;
        for a in earlier {
            let floors = a.floors.clone().unwrap_or_default();
            low = Some(match low {
                None => floors,
                Some(l) => Floors {
                    // A type one of them names no floor for has none.
                    entity: l
                        .entity
                        .into_iter()
                        .filter_map(|(t, n)| floors.entity.get(&t).map(|m| (t, n.min(*m))))
                        .collect(),
                    page: l.page.min(floors.page),
                    revision: l.revision.min(floors.revision),
                    log: l.log.min(floors.log),
                    user: l.user.min(floors.user),
                },
            });
            adoptions.begun(a.job_id, a.started, a.floors);
        }
        adoptions.low = low.unwrap_or_default();
        adoptions
    }

    /// One more began, at the time of its start record: of the running job, from here on.
    pub(crate) fn begun(&mut self, job_id: u64, started: u64, floors: Option<Floors>) {
        let set = floors.clone().unwrap_or_default();
        let mut force = self
            .raised
            .last()
            .map(|(_, f)| f.clone())
            .unwrap_or_default();
        for (t, n) in set.entity {
            let e = force.entity.entry(t).or_default();
            *e = n.max(*e);
        }
        force.page = force.page.max(set.page);
        force.revision = force.revision.max(set.revision);
        force.log = force.log.max(set.log);
        force.user = force.user.max(set.user);
        self.raised.push((started, force));
        self.jobs.insert(job_id, floors);
    }

    /// Whether `record`, which no longer says who wrote it, was the source's: whether its
    /// number `n` was under the floors in force when it was written. What was made here then
    /// took a number above them. A floor that a later adoption raised says nothing of it.
    fn under_floor(&self, record: &Record, n: u64, floor: impl Fn(&Floors) -> u64) -> bool {
        let written = record.header().appended_at;
        self.raised
            .iter()
            .rfind(|(started, _)| *started <= written)
            .is_some_and(|(_, f)| n <= floor(f))
    }

    /// Whether an adoption wrote `record` under a number of the source's, `floor` being the
    /// floor of the number's kind: a discussion it converted, and a `--current-only`
    /// record's revision, took numbers above it (0035 §4). A record that no longer says who
    /// wrote it goes by the floors of its time ([`Self::under_floor`]).
    fn of_source(&self, record: &Record, n: u64, floor: impl Fn(&Floors) -> u64) -> bool {
        match wrote(record, &self.jobs) {
            Wrote::Adoption(job) => self
                .jobs
                .get(&job)
                .and_then(Option::as_ref)
                .is_none_or(|f| n <= floor(f)),
            Wrote::Here => false,
            Wrote::Untold => self.under_floor(record, n, floor),
        }
    }

    /// Whether `record` is a change made here to what an adoption wrote, or a thing made
    /// here: an edit, a move, an import. One that no longer says who wrote it goes by its
    /// revision ID and the floors of its time.
    fn is_local(&self, record: &Record) -> bool {
        match wrote(record, &self.jobs) {
            Wrote::Adoption(_) => false,
            Wrote::Here => true,
            Wrote::Untold => record
                .header()
                .revid
                .is_some_and(|n| !self.under_floor(record, n, |f| f.revision)),
        }
    }

    /// Whether `record` is a `--current-only` adoption's: its revision ID is a fresh one.
    fn is_current_only(&self, record: &Record) -> bool {
        record.header().revid.is_some_and(|n| {
            matches!(wrote(record, &self.jobs), Wrote::Adoption(_))
                && !self.of_source(record, n, |f| f.revision)
        })
    }
}

/// How many clashes a refusal names.
const NAMED: usize = 10;

/// How many records are read at once to see who wrote them.
const AT_ONCE: usize = 1000;

/// What was found under the dump's numbers.
#[derive(Default)]
struct Found {
    /// By page ID: what it is the ID of, and whether an adoption wrote any of it.
    pages: BTreeMap<u64, (String, bool)>,
    /// By revision ID: what it is a revision of, likewise.
    revisions: BTreeMap<u64, (String, bool)>,
}

/// What a record's page is, in words.
fn what(record: &Record) -> String {
    let h = record.header();
    match h.payload_type.rsplit('/').next() {
        Some("thread") => "a discussion".into(),
        Some("changeset") => match &h.key {
            Some(key) => format!("the page of `{key}`"),
            None => "an entity's page".into(),
        },
        _ => "a page".into(),
    }
}

impl Found {
    /// Looks at a partition's records from offset `from` on.
    async fn look<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        adoptions: &Adoptions,
        ids: &SourceIds,
        (partition, from): (u64, u64),
        (pages, revisions): (Span, Span),
    ) -> Result<(), IngestError> {
        if pages.is_empty() && revisions.is_empty() {
            return Ok(());
        }
        let listed = |n: Option<u64>, span: Span, list: &[u64]| {
            n.filter(|n| span.holds(*n) && SourceIds::has(list, *n))
        };
        let page = |n| listed(n, pages, &ids.pages);
        let revision = |n| listed(n, revisions, &ids.revisions);
        let offsets: Vec<u64> = store
            .numbered(cx, partition, from, pages, revisions)
            .await?
            .iter()
            .filter(|n| page(n.page_id).is_some() || revision(n.revid).is_some())
            .map(|n| n.offset)
            .collect();
        for some in offsets.chunks(AT_ONCE) {
            for record in store.read_many(cx, partition, some).await?.values() {
                let h = record.header();
                if let Some(p) = page(h.page_id) {
                    let adopted = adoptions.of_source(record, p, |f| f.page);
                    note(&mut self.pages, p, record, adopted);
                }
                if let Some(r) = revision(h.revid) {
                    let adopted = adoptions.of_source(record, r, |f| f.revision);
                    note(&mut self.revisions, r, record, adopted);
                }
            }
        }
        Ok(())
    }

    /// Notes the dump's page IDs that were given to something with no record under them,
    /// those that the `log` names from offset `from` on among them.
    async fn take<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        ids: &SourceIds,
        drawn: &Drawn,
        from: u64,
    ) -> Result<(), IngestError> {
        let (Some(log), Some(pages)) = (drawn.log, drawn.pages) else {
            return Ok(());
        };
        let span = Span {
            above: 0,
            to: ids.pages.last().copied().unwrap_or(0),
        };
        if span.is_empty() {
            return Ok(());
        }
        let mut taken = store.page_ids_taken(cx, tenant, span, log, from).await?;
        taken.retain(|(id, _)| SourceIds::has(&ids.pages, *id) && !self.pages.contains_key(id));
        for some in taken.chunks(AT_ONCE) {
            let keys: Vec<String> = some.iter().map(|(id, _)| id.to_string()).collect();
            let recorded = store.latest_for_keys(cx, pages, &keys).await?;
            for (id, what) in some {
                if !recorded.contains_key(&id.to_string()) {
                    self.pages.insert(*id, (what.clone(), false));
                }
            }
        }
        Ok(())
    }
}

/// Notes what a number is of, and that an adoption wrote it where one of its records says so.
fn note(found: &mut BTreeMap<u64, (String, bool)>, n: u64, record: &Record, adopted: bool) {
    found.entry(n).or_insert_with(|| (what(record), false)).1 |= adopted;
}

/// The partitions an adoption's start is checked under: those its numbers are drawn under.
pub(crate) struct Drawn {
    /// The tenant's `actors`, where user IDs are drawn and accounts take their names.
    pub(crate) actors: Option<u64>,
    /// Its `log`, where a reserved title and a restriction set take a page ID.
    pub(crate) log: Option<u64>,
    /// Its `local`.
    pub(crate) local: u64,
    /// Its `pages`.
    pub(crate) pages: Option<u64>,
}

/// Refuses the adoption where the dump has a number this wiki gave out itself: a page ID, a
/// revision ID, an entity's ID or a user ID, the first of them named and all counted; and
/// before that where the two disagree on an account's name ([`name_clashes`]). A source's
/// log IDs are written nowhere, so none of them can clash (0035 §4).
///
/// What an earlier adoption wrote is the source's, and so is what was erased of it. Of a
/// number at or below the floors of every earlier adoption nothing was given out since the
/// first, so a second run over one dump looks for none.
///
/// Takes the locks of the partitions the numbers are drawn under, in the order of 03 §9.10,
/// and the caller raises the floors in the same unit of work. The partitions are read before
/// the locks are taken, and after it only what was appended since. `earlier` is what
/// `adoptions` is of: where another adoption has begun by the time the locks are held, or an
/// entity source was opened, what was read says nothing, and the answer is `false`. The
/// caller then gives the locks back and begins again.
///
/// 0035 §4 (A20).
///
/// # Errors
///
/// [`IngestError::AdoptionRefused`]; the store's.
pub(crate) async fn refuse_given_out<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    adoption: &Adoption,
    earlier: &[EarlierAdoption],
    adoptions: &Adoptions,
    drawn: &Drawn,
) -> Result<bool, IngestError> {
    let ids = &adoption.ids;
    let span = |list: &[u64], above: u64| Span {
        above,
        to: list.last().copied().unwrap_or(0),
    };
    let partitions = store.numbered_partitions(cx, tenant).await?;
    let mut found = Found::default();
    let mut read = Vec::with_capacity(partitions.len());
    for &p in &partitions {
        let size = store.partition_size(cx, p).await?;
        // A partition that began with an adoption has nothing older than its floors. One
        // that was written to before has, and is looked through for every number.
        let first = match size {
            0 => None,
            _ => store.read(cx, p, 0).await?,
        };
        let low = match first {
            Some(first) if matches!(wrote(&first, &adoptions.jobs), Wrote::Adoption(_)) => {
                adoptions.low.clone()
            }
            _ => Floors::default(),
        };
        let spans = (
            span(&ids.pages, low.page),
            span(&ids.revisions, low.revision),
        );
        read.push(((p, size), spans));
        found.look(store, cx, adoptions, ids, (p, 0), spans).await?;
    }
    let named = match drawn.log {
        Some(log) => store.partition_size(cx, log).await?,
        None => 0,
    };
    found.take(store, cx, tenant, ids, drawn, 0).await?;
    // A source's sync begins and ends its job in the `log` with the source's partition held.
    let (own, sources): (Vec<u64>, Vec<u64>) = partitions
        .iter()
        .partition(|p| **p == drawn.local || Some(**p) == drawn.pages);
    let accounts_and_log = [drawn.actors, drawn.log].into_iter().flatten();
    for p in sources.into_iter().chain(accounts_and_log).chain(own) {
        store.lock_partition(cx, p).await?;
    }
    if store.adoptions(cx, tenant).await? != earlier
        || store.numbered_partitions(cx, tenant).await? != partitions
    {
        return Ok(false);
    }
    refuse_names(store, cx, tenant, adoption).await?;
    for (since, spans) in read {
        found.look(store, cx, adoptions, ids, since, spans).await?;
    }
    found.take(store, cx, tenant, ids, drawn, named).await?;

    let mut clashes = Vec::new();
    for (id, (what, adopted)) in found.pages {
        if !adopted {
            clashes.push(format!("page {id} is {what} here"));
        }
    }
    for (id, (what, adopted)) in found.revisions {
        if !adopted {
            clashes.push(format!("revision {id} is of {what} here"));
        }
    }
    clashes.extend(entities_given_out(store, cx, tenant, adoption, adoptions, drawn.local).await?);
    if let Some(actors) = drawn.actors {
        clashes.extend(users_given_out(store, cx, adoption, adoptions, actors).await?);
    }
    if clashes.is_empty() {
        return Ok(true);
    }
    Err(IngestError::AdoptionRefused(format!(
        "{} of the dump's IDs {} given out by this wiki itself, and two things cannot share one (0035 §4):\n  {}\nNothing was written. Pages the source has made since can be brought by an import, which gives them new IDs",
        clashes.len(),
        if clashes.len() == 1 { "was" } else { "were" },
        first_of(&clashes),
    )))
}

/// The first of what a refusal is for, a line each, and how many more there are.
fn first_of(clashes: &[String]) -> String {
    let named = clashes[..clashes.len().min(NAMED)].join("\n  ");
    match clashes.len().saturating_sub(NAMED) {
        0 => named,
        more => format!("{named}\n  and {more} more"),
    }
}

/// Refuses the adoption where its accounts disagree with the tenant's, by the names they have
/// under the lock of `actors`.
async fn refuse_names<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    adoption: &Adoption,
) -> Result<(), IngestError> {
    let accounts: Vec<(String, String)> = adoption
        .accounts
        .iter()
        .filter_map(|draft| Some((draft.key.clone()?, name_of(&draft.body)?)))
        .collect();
    let mut held = Vec::new();
    for some in accounts.chunks(AT_ONCE) {
        let (keys, names): (Vec<String>, Vec<String>) = some.iter().cloned().unzip();
        held.extend(store.named_accounts(cx, tenant, &keys, &names).await?);
    }
    held.sort();
    held.dedup();
    let clashes = name_clashes(&held, &accounts);
    if clashes.is_empty() {
        return Ok(());
    }
    Err(IngestError::AdoptionRefused(format!(
        "the dump's accounts disagree with accounts the tenant already has, so adoption would give two accounts one name or rename one (0035 §5):\n  {}\nNothing was written. The owner must be created under the source's own user ID and name (`instance create --owner <user_id> --owner-name <name>`, 07 §2.5)",
        first_of(&clashes)
    )))
}

/// Where the source's accounts disagree with the tenant's (0035 §5, A16): a source account
/// whose name another key already holds, or a key already held under another name. Account
/// names are unique on a tenant, as on MediaWiki, and the adoption leaves an account it finds
/// present as it is (07 §2.5), so either case would leave the tenant with two accounts of one
/// name or the source's account under the wrong name. `held` and `adopted` are
/// `(actor key, name)` pairs.
fn name_clashes(held: &[(String, String)], adopted: &[(String, String)]) -> Vec<String> {
    let names: BTreeMap<&str, &str> = adopted.iter().map(|(k, n)| (&**k, &**n)).collect();
    let keys: BTreeMap<&str, &str> = adopted.iter().map(|(k, n)| (&**n, &**k)).collect();
    let mut out = Vec::new();
    for (k, n) in held {
        if let Some(key) = keys.get(&**n).filter(|key| **key != k) {
            out.push(format!(
                "`{n}` is {key} in the dump, but the tenant's {k} has that name"
            ));
        }
        if let Some(name) = names.get(&**k).filter(|name| **name != n) {
            out.push(format!(
                "{k} is `{name}` in the dump, but the tenant has it as `{n}`"
            ));
        }
    }
    out
}

/// The dump's entities whose numbers were given out here: those with a record that no
/// adoption wrote, and those kept for a create that has still to come.
async fn entities_given_out<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    tenant: &str,
    adoption: &Adoption,
    adoptions: &Adoptions,
    local: u64,
) -> Result<Vec<String>, IngestError> {
    let listed = |id: &EntityId| {
        let (Some(t), Some(n)) = (id.implied_entity_type(), id.numeric_id()) else {
            return false;
        };
        n > adoptions.low.entity.get(t).copied().unwrap_or(0)
            && adoption
                .ids
                .entities
                .get(t)
                .is_some_and(|list| SourceIds::has(list, n))
    };
    let mut out = Vec::new();
    if store.partition_size(cx, local).await? > 0 {
        let keys: Vec<String> = adoption
            .ids
            .entities
            .iter()
            .filter_map(|(t, list)| {
                let letter = match t.as_str() {
                    "item" => 'Q',
                    "property" => 'P',
                    "lexeme" => 'L',
                    _ => return None,
                };
                let low = adoptions.low.entity.get(t).copied().unwrap_or(0);
                Some(
                    list.iter()
                        .filter(move |n| **n > low)
                        .map(move |n| format!("{letter}{n}")),
                )
            })
            .flatten()
            .collect();
        for some in keys.chunks(AT_ONCE) {
            let newest = store.latest_for_keys(cx, local, some).await?;
            let offsets: Vec<u64> = newest.values().map(|(offset, _)| *offset).collect();
            for record in store.read_many(cx, local, &offsets).await?.values() {
                let h = record.header();
                if let (Some(key), Some(page)) = (&h.key, h.page_id)
                    && !adoptions.of_source(record, page, |f| f.page)
                {
                    out.push(format!("`{key}` was made here"));
                }
            }
        }
    }
    for id in store.entities_reserved(cx, tenant).await? {
        if listed(&id) {
            out.push(format!("`{id}` is reserved here for an entity to come"));
        }
    }
    Ok(out)
}

/// The dump's accounts whose user IDs were given out here: those above the floors whose key
/// is an account's that never had the name the source's has. One that had it is the source's
/// own, renamed here or not, as is an owner made under the ID and the name it has there
/// (07 §2.5). One that lost its names here says nothing, and was the source's where its
/// number is not above the floors of the time it was made.
async fn users_given_out<S: IngestStore>(
    store: &S,
    cx: &mut S::Cx,
    adoption: &Adoption,
    adoptions: &Adoptions,
    actors: u64,
) -> Result<Vec<String>, IngestError> {
    let users: BTreeMap<String, (u64, &str)> = adoption
        .ids
        .users
        .iter()
        .filter(|(n, _)| **n > adoptions.low.user)
        .map(|(n, name)| (format!("{}:{n}", adoption.issuer), (*n, name.as_str())))
        .collect();
    let keys: Vec<String> = users.keys().cloned().collect();
    let mut out = Vec::new();
    for some in keys.chunks(AT_ONCE) {
        let newest = store.latest_for_keys(cx, actors, some).await?;
        let offsets: Vec<u64> = newest.values().map(|(offset, _)| *offset).collect();
        for record in store.read_many(cx, actors, &offsets).await?.values() {
            let Some(key) = record.header().key.as_deref() else {
                continue;
            };
            let Some(&(n, name)) = users.get(key) else {
                continue;
            };
            if name_of(record.body()).as_deref() == Some(name) {
                continue;
            }
            let records = store.records_of_key(cx, actors, key).await?;
            let was = records
                .iter()
                .any(|r| name_of(r.body()).as_deref() == Some(name));
            let lost = records.iter().any(|r| r.body().content().is_erased());
            let source = records
                .first()
                .is_some_and(|made| adoptions.under_floor(made, n, |f| f.user));
            if !(was || lost && source) {
                out.push(format!("user `{key}` is another account here"));
            }
        }
    }
    Ok(out)
}

/// The name an actor's record gives.
fn name_of(body: &Body) -> Option<String> {
    let content = body.content().value().ok()??;
    content.get("name")?.as_text().map(str::to_owned)
}

/// How a revision of the source stands to what the tenant holds of its entity or page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Not here: it is to be written.
    New {
        /// Nothing of the entity or page is here.
        first: bool,
    },
    /// Here, and the same as far as both sides say.
    Same,
    /// Passed over: it is the newest revision here and its content was erased, or its whole
    /// entity or page was (0035 A17).
    Erased,
    /// Here, and not the same.
    Other(Differs),
    /// Here as a revision of something else, under this key.
    Elsewhere(String),
    /// Not here, and its page was changed here since an adoption last wrote it: written now
    /// it would stand over that change.
    Changed,
    /// Not here, behind a later revision of its entity or page that is.
    Behind,
}

impl Standing {
    /// Whether it is a conflict (`ts-adopt-conflict`), and how it is told.
    pub(crate) fn conflict(&self) -> Option<String> {
        Some(match self {
            Self::Other(differs) => format!("is present with {differs}"),
            Self::Elsewhere(key) => format!("is a revision of `{key}` here"),
            Self::Changed => "is new, and its page was changed here since it was adopted".into(),
            _ => return None,
        })
    }
}

/// What the tenant holds of one entity or page.
#[derive(Debug, Clone, Copy)]
struct Held {
    /// The newest revision ID.
    revid: u64,
    /// The entity or page was erased whole (01 §5.3).
    gone: bool,
    /// The newest revision was made here ([`Adoptions::is_local`]); without the history,
    /// all of it was.
    local: bool,
}

/// What the tenant holds of the entities and pages that a unit of work has revisions of:
/// read at once, under the unit's locks.
#[derive(Default)]
pub(crate) struct Here {
    held: BTreeMap<(u64, String), Held>,
    /// With the history, where each of the unit's revisions is.
    at: BTreeMap<u64, RevisionAt>,
    /// Without it, the records of each subject to compare with, one of which has to say the
    /// same: what an adoption wrote last, as an edit here on top of it is no business of the
    /// dump's.
    adopted: BTreeMap<(u64, String), Vec<u64>>,
    /// Without it, what a page's adopted revisions say together of its title, its namespace
    /// and its model, where the newest is an `edit`, which does not repeat them.
    named: BTreeMap<String, serde_json::Value>,
    records: BTreeMap<(u64, u64), Record>,
}

/// A revision of the dump by the partition it goes to, its key and its revision ID.
pub(crate) type Wanted = (u64, String, u64);

impl Here {
    /// Reads what is here of `wanted`, by statements over the whole unit.
    ///
    /// # Errors
    ///
    /// [`IngestError::AdoptionRefused`] for the history of an entity or page whose newest
    /// revision a `--current-only` adoption wrote: it took a fresh revision ID, and history
    /// can no longer go in front of it (0035 §7). The store's.
    pub(crate) async fn read<S: IngestStore>(
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        adoption: &Adoption,
        adoptions: &Adoptions,
        wanted: &[Wanted],
    ) -> Result<Self, IngestError> {
        let mut here = Self::default();
        let mut keys: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        for (partition, key, _) in wanted {
            let of = keys.entry(*partition).or_default();
            if of.last() != Some(key) {
                of.push(key.clone());
            }
        }
        // The newest record of each subject, and with the history each revision's own.
        let mut newest: Vec<(u64, String, u64, Option<u64>)> = Vec::new();
        let mut offsets: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (partition, mut keys) in keys {
            keys.sort_unstable();
            keys.dedup();
            for (key, (offset, header)) in store.latest_for_keys(cx, partition, &keys).await? {
                offsets.entry(partition).or_default().push(offset);
                newest.push((partition, key, offset, header.revid));
            }
        }
        if adoption.history {
            let revids: Vec<u64> = wanted.iter().map(|(_, _, revid)| *revid).collect();
            here.at = store.revisions_at(cx, tenant, &revids).await?;
            here.find_unlisted(store, cx, wanted, &newest).await?;
            for at in here.at.values() {
                offsets.entry(at.partition).or_default().push(at.offset);
            }
        }
        for (partition, mut offsets) in offsets {
            offsets.sort_unstable();
            offsets.dedup();
            for (offset, record) in store.read_many(cx, partition, &offsets).await? {
                here.records.insert((partition, offset), record);
            }
        }
        for (partition, key, offset, revid) in newest {
            here.hold(
                store,
                cx,
                (adoption, adoptions),
                (partition, key),
                (offset, revid),
            )
            .await?;
        }
        Ok(here)
    }

    /// Looks in the log for the revisions that should be here and have no row: behind the
    /// newest record of their subject, as one is whose record was erased.
    async fn find_unlisted<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        wanted: &[Wanted],
        newest: &[(u64, String, u64, Option<u64>)],
    ) -> Result<(), IngestError> {
        let newest: BTreeMap<(u64, &str), Option<u64>> = newest
            .iter()
            .map(|(partition, key, _, revid)| ((*partition, key.as_str()), *revid))
            .collect();
        let mut missing: BTreeMap<(u64, &str), Vec<u64>> = BTreeMap::new();
        for (partition, key, revid) in wanted {
            let subject = (*partition, key.as_str());
            if !self.at.contains_key(revid)
                && newest
                    .get(&subject)
                    .is_some_and(|n| n.is_none_or(|n| *revid <= n))
            {
                missing.entry(subject).or_default().push(*revid);
            }
        }
        for ((partition, key), revids) in missing {
            for (revid, offset) in store.offsets_of_revids(cx, partition, key, &revids).await? {
                let key = key.to_string();
                self.at.insert(
                    revid,
                    RevisionAt {
                        partition,
                        key,
                        offset,
                    },
                );
            }
        }
        Ok(())
    }

    /// Notes what is held of a subject, whose newest record is at `offset`.
    async fn hold<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        (adoption, adoptions): (&Adoption, &Adoptions),
        (partition, key): (u64, String),
        (offset, revid): (u64, Option<u64>),
    ) -> Result<(), IngestError> {
        let compacted = || IngestError::Store(format!("`{key}`'s newest record is compacted"));
        let mut newest = self
            .records
            .get(&(partition, offset))
            .ok_or_else(compacted)?
            .clone();
        let gone = newest.body().content().is_erased()
            && store.erased_whole(cx, partition, &key).await?.is_some();
        // A version of a file is a record under its page's key and no revision of the page.
        let revid = if let Some(revid) = revid {
            revid
        } else {
            let revid = store.highest_revid(cx, partition, &key).await?.unwrap_or(0);
            if let Some(offset) = store.offset_of_revid(cx, partition, &key, revid).await? {
                newest = store
                    .read(cx, partition, offset)
                    .await?
                    .ok_or_else(compacted)?;
            }
            revid
        };
        let local = if gone {
            false
        } else if !adoption.history {
            self.hold_adopted(store, cx, adoptions, (partition, &key), newest)
                .await?
        } else if adoptions.is_current_only(&newest) {
            return Err(IngestError::AdoptionRefused(format!(
                "`{key}` was adopted with --current-only, so its history cannot be adopted in front of it; it is backfilled instead (0035 §7)"
            )));
        } else {
            adoptions.is_local(&newest)
        };
        let held = Held { revid, gone, local };
        self.held.insert((partition, key), held);
        Ok(())
    }

    /// Notes the records that `--current-only` is compared with: the newest itself, or the
    /// last an adoption wrote under it, and after that one each that lost the attestation
    /// that said whose it was. The first record of a page or an entity of the source is an
    /// adoption's, whatever it lost: its ID was never given out here. Says whether the
    /// subject was made here, where it has none of these.
    async fn hold_adopted<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        adoptions: &Adoptions,
        (partition, key): (u64, &str),
        newest: Record,
    ) -> Result<bool, IngestError> {
        let wrote = |r: &Record| wrote(r, &adoptions.jobs);
        let whole = |r: &Record| names(r).is_none_or(|n| n.get("title").is_some());
        let compared = if matches!(wrote(&newest), Wrote::Adoption(_)) && whole(&newest) {
            vec![newest]
        } else {
            let mut records = store.records_of_key(cx, partition, key).await?;
            records.retain(|r| r.header().revid.is_some() && wrote(r) != Wrote::Here);
            let mut named = serde_json::Map::new();
            for names in records.iter().filter_map(names) {
                named.extend(names);
            }
            if !named.is_empty() {
                self.named.insert(key.to_string(), named.into());
            }
            let last = records
                .iter()
                .rposition(|r| matches!(wrote(r), Wrote::Adoption(_)))
                .unwrap_or(0);
            records.split_off(last.min(records.len()))
        };
        let offsets: Vec<u64> = compared.iter().map(|r| r.header().offset).collect();
        let made_here = offsets.is_empty();
        self.adopted.insert((partition, key.to_string()), offsets);
        for record in compared {
            self.records
                .insert((partition, record.header().offset), record);
        }
        Ok(made_here)
    }

    /// How a revision of the dump stands to what was here when the unit began.
    ///
    /// # Errors
    ///
    /// As [`differs`].
    pub(crate) fn standing(
        &self,
        (partition, key, revid): &Wanted,
        said: Said<'_>,
        comment: Option<&str>,
        history: bool,
    ) -> Result<Standing, IngestError> {
        let subject = (*partition, key.clone());
        let held = self.held.get(&subject);
        if held.is_some_and(|h| h.gone) {
            return Ok(Standing::Erased);
        }
        let offsets = if history {
            match self.at.get(revid) {
                Some(at) if at.partition == *partition && at.key == *key => vec![at.offset],
                Some(at) => return Ok(Standing::Elsewhere(at.key.clone())),
                None => Vec::new(),
            }
        } else {
            self.adopted.get(&subject).cloned().unwrap_or_default()
        };
        let mut other = None;
        for offset in &offsets {
            let record = self
                .records
                .get(&(*partition, *offset))
                .ok_or_else(|| IngestError::Store(format!("`{key}`'s record is compacted")))?;
            match differs(said, comment, history, record, self.named.get(key))? {
                Some(differs) => other = Some(differs),
                None if record.body().content().is_erased()
                    && (!history || held.is_some_and(|h| h.revid == *revid)) =>
                {
                    return Ok(Standing::Erased);
                }
                None => return Ok(Standing::Same),
            }
        }
        if let Some(differs) = other {
            return Ok(Standing::Other(differs));
        }
        Ok(match held {
            None => Standing::New { first: true },
            Some(h) if h.local => Standing::Changed,
            Some(h) if *revid < h.revid => Standing::Behind,
            Some(_) => Standing::New { first: false },
        })
    }
}

/// What a page's record says of its namespace, its title and its model; `None` for a record
/// that is no page's, or whose content is gone.
fn names(record: &Record) -> Option<serde_json::Map<String, serde_json::Value>> {
    let content = record.body().content().value().ok()??.to_json().ok()?;
    let serde_json::Value::Object(content) = content else {
        return None;
    };
    matches!(
        content.get("op").and_then(serde_json::Value::as_str),
        Some("create" | "edit")
    )
    .then(|| {
        content
            .into_iter()
            .filter(|(k, _)| matches!(k.as_str(), "ns" | "title" | "model"))
            .collect()
    })
}

/// What of a revision is not the same here as in the dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Differs {
    content: bool,
    text: bool,
    comment: bool,
}

impl std::fmt::Display for Differs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<&str> = [
            (self.content, "content"),
            (self.text, "text"),
            (self.comment, "comment"),
        ]
        .into_iter()
        .filter_map(|(differs, part)| differs.then_some(part))
        .collect();
        match parts.split_last() {
            Some((last, [])) => write!(f, "other {last}"),
            Some((last, rest)) => write!(f, "other {} and {last}", rest.join(", ")),
            None => write!(f, "nothing other"),
        }
    }
}

/// What a revision of the dump would be written as.
#[derive(Clone, Copy)]
pub(crate) enum Said<'a> {
    /// An entity's: the operation, its statements' IDs filled in as a write fills them.
    Entity(&'a Operation),
    /// A document page's.
    Page(&'a AdoptedPage),
}

/// What is not the same in `record` as in the dump's revision, or `None` where nothing is.
/// With `history` the record is the source's revision, and its comment and what the source
/// said of it count; without it the state alone does, `named` being what the page's records
/// say of its title, its namespace and its model where this one does not repeat them.
///
/// # Errors
///
/// A part that does not decode.
pub(crate) fn differs(
    said: Said<'_>,
    comment: Option<&str>,
    history: bool,
    record: &Record,
    named: Option<&serde_json::Value>,
) -> Result<Option<Differs>, IngestError> {
    let body = record.body();
    let (content, extra) = match said {
        Said::Entity(op) => (serde_json::to_value(op).map_err(|e| e.to_string())?, None),
        Said::Page(page) => (page.content.clone(), Some(page.extra.first())),
    };
    let mut out = Differs::default();
    // Parts both sides lack or withhold say nothing; those the record names as withheld are
    // read from its content, where that is still here.
    let mut withheld = withheld_in(&content);
    let told = !body.content().is_erased();
    let encoded = scatter_log::cbor::encode(&Value::from_json_owned(content.clone()))
        .map_err(|e| e.to_string())?;
    if let Some(bytes) = body.content().bytes()
        && bytes != encoded
    {
        let here = body
            .content()
            .value()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| IngestError::Store("a present part has a value".into()))?
            .to_json()
            .map_err(|e| e.to_string())?;
        withheld.extend(withheld_in(&here));
        out.content = match said {
            Said::Entity(op) => !same_entity(op, here, history),
            Said::Page(_) => !same_page(&content, named.unwrap_or(&here), history),
        };
    }
    let is_withheld = |part: &str| withheld.iter().any(|w| w == part);
    if let Some(text) = extra
        && !is_withheld("text")
        && !body.part(TEXT).is_some_and(Part::is_erased)
    {
        let dumps = text
            .map(scatter_log::cbor::encode)
            .transpose()
            .map_err(|e| e.to_string())?;
        // Without the content nothing says whether the source withheld the text.
        out.text = (told || body.part(TEXT).is_some())
            && body.part(TEXT).and_then(Part::bytes) != dumps.as_deref();
    }
    if history && !is_withheld("comment") && !body.comment().is_erased() {
        let here = body.comment().value().map_err(|e| e.to_string())?;
        let here = here.as_ref().and_then(Value::as_text).unwrap_or_default();
        out.comment = (told || !here.is_empty()) && here != comment.unwrap_or_default();
    }
    Ok((out != Differs::default()).then_some(out))
}

/// The index of a page record's text, the first part its type adds.
const TEXT: usize = scatter_log::body::CORE_PARTS;

/// The parts a record's content says the source withheld (0035 A14).
fn withheld_in(content: &serde_json::Value) -> Vec<String> {
    content
        .get("withheld")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_owned))
        .collect()
}

/// Whether an `adopt` here says what the dump's does, each read as this release reads it.
fn same_entity(dump: &Operation, here: serde_json::Value, history: bool) -> bool {
    let Ok(here) = serde_json::from_value::<Operation>(here) else {
        return false;
    };
    let (
        Operation::Adopt {
            entity: theirs,
            redirect: to,
            source_time: at,
            source_pageid: page,
            minor: small,
            withheld: hid,
            ..
        },
        Operation::Adopt {
            entity,
            redirect,
            source_time,
            source_pageid,
            minor,
            withheld,
            ..
        },
    ) = (dump, here)
    else {
        return false;
    };
    let hidden = hid.iter().chain(&withheld).any(|w| w == "content");
    let state = hidden
        || (*to == redirect
            && match (theirs, entity) {
                (None, None) => true,
                (Some(a), Some(b)) => plain(a.clone()) == plain(b),
                _ => false,
            });
    state && (!history || (*at == source_time && *page == source_pageid && *small == minor))
}

/// An entity without what is computed from the rest or from elsewhere: the hashes of its
/// snaks and references, which a release before 0006 A48 kept, and its snaks' data types,
/// which are its properties' (05 §3.7).
fn plain(mut entity: Entity) -> Entity {
    let bare = |snak: &mut Snak| {
        snak.hash = None;
        snak.datatype = None;
    };
    for statement in entity.statements.values_mut().flatten() {
        bare(&mut statement.mainsnak);
        statement.qualifiers.values_mut().flatten().for_each(bare);
        for reference in &mut statement.references {
            reference.hash = None;
            reference.snaks.values_mut().flatten().for_each(bare);
        }
    }
    entity
}

/// Whether a page's record here says what the dump's does; without the history, of the
/// page's namespace, title and model alone. A revision is a `create`, which has these, where
/// the dump has none of its page before it, and otherwise an `edit`, which has a model where
/// the one before it had another: they are compared where both records have them.
fn same_page(dump: &serde_json::Value, here: &serde_json::Value, history: bool) -> bool {
    let unsaid = |v: Option<&serde_json::Value>| {
        v.is_none_or(|v| v.is_null() || *v == serde_json::Value::Bool(false))
    };
    let of_page = ["ns", "title", "model"].iter().all(|field| {
        let (theirs, ours) = (dump.get(field), here.get(field));
        theirs == ours || unsaid(theirs) || unsaid(ours)
    });
    let of_revision = ["minor", "source_revid", "source_time"]
        .iter()
        .all(|field| {
            let (theirs, ours) = (dump.get(field), here.get(field));
            theirs == ours || (unsaid(theirs) && unsaid(ours))
        });
    of_page && (!history || of_revision)
}

#[cfg(test)]
mod name_clash_tests {
    use super::name_clashes;

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, n)| ((*k).to_string(), (*n).to_string()))
            .collect()
    }

    // 0035 §5, A16
    #[test]
    fn an_owner_under_another_id_with_a_source_name_is_refused() {
        let held = pairs(&[("t:3", "Librarybase")]);
        let adopted = pairs(&[("t:1", "Librarybase")]);
        assert_eq!(name_clashes(&held, &adopted).len(), 1);
    }

    #[test]
    fn an_owner_under_a_source_id_with_another_name_is_refused() {
        let held = pairs(&[("t:3", "Harej")]);
        let adopted = pairs(&[("t:3", "Librarybase")]);
        assert_eq!(name_clashes(&held, &adopted).len(), 1);
    }

    #[test]
    fn the_owner_as_the_source_has_it_and_a_rerun_pass() {
        let held = pairs(&[("t:3", "Harej"), ("t:1", "Librarybase")]);
        let adopted = pairs(&[("t:1", "Librarybase"), ("t:3", "Harej")]);
        assert!(name_clashes(&held, &adopted).is_empty());
    }
}
