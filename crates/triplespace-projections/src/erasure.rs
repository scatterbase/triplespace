//! Erasure (01 §5; 0006 §7, A38): the `erase` record's content, and what an erasure
//! changes in the views besides the record itself.
//!
//! A rebuild needs nothing here: it replays each target already erased in the log, and
//! the projections derive from an erased body what they derive on any replay (an erased
//! change set is left out of the fold, an erased page record writes no text, an activity
//! row carries the erased parts' bits). An erasure made while the views stand must bring
//! them to that same state, and [`rederive`] does, in the writer's unit of work: the
//! targets' activity rows, their stored revision states, the entity's later states and its
//! composition, and the layers of 03 §9.6 that hold a public form of the target. The
//! `erase` record's own projections are its `erase/erase` row (`crate::activity`) and
//! the inbox rows of its targets (`triplespace-notify`).
//!
//! The erase route reaches the revisions of a tenant's `local` and `pages` partitions
//! ([`reached`]). A page record's text is its `text` part, which may be erased but on the
//! page's latest revision, since the page's text, links and categories are drawn from it,
//! and MediaWiki refuses to hide it too ([`current_page_revision`]). A page record's
//! `content` part is its operation, the title and content model it sets, without which a
//! rebuild would lose the page or its move, so it is not erased on its own.
//!
//! By subject (0006 A39), an erasure takes every revision of an entity or a page: the
//! entity's by its key, which the `erase` record names; the page's by page ID, as offsets,
//! since a page's first record carries no key, with the page ID in the `erase` record's
//! header. With everything erased the subject is gone, as a rebuild would leave it:
//! [`rederive`] folds the entity to nothing, and [`clear_page`] takes the page's rows.
//! A thread erased with its content is gone likewise, and [`clear_thread`] takes its rows
//! and sets its talk pages back (0006 A64).

use std::collections::BTreeMap;

use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_wikibase_ids::{IdForm, TriplespaceId};
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value as Json, json};
use triplespace_cache_control::{Subject, Tag, tags_of};

use crate::backend::PgCx;
use crate::common::{PAYLOAD_CHANGESET, content, to_jsonb};

/// The payload type of an `erase` record (payloads.md §6).
pub const PAYLOAD: &str = "scatter:v0/erase";

/// The reason classes every instance has (01 §5.1); `site` configuration may add more.
pub const REASONS: [&str; 4] = ["legal", "privacy", "upstream", "operational"];

/// The partitions whose revisions the erase route reaches (0006 A38). Erasing in a mirror
/// partition, for a takedown or an upstream redaction (01 §5.4), is not supported yet.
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

/// An `erase` record's content (payloads.md §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Erase {
    /// What it erases.
    pub targets: Targets,
    /// The parts it erases by name; every part where absent.
    pub parts: Option<Vec<String>>,
    /// The reason class.
    pub reason: String,
    /// The reference to the authority for the erasure.
    pub authority: String,
}

impl Erase {
    /// The content of an `erase` record; `None` when that content is itself erased.
    ///
    /// # Errors
    ///
    /// A content that is not an `erase` record's.
    pub fn read(record: &Record) -> Result<Option<Self>, String> {
        let Some(v) = content(record)? else {
            return Ok(None);
        };
        Self::from_json(&to_jsonb(&v)).map(Some)
    }

    /// The content from its JSON (payloads.md §6).
    ///
    /// # Errors
    ///
    /// A field missing or of the wrong kind.
    pub fn from_json(j: &Json) -> Result<Self, String> {
        let bad = |what: &str| format!("an erase record's content: {what}");
        let t = j.get("targets").ok_or_else(|| bad("no targets"))?;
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
        let parts = match j.get("parts") {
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
            j.get(name)
                .and_then(Json::as_str)
                .map(String::from)
                .ok_or_else(|| bad(&format!("no {name}")))
        };
        Ok(Self {
            targets,
            parts,
            reason: text("reason")?,
            authority: text("authority")?,
        })
    }

    /// The content as JSON, as it is written.
    #[must_use]
    pub fn to_json(&self) -> Json {
        let targets = match &self.targets {
            Targets::Offsets(o) => json!({"offsets": o}),
            Targets::Key(k) => json!({"key": k}),
        };
        let mut j = json!({"targets": targets, "reason": self.reason, "authority": self.authority});
        if let Some(p) = &self.parts {
            j["parts"] = json!(p);
        }
        j
    }

