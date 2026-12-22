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

use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_wikibase_ids::{IdForm, TriplespaceId};
use scatter_wikibase_model::id::EntityId;
use serde_json::{Value as Json, json};
use triplespace_cache_control::Tag;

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
    crate::pages::clear(cx, tenant, page_id).await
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
) -> Result<Vec<String>, String> {
    let talks = crate::threads::clear(cx, tenant, thread).await?;
    crate::generation::bump(cx, tenant, &[], &talks).await?;
    let p = scatter_log_postgres::ids::partition_to_db(partition);
    let mut tags = Vec::with_capacity(talks.len());
    for talk in talks {
        let tag = crate::moderation::page_tag(talk)?;
        queue_purge(cx, tenant, &tag, p, erase_offset).await?;
        tags.push(tag);
    }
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

/// What [`rederive`] changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rederived {
    /// The `Cache-Tag`s queued for the proxy.
    pub tags: Vec<String>,
    /// The entities whose composition was queued.
    pub recomposed: Vec<String>,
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
        if record.header().payload_type == crate::threads::PAYLOAD {
            crate::threads::unauthor(cx, tenant, record).await?;
            if let Some(thread) = record.header().page_id
                && !threads.contains(&thread)
            {
                threads.push(thread);
            }
        }
        let o = i64::try_from(offset).map_err(|e| e.to_string())?;
        let upload = record.header().payload_type == crate::files::PAYLOAD;
        // A file version's row again from what its record still holds, and the bytes of
        // a hash nothing references now queued for destruction, with the hash's tag, so
        // that no cache serves them meanwhile (12 §5.3; 0039 A25).
        if upload && let Some((scope, sha256)) = crate::files::erased(cx, record).await? {
            let tag = Tag::Blob { scope, sha256 }.to_string();
            if !out.tags.contains(&tag) {
                queue_purge(cx, tenant, &tag, p, erase_offset).await?;
                out.tags.push(tag);
            }
        }
        let content_gone = text_erased(record);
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
        if let Some(tag) =
            crate::moderation::bump_record_subject(cx, tenant, partition, offset).await?
            && !out.tags.contains(&tag)
        {
            if let Some(Tag::Entity(id)) = Tag::parse(&tag) {
                let id = id.as_str();
                crate::rdf_work::queue(cx, tenant, &[id]).await?;
                // The tenant's suggestion lists may hold the erased labels and aliases, and
                // their keys name no entity, generation or epoch that the erasure moves: the
                // tenant's `sug:` keys go, once however many entities were erased (03 §9.6
                // step 2; 03 §9.1 principle 4).
                let suggest = Tag::Suggest(tenant.to_owned()).to_string();
                if !out.tags.contains(&suggest) {
                    queue_purge(cx, tenant, &suggest, p, erase_offset).await?;
                    out.tags.push(suggest);
                }
            }
            queue_purge(cx, tenant, &tag, p, erase_offset).await?;
            out.tags.push(tag);
        }
        // The record's own tag, beside its subject's, as a `read` ACL on the record queues
        // it: L1 deletes the record's `d:` keys by it, so the erased bytes leave memory
        // rather than wait out the TTL, and L2 the answers about the record (03 §9.6 steps
        // 2 and 3; 0014 §5).
        let tag = Tag::Record { partition, offset }.to_string();
        if !out.tags.contains(&tag) {
            queue_purge(cx, tenant, &tag, p, erase_offset).await?;
            out.tags.push(tag);
        }
    }
    // Each thread whose records lost a part, once however many did: the links its posts
    // write, from the text that is left; and the talk pages that list it, whose answers
    // draw its posts, bumped and tagged as the thread's own page is (0019 A45).
    for thread in threads {
        crate::threads::relink(cx, tenant, partition, thread, erase_offset).await?;
        let talks = crate::threads::talks(cx, tenant, thread).await?;
        crate::generation::bump(cx, tenant, &[], &talks).await?;
        for talk in talks {
            let tag = crate::moderation::page_tag(talk)?;
            if !out.tags.contains(&tag) {
                queue_purge(cx, tenant, &tag, p, erase_offset).await?;
                out.tags.push(tag);
            }
        }
    }
    // Each entity whose change sets lost their content, once however many did: its states
    // and graph state folded again, its cursor moved to the newest change set left, and
    // its composition queued, from which its resolved rows follow.
    for id in refold {
        crate::revision_state::refold(cx, tenant, partition, &id).await?;
        crate::sources::reset_cursor(cx, partition, &id).await?;
        let id = id.as_str().to_string();
        crate::inverse::queue(cx, tenant, &[recompose_key(p, erase_offset, &id)]).await?;
        out.recomposed.push(id);
    }
    crate::vacuum::queue(cx, Some(partition)).await?;
    Ok(out)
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
    let mut out = rederive(cx, "", partition, offsets, erase_offset).await?;
    let p = scatter_log_postgres::ids::partition_to_db(partition);
    let key = id.as_str().to_string();
    for tenant in crate::entities::EntityProjection::overlay_tenants(cx, id).await? {
        crate::generation::bump(cx, &tenant, std::slice::from_ref(&key), &[]).await?;
        // The row's `first_seen` is the earliest of its sources' and only ever moves
        // back, so the mirror's, now erased, would stay: the composition sets it again
        // from the sources that are left, as a rebuild does.
        cx.execute(
            "UPDATE view.entity SET first_seen = 'infinity' WHERE tenant = $1 AND id = $2",
            &[&tenant, &key],
        )
        .await
        .map_err(|e| crate::common::describe(&e))?;
        crate::inverse::queue(cx, &tenant, &[recompose_key(p, erase_offset, &key)]).await?;
        crate::rdf_work::queue(cx, &tenant, &[key.as_str()]).await?;
    }
    let tag = Tag::Entity(key.clone()).to_string();
    let tenants = crate::tenants::tenants(cx.conn())
        .await
        .map_err(|e| crate::common::describe(&e))?;
    for tenant in tenants {
        queue_purge(cx, &tenant.slug, &tag, p, erase_offset).await?;
        queue_purge(
            cx,
            &tenant.slug,
            &Tag::Suggest(tenant.slug.clone()).to_string(),
            p,
            erase_offset,
        )
        .await?;
    }
    if !out.tags.contains(&tag) {
        out.tags.push(tag);
    }
    Ok(out)
}

