//! A thread as its readers see it (0019 §9; 14 §2; 0023 §5): the body of
//! `GET /thread/{id}`, which is also the content of a `triplespace-thread` revision
//! (0041 §5; content-models.toml), so the Action API's `prop=revisions` and
//! `action=compare` serve the thread as of each revision.
//!
//! [`body`] folds the thread's records, up to a revision when one is named, and shapes
//! them: subject, title, status, home and listings, the posts as `as:Note` objects in tree
//! order, and `base`, the offset a later write names. A `record` ACL hides a post's text
//! or author from those outside its group (`texthidden`, `userhidden`, the part itself
//! omitted); erased text is `texthidden` and `erased`. A post that actors other than its
//! author edited names them in `editedBy`, `null` for one hidden from the viewer. An
//! author or an editor is written from the viewer's [`ShownActor`], so an account whose
//! name an `actor` ACL hides from the viewer is written as a record's hidden author is,
//! with no key (09 §9.9; 0128 §1). Whether the viewer may read the thread at all is the
//! caller's gate.
//!
//! [`kept_body`] and [`kept_listing`] keep a thread and a talk page's listing in L1, under
//! `th:` and `tp:`, for their visibility set (03 §9.4, §12.1; 0119 A9).

use std::collections::{HashMap, HashSet};

use scatter_actors::Timestamp;
use scatter_actors::evaluate::Effective;
use scatter_log_postgres::{PgClient, log};
use scatter_threads::{Category, ImportedFrom, Statuses, Target, Thread, ThreadOp};
use serde_json::{Value, json};
use triplespace_projections::acl_read::{Hidden, record_acls};
use triplespace_projections::common::{Partitions, partition_of};
use triplespace_projections::feed::iso8601;
use triplespace_projections::shown::ShownActor;
use triplespace_projections::threads::{read_record, text};

/// The thread's body as the viewer may see it, as of revision `upto` (the latest when
/// `None`). `None` when no thread has the page ID, or `upto` is none of its revisions.
///
/// # Errors
///
/// A database or record failure.
pub async fn body<C: PgClient + triplespace_projections::common::Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    hidden: &Hidden,
    id: u64,
    upto: Option<u64>,
    at: Timestamp,
) -> Result<Option<Value>, String> {
    Ok(body_refusing(client, tenant, who, hidden, id, upto, at)
        .await?
        .map(|(body, _)| body))
}