    /// The offsets it names; empty for a key.
    #[must_use]
    pub fn offsets(&self) -> Vec<u64> {
        match &self.targets {
            Targets::Offsets(o) => o.clone(),
            Targets::Key(_) => Vec::new(),
        }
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

/// Takes the rows a page's records derive, once every one of them has lost its content,
/// as a rebuild leaves a page none of whose records it applies (0006 A39): its row, its
/// redirect, its search text, its links and categories; redirects to it no longer resolve.
/// Its stored texts went with its records ([`rederive`]).
///
/// # Errors
///
/// The database's.
pub async fn clear_page(cx: &PgCx, tenant: &str, page_id: u64) -> Result<(), String> {
    crate::pages::clear(cx, tenant, page_id).await?;
    // The rows deleted here hold the page's title and text (01 §5.2).
    crate::vacuum::queue(cx, None).await
}

/// Queues, for the erasure worker, the tables the erasure's unit of work has updated or
/// deleted rows of since [`rederive`] queued its own (01 §5.2): what a caller takes after
/// it, such as an entity's rows of the update stream, holds the erased bytes in old row
/// versions as much as what the re-derivation took.
///
/// # Errors
///
/// The database's.
pub async fn vacuum(cx: &PgCx) -> Result<(), String> {
    crate::vacuum::queue(cx, None).await
}

/// Takes the rows a thread's records derive, once the erasure at `erase_offset` of
/// `partition` has taken the content of every one of them, so that the thread is gone as a
/// rebuild leaves it (0006 A64; `crate::threads::clear`): its page, its posts and its
/// attachments, with each talk page it was on set back to the threads left there, its
/// generation bumped and its tag queued, since its listing changed.
///
/// # Errors
///
/// The database's.
pub async fn clear_thread(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    thread: u64,
    erase_offset: u64,
) -> Result<Vec<Tag>, String> {
    let talks = crate::threads::clear(cx, tenant, thread).await?;
    crate::generation::bump(cx, tenant, &[], &talks).await?;
    let mut tags = Vec::with_capacity(talks.len());
    for talk in talks {
        tags.push(crate::moderation::page_tag(talk)?);
    }
    queue(cx, tenant, &tags, partition, erase_offset).await?;
    // The rows deleted here hold what the thread said of itself: its subject and its title.
    crate::vacuum::queue(cx, None).await?;
    Ok(tags)
}

/// The index of a part by its name: `content`, `comment`, `attestation`, or a page
/// record's `text` (payloads.md §9.1).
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

/// Whether a record's text is gone: its content part, or a part its type adds, such as a
/// page record's `text`, which hold what the revision said (01 §5.3).
#[must_use]
pub fn text_erased(record: &Record) -> bool {
    record
        .body()
        .parts()
        .iter()
        .enumerate()
        .any(|(i, p)| (i == CONTENT || i > ATTESTATION) && p.is_erased())
}

/// Whether the page record at `offset` of the `pages` partition is its page's latest
/// revision, whose content an erasure leaves alone (module docs).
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
    Ok(row
        .and_then(|r| r.get::<_, Option<i64>>(0))
        .is_some_and(|o| u64::try_from(o).ok() == Some(offset)))
}

/// A handler the registries name (03 §9.9, §9.10): the module that rewrites a table's rows
/// from the log for an erasure, or sets its stored flag for a hiding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handler {
    /// Its name in `erase = { rederive = … }` and `hide = { flag = … }`: the module's.
    pub name: &'static str,
    /// The crate the module is in.
    pub krate: &'static str,
    /// Whether an entry may name it for an erasure.
    pub rederives: bool,
    /// Whether an entry may name it for a hiding.
    pub flags: bool,
}

