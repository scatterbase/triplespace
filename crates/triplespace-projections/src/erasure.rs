//! Erasure (01 §5; 0006 §7, A38): what an `erase` record says, and what an erasure
//! changes in the views besides the record itself.
//!
//! An `erase` record says two things in two parts ([`Erase`]; 0006 A80). Its content names
//! what it erased, the targets and their parts, which everyone may read. Its basis, the
//! reason class and the reference to the authority, is a part of its own, which only a
//! holder of `ts-viewerasures` is given (09 §6.6). A record written before the basis had a
//! part holds it in its content, and is read as it is; [`basis_part`] says which of the
//! two a record is. The basis of a record that took a thing whole says as well what the
//! thing was under ([`crate::gone`]; 0126 A83), so that it stays hidden from whom it was.
//!
//! A rebuild needs nothing here: it replays each target already erased in the log, and
//! the projections derive from an erased body what they derive on any replay (an erased
//! change set is left out of the fold, an erased page record writes no text, an activity
//! row carries the erased parts' bits). An erasure made while the views stand must bring
//! them to that same state, and [`dispatch`] does, in the writer's unit of work: the
//! targets' activity rows, their stored revision states, the entity's later states and its
//! composition, and the layers of 03 §9.6 that hold a public form of the target. The
//! `erase` record's own projections are its `erase/erase` row (`crate::activity`) and
//! the inbox rows of its targets (`triplespace-notify`).
//!
//! **The handlers are a list, and the list is the registry's** (03 §9.10; 0126 §2).
//! [`handlers`] names, in the order an erasure calls them, each module that an entry of
//! the registries names for an erasure (`erase = { rederive = … }`), with the function
//! that does its work; [`dispatch`] calls each one whose entries hold a part the erasure
//! took, and nothing else calls them. Each reports the subjects whose answers it
//! changed, and the dispatch turns those into the generation bumps, the purge tags, the
//! update stream's queue and the `VACUUM`. A handler of a crate above this one (the
//! accounts service's, the update stream's) is named as due, and the entry point of
//! `triplespace-api-ingest` calls it. [`check_handlers`] holds the list against the
//! registries both ways.
//!
//! The same list says how each handler that an entry names for a hiding
//! (`hide = { flag = … }`) is run, and [`crate::hiding::dispatch`] calls those, a step of
//! the pipeline at a time.
//!
//! What an erasure may take is its entry point's to check (`triplespace-api-ingest`;
//! 03 §9.10): a revision of a tenant's `local` and `pages` partitions ([`reached`]), a
//! part of a record of its `actors`, `log` and `config`, a record a service wrote and its
//! holder removes, or, by a takedown, every record of an entity of a mirror or of one of
//! the tenant's entity sources.
//!
//! A page record's text is its `text` part, which may be erased but on the
//! page's latest revision, since the page's text, links and categories are drawn from it,
//! and MediaWiki refuses to hide it too ([`current_page_revision`]). A page record's
//! `content` part is its operation, the title and content model it sets, without which a
//! rebuild would lose the page or its move, so it is not erased on its own.
//!
//! By subject (0006 A39), an erasure takes every revision of an entity or a page: the
//! entity's by its key, which the `erase` record names; the page's by page ID, as offsets,
//! since a page's first record carries no key, with the page ID in the `erase` record's
//! header. With everything erased the subject is gone ([`Gone`]), as a rebuild would
//! leave it: the entity is folded to nothing, and the page's rows are taken
//! (`crate::pages::clear`). A thread erased with its content is gone likewise: its rows
//! are taken and its talk pages set back (`crate::threads::clear`; 0006 A64).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use scatter_log::body::{
    ATTESTATION, Body, BodyError, COMMENT, CONTENT, CORE_PARTS, Part as BodyPart,
};
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::{BoxFuture, Step};
use scatter_wikibase_model::id::EntityId;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use triplespace_cache_control::{Subject, Tag, tags_of};
use triplespace_db::stores::Part;

use crate::backend::PgCx;
use crate::common::{PAYLOAD_CHANGESET, PAYLOAD_LOGEVENT, content, to_jsonb};
use crate::gone::Stood;

/// The payload type of an `erase` record (payloads.md §6).
pub const PAYLOAD: &str = "scatter:v0/erase";

/// The part of an `erase` record that holds its basis, by the name payloads.md §6 gives it.
const BASIS: &str = "basis";

/// The index of that part, the first after the three every record has.
const BASIS_PART: usize = CORE_PARTS;

/// The reason classes every instance has (01 §5.1); `site` configuration may add more.
pub const REASONS: [&str; 4] = ["legal", "privacy", "upstream", "operational"];

/// The partitions whose revisions the erase route reaches (0006 A38). In a mirror's
/// partition or a source's, a takedown erases an entity whole, by its key (01 §5.4;
/// 0006 A66; 0126 A64), and never a revision.
#[must_use]
pub fn reached(partition_name: &str) -> bool {
    matches!(partition_name, "local" | "pages")
}

/// What an `erase` record names: offsets in its partition, or a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Targets {
    /// These offsets.
    Offsets(Vec<u64>),
    /// Every record with this key.
    Key(String),
}

/// The part of the `erase` record with this body that holds its reason class and its
/// authority: the basis, where the body has a part for it, and else the content, in which a
/// record written before there was one holds them (payloads.md §6; 0006 A80). It is read
/// from the number of parts alone. The content may be withheld or erased, and one that does
/// not parse must not pass for one with nothing to withhold.
#[must_use]
pub fn basis_part(body: &Body) -> usize {
    if body.part(BASIS_PART).is_some() {
        BASIS_PART
    } else {
        CONTENT
    }
}

/// A basis as a holder of `ts-viewerasures` is given it (09 §6.6): why, and not where the
/// thing stood, which may name a page or a user that the holder may not read.
#[must_use]
pub fn shown_basis(mut basis: Json) -> Json {
    if let Json::Object(fields) = &mut basis {
        fields.remove("stood");
    }
    basis
}

/// The part of an `erase` record that no answer may hold as it is written, whoever it is
/// given to: its basis, where that says where the thing stood ([`shown_basis`]). A part is
/// one commitment, so a copy of the record leaves it out whole. `None` for a record whose
/// basis says nothing of it, or is not there.
///
/// # Errors
///
/// A basis that is not canonical CBOR.
// 09 §6.6; 0016 A59; 0126 A84
pub fn unshown(record: &Record) -> Result<Option<usize>, String> {
    if record.header().payload_type != PAYLOAD {
        return Ok(None);
    }
    let part = basis_part(record.body());
    let basis = match record.body().part(part) {
        Some(p) => p.value().map_err(|e| e.to_string())?,
        None => None,
    };
    Ok(basis
        .is_some_and(|b| b.get("stood").is_some())
        .then_some(part))
}

/// What an `erase` record says (payloads.md §6): in its content what it erases, and in its
/// basis why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Erase {
    /// What it erases.
    pub targets: Targets,
    /// The parts it erases by name; every part where absent.
    pub parts: Option<Vec<String>>,
    /// The reason class; empty where the record read does not say it. Nothing that is
    /// derived from an `erase` record depends on it, or on the authority.
    pub reason: String,
    /// The reference to the authority for the erasure; empty likewise.
    pub authority: String,
    /// What each thing it took whole was under, a thread's talk pages that went with it
    /// included: read before it is taken, and the basis's too, since it says what was
    /// hidden and by what. Empty for any other erasure, and where the record does not
    /// say it, as one from before this does not.
    pub stood: Vec<Stood>,
}

impl Erase {
    /// What an `erase` record says, from whichever part holds its basis ([`basis_part`]);
    /// `None` when its content is itself erased.
    ///
    /// # Errors
    ///
    /// A content that is not an `erase` record's, or a basis that is not canonical CBOR.
    pub fn read(record: &Record) -> Result<Option<Self>, String> {
        let Some(v) = content(record)? else {
            return Ok(None);
        };
        let content = to_jsonb(&v);
        let body = record.body();
        let basis = match basis_part(body) {
            CONTENT => content.clone(),
            part => body
                .part(part)
                .map(BodyPart::value)
                .transpose()
                .map_err(|e| format!("an erase record's basis: {e}"))?
                .flatten()
                .map_or(Json::Null, |v| to_jsonb(&v)),
        };
        Self::from_json(&content, &basis).map(Some)
    }