/// [`body`], and whether anything within the thread was refused the viewer: a post's text,
/// author or editor that a `record` ACL hides from them, a listing left out, or an imported
/// post's names left out for an `actor` ACL. Where nothing was, every viewer who reads in
/// at least the groups this one does sees the same body (the `th:` key, 03 §9.4).
///
/// # Errors
///
/// A database or record failure.
#[allow(clippy::too_many_lines)]
pub async fn body_refusing<C: PgClient + triplespace_projections::common::Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    hidden: &Hidden,
    id: u64,
    upto: Option<u64>,
    at: Timestamp,
) -> Result<Option<(Value, bool)>, String> {
    let Some(partition) = partition_of(client, tenant, "pages").await? else {
        return Ok(None);
    };
    let records = log::read_by_key(client, partition, &id.to_string())
        .await
        .map_err(|e| e.to_string())?;
    let mut folded = Vec::new();
    let mut texts = HashMap::new();
    let mut offsets = HashMap::new();
    let mut erased = HashSet::new();
    let mut last_offset = 0;
    let mut reached = upto.is_none();
    for (offset, r) in &records {
        if r.header().payload_type != scatter_threads::PAYLOAD_THREAD {
            continue;
        }
        if upto.is_some() && reached {
            break;
        }
        last_offset = *offset;
        if upto.is_some() && r.header().revid == upto {
            reached = true;
        }
        let Some(rec) = read_record(r)? else {
            continue;
        };
        offsets.insert(rec.revid, *offset);
        match text(r) {
            Some(t) => {
                texts.insert(rec.revid, t);
            }
            None if rec.op.has_text() => {
                erased.insert(rec.revid);
            }
            None => {}
        }
        folded.push((rec, r.header().appended_at));
    }
    if folded.is_empty() || !reached {
        return Ok(None);
    }
    let appended: HashMap<u64, u64> = folded.iter().map(|(r, t)| (r.revid, *t)).collect();
    let actors: HashMap<u64, String> = folded
        .iter()
        .map(|(r, _)| (r.revid, r.actor.clone()))
        .collect();
    // What an import recorded of each post it wrote (0090 §6, §9).
    let imported: HashMap<u64, ImportedFrom> = folded
        .iter()
        .filter_map(|(r, _)| match &r.op {
            ThreadOp::Create { imported_from, .. } | ThreadOp::Post { imported_from, .. } => {
                imported_from.clone().map(|f| (r.revid, f))
            }
            _ => None,
        })
        .collect();
    let thread = Thread::replay(folded.iter().map(|(r, _)| r)).map_err(|e| e.to_string())?;
    // Each post's author and editors as this viewer may see them (09 §9.9; 0128 §1): the
    // only form a post writes one in, so a hidden account's key is in no answer. An
    // imported post's fields name its author (0090 §9), so they follow it too (09 §6.3).
    let written: Vec<String> = thread
        .posts()
        .iter()
        .flat_map(|p| std::iter::once(&p.actor).chain(p.edits.iter().filter_map(|e| actors.get(e))))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let authors = triplespace_projections::acl_read::Viewer::for_actors(tenant, who, at)
        .actors(client, &written)
        .await?;
    let shown = redactions(
        client, tenant, partition, &thread, &offsets, &actors, &authors, &erased, who, at,
    )
    .await?;
    let statuses = Statuses::embedded();
    let (mut attachments, left_out) =
        attachments_json(client, tenant, &thread, &appended, hidden).await?;
    let home = attachments.remove(0);
    let refused = left_out
        || authors.values().any(ShownActor::is_hidden)
        || shown.values().any(|sh| {
            (sh.text.hidden && !sh.text.visible)
                || (sh.user.hidden && !sh.user.visible)
                || sh.edited_by.iter().any(Option::is_none)
        });
    let body = json!({
        "id": id,
        "title": thread.title,
        "subject": thread.subject,
        "status": thread.status(),
        "category": match thread.category(statuses) { Category::Open => "open", Category::Closed => "closed" },
        "home": home,
        "listings": attachments,
        "posts": notes(&thread, &texts, &appended, &shown, &imported, &authors),
        "base": last_offset,
    });
    Ok(Some((body, refused)))
}

/// A thread target as JSON: `{kind: "page"|"actor", id}`.
#[must_use]
pub fn target_json(t: &Target) -> Value {
    match t {
        Target::Page(id) => json!({"kind": "page", "id": id}),
        Target::Actor(key) => json!({"kind": "actor", "id": key}),
    }
}

/// One part of a post's record, as the viewer sees it (0023 §5).
#[derive(Clone, Copy)]
struct Part {
    /// A `record` ACL hides it.
    hidden: bool,
    /// The viewer may still see it.
    visible: bool,
}

impl Default for Part {
    fn default() -> Self {
        Part {
            hidden: false,
            visible: true,
        }
    }
}

/// What the viewer may see of one post: the text of the record holding its current text,
/// and the actor of its own record; and who other than its author edited it, `None` for
/// an editor a `record` ACL hides from this viewer.
#[derive(Default, Clone)]
struct Shown {
    text: Part,
    user: Part,
    erased: bool,
    edited_by: Vec<Option<String>>,
}

/// Whether a record ACL hides a part, and whether this viewer may still see it.
fn part(acl: Option<&scatter_actors::Acl>, name: &str, who: &Effective, at: Timestamp) -> Part {
    let Some(a) = acl else {
        return Part::default();
    };
    let Some((kind, r)) = a.read_restrictions_at(at).next() else {
        return Part::default();
    };
    if !(a.parts.is_empty() || a.parts.iter().any(|p| p == name)) {
        return Part::default();
    }
    Part {
        hidden: true,
        visible: a.left_to(kind, r, who),
    }
}