/// The handlers of this crate, each a module of it: the list fails to compile when one is
/// renamed or removed.
macro_rules! handlers {
    ($($module:ident: $rederives:literal, $flags:literal;)*) => {
        $(#[allow(unused_imports)] use crate::$module as _;)*
        const HERE: &[Handler] = &[$(Handler {
            name: stringify!($module),
            krate: "triplespace-projections",
            rederives: $rederives,
            flags: $flags,
        }),*];
    };
}

handlers! {
    activity: true, false;
    actors: true, false;
    entities: true, false;
    files: true, false;
    identity: true, true;
    inverse: false, true;
    jobs: true, false;
    moderation: false, true;
    pages: true, false;
    refs: true, false;
    registry: true, false;
    reports: true, true;
    revision_state: true, false;
    sources: true, false;
    threads: true, false;
}

/// The handlers of the crates above this one, which own what they rewrite: the accounts
/// service's two tables of `private` (0126 A9, A10) and the update stream (02 §6.3).
/// `triplespace-server`'s tests hold these names against the modules.
const ABOVE: &[Handler] = &[
    Handler {
        name: "bindings",
        krate: "triplespace-accounts",
        rederives: true,
        flags: false,
    },
    Handler {
        name: "logins",
        krate: "triplespace-accounts",
        rederives: true,
        flags: false,
    },
    Handler {
        name: "updates",
        krate: "triplespace-rdf",
        rederives: true,
        flags: true,
    },
];

/// Every handler a registry entry may name.
pub fn handlers() -> impl Iterator<Item = &'static Handler> {
    HERE.iter().chain(ABOVE)
}

/// Holds the registries against the handlers (03 §9.9; 09 §9.8 rule 1; 0126 A28): every
/// handler that an entry of `view-tables.toml`, `private-tables.toml` or `outputs.toml`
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
        let does = handlers()
            .find(|h| h.name == name)
            .is_some_and(|h| if *erasure { h.rederives } else { h.flags });
        if !does {
            let what = if *erasure { "rederive" } else { "flag" };
            return Err(format!(
                "{entry} names `{name}` for `{what}`, which no handler does"
            ));
        }
    }
    for h in handlers() {
        for (does, erasure, what) in [(h.rederives, true, "rederive"), (h.flags, false, "flag")] {
            if does && !named.iter().any(|(_, n, e)| n == h.name && *e == erasure) {
                return Err(format!("no entry names `{}` for `{what}`", h.name));
            }
        }
    }
    Ok(())
}

/// What [`rederive`] changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rederived {
    /// The `Cache-Tag`s queued for the proxy.
    pub tags: Vec<Tag>,
    /// The entities whose composition was queued.
    pub recomposed: Vec<String>,
    /// For a takedown in a mirror partition: per tenant, the entities of the tenant's own
    /// clusters that were partners of what was taken down, whose rows and whose rows of
    /// the tenant's stream held the mirror's content with their own (0126 A22). The
    /// caller takes each out of that tenant's stream.
    pub partners: Vec<(String, Vec<String>)>,
}