    /// The same from JSON (payloads.md §6): the content, and what holds the basis, which is
    /// the content again for a record that has no part for it. A reason or an authority that
    /// is not there is left empty: the part may be withheld from a copy of the record.
    ///
    /// # Errors
    ///
    /// Targets or parts missing or of the wrong kind.
    pub fn from_json(content: &Json, basis: &Json) -> Result<Self, String> {
        let bad = |what: &str| format!("an erase record's content: {what}");
        let t = content.get("targets").ok_or_else(|| bad("no targets"))?;
        let targets = if let Some(o) = t.get("offsets") {
            Targets::Offsets(
                o.as_array()
                    .ok_or_else(|| bad("offsets is not a list"))?
                    .iter()
                    .map(|n| n.as_u64().ok_or_else(|| bad("an offset is not a number")))
                    .collect::<Result<_, _>>()?,
            )
        } else if let Some(k) = t.get("key").and_then(Json::as_str) {
            Targets::Key(k.to_string())
        } else {
            return Err(bad("targets names neither offsets nor a key"));
        };
        let parts = match content.get("parts") {
            None | Some(Json::Null) => None,
            Some(p) => Some(
                p.as_array()
                    .ok_or_else(|| bad("parts is not a list"))?
                    .iter()
                    .map(|n| {
                        n.as_str()
                            .map(String::from)
                            .ok_or_else(|| bad("a part is not text"))
                    })
                    .collect::<Result<_, _>>()?,
            ),
        };
        let text = |name: &str| {
            basis
                .get(name)
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let stood = match basis.get("stood") {
            None | Some(Json::Null) => Vec::new(),
            Some(stood) => Vec::<Stood>::deserialize(stood)
                .map_err(|e| format!("an erase record's basis: where it stood: {e}"))?,
        };
        Ok(Self {
            targets,
            parts,
            reason: text("reason"),
            authority: text("authority"),
            stood,
        })
    }

    /// The content as JSON, as it is written: the targets, and the parts where any are
    /// named. Everyone may read it, so the basis is not in it.
    fn content_json(&self) -> Json {
        let targets = match &self.targets {
            Targets::Offsets(o) => json!({"offsets": o}),
            Targets::Key(k) => json!({"key": k}),
        };
        let mut j = json!({"targets": targets});
        if let Some(p) = &self.parts {
            j["parts"] = json!(p);
        }
        j
    }

    /// The basis as JSON, as it is written: the reason class, the authority and, for an
    /// erasure that took something whole, where that stood.
    fn basis_json(&self) -> Json {
        let mut j = json!({"reason": self.reason, "authority": self.authority});
        if !self.stood.is_empty() {
            j["stood"] = json!(self.stood);
        }
        j
    }

    /// The body of the record that says this, with its comment and its attestation: four
    /// parts, the last of them the basis. It is the one encoding of an `erase` record that
    /// is written.
    ///
    /// # Errors
    ///
    /// A value with no canonical encoding.
    pub fn body(&self, comment: &Value, attestation: &Value) -> Result<Body, BodyError> {
        let mut body = Body::core(
            &Value::from_json(&self.content_json()),
            comment,
            attestation,
        )?;
        body.push(BodyPart::of(&Value::from_json(&self.basis_json()))?)?;
        Ok(body)
    }

    /// The offsets it names; empty for a key.
    #[must_use]
    pub fn offsets(&self) -> Vec<u64> {
        match &self.targets {
            Targets::Offsets(o) => o.clone(),
            Targets::Key(_) => Vec::new(),
        }
    }

    /// Whether it took the content of the entity `key` by naming it, and not its records
    /// (0006 A39): one that keeps the content takes a comment or an author from each.
    #[must_use]
    pub fn took_entity(&self, key: &str) -> bool {
        matches!(&self.targets, Targets::Key(k) if k == key)
            && self
                .part_names()
                .iter()
                .any(|name| part_index(name) == Some(CONTENT))
    }

    /// The parts it erases, by name, every core part where none are named.
    #[must_use]
    pub fn part_names(&self) -> Vec<String> {
        self.parts.clone().unwrap_or_else(|| {
            ["content", "comment", "attestation"]
                .map(String::from)
                .to_vec()
        })
    }
}

/// The offsets the `erase` record `record` erased in its partition: those it names, or
/// for a key every record under it before the `erase` record, which is what the writer
/// erased; later records under the key are not its.
///
/// # Errors
///
/// The database's.
pub async fn targets<C: PgClient>(
    client: &C,
    record: &Record,
    erase: &Erase,
) -> Result<Vec<u64>, String> {
    match &erase.targets {
        Targets::Offsets(o) => Ok(o.clone()),
        Targets::Key(k) => {
            let h = record.header();
            Ok(
                scatter_log_postgres::log::read_by_key(client, h.partition, k)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|(o, _)| o)
                    .filter(|&o| o < h.offset)
                    .collect(),
            )
        }
    }
}

/// Queues, for the erasure worker, the tables the erasure's unit of work has updated or
/// deleted rows of since [`dispatch`] queued its own (01 §5.2): what the entry point's
/// handlers take after it, an entity's rows of the update stream or an account's binding,
/// holds the erased bytes in old row versions as much as what the re-derivation took.
///
/// # Errors
///
/// The database's.
pub async fn vacuum(cx: &PgCx) -> Result<(), String> {
    crate::vacuum::queue(cx, None).await
}

/// The index of a part by its name, for the parts an erasure may take: `content`,
/// `comment`, `attestation`, or a page record's `text` (payloads.md §9.1). An `erase`
/// record's `basis` is not one, so a request that names it is refused.
#[must_use]
pub fn part_index(name: &str) -> Option<usize> {
    match name {
        "content" => Some(CONTENT),
        "comment" => Some(COMMENT),
        "attestation" => Some(ATTESTATION),
        "text" => Some(scatter_pages::TEXT_PART),
        _ => None,
    }
}

/// The names of the parts a payload type adds after the three every record has, in order
/// (payloads.md §9.1): what `verify` needs to match an `erase` record that names one with
/// the part it erased (01 §8.3), and what the record's route calls it.
#[must_use]
pub fn added_parts(payload_type: &str) -> Vec<String> {
    match payload_type {
        scatter_pages::PAYLOAD_PAGE | scatter_threads::PAYLOAD_THREAD => vec!["text".into()],
        PAYLOAD => vec![BASIS.into()],
        _ => Vec::new(),
    }
}

/// Whether a record's text is gone: its content part, or a part its type adds, such as a
/// page record's `text`, which hold what the revision said (01 §5.3). The part an `erase`
/// record adds is not one: its basis says why it erased, and what it erased stays said.
#[must_use]
pub fn text_erased(record: &Record) -> bool {
    let adds_text = record.header().payload_type != PAYLOAD;
    record
        .body()
        .parts()
        .iter()
        .enumerate()
        .any(|(i, p)| (i == CONTENT || (adds_text && i > ATTESTATION)) && p.is_erased())
}

/// Whether the page record at `offset` of the `pages` partition is its page's latest
/// revision, whose content an erasure leaves alone (module docs), or the record that holds
/// the text it shows: a move and a file's upload are revisions of the page with no text of
/// their own, so that text is an earlier record's, however many of them follow it (0126
/// A36; 0006 A78).
///
/// # Errors
///
/// The database's.
pub async fn current_page_revision(
    cx: &PgCx,
    tenant: &str,
    page_id: u64,
    offset: u64,
) -> Result<bool, String> {
    let row = cx
        .query_opt(
            "SELECT latest_offset FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &i64::try_from(page_id).map_err(|e| e.to_string())?],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
    if row
        .and_then(|r| r.get::<_, Option<i64>>(0))
        .is_some_and(|o| u64::try_from(o).ok() == Some(offset))
    {
        return Ok(true);
    }
    let text = crate::pages::latest_text_offset(cx, tenant, page_id).await?;
    Ok(text.is_some_and(|o| u64::try_from(o).ok() == Some(offset)))
}

/// A subject that goes with an erasure that took the content of its every record (0006
/// A39, A64): the rows a rebuild would no longer write for it are taken in the erasure's
/// unit of work, by the handlers of the tables that hold them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// A page, by its ID.
    Page(u64),
    /// A thread, by its page's ID.
    Thread(u64),
}

/// One erasure, as [`dispatch`] hands it to each handler (03 §9.10).
#[derive(Debug)]
pub struct Erasure<'a> {
    /// The tenant of the targets' partition; `""` for a mirror's, whose rows are shared.
    pub tenant: &'a str,
    /// The targets' partition.
    pub partition: u64,
    /// The offset of the `erase` record there.
    pub erase_offset: u64,
    /// The subject the erasure took whole, where it took one.
    pub gone: Option<Gone>,
    /// The targets that hold a record, as they read once erased, in the order named.
    pub targets: Vec<Record>,
    /// The entity each header key among the targets names (`entities_named`): an erased
    /// change set says what it was about in its key alone.
    pub entities: BTreeMap<String, EntityId>,
    /// What of the tenant's may hold what went, beside what the targets were about.
    pub reach: Reach,
}

/// What of its tenant's may hold what an erasure took where nothing the erasure changed
/// is named (03 §9.10): what [`dispatch`] reaches as a whole, since no tag, generation or
/// row says which of it does. It is read from what the erased record is, never from who
/// asked for the erasure or by which route, so a record erased by its holder reaches what
/// the same record erased by an oversighter does. A record of a kind no arm of
/// [`Reach::of`] names reaches everything, until its arm says what cannot hold it.
///
/// 0126 §2 (A54, A55, A74).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reach {
    /// The answers that carry the tenant's tag and no narrower one that is queued: a list
    /// or a feed, the RDF of another item, the render of a page that shows a label. With
    /// them the `ETag`s readers keep and the texts of the work queue's errors.
    pub answers: bool,
    /// The kept files of finished export jobs (03 §9.9).
    pub exports: bool,
    /// What came in and is not written yet: the file an import job was submitted with,
    /// and the lines a source's follower refused today (03 §9.9).
    pub incoming: bool,
}

impl Reach {
    /// Everything.
    pub const ALL: Self = Self {
        answers: true,
        exports: true,
        incoming: true,
    };
    /// Nothing: only what the record was about.
    pub const NONE: Self = Self {
        answers: false,
        exports: false,
        incoming: false,
    };

    /// What may hold a part of `record`, a record of a partition that no export reads
    /// where `private`.
    #[must_use]
    pub fn of(record: &Record, private: bool) -> Self {
        use crate::actors::payload;
        match record.header().payload_type.as_str() {
            // An account's public link shows on its profile and on the holder's own page,
            // which nothing stores for anybody; it is in no list, no feed and no RDF, an
            // export writes no link and an import reads none.
            payload::LINK => Self::NONE,
            // A surrogate's raw value, whatever its partition: a history and a feed name
            // the actor, an export writes it as the contributor of its revisions, and a
            // waiting import's file holds it (0126 A61).
            payload::ACTOR => Self::ALL,
            // The logins and the accounts are the instance's, and in no answer (0126 A30).
            _ if private => Self::NONE,
            // A setting: the site's name is in every answer's head and in an export's
            // `<siteinfo>`. An import takes no setting from its file, and a follower's
            // refusal is about an entity.
            scatter_log::registry::PAYLOAD_CONFIG => Self {
                incoming: false,
                ..Self::ALL
            },
            // An event of the log, which an export does not write. Where its content went,
            // it may have been the lines a job refused, which are the lines of its file or
            // of the source a follower reads: what a job's event was, its key says once its
            // content is gone.
            PAYLOAD_LOGEVENT => Self {
                answers: true,
                exports: false,
                incoming: record.body().content().is_erased()
                    && crate::jobs::job_of(record).is_some(),
            },
            // A membership, a block, an ACL or a signing key loses its comment alone
            // (0126 A29), which the log and the feeds show.
            payload::MEMBERSHIP | payload::BLOCK | payload::ACL | payload::KEY => Self {
                answers: true,
                ..Self::NONE
            },
            // What an entity, a page, a thread or a file said, and any kind added since.
            _ => Self::ALL,
        }
    }

    /// What either reaches.
    #[must_use]
    fn and(self, other: Self) -> Self {
        Self {
            answers: self.answers || other.answers,
            exports: self.exports || other.exports,
            incoming: self.incoming || other.incoming,
        }
    }
}