/// Whether the viewer may not see a page, or the place where one stood that is gone: a talk
/// page has no title any more once the page it is about was erased (0126 A85). `None` where
/// neither is known.
async fn page_absent<C: triplespace_projections::common::Partitions>(
    client: &C,
    tenant: &str,
    page: u64,
    title: Option<&(i32, String)>,
    hidden: &Hidden,
) -> Result<Option<bool>, String> {
    if let Some((ns, _)) = title {
        return Ok(Some(hidden.page(*ns, page)));
    }
    let stood = triplespace_projections::gone::page_of(client, tenant, page).await?;
    Ok(stood.map(|s| {
        hidden.pages.contains(&page) || s.namespaces.iter().any(|ns| hidden.page(*ns, page))
    }))
}

/// A page's namespace and title.
async fn page_title<C: PgClient>(
    client: &C,
    tenant: &str,
    page: Option<u64>,
) -> Option<(i32, String)> {
    triplespace_projections::queries::pages::named(client, tenant, page?)
        .await
        .ok()
        .flatten()
        .map(|p| (p.ns, p.title))
}

/// The home and the listings, each with its talk page and times.
///
/// A listing whose talk page the viewer may not read is left out, as a list leaves out
/// an absent page (09 §5.3): the talk page's title is that page's, not the thread's, and
/// a hidden user's talk page is named after them (09 §6.3). Where a listing has no talk
/// page yet, the page it is on decides. The home is never left out: whoever reads the
/// thread reads its home, which encloses it (09 §4.4). `hidden` is the index of the
/// request's one viewer, read through L0 by whoever built it (09 §9.2). Also whether one
/// was left out.
async fn attachments_json<C: triplespace_projections::common::Partitions>(
    client: &C,
    tenant: &str,
    thread: &Thread,
    appended: &HashMap<u64, u64>,
    hidden: &Hidden,
) -> Result<(Vec<Value>, bool), String> {
    let mut attachments = Vec::new();
    let mut left_out = false;
    for (k, a) in thread.attachments().enumerate() {
        let talk = page_title(client, tenant, a.talk).await;
        if k > 0 && !hidden.is_empty() {
            let mut absent = match a.talk {
                Some(id) => page_absent(client, tenant, id, talk.as_ref(), hidden).await?,
                None => None,
            };
            if let (None, Target::Page(id)) = (absent, &a.target) {
                let title = page_title(client, tenant, Some(*id)).await;
                absent = page_absent(client, tenant, *id, title.as_ref(), hidden).await?;
            }
            if absent == Some(true) {
                left_out = true;
                continue;
            }
        }
        attachments.push(json!({
            "target": target_json(&a.target),
            "talk_page_id": a.talk,
            "talk_page": talk.map_or(Value::Null, |(ns, title)| json!({"ns": ns, "title": title})),
            "attached": appended.get(&a.since).map(|t| iso8601(*t)),
            "pinned": a.pinned.and_then(|t| u64::try_from(t).ok()).map(iso8601),
        }));
    }
    Ok((attachments, left_out))
}

/// What the viewer may see of each post, from the `record` ACLs of the thread's records.
#[allow(clippy::too_many_arguments)]
async fn redactions<C: Partitions>(
    client: &C,
    tenant: &str,
    partition: u64,
    thread: &Thread,
    offsets: &HashMap<u64, u64>,
    actors: &HashMap<u64, String>,
    authors: &HashMap<String, ShownActor>,
    erased: &HashSet<u64>,
    who: &Effective,
    at: Timestamp,
) -> Result<HashMap<u64, Shown>, String> {
    let all: Vec<u64> = offsets.values().copied().collect();
    let acls = record_acls(client, tenant, partition, &all).await?;
    let acl_of = |revid: u64| offsets.get(&revid).and_then(|o| acls.get(o));
    Ok(thread
        .posts()
        .iter()
        .map(|p| {
            (
                p.revid,
                Shown {
                    text: part(acl_of(p.text), "text", who, at),
                    user: part(acl_of(p.revid), "attestation", who, at),
                    erased: erased.contains(&p.text),
                    edited_by: editors(p, actors, authors, |r| {
                        part(acl_of(r), "attestation", who, at).visible
                    }),
                },
            )
        })
        .collect())
}

