//! Threads (0019 §11; 03 §4.8; 14 §1): what a `scatter:v0/thread` record in a tenant's
//! `pages` partition projects to.
//!
//! - **`view.page`**: a row for the thread, in the `Thread` namespace with the title its
//!   `create` or `rename` minted, and a row for each talk page a record minted, in the
//!   subject's paired talk namespace, or `User talk` for an actor.
//! - **`view.talk_page`**: the target each talk page belongs to.
//! - **`view.thread`**: the home, subject, status, and the post count and times.
//! - **`view.thread_attachment`**: the home and the listings, with their pins.
//! - **`view.talk_page_thread`**: each thread that has been on a talk page, with its newest
//!   record while it was there, from which `clear` sets a talk page back when a thread is
//!   erased whole (0019 A44).
//! - **`view.post`**: one row per post, with the record holding its current text, and an
//!   imported post's DiscussionTools name, ID and original time.
//! - **`view.page_link`**: the links its posts write, from the thread's page (14 §1.6;
//!   0019 §5, A34), so that "What links here" lists the threads that discuss a page.
//!
//! The records are trusted as validated: the write path checks each against the thread's
//! fold before appending it. [`read_record`] gives the fold's view of a log record, which
//! the write path uses to replay a thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use scatter_actors::UserName;
use scatter_log::cbor::Value;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use scatter_threads::{
    ImportedFrom, Minted, NS_THREAD, PAYLOAD_THREAD, TEXT_PART, Target, ThreadOp,
};
use scatter_titles::Namespaces;
use scatter_wikibase_model::id::EntityId;

use crate::acl_read::Held;
use crate::backend::PgCx;
use crate::common::{attestation, attested, content, indexable, partition_info, time_of, to_jsonb};
use crate::gone;
use crate::talk_begun::{self, Beginnings};

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// The payload type of thread records.
pub const PAYLOAD: &str = PAYLOAD_THREAD;

/// The `target_kind` of a page target.
pub const TARGET_PAGE: i16 = 1;
/// The `target_kind` of an actor target.
pub const TARGET_ACTOR: i16 = 2;

/// A target as `(target_kind, target_id)`.
#[must_use]
pub fn target_columns(target: &Target) -> (i16, String) {
    match target {
        Target::Page(id) => (TARGET_PAGE, id.to_string()),
        Target::Actor(key) => (TARGET_ACTOR, key.clone()),
    }
}

/// Whether a page in this namespace is its own talk page: a thread or a board, whose paired
/// talk namespace is virtual and forwards to it (14 §1.4, §3.2).
#[must_use]
pub fn own_talk_page(ns: i32) -> bool {
    let reg = Namespaces::embedded();
    reg.get(ns)
        .and_then(|n| n.talk)
        .and_then(|t| reg.get(t))
        .is_some_and(|t| t.kind == scatter_titles::Kind::Virtual)
}

/// What the record's attestation map says the server minted.
#[must_use]
pub fn minted(record: &Record) -> Minted {
    let Some(a) = attestation(record) else {
        return Minted::default();
    };
    Minted {
        title: a.get("title").and_then(Value::as_text).map(str::to_owned),
        talk: a.get("talk").and_then(Value::as_u64),
        also: match a.get("also") {
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_u64).collect(),
            _ => Vec::new(),
        },
    }
}

/// A log record as the thread fold reads it; `None` when its content part is erased.
pub fn read_record(record: &Record) -> Result<Option<scatter_threads::Record>, String> {
    let Some(v) = content(record)? else {
        return Ok(None);
    };
    let op = ThreadOp::from_json(to_jsonb(&v))?;
    let h = record.header();
    Ok(Some(scatter_threads::Record {
        revid: h.revid.ok_or("a thread record carries a revision ID")?,
        actor: attested(record).actor.unwrap_or_default(),
        time: i64::try_from(h.appended_at).map_err(|e| e.to_string())?,
        has_text: op.has_text(),
        op,
        minted: minted(record),
    }))
}

/// The record's text part, where it has one.
#[must_use]
pub fn text(record: &Record) -> Option<String> {
    record
        .body()
        .part(TEXT_PART)
        .and_then(|p| p.value().ok().flatten())
        .and_then(|v| match v {
            Value::Text(t) => Some(t),
            _ => None,
        })
}

/// How many bytes the record's text is in the log, which is what was counted when it was
/// appended: one that holds a null character is read as longer (01 §3.5).
pub(crate) fn text_len(record: &Record) -> Option<usize> {
    match record.body().part(TEXT_PART)?.exact().ok()?? {
        Value::Text(t) => Some(t.len()),
        _ => None,
    }
}

fn i64_of(n: u64) -> Result<i64, String> {
    i64::try_from(n).map_err(|e| e.to_string())
}

/// The `view` rows of threads and talk pages.
#[derive(Debug, Default)]
pub struct ThreadProjection {
    /// The talk pages that erased records began, by partition, once a rebuild has come to an
    /// erased record ([`crate::talk_begun`]).
    begun: Mutex<HashMap<u64, Arc<Beginnings>>>,
}

impl ThreadProjection {
    /// Those of a partition as it is now.
    async fn beginnings(&self, cx: &PgCx, partition: u64) -> Result<Arc<Beginnings>, String> {
        let size = scatter_log_postgres::log::size(cx, partition)
            .await
            .map_err(|e| e.to_string())?;
        let held = self.held().get(&partition).cloned();
        if let Some(held) = held.filter(|b| b.of_size(size)) {
            return Ok(held);
        }
        let read = Arc::new(Beginnings::load(cx, partition, size).await?);
        self.held().insert(partition, read.clone());
        Ok(read)
    }

    fn held(&self) -> MutexGuard<'_, HashMap<u64, Arc<Beginnings>>> {
        self.begun.lock().expect("the talk pages begun")
    }

    /// Begins the talk pages that an erased record began, which other threads are on still.
    /// The record says nothing of its thread, and nothing is written of that.
    async fn begin_again(&self, cx: &PgCx, tenant: &str, record: &Record) -> Result<u64, String> {
        let h = record.header();
        let beginnings = self.beginnings(cx, h.partition).await?;
        let mut rows = 0;
        for begun in beginnings.at(h.offset) {
            // One of several that can have begun it, and what it is about was not there yet.
            if begun.by.len() > 1 && talk_title(cx, tenant, &begun.target).await?.is_none() {
                continue;
            }
            let at = At {
                tenant,
                thread: i64_of(h.page_id.ok_or("a thread record carries its page ID")?)?,
                revid: i64_of(h.revid.ok_or("a thread record carries a revision ID")?)?,
                offset: i64_of(h.offset)?,
                time: time_of(h.appended_at),
            };
            let talk = i64_of(begun.talk)?;
            let places = talk_begun::places(cx, tenant, h.partition, begun).await?;
            rows += match (&begun.target, places) {
                (Target::Page(page), Some(places)) => {
                    match put_about(cx, tenant, talk, &begun.target).await? {
                        0 => 0,
                        n => n + gone::somewhere(cx, tenant, begun.talk, *page, &places).await?,
                    }
                }
                (target, _) => talk_page(cx, tenant, talk, target, &at).await?,
            };
        }
        Ok(rows)
    }
}