impl Erasure<'_> {
    /// Whether a target has lost a part that a table holding `held` keeps a copy of, or
    /// something derived from: what decides whether the table's handler is called
    /// (03 §9.10). A part a payload type adds, such as a page record's `text`, is content.
    /// The parts are read from the targets as they stand, so a part an earlier erasure
    /// took counts too: a handler writes what a rebuild would, and writing it twice
    /// changes nothing. Every kind is named (09 §9.8 rule 2), so a new kind of part does
    /// not compile until this says which erasure reaches it.
    #[must_use]
    pub fn took(&self, held: Part) -> bool {
        self.targets.iter().any(|record| {
            let body = record.body();
            match held {
                Part::Content => text_erased(record),
                Part::Comment => body.comment().is_erased(),
                // An actor's name is kept for the attestation that names the actor.
                Part::Attestation | Part::Name => body.attestation().is_erased(),
            }
        })
    }

    /// The entity a change set among the targets is about, by its key.
    fn entity_of(&self, record: &Record) -> Option<&EntityId> {
        self.entities.get(record.header().key.as_deref()?)
    }

    /// The entities whose change sets lost their content, each once, in the targets'
    /// order: those folded and composed again.
    fn folded(&self) -> Vec<EntityId> {
        self.entities_where(text_erased)
    }

    /// The entities of the change sets among the targets that `lost` holds of, each once,
    /// in the targets' order.
    fn entities_where(&self, lost: impl Fn(&Record) -> bool) -> Vec<EntityId> {
        let mut out: Vec<EntityId> = Vec::new();
        for record in &self.targets {
            if record.header().payload_type == PAYLOAD_CHANGESET
                && lost(record)
                && let Some(id) = self.entity_of(record)
                && !out.contains(id)
            {
                out.push(id.clone());
            }
        }
        out
    }
}

/// What the handlers of one erasure have changed (03 §9.10). Each reports the subjects
/// whose answers it changed, and [`dispatch`], not the handler and not the caller, turns
/// them into the generation bumps, the purge tags and the queues of 03 §9.6. A handler
/// also leaves here what the handlers after it need.
#[derive(Debug, Default)]
pub struct Changed {
    /// The subjects whose answers changed, each once.
    subjects: Vec<Subject>,
    /// The entities composed again, which the update stream's handler takes out of the
    /// stream.
    recomposed: Vec<String>,
    /// From `identity` to `entities`: each entity's partners as its cluster stood before
    /// a link of it was erased, which hold its fused body and are in no cluster with it
    /// afterwards (0126 A22).
    former: BTreeMap<String, Vec<String>>,
    /// From `threads` and `pages` to `reports`: the keys of the stored reports that
    /// listed what went (0126 A7).
    reported: BTreeSet<String>,
    /// The surrogates whose raw value went (0126 A61). An actor is no subject: the answers
    /// that name one are about what it wrote, whatever that was.
    actors: Vec<String>,
}

impl Changed {
    /// Reports a subject whose answers the handler changed.
    fn subject(&mut self, subject: Subject) {
        if !self.subjects.contains(&subject) {
            self.subjects.push(subject);
        }
    }
}

/// A handler's work for an erasure: it brings its tables to what a rebuild would derive
/// from the erased targets, and reports what it changed.
pub type Run =
    for<'a> fn(&'a PgCx, &'a Erasure<'a>, &'a mut Changed) -> BoxFuture<'a, Result<(), String>>;

/// A handler of a crate above this one, which owns what it rewrites: [`dispatch`] says
/// that it is due, and the erasure's entry point (`triplespace-api-ingest`), which
/// depends on that crate, calls it in the same unit of work. The entry point matches on
/// this with no catch-all arm, so a handler added here does not compile until the entry
/// point calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Above {
    /// `triplespace_accounts::bindings::erased`: the row of `private.binding` that
    /// points at an erased binding record (0126 A9).
    Bindings,
    /// `triplespace_accounts::logins::erased`: the row of `private.login` whose newest
    /// record was erased (0126 A10).
    Logins,
    /// `triplespace_rdf::updates::erased`: what the update stream stored of the entities
    /// composed again (02 §6.3; 0126 A11).
    Updates,
}

/// How a handler is run for an erasure.
#[derive(Debug, Clone, Copy)]
pub enum Rederive {
    /// By this function, which [`dispatch`] calls.
    Here(Run),
    /// By a function of a crate above this one, which the entry point calls.
    Above(Above),
}

/// A queue a hiding fills for a handler that a worker of its own crate runs. The dispatch
/// of a hiding matches on this with no catch-all arm ([`crate::hiding::dispatch`]), so a
/// queue added here does not compile until the dispatch fills it and says how the output
/// is held to what is public until the worker has run, since no hiding waits for it (03
/// §9.10; 0126 A51).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    /// The update stream's work ([`crate::rdf_work`]): each entity whose public form
    /// changed, or a new epoch of the stream (09 §9.7; 0118 A11).
    Stream,
}

/// How a handler is run for a hiding (03 §9.10).
#[derive(Debug, Clone, Copy)]
pub enum Flag {
    /// By this function, which the projection that applies an `acl` record at this step
    /// of the pipeline calls through [`crate::hiding::dispatch`].
    Here(Step, crate::hiding::Run),
    /// By a worker of the handler's own crate, a crate above this one, from the work the
    /// dispatch queues for it at whichever step a handler reports some.
    Queued(Queue),
}

/// A handler the registries name (03 §9.9, §9.10): the module that rewrites a table's rows
/// from the log for an erasure, or sets its stored flag for a hiding.
#[derive(Debug, Clone, Copy)]
pub struct Handler {
    /// Its name in `erase = { rederive = … }` and `hide = { flag = … }`: the module's.
    pub name: &'static str,
    /// The crate the module is in.
    pub krate: &'static str,
    /// What it does for an erasure, where an entry may name it for one.
    pub rederive: Option<Rederive>,
    /// What it does for a hiding, where an entry may name it for one.
    pub flag: Option<Flag>,
}

/// The handlers of this crate, each a module of it, in the order an erasure calls them
/// and, step by step, a hiding: the list fails to compile when a module is renamed or
/// removed, when one that re-derives has no function of its name among [`run`]'s, and
/// when one that flags has none among [`crate::hiding`]'s.
macro_rules! handlers {
    (@flag $module:ident false) => {
        None
    };
    (@flag $module:ident $step:ident) => {{
        fn boxed<'a>(
            cx: &'a PgCx,
            hiding: &'a crate::hiding::Hiding<'a>,
            shown: &'a mut crate::hiding::Shown,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(crate::hiding::run::$module(cx, hiding, shown))
        }
        Some(Flag::Here(Step::$step, boxed))
    }};
    (@run $module:ident true) => {{
        fn boxed<'a>(
            cx: &'a PgCx,
            erasure: &'a Erasure<'a>,
            changed: &'a mut Changed,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(run::$module(cx, erasure, changed))
        }
        Some(Rederive::Here(boxed))
    }};
    (@run $module:ident false) => {
        None
    };
    ($($module:ident: $rederives:tt, $flags:tt;)*) => {
        $(#[allow(unused_imports)] use crate::$module as _;)*
        const HERE: &[Handler] = &[$(Handler {
            name: stringify!($module),
            krate: "triplespace-projections",
            rederive: handlers!(@run $module $rederives),
            flag: handlers!(@flag $module $flags),
        }),*];
    };
}

// Each handler: whether it re-derives for an erasure, and the step of the pipeline whose
// projection calls it for a hiding, or `false`.
//
// The order is the erasure's (03 §9.10): a record's own rows first; then the identity
// tables, before the entities they joined are folded, their cursors set back and their
// rows composed; a page's rows; and the stored reports last, from the keys the others
// left. A hiding calls the handlers of one step at a time, in this order too: at the
// registry step what the ACL's targets project and the pages they hold, then the reports; at the sources step a
// thread's links, which ask the ACLs, the flags, then the rows of a page, which ask those.
handlers! {
    activity: true, false;
    actors: true, false;
    registry: true, false;
    jobs: true, false;
    threads: true, Sources;
    files: true, false;
    identity: true, Clusters;
    revision_state: true, false;
    sources: true, false;
    entities: true, false;
    moderation: false, Sources;
    pages: true, Sources;
    inverse: false, Registry;
    sitelinks: false, Registry;
    reports: true, Registry;
}

/// The handlers of the crates above this one, which own what they rewrite: the accounts
/// service's two tables of `private` (0126 A9, A10) and the update stream (02 §6.3).
/// `triplespace-server`'s tests hold these names against the modules.
const ABOVE: &[Handler] = &[
    Handler {
        name: "bindings",
        krate: "triplespace-accounts",
        rederive: Some(Rederive::Above(Above::Bindings)),
        flag: None,
    },
    Handler {
        name: "logins",
        krate: "triplespace-accounts",
        rederive: Some(Rederive::Above(Above::Logins)),
        flag: None,
    },
    Handler {
        name: "updates",
        krate: "triplespace-rdf",
        rederive: Some(Rederive::Above(Above::Updates)),
        flag: Some(Flag::Queued(Queue::Stream)),
    },
];

/// Every handler a registry entry may name, in the order an erasure calls them.
pub fn handlers() -> impl Iterator<Item = &'static Handler> {
    HERE.iter().chain(ABOVE)
}