/// The start of the entity projection's key for an erased entity's composition: no entity
/// ID starts with `!` ([`crate::inverse::RECONCILE_KEY`]).
const RECOMPOSE: &str = "!erased:";

/// The entity projection's key that composes `id` again after the erasure at `offset` of
/// partition `partition` (its database form), and then queues the tenant's `sug:` keys
/// for deletion a second time ([`recomposed`]).
fn recompose_key(partition: i64, offset: u64, id: &str) -> String {
    format!("{RECOMPOSE}{partition}:{offset}:{id}")
}

/// The erasure's partition (its database form), its offset and the entity of a key
/// [`recompose_key`] made, or `None` for any other key.
pub(crate) fn recompose_of(key: &str) -> Option<(i64, u64, &str)> {
    let mut parts = key.strip_prefix(RECOMPOSE)?.splitn(3, ':');
    let partition = parts.next()?.parse().ok()?;
    let offset = parts.next()?.parse().ok()?;
    Some((partition, offset, parts.next()?))
}

/// An erased entity was composed again (03 §9.6 step 2; 0119 A11): the tenant's `sug:`
/// keys are queued for deletion once more, as the erasure at `offset` of `partition`'s.
/// The erasure's own purge deleted the lists kept before it, but until the composition
/// rewrote the entity's terms a suggestion read still found the erased label, and may
/// have kept it again for the rest of its 60 seconds.
pub(crate) async fn recomposed(
    cx: &PgCx,
    tenant: &str,
    partition: i64,
    offset: u64,
) -> Result<(), String> {
    queue_purge(
        cx,
        tenant,
        &Tag::Suggest(tenant.to_owned()).to_string(),
        partition,
        offset,
    )
    .await?;
    // The composition rewrote the entity's rows in this later unit of work, and their old
    // versions hold the erased terms.
    crate::vacuum::queue(cx, None).await
}

/// Queues `tag` for the purge consumers, as the erasure at `erase_offset` of `partition`'s
/// (03 §9.6 steps 2 and 3).
async fn queue_purge(
    cx: &PgCx,
    tenant: &str,
    tag: &str,
    partition: i64,
    erase_offset: u64,
) -> Result<(), String> {
    cx.execute(
        "INSERT INTO ops.purge (tenant, tag, reason, partition, \"offset\")
         VALUES ($1, $2, 'erase', $3, $4)",
        &[
            &tenant,
            &tag,
            &partition,
            &i64::try_from(erase_offset).map_err(|e| e.to_string())?,
        ],
    )
    .await
    .map_err(|e| crate::common::describe(&e))?;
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

    // 0119 A11: the key of an erased entity's composition carries the erasure, and no
    // entity's own key reads as one.
    #[test]
    fn an_erased_entitys_composition_names_the_erasure() {
        let key = recompose_key(-3, 42, "Q7");
        assert_eq!(key, "!erased:-3:42:Q7");
        assert_eq!(recompose_of(&key), Some((-3, 42, "Q7")));
        assert_eq!(
            recompose_of(&recompose_key(5, 9, "example.org:x")),
            Some((5, 9, "example.org:x"))
        );
        assert_eq!(recompose_of("Q7"), None);
        assert_eq!(recompose_of(crate::inverse::RECONCILE_KEY), None);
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