struct At<'a> {
    tenant: &'a str,
    thread: i64,
    revid: i64,
    offset: i64,
    time: std::time::SystemTime,
}

impl<B: Backend<Cx = PgCx>> Projection<B> for ThreadProjection {
    fn name(&self) -> &'static str {
        "thread"
    }

    fn step(&self) -> Step {
        Step::Sources
    }

    fn accepts(&self, header: &scatter_log::header::Header) -> bool {
        header.payload_type == PAYLOAD_THREAD
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let info = partition_info(cx, h.partition).await?;
            let Some(rec) = read_record(record)? else {
                let rows = self.begin_again(cx, &info.tenant, record).await?;
                return Ok(Applied::rows(usize::try_from(rows).unwrap_or(usize::MAX)));
            };
            let at = At {
                tenant: info.tenant.as_str(),
                thread: i64_of(h.page_id.ok_or("a thread record carries its page ID")?)?,
                revid: i64_of(rec.revid)?,
                offset: i64_of(h.offset)?,
                time: time_of(h.appended_at),
            };
            let mut rows = apply(cx, &at, &rec).await?;
            rows += usize::try_from(touch_talk_pages(cx, &at).await?).unwrap_or(0);
            rows += usize::try_from(link(cx, &at, h.partition, h.offset, &rec, record).await?)
                .unwrap_or(0);
            Ok(Applied::rows(rows))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            self.held().remove(&partition);
            crate::pages::unlink_threads(cx, &info.tenant).await?;
            for q in [
                "DELETE FROM view.post WHERE tenant = $1",
                "DELETE FROM view.thread_attachment WHERE tenant = $1",
                "DELETE FROM view.talk_page_thread WHERE tenant = $1",
                "DELETE FROM view.thread WHERE tenant = $1",
                "DELETE FROM view.talk_page WHERE tenant = $1",
            ] {
                cx.execute(q, &[&info.tenant]).await.map_err(|e| sql(&e))?;
            }
            Ok(())
        })
    }
}

/// A talk page's latest revision is its threads' latest (16 §6.1; 0019 A38): each record
/// of a thread moves the `view.page` row of every talk page the thread is attached to,
/// home or listing, to itself, so `prop=info` reports the `lastrevid` and `touched` that
/// `prop=revisions` on the talk title begins with. A board, which is a page of its own
/// with its own revisions, is left alone.
///
/// Each talk page also keeps which threads have moved it and how far
/// (`view.talk_page_thread`; 0019 A44): the record is the thread's newest on every talk
/// page it is attached to, a board included. A record that mints a talk page attaches the
/// thread to it, so a talk page has a row here for every thread whose record names it.
async fn touch_talk_pages(cx: &PgCx, at: &At<'_>) -> Result<u64, String> {
    cx.execute(
        "INSERT INTO view.talk_page_thread (tenant, talk_page_id, thread_id, latest_offset,
           latest_revid, latest_at)
         SELECT a.tenant, a.talk_page_id, a.thread_id, $5, $3, $4
           FROM view.thread_attachment a WHERE a.tenant = $1 AND a.thread_id = $2
         ON CONFLICT (tenant, talk_page_id, thread_id) DO UPDATE
           SET latest_offset = EXCLUDED.latest_offset, latest_revid = EXCLUDED.latest_revid,
               latest_at = EXCLUDED.latest_at
           WHERE view.talk_page_thread.latest_offset < EXCLUDED.latest_offset",
        &[&at.tenant, &at.thread, &at.revid, &at.time, &at.offset],
    )
    .await
    .map_err(|e| sql(&e))?;
    crate::pages::advance_talk_of(cx, at.tenant, at.thread, (at.offset, at.revid, at.time)).await
}

/// What a post's text links to, as `view.page_link` rows name it (10 §5.2): an entity by
/// its ID, any other page of this wiki by `{ns}:{title}`. A markdown post's links are its
/// `[[wiki links]]`; a wikitext post's are the links it writes, templates unexpanded.
#[must_use]
pub fn post_links(
    text: &str,
    media_type: &str,
    config: &scatter_wikitext::Config,
    page: &scatter_wikitext::Title,
) -> std::collections::BTreeSet<(i16, String)> {
    let titles: Vec<scatter_wikitext::Title> = if media_type == scatter_threads::WIKITEXT {
        scatter_wikitext::extract(text, config, page)
            .links
            .into_iter()
            .map(|l| l.target)
            .collect()
    } else {
        scatter_pages::markdown::render(text, &|_| String::new(), &|h| h.to_string())
            .links
            .iter()
            .filter_map(|t| scatter_wikitext::parse_target(t, config, page))
            .map(|t| t.title)
            .collect()
    };
    let namespaces = Namespaces::embedded();
    titles
        .into_iter()
        .filter(|t| t.interwiki.is_none() && !t.text.is_empty() && indexable(&[&t.text]))
        .map(|t| {
            match namespaces
                .get(t.namespace)
                .and_then(|n| n.entity_id(&t.text))
            {
                Some(id) => (crate::common::target_kind::ENTITY, id),
                None => (
                    crate::common::target_kind::TITLE,
                    format!("{}:{}", t.namespace, t.text),
                ),
            }
        })
        .collect()
}

/// Which of these records' texts an ACL hides: a `record` ACL on the text or on the whole
/// record (0023 §5). It is asked of the ACLs, which commit with their records, and not of
/// the feed's bits, which are written after them.
async fn hidden_texts(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
) -> Result<std::collections::HashSet<u64>, String> {
    use crate::moderation::{bits, visibility_bits};
    if offsets.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    Ok(
        crate::acl_read::record_acls(cx.conn(), tenant, partition, offsets)
            .await?
            .into_iter()
            .filter(|(_, acl)| visibility_bits(acl, false) & bits::CONTENT != 0)
            .map(|(offset, _)| offset)
            .collect(),
    )
}