/// Holds the registries against the handlers (03 §9.9; 09 §9.8 rule 1; 0126 A28): every
/// handler that an entry of `view-tables.toml`, `private-tables.toml`, `ops-tables.toml` or
/// `outputs.toml`
/// names for an erasure or for a hiding is one of [`handlers`] and does that, and every
/// handler is named for each thing it does, so that neither list keeps a name the other
/// has lost.
///
/// # Errors
///
/// The first name that is wrong, as text; or a registry file that does not read.
pub fn check_handlers() -> Result<(), String> {
    use triplespace_db::stores::{Erase, Hide, Reach};
    // (entry, handler, whether for an erasure)
    let mut named: Vec<(String, String, bool)> = Vec::new();
    for schema in triplespace_db::stores::declared().map_err(|e| e.to_string())? {
        for table in &schema.tables {
            let entry = format!("{}.{}", schema.schema, table.name);
            if let Some(Erase::Rederive(h)) = &table.erase {
                named.push((entry.clone(), h.clone(), true));
            }
            if let Some(Hide::Flag(h)) = &table.hide {
                named.push((entry, h.clone(), false));
            }
        }
    }
    for output in triplespace_db::stores::outputs().map_err(|e| e.to_string())? {
        let entry = format!("output {}", output.name);
        if let Some(Reach::Rederive(h)) = &output.erase {
            named.push((entry.clone(), h.clone(), true));
        }
        if let Some(Reach::Flag(h)) = &output.hide {
            named.push((entry, h.clone(), false));
        }
    }
    for (entry, name, erasure) in &named {
        let does = handlers().find(|h| h.name == name).is_some_and(|h| {
            if *erasure {
                h.rederive.is_some()
            } else {
                h.flag.is_some()
            }
        });
        if !does {
            let what = if *erasure { "rederive" } else { "flag" };
            return Err(format!(
                "{entry} names `{name}` for `{what}`, which no handler does"
            ));
        }
    }
    for h in handlers() {
        for (does, erasure, what) in [
            (h.rederive.is_some(), true, "rederive"),
            (h.flag.is_some(), false, "flag"),
        ] {
            if does && !named.iter().any(|(_, n, e)| n == h.name && *e == erasure) {
                return Err(format!("no entry names `{}` for `{what}`", h.name));
            }
        }
    }
    Ok(())
}

/// A handler's name with the parts its entries hold between them.
type Held = (String, Vec<Part>);

/// For each handler an entry names for an erasure, the parts its entries hold between
/// them (03 §9.9): read once from the registries the crates embed, which is what makes
/// the registry's list the list [`dispatch`] calls from.
fn held() -> Result<&'static [Held], String> {
    fn add(out: &mut Vec<Held>, name: &str, holds: &[Part]) {
        let at = out.iter().position(|(n, _)| n == name).unwrap_or_else(|| {
            out.push((name.to_owned(), Vec::new()));
            out.len() - 1
        });
        for part in holds {
            if !out[at].1.contains(part) {
                out[at].1.push(*part);
            }
        }
    }
    static HELD: OnceLock<Result<Vec<Held>, String>> = OnceLock::new();
    HELD.get_or_init(|| {
        use triplespace_db::stores::{Erase, Reach};
        let mut out = Vec::new();
        for schema in triplespace_db::stores::declared().map_err(|e| e.to_string())? {
            for table in &schema.tables {
                if let Some(Erase::Rederive(h)) = &table.erase {
                    add(&mut out, h, &table.holds);
                }
            }
        }
        for output in triplespace_db::stores::outputs().map_err(|e| e.to_string())? {
            if let Some(Reach::Rederive(h)) = &output.erase {
                add(&mut out, h, &output.holds);
            }
        }
        Ok(out)
    })
    .as_ref()
    .map(Vec::as_slice)
    .map_err(Clone::clone)
}

/// The handlers an erasure calls, by name and in order: each one that re-derives and
/// whose entries hold a part the erasure took ([`Erasure::took`]).
///
/// # Errors
///
/// A registry file that does not read.
pub fn due(erasure: &Erasure<'_>) -> Result<Vec<&'static Handler>, String> {
    let held = held()?;
    Ok(handlers()
        .filter(|h| h.rederive.is_some())
        .filter(|h| {
            held.iter()
                .any(|(name, parts)| name == h.name && parts.iter().any(|p| erasure.took(*p)))
        })
        .collect())
}

/// What [`dispatch`] changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rederived {
    /// The `Cache-Tag`s queued for the proxy.
    pub tags: Vec<Tag>,
    /// The entities composed again, which the update stream's handler takes out of the
    /// tenant's stream.
    pub recomposed: Vec<String>,
    /// For a takedown in a mirror partition: per tenant, the entities of the tenant's own
    /// clusters that were partners of what was taken down, whose rows and whose rows of
    /// the tenant's stream held the mirror's content with their own (0126 A22). The
    /// update stream's handler takes each out of that tenant's stream.
    pub partners: Vec<(String, Vec<String>)>,
    /// The handlers of the crates above this one that are due, in order: the entry point
    /// calls each in the erasure's unit of work.
    pub above: Vec<Above>,
    /// Each target's offset with its payload type, for those handlers: one of a table of
    /// `private` is called for a record of that table's kind alone.
    pub targets: Vec<(u64, String)>,
}

/// The handlers of this crate, one for each module the registries name for an erasure
/// (03 §9.9), under the module's name. Each brings its module's tables to what a rebuild
/// would derive from the erased targets, through the functions of the module, which owns
/// them (22 §1.2 rule 13), and reports the subjects whose answers it changed.
mod run {
    use scatter_log_postgres::ids::partition_to_db;
    use triplespace_cache_control::Subject;

    use super::{Changed, Erasure, Gone, compose, names_entity, partners_of, text_erased};
    use crate::backend::PgCx;
    use crate::common::{PAYLOAD_CHANGESET, PAYLOAD_LOGEVENT};

    /// `view.activity`: each target's row again from the erased record, with the erased
    /// parts' bits (01 §5.3), and what that changes in the rows beside it (0126 A77). The
    /// record of a setting, a link or an uploaded version has no row there, and its erasure
    /// gives it none (A66).
    pub(super) async fn activity(
        cx: &PgCx,
        e: &Erasure<'_>,
        _: &mut Changed,
    ) -> Result<(), String> {
        crate::activity::erased(cx, &e.targets).await
    }

    /// The actors' tables: an erased link is an unlink (0007 §7), and its row goes here,
    /// whoever asked for the erasure; and a surrogate whose record lost its content loses
    /// its raw value and stays as an opaque actor (07 §1.4; 0126 A61). The other records
    /// of the partition stand whole or leave by vanishing (0126 A29), so their rows are as
    /// a rebuild writes them already.
    pub(super) async fn actors(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        for record in &e.targets {
            if !record.body().content().is_erased() {
                continue;
            }
            if record.header().payload_type == crate::actors::payload::LINK {
                crate::actors::unlink(cx, e.tenant, record).await?;
            } else if let Some(key) = crate::actors::erased_surrogate(cx, e.tenant, record).await? {
                changed.actors.push(key);
            }
        }
        Ok(())
    }

    /// `view.registry`: the entry of a config record that lost its content falls back to
    /// the newest record of its key that survives (0126 A29); and one that lost its
    /// attestation, which says who set it, is written again without that (A66).
    pub(super) async fn registry(
        cx: &PgCx,
        e: &Erasure<'_>,
        _: &mut Changed,
    ) -> Result<(), String> {
        for record in &e.targets {
            if record.header().payload_type == scatter_log::registry::PAYLOAD_CONFIG
                && (record.body().content().is_erased() || record.body().attestation().is_erased())
            {
                crate::registry::erased(cx, record).await?;
            }
        }
        Ok(())
    }

    /// A job's tables, where an event of a job lost a part: the job's rows are written
    /// again from its events. The rejected lines of an event that lost its content go, and
    /// a job it closed stays closed with no counts (0126 A32, A33); why a job was run goes
    /// with its start's comment (0126 A60), and who ran it with its start's attestation
    /// (A66).
    pub(super) async fn jobs(cx: &PgCx, e: &Erasure<'_>, _: &mut Changed) -> Result<(), String> {
        for record in &e.targets {
            let body = record.body();
            if record.header().payload_type == PAYLOAD_LOGEVENT
                && (body.content().is_erased()
                    || body.comment().is_erased()
                    || body.attestation().is_erased())
            {
                crate::jobs::erased(cx, e.tenant, record).await?;
            }
        }
        Ok(())
    }

    /// A thread's tables: a post is left without its author where its record's
    /// attestation went, and each thread whose records lost a part has the links its
    /// posts write written again from the text that is left (0019 A43). A thread erased
    /// whole loses its rows, and each talk page it was on is set back (0006 A64).
    pub(super) async fn threads(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        let mut threads: Vec<u64> = Vec::new();
        for record in &e.targets {
            if record.header().payload_type != crate::threads::PAYLOAD {
                continue;
            }
            crate::threads::unauthor(cx, e.tenant, record).await?;
            if let Some(thread) = record.header().page_id
                && !threads.contains(&thread)
            {
                threads.push(thread);
            }
        }
        for thread in threads {
            let reported = crate::threads::relink(cx, e.tenant, e.partition, thread).await?;
            changed.reported.extend(reported);
        }
        if let Some(Gone::Thread(thread)) = e.gone {
            let (talks, reported) = crate::threads::clear(cx, e.tenant, thread).await?;
            for talk in talks {
                changed.subject(Subject::Page(
                    u64::try_from(talk).map_err(|e| e.to_string())?,
                ));
            }
            changed.reported.extend(reported);
        }
        Ok(())
    }

    /// A file's tables: a version's row again from what its upload record still holds,
    /// and the bytes of a hash nothing references now queued for destruction (12 §5.3;
    /// 0039 A25).
    pub(super) async fn files(cx: &PgCx, e: &Erasure<'_>, _: &mut Changed) -> Result<(), String> {
        for record in &e.targets {
            if record.header().payload_type == crate::files::PAYLOAD {
                crate::files::erased(cx, record).await?;
            }
        }
        Ok(())
    }

    /// The identity tables: a change set that linked entities, blocked a link or retired
    /// an ID loses its rows, and the clusters around them are worked out again (0126
    /// A12), before the entities are folded and composed. Each entity's partners are read
    /// first, as its cluster stood before the erasure (0126 A22).
    pub(super) async fn identity(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        for record in &e.targets {
            if record.header().payload_type != PAYLOAD_CHANGESET
                || !record.body().content().is_erased()
            {
                continue;
            }
            if let Some(id) = e.entity_of(record) {
                let partners = changed.former.entry(id.as_str().to_string()).or_default();
                for member in partners_of(cx, e.tenant, id.as_str()).await? {
                    if !partners.contains(&member) {
                        partners.push(member);
                    }
                }
            }
            crate::identity::erased(cx, e.tenant, record).await?;
            // The other end of an erased link may be an ID no graph holds, which the
            // recomputation queued for the update stream all the same: the queue would
            // keep the ID until a worker ran (0126 A14).
            crate::rdf_work::unqueue_absent(cx, e.tenant).await?;
        }
        Ok(())
    }