/// The key the viewer is shown for an actor: `None` for one hidden from them, and for one
/// that was not asked for, so that no key is written but a [`ShownActor`]'s.
fn shown_key(authors: &HashMap<String, ShownActor>, actor: &str) -> Option<String> {
    authors
        .get(actor)
        .and_then(ShownActor::key)
        .map(str::to_string)
}

/// The actors other than a post's author who edited it, in the order of their first edit;
/// `None` for one the viewer may not see: one whose edit a `record` ACL hides the author
/// of, and one whose name an `actor` ACL hides (09 §6.3).
fn editors(
    p: &scatter_threads::Post,
    actors: &HashMap<u64, String>,
    authors: &HashMap<String, ShownActor>,
    visible: impl Fn(u64) -> bool,
) -> Vec<Option<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for e in &p.edits {
        let Some(a) = actors.get(e) else { continue };
        if *a == p.actor || !seen.insert(a.clone()) {
            continue;
        }
        out.push(visible(*e).then(|| shown_key(authors, a)).flatten());
    }
    out
}

/// The posts as `as:Note` objects in tree order: each post, then its replies.
fn notes(
    thread: &Thread,
    texts: &HashMap<u64, String>,
    appended: &HashMap<u64, u64>,
    shown: &HashMap<u64, Shown>,
    imported: &HashMap<u64, ImportedFrom>,
    authors: &HashMap<String, ShownActor>,
) -> Vec<Value> {
    let posts = thread.posts();
    let mut children: HashMap<Option<u64>, Vec<usize>> = HashMap::new();
    for (k, p) in posts.iter().enumerate() {
        let parent = p.parent.filter(|r| thread.post(*r).is_some());
        children.entry(parent).or_default().push(k);
    }
    let mut out = Vec::with_capacity(posts.len());
    let mut stack: Vec<(usize, usize)> = children
        .get(&None)
        .map(|v| v.iter().rev().map(|k| (*k, 0)).collect())
        .unwrap_or_default();
    while let Some((k, depth)) = stack.pop() {
        let p = &posts[k];
        // implements 0128 §1 (A13)
        let author = shown_key(authors, &p.actor);
        let mut note = json!({
            "type": "Note",
            "id": p.revid,
            "inReplyTo": p.parent,
            "attributedTo": author,
            "published": appended.get(&p.revid).map(|t| iso8601(*t)),
            "updated": p.edits.last().and_then(|r| appended.get(r)).map(|t| iso8601(*t)),
            "mediaType": p.media_type,
            "content": texts.get(&p.text),
            "depth": depth,
            "collapsed": thread.is_collapsed(p.revid),
        });
        let sh = shown.get(&p.revid).cloned().unwrap_or_default();
        if !sh.edited_by.is_empty() {
            note["editedBy"] = json!(sh.edited_by);
        }
        if sh.erased {
            note["texthidden"] = json!(true);
            note["erased"] = json!(true);
        } else if sh.text.hidden {
            note["texthidden"] = json!(true);
        }
        if sh.erased || !sh.text.visible {
            note["content"] = Value::Null;
        }
        // A hidden account's post reads as one whose author a `record` ACL hides.
        if sh.user.hidden || author.is_none() {
            note["userhidden"] = json!(true);
            if !sh.user.visible {
                note["attributedTo"] = Value::Null;
            }
        }
        if let Some(s) = &p.status {
            note["status"] = json!(s);
        }
        if let Some(h) = p.heading {
            note["heading"] = json!(h);
        }
        if let Some(r) = p.collapse {
            note["collapse"] = json!({"first": r.first, "last": r.last});
        }
        if p.imported {
            note["imported"] = json!(true);
        }
        // An imported post's own fields (14 §1.5): its DiscussionTools name and ID, which
        // its anchors are (0090 §9), and for its byline the user its signature names and
        // its original time (0090 §6). The name its signature gives is the author's, and
        // a DiscussionTools name and ID are made of it (`c-{user}-{time}`), so all four
        // go where the author is hidden: by a `record` ACL on the post, or by an `actor`
        // ACL on the author (09 §6.3). The post is then anchored by its revision ID alone.
        // A reply's ID also carries its parent's author (`-{parent user}-{parent time}`),
        // so the two IDs go where the parent's author is hidden too (0090 A15).
        if let Some(f) = imported.get(&p.revid) {
            let mut from = serde_json::Map::new();
            let named = |revid: u64, actor: &str| {
                let sh = shown.get(&revid).cloned().unwrap_or_default();
                (!sh.user.hidden || sh.user.visible)
                    && authors.get(actor).is_some_and(|a| !a.is_hidden())
            };
            let user_shown = named(p.revid, &p.actor);
            let id_shown = user_shown
                && p.parent
                    .and_then(|r| thread.post(r))
                    .is_none_or(|parent| named(parent.revid, &parent.actor));
            for (key, value, shown) in [
                ("name", &f.name, user_shown),
                ("id", &f.id, id_shown),
                ("legacy_id", &f.legacy_id, id_shown),
                ("signed_as", &f.signed_as, user_shown),
                ("timestamp", &f.timestamp, true),
            ] {
                if let (Some(v), true) = (value, shown) {
                    from.insert(key.to_string(), json!(v));
                }
            }
            if !from.is_empty() {
                note["importedFrom"] = Value::Object(from);
            }
        }
        out.push(note);
        if let Some(kids) = children.get(&Some(p.revid)) {
            stack.extend(kids.iter().rev().map(|c| (*c, depth + 1)));
        }
    }
    out
}