/// What the text every post of a thread shows links to: each post's own text, or its
/// latest `edit`'s, among the thread's records up to `upto` where one is given, and
/// nothing for a text that was erased or is hidden (0126 A76).
async fn current_links(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    thread: u64,
    upto: Option<u64>,
    config: &scatter_wikitext::Config,
    page: &scatter_wikitext::Title,
) -> Result<std::collections::BTreeSet<(i16, String)>, String> {
    use std::collections::{BTreeSet, HashMap};
    let records = scatter_log_postgres::log::read_by_key(cx, partition, &thread.to_string())
        .await
        .map_err(|e| e.to_string())?;
    // Each post's text, with the offset of the record that holds it and its media type.
    let mut current: HashMap<u64, (u64, String, Option<String>)> = HashMap::new();
    for (o, r) in &records {
        if upto.is_some_and(|u| *o > u) {
            break;
        }
        if r.header().payload_type != PAYLOAD_THREAD {
            continue;
        }
        let Some(prior) = read_record(r)? else {
            continue;
        };
        let media = prior
            .op
            .media_type()
            .unwrap_or(scatter_threads::MARKDOWN)
            .to_string();
        match &prior.op {
            ThreadOp::Create { .. } | ThreadOp::Post { .. } => {
                current.insert(prior.revid, (*o, media, text(r)));
            }
            ThreadOp::Edit { object, .. } => {
                current.insert(*object, (*o, media, text(r)));
            }
            _ => {}
        }
    }
    // Only a text with a link in it is asked about: most posts have none.
    current.retain(|_, (_, _, t)| t.as_ref().is_some_and(|t| t.contains("[[")));
    let holders: Vec<u64> = current.values().map(|(o, _, _)| *o).collect();
    let hidden = hidden_texts(cx, tenant, partition, &holders).await?;
    let mut links = BTreeSet::new();
    for (offset, media, t) in current.values() {
        if let Some(t) = t
            && !hidden.contains(offset)
        {
            links.extend(post_links(t, media, config, page));
        }
    }
    Ok(links)
}

/// Deletes the links a thread's posts wrote, and returns the tags of the titles they named.
async fn unlink(
    cx: &PgCx,
    tenant: &str,
    thread: i64,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut touched = std::collections::BTreeSet::new();
    for (kind, target) in crate::pages::unlink(cx, tenant, thread).await? {
        if kind == crate::common::target_kind::TITLE {
            touched.insert(format!("title:{target}"));
        }
    }
    Ok(touched)
}