    /// The stored revision states: that of a record that lost its text is forgotten, for
    /// the record's revision and for each move that kept the text, which names it, and
    /// each entity whose change sets lost their content has its states and its graph
    /// state folded again without them (01 §5.3).
    pub(super) async fn revision_state(
        cx: &PgCx,
        e: &Erasure<'_>,
        _: &mut Changed,
    ) -> Result<(), String> {
        let partition = partition_to_db(e.partition);
        for record in &e.targets {
            let h = record.header();
            if text_erased(record) && h.payload_type != PAYLOAD_CHANGESET {
                let offset = i64::try_from(h.offset).map_err(|e| e.to_string())?;
                crate::revision_state::forget_at(cx, partition, offset).await?;
            }
        }
        for id in e.folded() {
            crate::revision_state::refold(cx, e.tenant, e.partition, &id).await?;
        }
        Ok(())
    }

    /// An entity's sources: the version cursor of each entity folded again is set back
    /// to the newest change set left, with that one's content hash (01 §5.3). The cursor
    /// names the job its change set was written by, which the attestation says, so it is
    /// written again where only that went (0126 A66).
    pub(super) async fn sources(cx: &PgCx, e: &Erasure<'_>, _: &mut Changed) -> Result<(), String> {
        for id in e.entities_where(|r| text_erased(r) || r.body().attestation().is_erased()) {
            crate::sources::reset_cursor(cx, e.partition, &id).await?;
        }
        Ok(())
    }

    /// An entity's rows, its terms, identifiers, projected statements and references:
    /// each entity folded again is composed in the erasure's unit of work (0126 A4), and
    /// so is every entity whose rows held its content.
    pub(super) async fn entities(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        for id in e.folded() {
            let former = changed.former.get(id.as_str()).cloned().unwrap_or_default();
            // The entities its statements are projected onto by an inverse rule, read
            // before its composition replaces those rows (06 §7.5).
            let onto = crate::inverse::targets_of(cx, e.tenant, id.as_str()).await?;
            // 0126 §2 (A4): composed here, not queued for the worker. When it was first
            // seen is read from the change sets that are left, as the rest is.
            crate::entities::reset_first_seen(cx, e.tenant, &id).await?;
            compose(cx, e.tenant, &id).await?;
            // A record a load wrote has no activity row that says what it is about, so the
            // entity is reported here and not from its targets alone (0126 A64).
            changed.subject(Subject::Entity(id.as_str().to_string()));
            changed.recomposed.push(id.as_str().to_string());
            // The other members of its cluster each hold the fused body, and the
            // composition wrote theirs again with its own: what they showed held the
            // erased content too, so they are bumped, tagged and taken out of the stream
            // as it is (0126 A15).
            let partners = partners_of(cx, e.tenant, id.as_str()).await?;
            // And those it was in a cluster with until the erasure took the link (0126
            // A22): the composition above no longer reaches them, so each is composed
            // here. One that names no entity has no rows and shows nothing, and its ID
            // is what the erased link said: it is left out, so that no queue keeps it
            // (0126 A14).
            let mut left = Vec::new();
            for member in &former {
                if !partners.contains(member) && names_entity(cx, e.tenant, member).await? {
                    left.push(member.clone());
                }
            }
            // 0126 §2 (A13): and so is each of those, whose rows held a copy of a
            // statement that may be the erased one. Each is listed with whether a
            // composition has written its rows already: a partner's was written with the
            // entity's.
            let mut work: Vec<(String, bool)> =
                partners.iter().cloned().map(|m| (m, true)).collect();
            for target in left.into_iter().chain(onto) {
                if !work.iter().any(|(listed, _)| *listed == target) {
                    work.push((target, false));
                }
            }
            let mut next = 0;
            while let Some((target, composed)) = work.get(next).cloned() {
                next += 1;
                let Ok(target_id) = super::EntityId::parse(&target) else {
                    continue;
                };
                // A former partner and a target of a rule are composed now, whatever
                // composed them earlier in this unit of work: their rows held this
                // entity's statements until its own composition above. And the other
                // members of the cluster each is in hold its fused body, which its
                // composition wrote again with its own, so they are reported with it
                // (0126 A23).
                if !composed {
                    compose(cx, e.tenant, &target_id).await?;
                    for member in partners_of(cx, e.tenant, &target).await? {
                        if !work.iter().any(|(listed, _)| *listed == member) {
                            work.push((member, true));
                        }
                    }
                }
                if changed.recomposed.contains(&target) {
                    continue;
                }
                changed.subject(Subject::Entity(target.clone()));
                changed.recomposed.push(target);
            }
        }
        Ok(())
    }

    /// A page's tables: a page erased whole loses its row, its redirect, its search
    /// text, its links and categories and its stored texts, as a rebuild leaves a page
    /// none of whose records it applies (0006 A39); and its talk page the title it had from
    /// the page (0126 A85).
    pub(super) async fn pages(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        if let Some(Gone::Page(page)) = e.gone {
            let reported = crate::pages::clear(cx, e.tenant, page).await?;
            changed.reported.extend(reported);
            // Its talk page's title was the page's, and the threads there show it.
            let (shown, reported) = crate::threads::clear_talk_of(cx, e.tenant, page).await?;
            for page in shown {
                changed.subject(Subject::Page(page));
            }
            changed.reported.extend(reported);
        }
        Ok(())
    }

    /// The stored reports, and the queue's errors, whichever projection's, whose text goes
    /// (0126 A57): the entries of every title and category that the rows taken above named
    /// are computed again, here and not when the worker next runs (03 §9.6; 0126 A7). What
    /// waits by name has gone by now: [`super::dispatch`] takes it before the first handler
    /// runs.
    pub(super) async fn reports(
        cx: &PgCx,
        e: &Erasure<'_>,
        changed: &mut Changed,
    ) -> Result<(), String> {
        if e.reach.answers {
            crate::backend::forget_errors(cx, e.tenant).await?;
        }
        crate::reports::recompute(cx, e.tenant, &changed.reported).await
    }
}

/// Applies to the views the erasure that the `erase` record at `erase_offset` of
/// `partition` has just made of the targets at `offsets` (03 §9.10): brings them to what a
/// rebuild would derive from the erased log (module docs). It calls each handler the
/// registries name for an erasure whose entries hold a part the erasure took ([`due`]), in
/// the order of [`handlers`], once it has moved the tenant's L0 epoch (`reach_answers`) and
/// keeps out what computes the reports (`crate::reports::unname_queued`), and then does
/// itself what follows from what they changed: the generation of every subject bumped and
/// its tags queued, each record's own among them, so that L1 deletes the record's `d:` keys
/// by it and the erased bytes leave memory rather than wait out the TTL (03 §9.6 items 1 to
/// 3; 0014 §5); the tenant's own tag queued, its kept exports void and what came in and
/// waits taken, each where it may hold what went ([`Reach`]; 0126 A54, A55, A74); an
/// entity's public form queued for the update stream (item 6); and the tables this unit of
/// work left old row versions in queued for the erasure worker's `VACUUM` (`crate::vacuum`;
/// 01 §5.2). The handlers of the crates above this one that are due are named in the
/// result, for the entry point to call. For a `packed` partition, its fragment candidates
/// and the candidate and full sweeps (0058 §6) are not built yet, since no partition is
/// packed yet.
///
/// `gone` is the page or the thread whose every record the erasure took the content of.
///
/// # Errors
///
/// The database's, a target that does not decode, or a registry file that does not read.
pub async fn dispatch(
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
    erase_offset: u64,
    gone: Option<Gone>,
) -> Result<Rederived, String> {
    let targets = targets_at(cx, partition, offsets).await?;
    let entities = entities_named(cx, &targets).await?;
    let private = scatter_log_postgres::registry::describe(&*cx, partition)
        .await
        .map_err(|e| crate::common::describe(&e))?
        .is_some_and(|p| p.export == "private");
    let reach = targets
        .iter()
        .map(|r| Reach::of(r, private))
        .reduce(Reach::and)
        .unwrap_or(Reach::ALL);
    // A mirror's takedown is in the partition of no tenant, and every tenant serves what it
    // took: [`rederive_mirror`] reaches each.
    let answers = reach.answers && !tenant.is_empty();
    if answers {
        reach_answers(cx, tenant).await?;
    }
    // The titles and categories that wait for the reports by name go where a page's or a
    // post's text did (0126 A57), before the first row of the views is written: what
    // computes the reports is waited for, and may itself wait for a row (0126 A80).
    if targets.iter().any(names_titles) {
        crate::reports::unname_queued(cx, tenant).await?;
    }
    let erasure = Erasure {
        tenant,
        partition,
        erase_offset,
        gone,
        targets,
        entities,
        reach,
    };
    let mut changed = Changed::default();
    // What the answers that showed each target are about, read before any handler runs,
    // while an upload's version row still names its bytes: the record, the page or
    // entity it was written to and, for an upload's, the file version (03 §10.5). And
    // the talk pages that list a thread among them, whose answers draw its posts, their
    // histories included (0019 A45), and the page each entity among them is filed under,
    // whose answers show its change sets (0127 A13), read while the entity still has its
    // row: whatever part went, each is bumped and tagged.
    for record in &erasure.targets {
        let offset = record.header().offset;
        for subject in crate::purges::subjects_of_record(&*cx, tenant, partition, offset).await? {
            changed.subject(subject);
        }
    }
    crate::purges::listed(cx, tenant, &mut changed.subjects).await?;
    // And the items that link to a page among them, which show its title (06 §4.6).
    for id in Box::pin(crate::own_pages::showing(cx, tenant, &changed.subjects)).await? {
        changed.subject(Subject::Entity(id));
    }
    let message = took_a_message(cx, tenant, &erasure.targets, &changed.subjects).await?;
    let mut above = Vec::new();
    for handler in due(&erasure)? {
        match handler.rederive {
            Some(Rederive::Here(run)) => run(cx, &erasure, &mut changed).await?,
            Some(Rederive::Above(handler)) => above.push(handler),
            None => {}
        }
    }
    // And for the subjects the handlers added: an entity composed again because what was
    // erased was projected onto it, or joined to it, has a page too.
    crate::purges::listed(cx, tenant, &mut changed.subjects).await?;
    crate::purges::bump(cx, tenant, &changed.subjects).await?;
    let mut tags = tags_of(&changed.subjects);
    let entities: Vec<&str> = changed
        .subjects
        .iter()
        .filter_map(|s| match s {
            Subject::Entity(id) => Some(id.as_str()),
            Subject::Page(_) | Subject::Record { .. } | Subject::FileVersion { .. } => None,
        })
        .collect();
    if !entities.is_empty() {
        crate::rdf_work::queue(cx, tenant, &entities).await?;
    }
    // The tenant's suggestion lists may hold the erased labels and aliases, or an erased
    // page's title. No read asks for one again, since their keys name the tenant's L0
    // epoch, moved above; and so that the bytes leave L1 before their 60 seconds, the
    // tenant's `sug:` keys go, once however many entities and pages were reached (03 §9.6
    // step 2; 0119 A15, A17).
    if changed
        .subjects
        .iter()
        .any(|s| matches!(s, Subject::Entity(_) | Subject::Page(_)))
    {
        tags.push(Tag::Suggest(tenant.to_owned()));
    }
    // What the erasure took may stand where nothing it changed is named: in the RDF of
    // another item or the render of a page that shows an erased label, in a list or a feed,
    // which carries its tenant's tag alone, in an export's kept file, and behind an `ETag` a
    // reader keeps. Which of them can hold it follows from what the record was ([`Reach`]):
    // one that none holds costs the tenant nothing, so that an account that removes its
    // own links does not keep the tenant's caches empty (0126 A74). The tenant's own tag is
    // on every public answer of the tenant, so that a proxy keeps none that holds what was
    // erased (03 §9.6 step 3, §10.3; 0126 A54). An erasure is rare, and what it costs is
    // that the proxy fills again.
    tags.extend(changed.actors.iter().cloned().map(Tag::Actor));
    if answers {
        tags.push(Tag::Tenant(tenant.to_owned()));
    }
    queue(cx, tenant, &tags, partition, erase_offset).await?;
    if message {
        let cause = (partition, erase_offset);
        crate::purges::message(cx, tenant, crate::purges::Reason::Erase, cause).await?;
    }
    // An export job's kept file is rewritten by none of the above: the erasure takes the
    // tenant's kept files with it, here, in its unit of work (03 §9.9; 0126 A20, A25).
    if reach.exports {
        crate::export_epoch::void(cx, tenant).await?;
    }
    if reach.incoming {
        // Nor is the file a job was submitted with, claimed or not, which a run of the
        // job would write from again (0126 A38, A48).
        crate::jobs::take_files(cx, tenant).await?;
        // Nor are the lines a follower refused today, which it keeps until its day closes
        // (0126 A58). The instance has a provider's follower alone, which a takedown in
        // that provider's mirror reaches, and nothing else erased does.
        if !tenant.is_empty() {
            crate::jobs::take_rejects(cx, tenant, None).await?;
        }
    }
    crate::vacuum::queue(cx, Some(partition)).await?;
    Ok(Rederived {
        tags,
        recomposed: changed.recomposed,
        partners: Vec::new(),
        above,
        targets: erasure
            .targets
            .iter()
            .map(|r| (r.header().offset, r.header().payload_type.clone()))
            .collect(),
    })
}