/// Brings the views to what a rebuild would derive from the targets at `offsets` of
/// `partition`, which an `erase` record at `erase_offset` has just erased in the log
/// (module docs). For each target: its activity row again from the erased record; with
/// its content erased, a change set's entity folded again, its version cursor set back
/// and recomposed; with its text
/// erased, a page record's stored text deleted; an upload record's version row written
/// again, naming no bytes where its content went (`crate::files::erased`); a thread
/// record's post left without its author where its attestation went, its thread's links
/// written again from the text that is left (`crate::threads`), and the talk pages that
/// list the thread bumped and tagged; and, whatever part went, the generation of its page or entity
/// bumped with the tag queued (03 §9.6 items 1 and 3), and an entity's public form queued
/// for the update stream (item 6).
///
/// Last, the tables this unit of work left old row versions in are queued for the erasure
/// worker's `VACUUM` (`crate::vacuum`; 01 §5.2). For a `packed` partition, its fragment
/// candidates and the candidate and full sweeps (0058 §6) are not built yet, since no
/// partition is packed yet.
///
/// # Errors
///
/// The database's, or a target that does not decode.
pub async fn rederive(
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
    erase_offset: u64,
) -> Result<Rederived, String> {
    let mut out = Rederived::default();
    let mut refold = Vec::new();
    // Each entity's partners as its cluster stood before a link of it was erased, which
    // hold its fused body and are in no cluster with it afterwards (0126 A22).
    let mut former: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut threads: Vec<u64> = Vec::new();
    let p = scatter_log_postgres::ids::partition_to_db(partition);
    for &offset in offsets {
        let slot = scatter_log_postgres::log::read(&*cx, partition, offset)
            .await
            .map_err(|e| e.to_string())?;
        let Some(record) = slot.record() else {
            continue;
        };
        crate::activity::apply_record(cx, record).await?;
        // An erased link is an unlink (0007 §7): its row goes here, in the erasure's unit
        // of work, whoever asked for the erasure (0126 §2).
        if record.header().payload_type == crate::actors::payload::LINK
            && record.body().content().is_erased()
        {
            crate::actors::unlink(cx, tenant, record).await?;
        }
        if record.header().payload_type == crate::threads::PAYLOAD {
            crate::threads::unauthor(cx, tenant, record).await?;
            if let Some(thread) = record.header().page_id
                && !threads.contains(&thread)
            {
                threads.push(thread);
            }
        }
        let o = i64::try_from(offset).map_err(|e| e.to_string())?;
        // What the answers that showed the record are about, read while an upload's
        // version row still names its bytes: the record, the page or entity it was
        // written to and, for an upload's, the file version (03 §10.5).
        let subjects = crate::purges::subjects_of_record(cx, tenant, partition, offset).await?;
        // A file version's row again from what its record still holds, and the bytes of
        // a hash nothing references now queued for destruction (12 §5.3; 0039 A25). The
        // hash's tag is among the version's, so no cache serves the bytes meanwhile.
        if record.header().payload_type == crate::files::PAYLOAD {
            crate::files::erased(cx, record).await?;
        }
        let content_gone = text_erased(record);
        // A change set that linked entities, blocked a link or retired an ID: its rows
        // of the identity tables go, and the clusters around them are worked out again
        // (0126 §2), before the entity is folded and composed below.
        if record.header().payload_type == PAYLOAD_CHANGESET && record.body().content().is_erased()
        {
            if let Some(id) = entity_of(record) {
                let partners = former.entry(id.as_str().to_string()).or_default();
                for member in partners_of(cx, tenant, id.as_str()).await? {
                    if !partners.contains(&member) {
                        partners.push(member);
                    }
                }
            }
            crate::identity::erased(cx, tenant, record).await?;
            // The other end of an erased link may be an ID no graph holds, which the
            // recomputation queued for the update stream all the same: the queue would
            // keep the ID until a worker ran (0126 A14).
            crate::rdf_work::unqueue_absent(cx, tenant).await?;
        }
        if content_gone && record.header().payload_type == PAYLOAD_CHANGESET {
            if let Some(id) = entity_of(record)
                && !refold.contains(&id)
            {
                refold.push(id);
            }
        } else if content_gone {
            cx.execute(
                "DELETE FROM view.entity_revision WHERE partition = $1 AND \"offset\" = $2",
                &[&p, &o],
            )
            .await
            .map_err(|e| crate::common::describe(&e))?;
        }
        // Whatever part went, the page or entity is bumped and every subject's tags are
        // queued, the record's own among them: L1 deletes the record's `d:` keys by it,
        // so the erased bytes leave memory rather than wait out the TTL, and L2 the
        // answers about the record (03 §9.6 steps 2 and 3; 0014 §5).
        crate::purges::bump(cx, tenant, &subjects).await?;
        let mut tags = tags_of(&subjects);
        for s in &subjects {
            let Subject::Entity(id) = s else { continue };
            if out.tags.contains(&Tag::Entity(id.clone())) {
                continue;
            }
            crate::rdf_work::queue(cx, tenant, &[id.as_str()]).await?;
            // The tenant's suggestion lists may hold the erased labels and aliases, and
            // their keys name no entity, generation or epoch that the erasure moves: the
            // tenant's `sug:` keys go, once however many entities were erased (03 §9.6
            // step 2; 03 §9.1 principle 4).
            tags.push(Tag::Suggest(tenant.to_owned()));
        }
        queue_new(cx, tenant, &mut out, tags, partition, erase_offset).await?;
    }
    // Each thread whose records lost a part, once however many did: the links its posts
    // write, from the text that is left; and the talk pages that list it, whose answers
    // draw its posts, bumped and tagged as the thread's own page is (0019 A45).
    for thread in threads {
        crate::threads::relink(cx, tenant, partition, thread).await?;
        let talks = crate::threads::talks(cx, tenant, thread).await?;
        crate::generation::bump(cx, tenant, &[], &talks).await?;
        let mut tags = Vec::with_capacity(talks.len());
        for talk in talks {
            tags.push(crate::moderation::page_tag(talk)?);
        }
        queue_new(cx, tenant, &mut out, tags, partition, erase_offset).await?;
    }
    // Each entity whose change sets lost their content, once however many did: its states
    // and graph state folded again, its cursor moved to the newest change set left, and
    // its composition queued, from which its resolved rows follow.
    for id in refold {
        let left = former.remove(id.as_str()).unwrap_or_default();
        refold_entity(cx, tenant, partition, &id, &left, erase_offset, &mut out).await?;
    }
    // An export job's kept file is rewritten by none of the above: the erasure takes the
    // tenant's kept files with it, here, in its unit of work (03 §9.9; 0126 A20, A25).
    crate::export_epoch::void(cx, tenant).await?;
    crate::vacuum::queue(cx, Some(partition)).await?;
    Ok(out)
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
async fn partners_of(cx: &PgCx, tenant: &str, id: &str) -> Result<Vec<String>, String> {
    Ok(crate::identity::membership(cx, tenant, id)
        .await?
        .map(|m| m.members)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m != id)
        .collect())
}