/// A post whose record lost its attestation to an erasure has no author, as a rebuild
/// leaves it (01 §5.3; 0019 A43).
pub(crate) async fn unauthor(cx: &PgCx, tenant: &str, record: &Record) -> Result<(), String> {
    if !record.body().attestation().is_erased() {
        return Ok(());
    }
    let Some(revid) = record.header().revid else {
        return Ok(());
    };
    cx.execute(
        "UPDATE view.post SET actor = NULL WHERE tenant = $1 AND revid = $2",
        &[&tenant, &i64_of(revid)?],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// Takes the rows a thread's records derived, once an erasure has taken the content of
/// every one of them, as a rebuild leaves a thread none of whose records it applies (01
/// §5.1; 0006 A64; 0019 A44): its page row and what hangs from it, its posts, its
/// attachments and its own row. Each talk page the thread was ever on is set back to the
/// newest record of the threads still counted there (`view.talk_page_thread`), or, where
/// this was the only thread whose records named it, goes too: a rebuild would not mint it.
/// A board, which is a page of its own, keeps its page row either way. Returns the talk
/// pages, whose listings changed, and the keys of the stored reports that listed what
/// went, for the erasure's `reports` handler to recompute (03 §9.10). The links its posts
/// wrote went with their text ([`relink`]).
pub(crate) async fn clear(
    cx: &PgCx,
    tenant: &str,
    thread: u64,
) -> Result<(Vec<i64>, std::collections::BTreeSet<String>), String> {
    let id = i64_of(thread)?;
    let mut reported = std::collections::BTreeSet::new();
    let mut talks: Vec<i64> = cx
        .query(
            "DELETE FROM view.talk_page_thread WHERE tenant = $1 AND thread_id = $2
             RETURNING talk_page_id",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut named = Vec::new();
    for talk in &talks {
        let newest = cx
            .query_opt(
                "SELECT latest_offset, latest_revid, latest_at FROM view.talk_page_thread
                 WHERE tenant = $1 AND talk_page_id = $2 ORDER BY latest_offset DESC LIMIT 1",
                &[&tenant, talk],
            )
            .await
            .map_err(|e| sql(&e))?;
        if let Some(r) = newest {
            crate::pages::set_talk_latest(cx, tenant, *talk, (r.get(0), r.get(1), r.get(2)))
                .await?;
        } else {
            // The reports that listed the talk page lose it with its row, in the
            // erasure's unit of work and not when the worker next runs (03 §9.6; 0126 A7).
            reported.extend(crate::reports::keys_of_page(cx, tenant, *talk).await?);
            cx.execute(
                "DELETE FROM view.talk_page WHERE tenant = $1 AND page_id = $2",
                &[&tenant, talk],
            )
            .await
            .map_err(|e| sql(&e))?;
            // Nothing says any more which page it was about, so what remains of its deletion
            // is what its own ACL says, as in a rebuild.
            let page = u64::try_from(*talk).map_err(|e| e.to_string())?;
            let deleted = crate::moderation::is_deleted(cx, tenant, page).await?;
            gone::set_deleted(cx, tenant, *talk, deleted).await?;
            named.extend(untitle(cx, tenant, *talk).await?);
        }
    }
    talks.extend(named);
    for q in [
        "DELETE FROM view.post WHERE tenant = $1 AND thread_id = $2",
        "DELETE FROM view.thread_attachment WHERE tenant = $1 AND thread_id = $2",
        "DELETE FROM view.thread WHERE tenant = $1 AND page_id = $2",
    ] {
        cx.execute(q, &[&tenant, &id]).await.map_err(|e| sql(&e))?;
    }
    reported.extend(crate::pages::clear(cx, tenant, thread).await?);
    Ok((talks, reported))
}

/// Takes the title of the talk page of a page that an erasure took whole: it was the page's,
/// so it goes with it, as a rebuild, which does not know it, leaves the talk page with none
/// (0126 A85). The threads stay, each at its own title, and so does what the talk page is
/// home to; where it stood is in `view.gone`. Returns the pages whose answers showed the
/// title, the talk page's own and those of its threads, and the keys of the stored reports
/// that listed it. A board, which is its own talk page, went with its row.
pub(crate) async fn clear_talk_of(
    cx: &PgCx,
    tenant: &str,
    subject: u64,
) -> Result<(Vec<u64>, std::collections::BTreeSet<String>), String> {
    let mut reported = std::collections::BTreeSet::new();
    let talk = cx
        .query_opt(
            "SELECT page_id FROM view.talk_page
             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3
               AND target_id <> page_id::text",
            &[&tenant, &TARGET_PAGE, &subject.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(talk) = talk.map(|r| r.get::<_, i64>(0)) else {
        return Ok((Vec::new(), reported));
    };
    reported.extend(crate::reports::keys_of_page(cx, tenant, talk).await?);
    let mut shown = vec![talk];
    shown.extend(untitle(cx, tenant, talk).await?);
    let threads = cx
        .query(
            "SELECT thread_id FROM view.thread_attachment
             WHERE tenant = $1 AND talk_page_id = ANY($2)",
            &[&tenant, &shown],
        )
        .await
        .map_err(|e| sql(&e))?;
    shown.extend(threads.iter().map(|r| r.get::<_, i64>(0)));
    let shown = shown.into_iter().filter_map(|p| u64::try_from(p).ok());
    Ok((shown.collect(), reported))
}

/// Takes a talk page's row, and gives its title to the first talk page that waits for it: a
/// user's, whose title the talk page of their user page had, or that of a page which had the
/// title of this one's page when it was begun, whatever its title is now. A rebuild, in which
/// this one never had it, gives it there (01 §5.3). Returns the talk page that got it, if any.
async fn untitle(cx: &PgCx, tenant: &str, talk: i64) -> Result<Option<i64>, String> {
    let title = cx
        .query_opt(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &talk],
        )
        .await
        .map_err(|e| sql(&e))?;
    if crate::pages::drop_talk(cx, tenant, talk).await? == 0 {
        return Ok(None);
    }
    let Some((ns, title)) = title.map(|r| (r.get::<_, i32>(0), r.get::<_, String>(1))) else {
        return Ok(None);
    };
    let next = cx
        .query_opt(
            "SELECT k.page_id, l.latest_offset, l.latest_revid, l.latest_at
             FROM view.gone g
             JOIN view.talk_page k ON k.tenant = g.tenant AND k.page_id::text = g.id
             JOIN LATERAL (SELECT t.latest_offset, t.latest_revid, t.latest_at
                           FROM view.talk_page_thread t
                           WHERE t.tenant = k.tenant AND t.talk_page_id = k.page_id
                           ORDER BY t.latest_offset DESC LIMIT 1) l ON true
             WHERE g.tenant = $1 AND g.waits = $2
             ORDER BY k.page_id LIMIT 1",
            &[&tenant, &talk],
        )
        .await
        .map_err(|e| sql(&e))?;
    let Some(r) = next else {
        return Ok(None);
    };
    let next: i64 = r.get(0);
    let latest = Some((r.get(1), r.get(2), r.get(3)));
    // Another may have got the title meanwhile, where this one was deleted and had it still.
    if entitle(cx, tenant, next, (ns, &title), latest).await? == 0 {
        return Ok(None);
    }
    gone::named(cx, tenant, next).await?;
    Ok(Some(next))
}

/// Gives a talk page its row, with its title, unless another page has that. A deletion that came
/// while it had none is in the row it gets: in a rebuild the thread that began the talk page may
/// have been erased since, and the row comes with a later one. Returns the rows written.
async fn entitle(
    cx: &PgCx,
    tenant: &str,
    talk: i64,
    named: (i32, &str),
    latest: Option<crate::pages::Latest>,
) -> Result<u64, String> {
    let put = crate::pages::put_talk(cx, tenant, talk, named, latest).await?;
    let page = u64::try_from(talk).map_err(|e| e.to_string())?;
    if put > 0 && crate::moderation::is_deleted(cx, tenant, page).await? {
        crate::pages::set_deleted(cx, tenant, talk, true).await?;
    }
    Ok(put)
}

/// The talk pages that list a thread, or ever did (`view.thread_attachment`,
/// `view.talk_page_thread`): those whose answers may draw its posts, which an erasure of
/// a post's text makes stale (0019 A43, A45).
pub(crate) async fn talks(cx: &PgCx, tenant: &str, thread: u64) -> Result<Vec<i64>, String> {
    let id = i64_of(thread)?;
    Ok(cx
        .query(
            "SELECT talk_page_id FROM view.thread_attachment WHERE tenant = $1 AND thread_id = $2
             UNION
             SELECT talk_page_id FROM view.talk_page_thread WHERE tenant = $1 AND thread_id = $2
             ORDER BY 1",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// What a hiding, or its end, made of the links of a thread ([`hide_text`]).
#[derive(Debug)]
pub(crate) struct Relinked {
    /// The thread.
    pub thread: i64,
    /// The report keys of the titles its posts named and name (0047 §4.3).
    pub touched: std::collections::BTreeSet<String>,
}

/// Derives a thread's links again, once an ACL on the record at `offset` hid the text of
/// one of its posts or showed it again (0126 A76; 09 §6.3). `None` where they are as they
/// were: no thread's record is there, or its text has no link that no other post makes, or
/// its post shows a later one.
///
/// The thread's row is locked first, as for a page's text ([`crate::pages`]): an ACL is
/// written under the lock of another partition than the thread's, so a post may be applied
/// at the same time, and the one that comes second sees what the first wrote.
pub(crate) async fn hide_text(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
) -> Result<Option<Relinked>, String> {
    let slot = match scatter_log_postgres::log::read(cx, partition, offset).await {
        Ok(s) => s,
        Err(scatter_log::store::StoreError::NoOffset { .. }) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let Some(h) = slot.record().map(Record::header) else {
        return Ok(None);
    };
    let (true, Some(thread)) = (h.payload_type == PAYLOAD_THREAD, h.page_id) else {
        return Ok(None);
    };
    if crate::common::partition_info(cx, partition).await?.tenant != tenant {
        return Ok(None);
    }
    let id = i64_of(thread)?;
    if !lock(cx, tenant, id).await? {
        return Ok(None);
    }
    let before = linked(cx, tenant, id).await?;
    let touched = relink(cx, tenant, partition, thread).await?;
    let changed = before != linked(cx, tenant, id).await?;
    Ok(changed.then_some(Relinked {
        thread: id,
        touched,
    }))
}

/// Writes a thread's links again for the worker, under the lock [`hide_text`] takes, and
/// gives the keys of the reports that count them: what a migration that took them queues
/// (0126 A76).
pub(crate) async fn link_again(
    cx: &PgCx,
    tenant: &str,
    thread: u64,
) -> Result<std::collections::BTreeSet<String>, String> {
    let partition = crate::common::partition_of(cx.conn(), tenant, "pages").await?;
    let (Some(partition), true) = (partition, lock(cx, tenant, i64_of(thread)?).await?) else {
        return Ok(std::collections::BTreeSet::new());
    };
    relink(cx, tenant, partition, thread).await
}

/// Locks a thread's row of `view.page`, and says whether it has one.
async fn lock(cx: &PgCx, tenant: &str, thread: i64) -> Result<bool, String> {
    Ok(cx
        .query_opt(
            "SELECT 1 FROM view.page WHERE tenant = $1 AND page_id = $2 FOR UPDATE",
            &[&tenant, &thread],
        )
        .await
        .map_err(|e| sql(&e))?
        .is_some())
}

/// The links a thread's posts made, as `view.page_link` holds them.
async fn linked(
    cx: &PgCx,
    tenant: &str,
    thread: i64,
) -> Result<std::collections::BTreeSet<(i16, String)>, String> {
    Ok(cx
        .query(
            "SELECT target_kind, target_id FROM view.page_link
              WHERE tenant = $1 AND from_page = $2 AND NOT from_render",
            &[&tenant, &thread],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// Writes a thread's links again from the text its posts still show, after an erasure took
/// some of it or a hiding hid some, as a rebuild derives them (01 §5.3; 0019 A43; 0126
/// A76). Returns the keys of the reports that list the titles it named, which the
/// erasure's `reports` handler recomputes in the same unit of work, not a worker later (03
/// §9.6, §9.10; 0126 A7), and which a hiding queues.
pub(crate) async fn relink(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    thread: u64,
) -> Result<std::collections::BTreeSet<String>, String> {
    const TITLE: i16 = crate::common::target_kind::TITLE;
    let id = i64_of(thread)?;
    let title: String = cx
        .query_opt(
            "SELECT title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .map(|r| r.get(0))
        .unwrap_or_default();
    let page = scatter_wikitext::Title::new(NS_THREAD, &title);
    let config = crate::pages::TenantNames::load(cx.conn(), tenant)
        .await?
        .config();
    let links = current_links(cx, tenant, partition, thread, None, &config, &page).await?;
    let mut touched = unlink(cx, tenant, id).await?;
    for (kind, target) in &links {
        crate::pages::link(cx, tenant, id, *kind, target).await?;
        if *kind == TITLE {
            touched.insert(format!("title:{target}"));
        }
    }
    Ok(touched)
}

/// Writes the `view.page_link` rows a record's text makes, from the thread's page (14
/// §1.6). A `create` or `post` adds its links. An `edit` may have removed some, so the
/// thread's rows are rewritten from the current text of every post: the text a post's
/// latest `edit` holds, and nothing for text that was erased or is hidden. The record's own
/// text may be hidden already where the views are derived again.
async fn link(
    cx: &PgCx,
    at: &At<'_>,
    partition: u64,
    offset: u64,
    rec: &scatter_threads::Record,
    record: &Record,
) -> Result<u64, String> {
    use std::collections::BTreeSet;
    const TITLE: i16 = crate::common::target_kind::TITLE;
    if !rec.op.has_text() {
        return Ok(0);
    }
    let editing = matches!(rec.op, ThreadOp::Edit { .. });
    let own = text(record);
    if !editing && own.as_deref().is_none_or(|t| !t.contains("[[")) {
        return Ok(0);
    }
    let title: String = cx
        .query_opt(
            "SELECT title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&at.tenant, &at.thread],
        )
        .await
        .map_err(|e| sql(&e))?
        .map(|r| r.get(0))
        .unwrap_or_default();
    let page = scatter_wikitext::Title::new(NS_THREAD, &title);
    let config = crate::pages::TenantNames::load(cx.conn(), at.tenant)
        .await?
        .config();
    let markup = |m: Option<&str>| m.unwrap_or(scatter_threads::MARKDOWN).to_string();
    let mut links: BTreeSet<(i16, String)> = BTreeSet::new();
    let mut touched: BTreeSet<String> = BTreeSet::new();
    if editing {
        let thread = u64::try_from(at.thread).unwrap_or(0);
        let upto = Some(offset);
        links = current_links(cx, at.tenant, partition, thread, upto, &config, &page).await?;
        touched = unlink(cx, at.tenant, at.thread).await?;
    } else if let Some(t) = &own
        && !hidden_texts(cx, at.tenant, partition, &[offset])
            .await?
            .contains(&offset)
    {
        links = post_links(t, &markup(rec.op.media_type()), &config, &page);
    }
    let mut rows = 0;
    for (kind, id) in &links {
        let n = crate::pages::link(cx, at.tenant, at.thread, *kind, id).await?;
        if *kind == TITLE && (n > 0 || editing) {
            touched.insert(format!("title:{id}"));
        }
        rows += n;
    }
    crate::reports::queue(cx, at.tenant, partition, offset, &touched).await?;
    Ok(rows)
}

#[allow(clippy::too_many_lines)]
async fn apply(cx: &PgCx, at: &At<'_>, rec: &scatter_threads::Record) -> Result<usize, String> {
    let tenant = at.tenant;
    let mut rows = 0;
    let talk = rec.minted.talk.map(i64_of).transpose()?;
    match &rec.op {
        ThreadOp::Create {
            name,
            target,
            also,
            status,
            pinned,
            imported_from,
            ..
        } => {
            let title = rec
                .minted
                .title
                .clone()
                .unwrap_or_else(|| at.thread.to_string());
            rows += crate::pages::put_thread(
                cx,
                tenant,
                at.thread,
                (NS_THREAD, &title),
                (at.offset, at.revid, at.time),
            )
            .await?;
            let subject = scatter_threads::normalize_subject(name).unwrap_or_else(|_| name.clone());
            let (kind, id) = target_columns(target);
            rows += cx
                .execute(
                    "INSERT INTO view.thread (tenant, page_id, target_kind, target_id, talk_page_id, subject,
                       status, created, last_post, post_count)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, 1)
                     ON CONFLICT (tenant, page_id) DO NOTHING",
                    &[
                        &tenant,
                        &at.thread,
                        &kind,
                        &id,
                        &talk,
                        &subject,
                        &status.as_deref().unwrap_or(scatter_threads::OPEN),
                        &at.time,
                    ],
                )
                .await
                .map_err(|e| sql(&e))?;
            if let Some(t) = talk {
                rows += talk_page(cx, tenant, t, target, at).await?;
                let pin = pinned.then_some(at.time);
                rows += attach(cx, at, t, true, pin).await?;
            }
            for (k, t) in also.iter().enumerate() {
                if let Some(id) = rec.minted.also.get(k).copied().map(i64_of).transpose()? {
                    rows += talk_page(cx, tenant, id, t, at).await?;
                    rows += attach(cx, at, id, false, None).await?;
                }
            }
            rows += post(cx, at, &rec.actor, None, imported_from.as_ref()).await?;
        }
        ThreadOp::Post {
            in_reply_to,
            status,
            imported_from,
            ..
        } => {
            let parent = in_reply_to.map(i64_of).transpose()?;
            rows += post(cx, at, &rec.actor, parent, imported_from.as_ref()).await?;
            rows += cx
                .execute(
                    "UPDATE view.thread SET post_count = post_count + 1,
                       last_post = GREATEST(last_post, $3), status = COALESCE($4, status)
                     WHERE tenant = $1 AND page_id = $2",
                    &[&tenant, &at.thread, &at.time, status],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        ThreadOp::Edit { object, .. } => {
            let object = i64_of(*object)?;
            rows += cx
                .execute(
                    "UPDATE view.post SET updated = $3, latest_offset = $4
                     WHERE tenant = $1 AND revid = $2 AND latest_offset < $4",
                    &[&tenant, &object, &at.time, &at.offset],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        ThreadOp::Rename { name } => {
            let subject = scatter_threads::normalize_subject(name).unwrap_or_else(|_| name.clone());
            rows += cx
                .execute(
                    "UPDATE view.thread SET subject = $3 WHERE tenant = $1 AND page_id = $2",
                    &[&tenant, &at.thread, &subject],
                )
                .await
                .map_err(|e| sql(&e))?;
            if let Some(title) = &rec.minted.title {
                rows += crate::pages::retitle(cx, tenant, at.thread, title).await?;
            }
        }
        ThreadOp::Move { target, keep } => {
            let Some(t) = talk else {
                return Err("a move's attestation carries the new home's talk page".into());
            };
            rows += talk_page(cx, tenant, t, target, at).await?;
            rows += if *keep {
                cx.execute(
                    "UPDATE view.thread_attachment SET home = false, attached_revid = $3
                     WHERE tenant = $1 AND thread_id = $2 AND home",
                    &[&tenant, &at.thread, &at.revid],
                )
                .await
            } else {
                cx.execute(
                    "DELETE FROM view.thread_attachment WHERE tenant = $1 AND thread_id = $2 AND home",
                    &[&tenant, &at.thread],
                )
                .await
            }
            .map_err(|e| sql(&e))?;
            // A listing promoted to home keeps its pin.
            let promoted = cx
                .execute(
                    "UPDATE view.thread_attachment SET home = true, attached = $4, attached_revid = $5
                     WHERE tenant = $1 AND thread_id = $2 AND talk_page_id = $3",
                    &[&tenant, &at.thread, &t, &at.time, &at.revid],
                )
                .await
                .map_err(|e| sql(&e))?;
            if promoted == 0 {
                rows += attach(cx, at, t, true, None).await?;
            }
            let (kind, id) = target_columns(target);
            rows += cx
                .execute(
                    "UPDATE view.thread SET target_kind = $3, target_id = $4, talk_page_id = $5
                     WHERE tenant = $1 AND page_id = $2",
                    &[&tenant, &at.thread, &kind, &id, &t],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        ThreadOp::Attach { target } => {
            let t = talk.ok_or("an attach's attestation carries the talk page")?;
            rows += talk_page(cx, tenant, t, target, at).await?;
            rows += attach(cx, at, t, false, None).await?;
        }
        ThreadOp::Detach { .. } => {
            let t = talk.ok_or("a detach's attestation carries the talk page")?;
            rows += cx
                .execute(
                    "DELETE FROM view.thread_attachment
                     WHERE tenant = $1 AND thread_id = $2 AND talk_page_id = $3 AND NOT home",
                    &[&tenant, &at.thread, &t],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
        ThreadOp::Pin { .. } | ThreadOp::Unpin { .. } => {
            let t = talk.ok_or("a pin's attestation carries the talk page")?;
            let pin = matches!(rec.op, ThreadOp::Pin { .. }).then_some(at.time);
            rows += cx
                .execute(
                    "UPDATE view.thread_attachment SET pinned = $4
                     WHERE tenant = $1 AND thread_id = $2 AND talk_page_id = $3",
                    &[&tenant, &at.thread, &t, &pin],
                )
                .await
                .map_err(|e| sql(&e))?;
        }
    }
    if !matches!(rec.op, ThreadOp::Create { .. }) {
        rows += crate::pages::advance(
            cx,
            tenant,
            at.thread,
            (at.offset, Some(at.revid), at.time),
            1,
        )
        .await?;
    }
    Ok(usize::try_from(rows).unwrap_or(usize::MAX))
}

async fn attach(
    cx: &PgCx,
    at: &At<'_>,
    talk: i64,
    home: bool,
    pinned: Option<std::time::SystemTime>,
) -> Result<u64, String> {
    cx.execute(
        "INSERT INTO view.thread_attachment (tenant, thread_id, talk_page_id, home, attached,
           attached_revid, pinned)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (tenant, thread_id, talk_page_id) DO UPDATE SET home = EXCLUDED.home,
           attached = EXCLUDED.attached, attached_revid = EXCLUDED.attached_revid",
        &[
            &at.tenant, &at.thread, &talk, &home, &at.time, &at.revid, &pinned,
        ],
    )
    .await
    .map_err(|e| sql(&e))
}

async fn post(
    cx: &PgCx,
    at: &At<'_>,
    actor: &str,
    parent: Option<i64>,
    from: Option<&ImportedFrom>,
) -> Result<u64, String> {
    let original = from
        .and_then(|f| f.timestamp.as_deref())
        .and_then(crate::feed::parse_timestamp)
        .map(time_of);
    let actor = (!actor.is_empty()).then_some(actor);
    cx.execute(
        "INSERT INTO view.post (tenant, revid, thread_id, parent_revid, actor, published,
           latest_offset, dt_name, dt_id, original)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (tenant, revid) DO NOTHING",
        &[
            &at.tenant,
            &at.revid,
            &at.thread,
            &parent,
            &actor,
            &at.time,
            &at.offset,
            &from.and_then(|f| f.name.clone()),
            &from.and_then(|f| f.id.clone()),
            &original,
        ],
    )
    .await
    .map_err(|e| sql(&e))
}

/// The namespace and title of a target's talk page, where it can be named: the subject's
/// title in the paired talk namespace, an entity's beside the namespace the read model has
/// it in ([`Held::talk`]), or the actor's name in `User talk`. `None` for a page that is its
/// own talk page, and for an unknown target.
pub async fn talk_title<C: scatter_log_postgres::PgClient>(
    client: &C,
    tenant: &str,
    target: &Target,
) -> Result<Option<(i32, String)>, String> {
    Ok(match target {
        Target::Page(page) => {
            let page = i64_of(*page)?;
            let document = client
                .query_opt(
                    "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
                    &[&tenant, &page],
                )
                .await
                .map_err(|e| sql(&e))?
                .and_then(|r| {
                    let ns: i32 = r.get(0);
                    scatter_titles::talk_number(ns)
                        .filter(|t| *t != ns)
                        .map(|t| (t, r.get::<_, String>(1)))
                });
            if document.is_some() {
                return Ok(document);
            }
            let entity: Option<String> = client
                .query_opt(
                    "SELECT id FROM view.entity
                     WHERE tenant IN ($1, '') AND page_id = $2
                     ORDER BY (tenant = $1) DESC LIMIT 1",
                    &[&tenant, &page],
                )
                .await
                .map_err(|e| sql(&e))?
                .map(|r| r.get(0));
            match entity {
                Some(id) => Held::own(client, tenant, &id)
                    .await?
                    .talk(&id)
                    .map(|(ns, title)| (ns, title.to_string())),
                None => None,
            }
        }
        Target::Actor(key) => client
            .query_opt(
                "SELECT name FROM view.actor WHERE tenant = $1 AND actor_key = $2 AND name IS NOT NULL",
                &[&tenant, key],
            )
            .await
            .map_err(|e| sql(&e))?
            .map(|r| (3, r.get::<_, String>(0))),
    })
}

/// Names the talk page of an entity that has no name yet, and returns the rows written. A
/// rebuild that comes to a thread on an entity whose change sets have lost their content
/// does not know which entity it is about; the `erase` record that took them names them,
/// and they the entity ([`crate::gone`]; 0126 A85). Its ID is no content, so the talk page
/// stays as it was. For a shared mirror, whose tenant is `""`, every tenant's talk page.
///
/// One that a thread began which an erasure has taken since may have no other thread yet
/// where a rebuild is: its newest record comes with that one.
pub(crate) async fn name_entity_talk(
    cx: &PgCx,
    owner: &str,
    page: u64,
    id: &EntityId,
) -> Result<u64, String> {
    let talks = cx
        .query(
            "SELECT k.tenant, k.page_id, l.latest_offset, l.latest_revid, l.latest_at
             FROM view.talk_page k
             LEFT JOIN LATERAL (SELECT t.latest_offset, t.latest_revid, t.latest_at
                           FROM view.talk_page_thread t
                           WHERE t.tenant = k.tenant AND t.talk_page_id = k.page_id
                           ORDER BY t.latest_offset DESC LIMIT 1) l ON true
             WHERE k.tenant IN (SELECT $1 UNION ALL
                                SELECT r.code FROM view.registry r
                                WHERE $1 = '' AND r.tenant = '' AND r.kind = 'tenant')
               AND k.target_kind = $2 AND k.target_id = $3
               AND NOT EXISTS (SELECT 1 FROM view.page p
                               WHERE p.tenant = k.tenant AND p.page_id = k.page_id)",
            &[&owner, &TARGET_PAGE, &page.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?;
    let mut rows = 0;
    for r in &talks {
        let (tenant, talk): (String, i64) = (r.get(0), r.get(1));
        let held = Held::own(cx, &tenant, id.as_str()).await?;
        if let Some(named) = held.talk(id.as_str()) {
            let latest = match (r.get(2), r.get(3), r.get(4)) {
                (Some(offset), Some(revid), Some(at)) => Some((offset, revid, at)),
                _ => None,
            };
            let put = entitle(cx, &tenant, talk, named, latest).await?;
            let page = u64::try_from(talk).map_err(|e| e.to_string())?;
            rows += if put > 0 {
                put
            } else {
                gone::unnamed(cx, &tenant, page, Some(named), None).await?
            };
        }
    }
    Ok(rows)
}

/// Writes what a talk page is about, unless it is there already.
async fn put_about(cx: &PgCx, tenant: &str, talk: i64, target: &Target) -> Result<u64, String> {
    let (kind, id) = target_columns(target);
    cx.execute(
        "INSERT INTO view.talk_page (tenant, page_id, target_kind, target_id)
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        &[&tenant, &talk, &kind, &id],
    )
    .await
    .map_err(|e| sql(&e))
}

/// Records a talk page for a target, and its `view.page` row where its title can be named:
/// the subject's title in the paired talk namespace, or the actor's name in `User talk`.
/// One that gets no row, since another page has the title or the user has no name, has where
/// it stands written beside ([`crate::gone::unnamed`]), so that what encloses it is known.
async fn talk_page(
    cx: &PgCx,
    tenant: &str,
    talk: i64,
    target: &Target,
    at: &At<'_>,
) -> Result<u64, String> {
    let n = put_about(cx, tenant, talk, target).await?;
    if n == 0 || matches!(target, Target::Page(p) if i64::try_from(*p).ok() == Some(talk)) {
        return Ok(n);
    }
    let named = talk_title(cx, tenant, target).await?;
    let named = named.as_ref().map(|(ns, title)| (*ns, title.as_str()));
    let page = u64::try_from(talk).map_err(|e| e.to_string())?;
    if let Target::Page(subject) = target {
        gone::begun(cx, tenant, page, *subject, named.map(|(ns, _)| ns)).await?;
    }
    if let Some(named) = named {
        let latest = Some((at.offset, at.revid, at.time));
        let m = entitle(cx, tenant, talk, named, latest).await?;
        if m > 0 {
            return Ok(n + m + gone::titled(cx, tenant, talk, named.0).await?);
        }
    }
    let actor = match target {
        Target::Actor(key) => Some(key.as_str()),
        Target::Page(_) => None,
    };
    if named.is_none() && actor.is_none() {
        return Ok(n);
    }
    Ok(n + gone::unnamed(cx, tenant, page, named, actor).await?)
}

/// The most user pages a post's mentions address (16 §5.2): Echo's `$wgEchoMaxMentionsCount`.
/// Links past it are not mentions.
pub const MAX_MENTIONS: usize = 50;

/// The User namespace.
const USER_NS: i32 = 2;

/// The users a post's text mentions (16 §5.2): the titles of its links in the User
/// namespace, the page itself and not a subpage, in order, each once, at most
/// [`MAX_MENTIONS`]. A markdown post's links are its `[[wiki links]]`, so a link in code is
/// not one; a wikitext post's are the links it writes, templates unexpanded. Each is the
/// user's name, a `UserName` (0129 §2, A8): the title of a user's page read as the name
/// of its user, which the lookup by name takes.
#[must_use]
pub fn mentions(
    text: &str,
    media_type: &str,
    config: &scatter_wikitext::Config,
    page: &scatter_wikitext::Title,
) -> Vec<UserName> {
    let titles: Vec<scatter_wikitext::Title> = if media_type == scatter_threads::WIKITEXT {
        scatter_wikitext::extract(text, config, page)
            .links
            .into_iter()
            .map(|l| l.target)
            .collect()
    } else {
        scatter_pages::markdown::render(text, &|_| String::new(), &|h| h.to_string())
            .links
            .iter()
            .filter_map(|t| scatter_wikitext::parse_target(t, config, page))
            .map(|t| t.title)
            .collect()
    };
    let mut out: Vec<UserName> = Vec::new();
    for t in titles {
        if t.interwiki.is_none()
            && t.namespace == USER_NS
            && !t.text.is_empty()
            && !t.text.contains('/')
        {
            let name = UserName::normalize(&t.text);
            if !out.contains(&name) {
                out.push(name);
            }
        }
        if out.len() == MAX_MENTIONS {
            break;
        }
    }
    out
}

/// What a thread record means for notifications (16 §5.2), from the record and its
/// thread as it stood before it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addressed {
    /// The thread's page ID.
    pub thread: u64,
    /// Whether the record is a `create` or a `post`: something new on the thread's home.
    pub new_post: bool,
    /// The home's actor key, when the home is a user talk page.
    pub home_actor: Option<String>,
    /// The author of the post this one answers, unless that post was imported.
    pub replied_to: Option<String>,
    /// Whoever started the thread, when this record moved it from an open status to a
    /// closed one, unless the thread was imported.
    pub closed_for: Option<String>,
    /// The user names the record's text mentions that the post's text before it did not.
    pub mentions: Vec<UserName>,
}

/// A thread as it stood before the record at `offset`, if it existed, and the text of every
/// earlier record of it, by revision ID.
async fn thread_before(
    cx: &PgCx,
    partition: u64,
    thread: u64,
    offset: u64,
) -> Result<
    (
        Option<scatter_threads::Thread>,
        std::collections::HashMap<u64, String>,
    ),
    String,
> {
    let records = scatter_log_postgres::log::read_by_key(cx, partition, &thread.to_string())
        .await
        .map_err(|e| e.to_string())?;
    let mut before = Vec::new();
    let mut texts = std::collections::HashMap::new();
    for (o, r) in &records {
        if *o >= offset {
            break;
        }
        if r.header().payload_type != PAYLOAD_THREAD {
            continue;
        }
        if let Some(prior) = read_record(r)? {
            if let Some(t) = text(r) {
                texts.insert(prior.revid, t);
            }
            before.push(prior);
        }
    }
    let prior = if before.is_empty() {
        None
    } else {
        Some(scatter_threads::Thread::replay(before.iter()).map_err(|e| e.to_string())?)
    };
    Ok((prior, texts))
}

/// What a thread record addresses (16 §5.2), or `None` when it addresses nobody: an
/// operation without a post, an imported thread or post, an erased record.
///
/// # Errors
///
/// A database failure, or a thread whose records do not replay.
pub async fn addressed(
    cx: &PgCx,
    tenant: &str,
    record: &Record,
) -> Result<Option<Addressed>, String> {
    use scatter_threads::{Category, Statuses};
    let h = record.header();
    let Some(rec) = read_record(record)? else {
        return Ok(None);
    };
    let imported = match &rec.op {
        ThreadOp::Create { imported_from, .. } | ThreadOp::Post { imported_from, .. } => {
            imported_from.is_some()
        }
        ThreadOp::Edit { .. } => false,
        _ => return Ok(None),
    };
    if imported {
        return Ok(None);
    }
    let Some(thread) = h.page_id else {
        return Ok(None);
    };
    let (prior, texts) = thread_before(cx, h.partition, thread, h.offset).await?;
    let mut out = Addressed {
        thread,
        ..Addressed::default()
    };
    let home = match (&rec.op, &prior) {
        (ThreadOp::Create { target, .. }, _) => Some(target.clone()),
        (_, Some(p)) => Some(p.home.target.clone()),
        (_, None) => None,
    };
    if let Some(Target::Actor(key)) = home {
        out.home_actor = Some(key);
    }
    let statuses = Statuses::embedded();
    let mut media = rec
        .op
        .media_type()
        .unwrap_or(scatter_threads::MARKDOWN)
        .to_string();
    let mut old_text: Option<&str> = None;
    match &rec.op {
        ThreadOp::Create { .. } => out.new_post = true,
        ThreadOp::Post {
            in_reply_to,
            status,
            ..
        } => {
            out.new_post = true;
            let Some(p) = &prior else {
                return Ok(None);
            };
            out.replied_to = in_reply_to
                .and_then(|r| p.post(r))
                .filter(|post| !post.imported && !post.actor.is_empty())
                .map(|post| post.actor.clone());
            let closes = status.as_deref().is_some_and(|s| {
                statuses
                    .get(s)
                    .is_some_and(|s| s.category == Category::Closed)
            });
            if closes && p.category(statuses) == Category::Open {
                out.closed_for = p
                    .posts()
                    .first()
                    .filter(|post| !post.imported && !post.actor.is_empty())
                    .map(|post| post.actor.clone());
            }
        }
        ThreadOp::Edit { object, .. } => {
            let Some(post) = prior.as_ref().and_then(|p| p.post(*object)) else {
                return Ok(None);
            };
            media.clone_from(&post.media_type);
            old_text = texts.get(&post.text).map(String::as_str);
        }
        _ => {}
    }
    if let Some(new_text) = text(record) {
        let names = crate::pages::TenantNames::load(cx.conn(), tenant).await?;
        let config = names.config();
        let title = prior
            .as_ref()
            .and_then(|p| p.title.clone())
            .or_else(|| rec.minted.title.clone())
            .unwrap_or_default();
        let page = scatter_wikitext::Title::new(NS_THREAD, &title);
        let had = old_text
            .map(|t| mentions(t, &media, &config, &page))
            .unwrap_or_default();
        out.mentions = mentions(&new_text, &media, &config, &page)
            .into_iter()
            .filter(|m| !had.contains(m))
            .collect();
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str, media: &str) -> Vec<String> {
        let config = crate::pages::wikitext_config();
        let page = scatter_wikitext::Title::new(NS_THREAD, "2026-10-25/Scope");
        mentions(text, media, config, &page)
            .into_iter()
            .map(UserName::into_string)
            .collect()
    }

    #[test]
    fn a_mention_is_a_link_to_a_user_page() {
        let md = scatter_threads::MARKDOWN;
        assert_eq!(
            names(
                "Hi [[User:alice]] and [[user:Bob|Bob]]; again [[User:Alice]]. \
                 Not [[User:Carol/Sandbox]], [[User talk:Dave]], [[w:User:Ed]] or `[[User:Fay]]`.",
                md
            ),
            vec!["Alice", "Bob"]
        );
        assert_eq!(
            names(
                "Pinging [[User:Gil]] and [[Project:Scope]].",
                scatter_threads::WIKITEXT
            ),
            vec!["Gil"]
        );
    }

    // 03 §4.3: a title that no index can hold is no page's, and the post links to none.
    #[test]
    fn a_link_no_index_can_hold_is_none() {
        let config = crate::pages::wikitext_config();
        let page = scatter_wikitext::Title::new(NS_THREAD, "2026-10-25/Scope");
        let text = format!("[[Soup]] [[{}]]", "a".repeat(3_000));
        let links = post_links(&text, scatter_threads::WIKITEXT, config, &page);
        let soup = (crate::common::target_kind::TITLE, "0:Soup".to_string());
        assert_eq!(links.into_iter().collect::<Vec<_>>(), [soup]);
    }

    #[test]
    fn mentions_stop_at_the_cap() {
        let text = (0..MAX_MENTIONS + 5)
            .map(|i| format!("[[User:U{i}]]"))
            .collect::<Vec<_>>()
            .join(" ");
        let got = names(&text, scatter_threads::MARKDOWN);
        assert_eq!(got.len(), MAX_MENTIONS);
        assert_eq!(got[0], "U0");
    }
}