/// The records at `offsets` of `partition`, as they stand once erased.
async fn targets_at(cx: &PgCx, partition: u64, offsets: &[u64]) -> Result<Vec<Record>, String> {
    let mut targets = Vec::with_capacity(offsets.len());
    for &offset in offsets {
        let slot = scatter_log_postgres::log::read(cx, partition, offset)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(record) = slot.record() {
            targets.push(record.clone());
        }
    }
    Ok(targets)
}

/// Whether `targets` took an interface message, or a text one had, which an answer from
/// before the edit that replaced it can still say (03 §9.6; 0126 A76); asked while the page,
/// one of `subjects`, has its row.
async fn took_a_message(
    cx: &PgCx,
    tenant: &str,
    targets: &[Record],
    subjects: &[Subject],
) -> Result<bool, String> {
    let text = |r: &Record| r.header().payload_type == crate::pages::PAYLOAD && text_erased(r);
    Ok(targets.iter().any(text) && crate::pages::any_message(cx, tenant, subjects).await?)
}

/// Whether an erased record held a text that can name a title or a category: a page's or a
/// post's.
fn names_titles(record: &Record) -> bool {
    [crate::pages::PAYLOAD, crate::threads::PAYLOAD]
        .contains(&record.header().payload_type.as_str())
        && text_erased(record)
}

/// Moves `tenant`'s L0 epoch (03 §12.2; 0014 A52), which every process reads from Postgres
/// on every request: an `ETag` hashed under the old epoch is current in none of them,
/// whatever version of the entity it still holds (03 §9.3; 0126 A55), and a suggestion list
/// kept in L1 under it is asked for no longer (03 §12.1; 0126 A56). In the erasure's unit of
/// work, so from the moment it commits.
///
/// Called before the first row of the tenant's views is written, as the projection of an ACL
/// moves it before its own ([`crate::actors::AclProjection`]): the epoch's row is held to the
/// end of the unit of work, so an erasure and a restriction of one tenant run one after the
/// other from there, and neither waits at a page's or an entity's row for the other to give
/// up the epoch (03 §9.10; 0126 A74).
async fn reach_answers(cx: &PgCx, tenant: &str) -> Result<(), String> {
    crate::common::bump_l0_epoch(cx, tenant).await
}

/// [`dispatch`] for targets none of whose subjects is gone with them: what the tests of
/// the projections call, and a mirror's takedown ([`rederive_mirror`]).
///
/// # Errors
///
/// [`dispatch`]'s.
pub async fn rederive(
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
    erase_offset: u64,
) -> Result<Rederived, String> {
    dispatch(cx, tenant, partition, offsets, erase_offset, None).await
}

/// Whether `id` names an entity on `tenant` or in the shared view: one with a row, as
/// [`crate::rdf_work::unqueue_absent`] reads it.
async fn names_entity(cx: &PgCx, tenant: &str, id: &str) -> Result<bool, String> {
    cx.query_opt(
        "SELECT 1 FROM view.entity WHERE tenant IN ($1, '') AND id = $2 LIMIT 1",
        &[&tenant, &id],
    )
    .await
    .map(|r| r.is_some())
    .map_err(|e| crate::common::describe(&e))
}

/// The other members of the cluster `id` is in on `tenant`, as the tables have it now.
pub(crate) async fn partners_of(cx: &PgCx, tenant: &str, id: &str) -> Result<Vec<String>, String> {
    Ok(crate::identity::membership(cx, tenant, id)
        .await?
        .map(|m| m.members)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m != id)
        .collect())
}

/// [`rederive`] for a takedown in a mirror partition (01 §5.4; 0006 A66): the targets at
/// `offsets` of the mirror `partition` are every record of the entity `id` there, erased
/// whole by the `erase` record at `erase_offset`. The shared rows are brought to what a
/// rebuild derives, as [`dispatch`] does for a tenant's; then every tenant that overlays
/// the entity composes it again without the mirror's state, with its generation bumped,
/// and the entity's tag and the tenant's own are queued for every tenant and its L0 epoch
/// moved, since each serves the shared rows (0126 A54, A55): the epochs before the first
/// row, as [`dispatch`] moves one tenant's (0126 A74). The takedown of an item of a
/// tenant's own entity source is no case of this: its rows are that tenant's, and
/// [`dispatch`] does it.
///
/// # Errors
///
/// The database's, or a target that does not decode.
pub async fn rederive_mirror(
    cx: &mut PgCx,
    partition: u64,
    id: &EntityId,
    offsets: &[u64],
    erase_offset: u64,
) -> Result<Rederived, String> {
    let key = id.as_str().to_string();
    let tenants = crate::tenants::primary_first(cx.conn())
        .await
        .map_err(|e| crate::common::describe(&e))?;
    for tenant in &tenants {
        reach_answers(cx, tenant).await?;
    }
    // The entity's partners in each tenant's own clusters, before the takedown changes
    // them: a tenant's entity linked to the mirror's showed its content (0126 A22).
    let mut partners = crate::identity::tenant_partners(cx, &key).await?;
    let mut out = rederive(cx, "", partition, offsets, erase_offset).await?;
    // The shared entities whose rows the takedown changed: the entity, its partners of
    // the shared view and the targets of its rules. Each tenant that overlays one composes
    // it again, as it does the entity.
    let mut shared = vec![key.clone()];
    for other in &out.recomposed {
        if !shared.contains(other) {
            shared.push(other.clone());
        }
    }
    for sid in &shared {
        let Ok(entity) = EntityId::parse(sid) else {
            continue;
        };
        for tenant in crate::entities::EntityProjection::overlay_tenants(cx, &entity).await? {
            crate::generation::bump(cx, &tenant, std::slice::from_ref(sid), &[]).await?;
            if *sid == key {
                crate::entities::reset_first_seen(cx, &tenant, &entity).await?;
            }
            compose(cx, &tenant, &entity).await?;
            crate::rdf_work::queue(cx, &tenant, &[sid.as_str()]).await?;
        }
    }
    // A tenant's own entities that were, or still are, in a cluster of the tenant's with
    // the entity: composed, bumped, tagged and queued on that tenant, and named for the
    // caller to take out of the tenant's stream.
    for (tenant, members) in crate::identity::tenant_partners(cx, &key).await? {
        let list = partners.entry(tenant).or_default();
        for member in members {
            if !list.contains(&member) {
                list.push(member);
            }
        }
    }
    for (tenant, members) in partners {
        let mut subjects = Vec::new();
        let mut tags = Vec::new();
        let mut named = Vec::new();
        for member in members {
            if shared.contains(&member) || !names_entity(cx, &tenant, &member).await? {
                continue;
            }
            let Ok(entity) = EntityId::parse(&member) else {
                continue;
            };
            compose(cx, &tenant, &entity).await?;
            crate::rdf_work::queue(cx, &tenant, &[member.as_str()]).await?;
            subjects.push(Subject::Entity(member.clone()));
            tags.push(Tag::Entity(member.clone()));
            named.push(member);
        }
        if named.is_empty() {
            continue;
        }
        crate::purges::bump(cx, &tenant, &subjects).await?;
        queue(cx, &tenant, &tags, partition, erase_offset).await?;
        out.partners.push((tenant, named));
    }
    // Every tenant serves the shared rows, so each shared entity's tag is every tenant's,
    // and what the takedown took is anywhere a tenant's own erasure's may be.
    let shared_tags: Vec<Tag> = shared.iter().cloned().map(Tag::Entity).collect();
    for tenant in tenants {
        let mut tags = shared_tags.clone();
        tags.push(Tag::Suggest(tenant.clone()));
        tags.push(Tag::Tenant(tenant.clone()));
        queue(cx, &tenant, &tags, partition, erase_offset).await?;
    }
    for tag in shared_tags {
        if !out.tags.contains(&tag) {
            out.tags.push(tag);
        }
    }
    out.recomposed = shared;
    Ok(out)
}