/// One entity whose change sets lost their content, for [`rederive`]: folded and composed
/// again, with the other members of its cluster, those it was in a cluster with before
/// the erasure (`former`), the targets of its inverse rules, and the members of the
/// clusters those are in.
async fn refold_entity(
    cx: &mut PgCx,
    tenant: &str,
    partition: u64,
    id: &EntityId,
    former: &[String],
    erase_offset: u64,
    out: &mut Rederived,
) -> Result<(), String> {
    crate::revision_state::refold(cx, tenant, partition, id).await?;
    crate::sources::reset_cursor(cx, partition, id).await?;
    // The entities its statements are projected onto by an inverse rule, read
    // before its composition replaces those rows (06 §7.5).
    let onto = crate::inverse::targets_of(cx, tenant, id.as_str()).await?;
    // 0126 §2 (A4): composed here, not queued for the worker.
    compose(cx, tenant, id).await?;
    out.recomposed.push(id.as_str().to_string());
    // The other members of its cluster each hold the fused body, and the composition
    // wrote theirs again with its own: what they showed held the erased content too,
    // so they are bumped, tagged and taken out of the stream as it is (0126 A15).
    let partners = partners_of(cx, tenant, id.as_str()).await?;
    // And those it was in a cluster with until the erasure took the link (0126 A22): the
    // composition above no longer reaches them, so each is composed here. One that names
    // no entity has no rows and shows nothing, and its ID is what the erased link said:
    // it is left out, so that no queue keeps it (0126 A14).
    let mut left = Vec::new();
    for member in former {
        if !partners.contains(member) && names_entity(cx, tenant, member).await? {
            left.push(member.clone());
        }
    }
    // 0126 §2 (A13): and so is each of those, whose rows held a copy of a statement
    // that may be the erased one; bumped and tagged as the entity itself is. Each is
    // listed with whether a composition has written its rows already: a partner's was
    // written with the entity's.
    let mut tags = Vec::new();
    let mut subjects = Vec::new();
    let mut work: Vec<(String, bool)> = partners.iter().cloned().map(|m| (m, true)).collect();
    for target in left.into_iter().chain(onto) {
        if !work.iter().any(|(listed, _)| *listed == target) {
            work.push((target, false));
        }
    }
    let mut next = 0;
    while let Some((target, composed)) = work.get(next).cloned() {
        next += 1;
        let Ok(target_id) = EntityId::parse(&target) else {
            continue;
        };
        // A former partner and a target of a rule are composed now, whatever composed
        // them earlier in this unit of work: their rows held this entity's statements
        // until its own composition above. And the other members of the cluster each is
        // in hold its fused body, which its composition wrote again with its own, so
        // they are bumped, tagged and taken out of the stream with it (0126 A23).
        if !composed {
            compose(cx, tenant, &target_id).await?;
            for member in partners_of(cx, tenant, &target).await? {
                if !work.iter().any(|(listed, _)| *listed == member) {
                    work.push((member, true));
                }
            }
        }
        if out.recomposed.contains(&target) {
            continue;
        }
        crate::rdf_work::queue(cx, tenant, &[target.as_str()]).await?;
        tags.push(Tag::Entity(target.clone()));
        subjects.push(Subject::Entity(target.clone()));
        out.recomposed.push(target);
    }
    crate::purges::bump(cx, tenant, &subjects).await?;
    queue_new(cx, tenant, out, tags, partition, erase_offset).await?;
    Ok(())
}