/// The `th:` key's TTL ceiling (03 §12.1).
pub const TTL: std::time::Duration = std::time::Duration::from_hours(24);

/// The latest body of thread `id` for a viewer who reads it, `chain` being its enclosure
/// chain: from L1 where it holds the thread's latest revision for the thread's visibility
/// set, else computed for that set's reader and kept there ([`crate::l1_vis`]). Where the
/// set's reader was refused something within the thread, or the thread is restricted to
/// nobody, it is computed for this viewer alone, as [`body`] computes it.
///
/// The key is `c{epoch}:{tenant}:th:{pageid}:{gen}:{vis}:{revid}` (03 §12.1). Its `{vis}`
/// is taken with the tenant's L0 epoch in place of its visibility epoch: a listing's talk
/// page and an imported post's author are hidden by ACLs that bump nothing the key names,
/// and the L0 epoch moves on every ACL written on the tenant (03 §12.2; 0119 A9).
///
/// # Errors
///
/// A database or record failure.
#[allow(clippy::too_many_arguments)]
pub async fn kept_body(
    app: &crate::App,
    client: &tokio_postgres::Client,
    tenant: &str,
    who: &Effective,
    hidden: &Hidden,
    id: u64,
    chain: &[scatter_actors::Acl],
    at: Timestamp,
) -> Result<Option<Value>, String> {
    let l1 = app.l1();
    let own = || body(client, tenant, who, hidden, id, None, at);
    if !l1.configured() {
        return own().await;
    }
    let set = scatter_actors::acl::visibility(chain, at);
    let l0_epoch = app.l0().reader(client).l0_epoch(tenant).await?;
    let (Some(vis), Some(reader)) = (
        crate::l1_vis::segment(&set, Some(l0_epoch)),
        crate::l1_vis::reader(&set),
    ) else {
        return own().await;
    };
    let Some((generation, revid)) =
        triplespace_projections::queries::threads::thread_version(client, tenant, id)
            .await
            .map_err(|e| e.to_string())?
    else {
        return own().await;
    };
    let key = triplespace_cache::Key::thread(
        l1.epoch(),
        tenant,
        id,
        &triplespace_cache::key::Generation::row(generation),
        &vis,
        revid,
    );
    let for_set = || async {
        let viewer = crate::pages::viewer_of(app, client, tenant, &reader).await?;
        Ok::<_, String>(
            body_refusing(client, tenant, &reader, &viewer.hidden, id, None, at)
                .await?
                .map(|(b, refused)| if refused { crate::l1_vis::INEXACT } else { b }),
        )
    };
    match crate::l1_entry::through(l1, app.json_flights(), &key, TTL, for_set).await? {
        Some(b) if b != crate::l1_vis::INEXACT => Ok(Some(b)),
        _ => own().await,
    }
}