/// The start of the entity projection's key that an erasure queued for an erased entity's
/// composition, before it composed in its own unit of work (0126 A4): no entity ID starts
/// with `!` ([`crate::inverse::RECONCILE_KEY`]).
const QUEUED: &str = "!erased:";

/// The entity of a key an erasure queued, `!erased:{partition}:{offset}:{id}`, or `None`
/// for any other key. Nothing queues one now; the worker still composes one it finds.
pub(crate) fn queued_entity(key: &str) -> Option<&str> {
    key.strip_prefix(QUEUED)?.splitn(3, ':').nth(2)
}

/// Composes `id` on `tenant` in the erasure's unit of work (03 §9.10; 0126 A4): its row,
/// terms, identifiers and references written from the states that are left, and taken
/// when none is, so that no read after the erasure commits finds an erased label. The
/// order of the tenant's graphs is the registry's with the tenant's sources, as a dump's
/// and the update stream's composition takes it.
async fn compose(cx: &PgCx, tenant: &str, id: &EntityId) -> Result<(), String> {
    let registry = crate::entity_sources::registry_for(cx, tenant).await?;
    let slugs: Vec<&str> = registry
        .providers()
        .iter()
        .map(|p| p.slug.as_str())
        .collect();
    crate::entities::EntityProjection::new(&slugs, &registry)
        .compose(cx, tenant, id)
        .await
        .map(|_| ())
}

/// Queues `tags` for the purge consumers, as the erasure at `erase_offset` of
/// `partition`'s (03 §9.6 steps 2 and 3).
async fn queue(
    cx: &PgCx,
    tenant: &str,
    tags: &[Tag],
    partition: u64,
    erase_offset: u64,
) -> Result<(), String> {
    crate::purges::queue(
        cx,
        tenant,
        tags,
        crate::purges::Reason::Erase,
        Some((partition, erase_offset)),
    )
    .await
}