/// [`rederive`] for a takedown in a mirror partition (01 §5.4; 0006 A66): the targets at
/// `offsets` of the mirror `partition` are every record of the entity `id` there, erased
/// whole by the `erase` record at `erase_offset`. The shared rows are brought to what a
/// rebuild derives, as [`rederive`] does for a tenant's; then every tenant that overlays
/// the entity composes it again without the mirror's state, with its generation bumped,
/// and the entity's tag is queued for every tenant, since each serves the shared rows.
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
                // The row's `first_seen` is the earliest of its sources' and only ever
                // moves back, so the mirror's, now erased, would stay: the composition
                // sets it again from the sources that are left, as a rebuild does.
                cx.execute(
                    "UPDATE view.entity SET first_seen = 'infinity' WHERE tenant = $1 AND id = $2",
                    &[&tenant, &key],
                )
                .await
                .map_err(|e| crate::common::describe(&e))?;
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
    // Every tenant serves the shared rows, so each shared entity's tag is every tenant's.
    let shared_tags: Vec<Tag> = shared.iter().cloned().map(Tag::Entity).collect();
    let tenants = crate::tenants::tenants(cx.conn())
        .await
        .map_err(|e| crate::common::describe(&e))?;
    for tenant in tenants {
        let mut tags = shared_tags.clone();
        tags.push(Tag::Suggest(tenant.slug.clone()));
        queue(cx, &tenant.slug, &tags, partition, erase_offset).await?;
    }
    for tag in shared_tags {
        if !out.tags.contains(&tag) {
            out.tags.push(tag);
        }
    }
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

/// [`queue`] for the tags of `tags` that `out` does not hold yet, which it then holds: a
/// tag is queued once for an erasure, however many of its targets name it.
async fn queue_new(
    cx: &PgCx,
    tenant: &str,
    out: &mut Rederived,
    tags: Vec<Tag>,
    partition: u64,
    erase_offset: u64,
) -> Result<(), String> {
    let mut new: Vec<Tag> = Vec::new();
    for tag in tags {
        if !out.tags.contains(&tag) && !new.contains(&tag) {
            new.push(tag);
        }
    }
    queue(cx, tenant, &new, partition, erase_offset).await?;
    out.tags.extend(new);
    Ok(())
}

/// Whether `id` is a keyed entity's, whose records are filed under a surrogate rather
/// than the ID (0009 §7), which erasure by subject does not reach yet.
#[must_use]
pub fn keyed(id: &EntityId) -> bool {
    id.form() == IdForm::Keyed
}

/// The entity a change set's header names: its key, where that is an entity ID and not a
/// keyed entity's surrogate.
fn entity_of(record: &Record) -> Option<EntityId> {
    record
        .header()
        .key
        .as_deref()
        .and_then(|k| EntityId::parse(k).ok())
        .filter(|id| id.form() != IdForm::Keyed)
}

#[cfg(test)]
mod tests {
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
        assert!(activity.rederives && !activity.flags);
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

    /// payloads.md §6: the content round-trips as the examples write it, and a record that
    /// names no parts erases every core part.
    #[test]
    fn the_content_reads_as_payloads_md_writes_it() {
        let e = Erase::from_json(&json!({
            "targets": {"offsets": [41, 42]}, "parts": ["attestation"],
            "reason": "privacy", "authority": "ticket:4411"
        }))
        .unwrap();
        assert_eq!(e.offsets(), [41, 42]);
        assert_eq!(e.part_names(), ["attestation"]);
        let k = Erase::from_json(&json!({
            "targets": {"key": "local:42"}, "reason": "privacy", "authority": "vanish"
        }))
        .unwrap();
        assert!(k.offsets().is_empty());
        assert_eq!(k.part_names(), ["content", "comment", "attestation"]);
        assert_eq!(
            k.to_json(),
            json!({"targets": {"key": "local:42"}, "reason": "privacy", "authority": "vanish"})
        );
        assert_eq!(part_index("comment"), Some(COMMENT));
        assert_eq!(part_index("text"), Some(scatter_pages::TEXT_PART));
        assert_eq!(part_index("body"), None);
        assert!(reached("local") && reached("pages") && !reached("actors"));
    }
}