/// The threads attached to talk page or board `talk_page` that `who` may read, as
/// `GET /page/{id}/threads` lists them (each without its posts), pinned first in the order
/// they were pinned, then by last activity; and whether a thread was left out for them. A
/// thread deleted for its deletion group stays for that group, marked (0023 §4).
///
/// # Errors
///
/// The database's.
pub async fn listing<C: PgClient + Partitions>(
    client: &C,
    tenant: &str,
    who: &Effective,
    talk_page: u64,
    at: Timestamp,
) -> Result<(Vec<Value>, bool), String> {
    let rows = triplespace_projections::queries::threads::listed(client, tenant, talk_page)
        .await
        .map_err(|e| e.to_string())?;
    let statuses = Statuses::embedded();
    let mut threads = Vec::with_capacity(rows.len());
    let mut left_out = false;
    for r in rows {
        let Some(chain) =
            triplespace_projections::acl_read::thread_chain(client, tenant, r.thread).await?
        else {
            continue;
        };
        if scatter_actors::read_decision(who, &chain, at) != scatter_actors::ReadDecision::Readable
        {
            left_out = true;
            continue;
        }
        let category = statuses
            .get(&r.status)
            .map_or("open", |s| match s.category {
                Category::Open => "open",
                Category::Closed => "closed",
            });
        threads.push(json!({
            "id": r.thread,
            "title": r.title,
            "subject": r.subject,
            "status": r.status,
            "category": category,
            "home": r.home,
            "pinned": r.pinned,
            "last_post": r.last_post,
            "posts": r.posts,
            "deleted": triplespace_projections::acl_read::removed(&chain, at),
        }));
    }
    Ok((threads, left_out))
}

/// [`listing`] for a viewer who reads the talk page, `chain` being its enclosure chain: from
/// L1 where it holds the page's listing version for the page's visibility set, else computed
/// for that set's reader and kept there, as [`kept_body`] keeps a thread. The key is
/// `c{epoch}:{tenant}:tp:{pageid}:{gen}:{vis}:{listing}` (03 §12.1), `{vis}` taken with the
/// tenant's L0 epoch, since each thread listed is decided by its own chain (0119 A9).
///
/// # Errors
///
/// The database's.
pub async fn kept_listing(
    app: &crate::App,
    client: &tokio_postgres::Client,
    tenant: &str,
    who: &Effective,
    talk_page: u64,
    chain: &[scatter_actors::Acl],
    at: Timestamp,
) -> Result<Vec<Value>, String> {
    let l1 = app.l1();
    let own = || async { Ok::<_, String>(listing(client, tenant, who, talk_page, at).await?.0) };
    if !l1.configured() {
        return own().await;
    }
    let set = scatter_actors::acl::visibility(chain, at);
    let l0_epoch = app.l0().reader(client).l0_epoch(tenant).await?;
    let (Some(vis), Some(reader)) = (
        crate::l1_vis::segment(&set, Some(l0_epoch)),
        crate::l1_vis::reader(&set),
    ) else {
        return own().await;
    };
    let Some((generation, version)) =
        triplespace_projections::queries::threads::listing_version(client, tenant, talk_page)
            .await
            .map_err(|e| e.to_string())?
    else {
        return own().await;
    };
    let key = triplespace_cache::Key::thread_listing(
        l1.epoch(),
        tenant,
        talk_page,
        &triplespace_cache::key::Generation::row(generation),
        &vis,
        &triplespace_cache::key::Segment::new(&version),
    );
    let for_set = || async {
        let (threads, refused) = listing(client, tenant, &reader, talk_page, at).await?;
        Ok::<_, String>(Some(if refused {
            crate::l1_vis::INEXACT
        } else {
            Value::Array(threads)
        }))
    };
    match crate::l1_entry::through(l1, app.json_flights(), &key, TTL, for_set).await? {
        Some(Value::Array(threads)) => Ok(threads),
        _ => own().await,
    }
}