/// The entity each key among the change sets of `targets` names, a keyed entity's found
/// by its surrogate (0009 §7): one of a tenant's `local` partition may be about any
/// entity, a source's item and a keyed one among them.
async fn entities_named(
    cx: &PgCx,
    targets: &[Record],
) -> Result<BTreeMap<String, EntityId>, String> {
    let mut out = BTreeMap::new();
    for record in targets {
        let h = record.header();
        if h.payload_type == PAYLOAD_CHANGESET
            && let Some(key) = h.key.as_deref()
            && !out.contains_key(key)
            && let Some(id) = crate::common::entity_named(cx, key).await?
        {
            out.insert(key.to_string(), id);
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // 0126 §1 (A28); 03 §9.9: the registries and the handlers agree, and each handler of
    // this crate is one of its modules.
    #[test]
    fn the_registries_and_the_handlers_agree() {
        check_handlers().unwrap();
        let here: Vec<&str> = HERE.iter().map(|h| h.name).collect();
        assert_eq!(here.len(), 15);
        assert!(here.contains(&"activity") && here.contains(&"moderation"));
        let activity = handlers().find(|h| h.name == "activity").unwrap();
        assert!(activity.rederive.is_some() && activity.flag.is_none());
    }

    /// A change set, a page record or a thread's record at offset 7 of partition 3, with
    /// the parts of `erased` gone.
    pub(crate) fn target(payload: &str, key: Option<&str>, erased: &[usize]) -> Record {
        use scatter_log::body::{Body, Part as BodyPart};
        use scatter_log::cbor::Value;
        let text = Value::text("words");
        let mut body = Body::core(&text, &text, &text).unwrap();
        if payload != PAYLOAD_CHANGESET {
            body.push(BodyPart::of(&text).unwrap()).unwrap();
        }
        for &part in erased {
            body.erase(part).unwrap();
        }
        Record::seal(
            scatter_log::header::Header {
                version: 1,
                partition: 3,
                offset: 7,
                appended_at: 1,
                payload_type: payload.into(),
                key: key.map(String::from),
                commitment: [0; 32],
                revid: None,
                logid: None,
                page_id: None,
            },
            body,
        )
    }

    fn erasure(targets: Vec<Record>) -> Erasure<'static> {
        let entities = targets
            .iter()
            .filter_map(|r| r.header().key.clone())
            .filter_map(|k| crate::common::entity_of_key(&k).map(|id| (k, id)))
            .collect();
        Erasure {
            tenant: "t",
            partition: 3,
            erase_offset: 8,
            gone: None,
            targets,
            entities,
            reach: Reach::ALL,
        }
    }

    fn names(e: &Erasure<'_>) -> Vec<&'static str> {
        due(e).unwrap().iter().map(|h| h.name).collect()
    }

    // 0126 §2; 03 §9.10: the erasure calls the handlers the registries name for it, each
    // when its entries hold a part that went, in the list's order; and a handler of a
    // crate above this one is among them, for the entry point to call.
    #[test]
    fn an_erasure_calls_the_handlers_whose_entries_hold_what_went() {
        // A comment: the tables that keep one, which are the activity's, a file version's
        // and, for the summary its start record's comment says (0126 A60), a job's.
        let comment = erasure(vec![target(PAYLOAD_CHANGESET, Some("Q1"), &[COMMENT])]);
        assert!(comment.took(Part::Comment) && !comment.took(Part::Content));
        assert_eq!(names(&comment), ["activity", "jobs", "files"]);
        // An attestation, which an actor's name is kept for: a post's row holds one.
        let who = erasure(vec![target(PAYLOAD_CHANGESET, Some("Q1"), &[ATTESTATION])]);
        assert!(who.took(Part::Attestation) && who.took(Part::Name));
        // So do a job's row, a setting's and an entity's cursor, which names a job.
        assert_eq!(
            names(&who),
            [
                "activity", "actors", "registry", "jobs", "threads", "files", "sources"
            ]
        );
        // Content: every handler that re-derives, in the order the erasure needs, the
        // identity tables before the entities are folded and composed and the reports
        // last; then the three of the crates above.
        let content = erasure(vec![target(PAYLOAD_CHANGESET, Some("Q1"), &[CONTENT])]);
        assert_eq!(
            names(&content),
            [
                "activity",
                "actors",
                "registry",
                "jobs",
                "threads",
                "files",
                "identity",
                "revision_state",
                "sources",
                "entities",
                "pages",
                "reports",
                "bindings",
                "logins",
                "updates",
            ]
        );
        assert_eq!(content.folded().len(), 1);
        // A part a payload type adds is content: a page record's text.
        let text = erasure(vec![target(
            scatter_pages::PAYLOAD_PAGE,
            None,
            &[scatter_pages::TEXT_PART],
        )]);
        assert!(text.took(Part::Content) && text.folded().is_empty());
        // Nothing gone, nothing called: the handlers are the registry's, not the caller's.
        let none = erasure(vec![target(PAYLOAD_CHANGESET, Some("Q1"), &[])]);
        assert!(names(&none).is_empty());
        // Every handler that re-derives is called for some part, so none is in the list
        // and out of the erasure's reach.
        let all = erasure(vec![target(
            PAYLOAD_CHANGESET,
            Some("Q1"),
            &[CONTENT, COMMENT, ATTESTATION],
        )]);
        let called = names(&all);
        for h in handlers().filter(|h| h.rederive.is_some()) {
            assert!(called.contains(&h.name), "{} is never called", h.name);
        }
    }

    // 03 §9.10; 0126 A74: what an erased record reaches beside what it was about follows
    // from what the record is: a link nothing, whatever its partition; what an act's
    // record can lose, the answers that show it; and what an entity, a page or an unknown
    // kind of record said, everything.
    #[test]
    fn what_an_erasure_reaches_follows_from_what_the_record_is() {
        use crate::actors::payload;
        let of = |payload: &str, erased: &[usize]| Reach::of(&target(payload, None, erased), false);
        let all = [CONTENT, COMMENT, ATTESTATION];
        assert_eq!(of(payload::LINK, &all), Reach::NONE);
        for said in [
            PAYLOAD_CHANGESET,
            scatter_pages::PAYLOAD_PAGE,
            scatter_threads::PAYLOAD_THREAD,
            crate::files::PAYLOAD,
            payload::ACTOR,
            "scatter:v0/not-yet",
        ] {
            assert_eq!(of(said, &[COMMENT]), Reach::ALL, "{said}");
        }
        let (answers, exports) = (true, false);
        for act in [
            payload::MEMBERSHIP,
            payload::BLOCK,
            payload::ACL,
            payload::KEY,
            PAYLOAD_LOGEVENT,
        ] {
            let incoming = false;
            let reach = Reach {
                answers,
                exports,
                incoming,
            };
            assert_eq!(of(act, &[COMMENT]), reach, "{act}");
        }
        // The lines a job refused are its file's, and a job's event is under its number.
        assert!(!of(PAYLOAD_LOGEVENT, &[CONTENT]).incoming);
        let refused = target(PAYLOAD_LOGEVENT, Some("17"), &[CONTENT]);
        assert!(Reach::of(&refused, false).incoming);
        // A setting is in an export's head and in no import.
        let setting = of(scatter_log::registry::PAYLOAD_CONFIG, &[CONTENT]);
        assert!(setting.answers && setting.exports && !setting.incoming);
        // A record of a partition nothing reads reaches nothing, but a surrogate's.
        let private = |payload: &str| Reach::of(&target(payload, None, &all), true);
        assert_eq!(private("scatter:v0/login"), Reach::NONE);
        assert_eq!(private(payload::ACTOR), Reach::ALL);
        assert_eq!(Reach::NONE.and(setting), setting);
    }

    // 0126 §2 (A4): a key an erasure queued before it composed in its own unit of work
    // still names its entity, and no entity's own key reads as one.
    #[test]
    fn a_queued_composition_names_its_entity() {
        assert_eq!(queued_entity("!erased:-3:42:Q7"), Some("Q7"));
        assert_eq!(
            queued_entity("!erased:5:9:example.org:x"),
            Some("example.org:x")
        );
        assert_eq!(queued_entity("Q7"), None);
        assert_eq!(queued_entity(crate::inverse::RECONCILE_KEY), None);
    }

    /// A record of the payload type with this body, for a test of what is read from it.
    fn record(payload_type: &str, body: Body) -> Record {
        Record::seal(
            scatter_log::header::Header {
                version: 0,
                partition: 1,
                offset: 7,
                appended_at: 1,
                payload_type: payload_type.into(),
                key: None,
                commitment: [0; 32],
                revid: None,
                logid: None,
                page_id: None,
            },
            body,
        )
    }

    /// The body of an `erase` record from before its basis had a part: three parts, the
    /// reason class and the authority in the content.
    fn before_the_basis(content: &Json) -> Body {
        Body::core(
            &Value::from_json(content),
            &Value::Null,
            &Value::map(vec![(Value::text("actor"), Value::text("local:1"))]),
        )
        .unwrap()
    }

    /// payloads.md §6; 0006 §7 (A80): the content names the targets and the parts and
    /// nothing more, the basis is part 3 and holds the reason class and the authority, and
    /// what is written reads back as it was. A record that names no parts erases every core
    /// part.
    #[test]
    fn an_erase_record_reads_as_payloads_md_writes_it() {
        let some = Erase {
            targets: Targets::Offsets(vec![41, 42]),
            parts: Some(vec!["attestation".into()]),
            reason: "privacy".into(),
            authority: "ticket:4411".into(),
            stood: Vec::new(),
        };
        assert_eq!(some.offsets(), [41, 42]);
        assert_eq!(some.part_names(), ["attestation"]);
        let every = Erase {
            targets: Targets::Key("local:42".into()),
            parts: None,
            reason: "privacy".into(),
            authority: "vanish".into(),
            stood: Vec::new(),
        };
        assert!(every.offsets().is_empty());
        assert_eq!(every.part_names(), ["content", "comment", "attestation"]);
        // 0006 §7 (A39): it took the entity where it names it, and its content is among the
        // parts.
        assert!(every.took_entity("local:42"));
        assert!(!every.took_entity("local:4") && !some.took_entity("local:42"));
        let kept = Erase {
            parts: Some(vec!["comment".into()]),
            ..every.clone()
        };
        assert!(!kept.took_entity("local:42"));
        for (erase, content, basis) in [
            (
                &some,
                json!({"targets": {"offsets": [41, 42]}, "parts": ["attestation"]}),
                json!({"reason": "privacy", "authority": "ticket:4411"}),
            ),
            (
                &every,
                json!({"targets": {"key": "local:42"}}),
                json!({"reason": "privacy", "authority": "vanish"}),
            ),
        ] {
            let body = erase.body(&Value::text("why"), &Value::Null).unwrap();
            assert_eq!(body.parts().len(), 4);
            let part = |i: usize| to_jsonb(&body.part(i).unwrap().value().unwrap().unwrap());
            assert_eq!(part(CONTENT), content);
            assert_eq!(part(COMMENT), json!("why"));
            assert_eq!(part(3), basis);
            assert_eq!(basis_part(&body), 3);
            let read = Erase::read(&record(PAYLOAD, body)).unwrap();
            assert_eq!(read.as_ref(), Some(erase));
        }
    }

    /// payloads.md §6; 09 §6.6 (0126 A83, A86): the basis of an erasure that took something
    /// whole says what that was under, by numbers and keys, and which talk pages a thread's
    /// records named, and leaves out what there is none of and what is not known; it reads
    /// back as it was written, and a holder of the right is not given it.
    #[test]
    fn a_basis_says_where_a_thing_stood() {
        use crate::gone::Named;
        use scatter_actors::acl::SetMember;
        let bare = Stood {
            what: SetMember::Page(12),
            entity_type: None,
            namespaces: [4].into(),
            home: None,
            pages: [].into(),
            subjects: [].into(),
            actors: [].into(),
            encloses: [].into(),
            talks: None,
        };
        let erase = Erase {
            targets: Targets::Offsets(vec![3]),
            parts: None,
            reason: "legal".into(),
            authority: "notice:7".into(),
            stood: vec![
                Stood {
                    namespaces: [214, 5].into(),
                    home: Some(30),
                    pages: [9].into(),
                    subjects: [8].into(),
                    actors: ["local:1".to_string()].into(),
                    encloses: [13].into(),
                    talks: Some(vec![Named { id: 30, offset: 2 }]),
                    ..bare.clone()
                },
                Stood {
                    talks: Some(vec![]),
                    ..bare.clone()
                },
                bare.clone(),
                Stood {
                    what: SetMember::Entity("lb:Q5".into()),
                    entity_type: Some("item".into()),
                    namespaces: [].into(),
                    ..bare
                },
            ],
        };
        let body = erase.body(&Value::Null, &Value::Null).unwrap();
        let basis = to_jsonb(&body.part(3).unwrap().value().unwrap().unwrap());
        assert_eq!(
            basis,
            json!({"reason": "legal", "authority": "notice:7", "stood": [
                {"kind": "page", "id": 12, "namespaces": [5, 214], "home": 30, "pages": [9],
                 "subjects": [8], "actors": ["local:1"], "encloses": [13],
                 "talks": [{"id": 30, "offset": 2}]},
                {"kind": "page", "id": 12, "namespaces": [4], "talks": []},
                {"kind": "page", "id": 12, "namespaces": [4]},
                {"kind": "entity", "id": "lb:Q5", "type": "item"},
            ]})
        );
        assert_eq!(
            shown_basis(basis),
            json!({"reason": "legal", "authority": "notice:7"})
        );
        let read = Erase::read(&record(PAYLOAD, body)).unwrap();
        assert_eq!(read, Some(erase));
    }

    /// 0006 §7 (A80): a record from before the basis had a part reads as the same erasure,
    /// from its content, and its basis is found there. Which of the two a record is, is
    /// told from its parts, so a content that is erased or does not parse changes nothing.
    #[test]
    fn an_older_record_holds_its_basis_in_its_content() {
        let content = json!({
            "targets": {"offsets": [41, 42]}, "parts": ["attestation"],
            "reason": "privacy", "authority": "ticket:4411"
        });
        let body = before_the_basis(&content);
        assert_eq!(basis_part(&body), CONTENT);
        let old = Erase::read(&record(PAYLOAD, body.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(old.reason, "privacy");
        assert_eq!(old.authority, "ticket:4411");
        let rewritten = old.body(&Value::Null, &Value::Null).unwrap();
        assert_eq!(
            Erase::read(&record(PAYLOAD, rewritten.clone())).unwrap(),
            Some(old),
            "the two say the same"
        );

        let mut gone = body;
        gone.erase(CONTENT).unwrap();
        assert_eq!(basis_part(&gone), CONTENT);
        assert_eq!(Erase::read(&record(PAYLOAD, gone)).unwrap(), None);
        assert_eq!(basis_part(&before_the_basis(&json!("no erasure"))), CONTENT);
        let mut gone = rewritten;
        gone.erase(CONTENT).unwrap();
        assert_eq!(basis_part(&gone), 3);
    }

    /// 0006 §7 (A80): a copy of the record that its basis was kept out of is read all the
    /// same, and so is one that says only part of it: what an erasure took is in the
    /// content alone.
    #[test]
    fn an_erase_record_reads_without_its_basis() {
        let erase = Erase {
            targets: Targets::Offsets(vec![3]),
            parts: None,
            reason: "legal".into(),
            authority: "notice:7".into(),
            stood: Vec::new(),
        };
        let mut body = erase.body(&Value::Null, &Value::Null).unwrap();
        body.erase(3).unwrap();
        assert_eq!(basis_part(&body), 3);
        let bare = Erase {
            reason: String::new(),
            authority: String::new(),
            ..erase
        };
        assert_eq!(
            Erase::read(&record(PAYLOAD, body)).unwrap(),
            Some(bare.clone())
        );
        let content = json!({"targets": {"offsets": [3]}});
        assert_eq!(
            Erase::from_json(&content, &json!({"reason": "legal"})).unwrap(),
            Erase {
                reason: "legal".into(),
                ..bare
            }
        );
        let e = Erase::from_json(&json!({"parts": ["text"]}), &Json::Null).unwrap_err();
        assert_eq!(e, "an erase record's content: no targets");
    }

    /// 01 §5.3: a part a type adds holds text, and an `erase` record's basis is none. Its
    /// content is.
    #[test]
    fn a_basis_is_not_text() {
        let erase = Erase {
            targets: Targets::Offsets(vec![3]),
            parts: None,
            reason: "legal".into(),
            authority: "notice:7".into(),
            stood: Vec::new(),
        };
        let body = erase.body(&Value::Null, &Value::Null).unwrap();
        let without = |payload: &str, part: usize| {
            let mut body = body.clone();
            body.erase(part).unwrap();
            text_erased(&record(payload, body))
        };
        assert!(!without(PAYLOAD, 3));
        assert!(!without(PAYLOAD, COMMENT));
        assert!(without(PAYLOAD, CONTENT));
        assert!(without(scatter_pages::PAYLOAD_PAGE, 3));
    }

    /// payloads.md §9.1; 01 §8.3: the parts by name.
    #[test]
    fn parts_are_named_as_they_are_counted() {
        assert_eq!(part_index("comment"), Some(COMMENT));
        assert_eq!(part_index("text"), Some(scatter_pages::TEXT_PART));
        assert_eq!(part_index("body"), None);
        // Nothing erases a basis (01 §5.1), and `verify` and the record's route name it.
        assert_eq!(part_index(BASIS), None);
        assert_eq!(added_parts(PAYLOAD), [BASIS]);
        assert_eq!(BASIS_PART, ATTESTATION + 1);
        // 01 §8.3: what `verify` matches by name is what the erasure erased by index.
        for payload in [
            scatter_pages::PAYLOAD_PAGE,
            scatter_threads::PAYLOAD_THREAD,
            "scatter:v0/changeset",
        ] {
            for (i, name) in added_parts(payload).iter().enumerate() {
                assert_eq!(part_index(name), Some(ATTESTATION + 1 + i), "{payload}");
            }
        }
        assert_eq!(scatter_threads::TEXT_PART, scatter_pages::TEXT_PART);
        assert!(reached("local") && reached("pages") && !reached("actors"));
    }
}
