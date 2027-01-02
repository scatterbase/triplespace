//! `prop=revisions` (compat §3.2; 0012 §4; 18 §2.3): an entity page's local revisions,
//! in MediaWiki's shape, with the entity's state at any of them as `content`.
//!
//! The page set is `titles=` (entity titles in any form the Action API accepts),
//! `pageids=` or `revids=`. The rows are the local graph's change-set records for the
//! entity — the one-target feed of [`triplespace_projections::feed`] narrowed to
//! `source=local`, `kind=edit` — so a mirror's syncs do not appear here (they are
//! `rckind=sync` rows of the feed and the History tab's). `rvprop` takes MediaWiki's
//! `ids`, `flags`, `timestamp`, `user`, `userid`, `size`, `comment`, `parsedcomment`,
//! `tags`, `content`, `contentmodel` and the Triplespace additions `source`, `job`,
//! `operator` and `record` (the revision's `{partition, offset}`, which the site's diff
//! page resolves a revision ID through); `rvslots=main` (or `*`) puts the content under `slots.main` as
//! MediaWiki does since 1.32, otherwise under `*`/`content` by `formatversion`.
//! `rvlimit`, `rvdir`, `rvstart`, `rvend`, `rvstartid`, `rvendid` and `rvcontinue`
//! page as `list=recentchanges` does. `rvprop=content` at a revision is the local
//! graph's state after it, read through [`triplespace_projections::revisions`]: the
//! fold for now, one `view.entity_revision` row once 0083's tier-1 state lands. An
//! erased part sets `texthidden`, `commenthidden` or `userhidden`, and `erased`. A hidden
//! part sets the same flag, and is given beside it to a reader the hiding leaves it to,
//! as MediaWiki gives it to a holder of `deletedtext` or `deletedhistory` (09 §6.3; 0126
//! A63): the text, the summary or the user, in an answer that is private.
//!
//! Several pages in one request are served in turn; `rvlimit` then applies per page,
//! as MediaWiki applies it only to a single page, and continuation names the page.

use std::collections::{BTreeMap, HashMap};

use scatter_wikibase_model::entity::PageInfo;
use serde_json::{Map, Value, json};
use triplespace_projections::acl_read::Viewer;
use triplespace_projections::feed::{self, Cursor, Direction, Feed, Flag, TargetSet, target_kind};
use triplespace_projections::shown::ShownActor;
use triplespace_projections::{queries, revisions};

use crate::activity::{comment_text, mw_row, viewer, visibility};
use crate::api::Ctx;
use crate::entity_json::{add_derived_terms, hasher_for, iso8601};
use crate::modules::pageset::{self, PageAsk};
use crate::response::{ApiError, ApiResponse};

/// Whether a content model is a thread's or a talk page's, which `action=parse` does not
/// render.
pub(crate) fn is_discussion(model: &str) -> bool {
    matches!(model, "triplespace-thread" | "triplespace-talk")
}

/// Whether a page is a talk page, whose revisions are its threads' (composite,
/// content-models.toml `source = "composite"`; 16 §6.1).
pub(crate) fn is_talk(page: &PageAsk) -> bool {
    page.content_model() == "triplespace-talk"
}

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 500;

/// The content model of an entity page, by its namespace (namespaces.toml).
pub(crate) fn content_model(ns: i64) -> &'static str {
    match ns {
        122 => "wikibase-property",
        146 => "wikibase-lexeme",
        210 => "triplespace-domain",
        212 => "triplespace-keyword",
        216 => "triplespace-notation",
        314 => "triplespace-remote",
        _ => "wikibase-item",
    }
}

/// The feed of one page's local revisions, from the request's `rv*` parameters.
fn feed_for(ctx: &Ctx, page: &PageAsk) -> Result<Feed, ApiError> {
    let mut f = Feed::everything(DEFAULT_LIMIT);
    f.set = match &page.id {
        Some(id) => TargetSet::Target {
            kind: target_kind::ENTITY,
            id: id.as_str().to_string(),
        },
        // A talk page's revisions are those of the threads attached to it (16 §6.1).
        None if is_talk(page) => TargetSet::Talk(page.page_id),
        None => TargetSet::Target {
            kind: target_kind::PAGE,
            id: page.page_id.to_string(),
        },
    };
    f.filters.kinds = vec!["edit".into(), "erased".into()];
    f.filters.sources = vec![if page.doc.is_some() { "pages" } else { "local" }.into()];
    f.direction = match ctx.params.get("rvdir").unwrap_or("older") {
        "older" => Direction::Older,
        "newer" => Direction::Newer,
        other => return Err(ApiError::bad_value("rvdir", other)),
    };
    let time = |name: &str| -> Result<Option<u64>, ApiError> {
        match ctx.params.get(name) {
            None => Ok(None),
            Some(v) => feed::parse_timestamp(v)
                .map(Some)
                .ok_or_else(|| ApiError::bad_value(name, v)),
        }
    };
    let (start, end) = (time("rvstart")?, time("rvend")?);
    match f.direction {
        Direction::Older => {
            f.filters.until = start;
            f.filters.since = end;
        }
        Direction::Newer => {
            f.filters.since = start;
            f.filters.until = end;
        }
    }
    f.limit = match ctx.params.get("rvlimit") {
        None => DEFAULT_LIMIT,
        Some("max") => MAX_LIMIT,
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| ApiError::bad_value("rvlimit", v))?
            .clamp(1, MAX_LIMIT),
    };
    if let Some(c) = ctx.params.get("rvcontinue") {
        f.cursor = Some(Cursor::parse(c).ok_or_else(|| ApiError::bad_value("rvcontinue", c))?);
    }
    if let Some(u) = ctx.params.get("rvuser") {
        f.filters.actor = Some(u.to_string());
    }
    if ctx.params.list("rvshow").iter().any(|s| s == "minor") {
        f.filters.minor = Flag::Only;
    }
    Ok(f)
}

/// What of a revision's hidden parts is left to the caller (09 §6.3; 0126 A63).
#[derive(Default)]
struct Left {
    /// The parts, as visibility bits.
    bits: i16,
    /// Who made the revision, where that is one of them.
    user: Option<ShownActor>,
}

/// What of these rows' hidden parts is left to the caller, by partition and offset: empty
/// where nothing is hidden, which costs nothing. The feed names no hidden user to anybody
/// (`feed::withhold`), so the user is read here, and is told as the viewer is told any
/// account: one whose name is hidden from the caller stays hidden. The text of a move is
/// that of the record that holds it, so it is left to whom that record's hiding leaves it
/// (0006 A78), and by the move's own where its event is hidden too.
async fn left_to_caller(
    ctx: &Ctx,
    viewer: &Viewer,
    rows: &[feed::Row],
) -> Result<HashMap<(u64, u64), Left>, ApiError> {
    let own = rows.iter().map(|r| (r.partition, r.offset, r.visibility));
    let texts = rows
        .iter()
        .filter_map(|r| Some((r.partition, r.text_offset?, r.text_visibility)));
    let left = viewer
        .left_parts(ctx.db(), own.chain(texts))
        .await
        .map_err(ApiError::internal)?;
    let left_of = |partition: u64, offset: u64| left.get(&(partition, offset)).copied();
    let mut out: HashMap<(u64, u64), Left> = HashMap::new();
    let mut users: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for r in rows {
        let mut bits = left_of(r.partition, r.offset).unwrap_or(0);
        if let Some(holder) = r.text_offset
            && r.text_visibility & visibility::CONTENT != 0
        {
            let text = left_of(r.partition, holder).unwrap_or(0) & visibility::CONTENT;
            if r.visibility & visibility::CONTENT == 0 {
                bits |= text;
            } else if text == 0 {
                bits &= !visibility::CONTENT;
            }
        }
        if bits & visibility::USER != 0 {
            users.entry(r.partition).or_default().push(r.offset);
        }
        if bits != 0 {
            out.insert((r.partition, r.offset), Left { bits, user: None });
        }
    }
    for (partition, offsets) in users {
        let made =
            queries::activity::hiding_of(ctx.db(), &ctx.tenant.slug, partition, &offsets).await?;
        let keys: Vec<String> = made.iter().filter_map(|(_, _, k)| k.clone()).collect();
        let shown = viewer
            .actors(ctx.db(), &keys)
            .await
            .map_err(ApiError::internal)?;
        for (offset, _, key) in made {
            if let Some(left) = out.get_mut(&(partition, offset)) {
                left.user = key
                    .and_then(|k| shown.get(&k).cloned())
                    .filter(|a| !a.is_hidden());
            }
        }
    }
    Ok(out)
}

/// The revision before `row` among the page's revisions, whoever made it and whenever:
/// MediaWiki's `parentid`, 0 for the first.
async fn parent_of(ctx: &Ctx, page: &PageAsk, row: &feed::Row) -> Result<u64, ApiError> {
    let mut f = Feed::everything(1);
    f.set = feed_for(ctx, page)?.set;
    f.filters.kinds = vec!["edit".into(), "erased".into()];
    f.filters.sources = vec![if page.doc.is_some() { "pages" } else { "local" }.into()];
    f.direction = Direction::Older;
    f.cursor = Some(row.cursor());
    let p = feed::query(ctx.db(), &ctx.tenant.slug, &f, &viewer(ctx).await?)
        .await
        .map_err(ApiError::internal)?;
    Ok(p.rows.first().and_then(|r| r.revid).unwrap_or(0))
}

/// The parent of each row, in order: the next older row of the list where it has one,
/// one query at the list's older end otherwise.
async fn parents(
    ctx: &Ctx,
    page: &PageAsk,
    rows: &[feed::Row],
    direction: Direction,
) -> Result<Vec<u64>, ApiError> {
    let mut out = vec![0; rows.len()];
    let n = rows.len();
    for i in 0..n {
        let older = match direction {
            Direction::Older => rows.get(i + 1),
            Direction::Newer => i.checked_sub(1).and_then(|j| rows.get(j)),
        };
        out[i] = match older {
            Some(r) => r.revid.unwrap_or(0),
            None => parent_of(ctx, page, &rows[i]).await?,
        };
    }
    Ok(out)
}

/// The content of a revision: a document page's text after it, a thread as it stood
/// after it (the `GET /thread/{id}` body as this viewer may see it, 0041 §5), a talk page
/// as wikitext with its threads as they stood after it ([`crate::talk_text`]), or the
/// entity's local state after it in Wikibase's JSON.
pub(crate) async fn content_at(
    ctx: &Ctx,
    page: &PageAsk,
    offset: u64,
    revid: Option<u64>,
) -> Result<Option<String>, ApiError> {
    if is_talk(page) {
        let Some(r) = revid else {
            return Ok(None);
        };
        return crate::talk_text::text_at(
            ctx.db(),
            &ctx.tenant.slug,
            &ctx.caller.effective,
            &ctx.viewer().await?.hidden,
            page.page_id,
            Some(r),
        )
        .await
        .map(Some);
    }
    if page.content_model() == "triplespace-thread" {
        let Some(r) = revid else {
            return Ok(None);
        };
        let body = crate::thread_view::body(
            ctx.db(),
            &ctx.tenant.slug,
            &ctx.caller.effective,
            &ctx.viewer().await?.hidden,
            page.page_id,
            Some(r),
            scatter_actors::Timestamp(crate::edit::now_micros()),
        )
        .await
        .map_err(ApiError::internal)?;
        return Ok(body.map(|b| serde_json::to_string_pretty(&b).unwrap_or_default()));
    }
    let Some(id) = &page.id else {
        return match revid {
            Some(r) => crate::pages::text_at(ctx.db(), &ctx.tenant.slug, page.page_id, r).await,
            None => Ok(None),
        };
    };
    let Some((rev, state)) = revisions::local_state_at(ctx.db(), &ctx.tenant.slug, id, offset)
        .await
        .map_err(ApiError::internal)?
    else {
        return Ok(None);
    };
    // After a redirect the page is one, as Wikibase keeps it, whatever it was before.
    if let Some(to) = &state.redirect_to {
        return Ok(Some(
            json!({"entity": id.as_str(), "redirect": to.as_str()}).to_string(),
        ));
    }
    let Some(mut entity) = state.entity else {
        return Ok(Some(String::new()));
    };
    add_derived_terms(&mut entity);
    let info = PageInfo {
        pageid: Some(page.page_id),
        ns: Some(page.ns),
        title: Some(page.title.clone()),
        lastrevid: rev.revid(),
        modified: Some(iso8601(triplespace_projections::entities::shown_time(
            &rev.header,
            &rev.operation,
        ))),
    };
    Ok(Some(entity.to_wikibase_json(
        &hasher_for(id, ctx.registry().await?, &ctx.tenant.base),
        Some(&info),
    )))
}

/// `prop=revisions`. Whether it told the caller a hidden part, which makes the answer
/// private.
#[allow(clippy::too_many_lines)]
pub async fn run(
    ctx: &Ctx,
    query: &mut Map<String, Value>,
    body: &mut Map<String, Value>,
    response: &mut ApiResponse,
) -> Result<bool, ApiError> {
    ctx.caller.require("read")?;
    let site = crate::pages::Site::load(ctx).await?;
    let mut set = pageset::resolve(ctx, &site).await?;
    set.report(query);
    let pages = std::mem::take(&mut set.pages);
    revisions_of(ctx, query, body, response, &pages, "revisions").await
}

/// `prop=deletedrevisions` (0023 §8; 18 §2.4): the revisions of the deleted pages that
/// had the titles named, for members of their deletion group, with `drv*` parameters as
/// `prop=revisions` takes `rv*`. For anyone else the page is a title with no deleted
/// revisions. By title only: a deleted page has no live page ID to ask by. Answers as
/// [`run`] does.
pub async fn deleted(
    ctx: &Ctx,
    query: &mut Map<String, Value>,
    body: &mut Map<String, Value>,
    response: &mut ApiResponse,
) -> Result<bool, ApiError> {
    ctx.caller.require("deletedhistory")?;
    let site = crate::pages::Site::load(ctx).await?;
    let mut pages = Vec::new();
    for t in ctx.params.list("titles") {
        if crate::pages::names_entity(&site, &t) {
            continue;
        }
        let Some(title) = crate::pages::resolve_title(&site, &t) else {
            continue;
        };
        for page in crate::pages::deleted_by_title(ctx, &title).await? {
            pages.push(pageset::document_ask(&site, page));
        }
    }
    let as_rv = ctx.params.with_prefix_as("drv", "rv");
    let ctx = Ctx {
        accounts: tokio::sync::OnceCell::new(),
        params: as_rv,
        client: crate::lease::get(ctx.app.pool())
            .await
            .map_err(ApiError::internal)?,
        app: ctx.app.clone(),
        tenant: ctx.tenant.clone(),
        origin: ctx.origin.clone(),
        caller: ctx.caller.clone(),
        formatversion: ctx.formatversion,
        set_cookie: None,
        warnings: Vec::new(),
        cache_class: crate::http_cache::Keep::Private,
        subjects: Vec::new(),
        accept_language: ctx.accept_language.clone(),
        batch: std::sync::atomic::AtomicU64::new(0),
        unchanged: std::sync::Mutex::new(None),
        conflict_patched: std::sync::atomic::AtomicBool::new(false),
        epochs: std::sync::Arc::default(),
        viewer: tokio::sync::OnceCell::new(),
        get: false,
        if_none_match: None,
        version_etag: None,
        module: "main".into(),
    };
    revisions_of(&ctx, query, body, response, &pages, "deletedrevisions").await
}

async fn revisions_of(
    ctx: &Ctx,
    query: &mut Map<String, Value>,
    body: &mut Map<String, Value>,
    response: &mut ApiResponse,
    pages: &[PageAsk],
    field: &str,
) -> Result<bool, ApiError> {
    let mut props = ctx.params.list("rvprop");
    if props.is_empty() {
        props = ["ids", "timestamp", "flags", "comment", "user"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
    }
    let want = |p: &str| props.iter().any(|x| x == p);
    let slots = ctx.params.list("rvslots");
    let in_slots = slots.iter().any(|s| s == "main" || s == "*");
    if want("content") && !in_slots {
        response.warn(
            "revisions",
            ApiError::deprecation("apiwarn-deprecation-missingparam", &[&"rvslots"]),
        );
    }
    let v2 = ctx.formatversion == 2;
    let mut out: Vec<Value> = query
        .remove("pages")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let viewer = viewer(ctx).await?;
    let mut told_hidden = false;
    for page in pages {
        let mut feed = feed_for(ctx, page)?;
        if let Some(r) = page.only_revid {
            // `revids=`: the one revision, whatever the window says.
            feed.filters.revid = Some(r);
            feed.filters.since = None;
            feed.filters.until = None;
            feed.cursor = None;
            feed.limit = 1;
        }
        let p = feed::query(ctx.db(), &ctx.tenant.slug, &feed, &viewer)
            .await
            .map_err(ApiError::internal)?;
        let mut revs = Vec::with_capacity(p.rows.len());
        let parent_ids = if want("ids") {
            parents(ctx, page, &p.rows, feed.direction).await?
        } else {
            vec![0; p.rows.len()]
        };
        let left = left_to_caller(ctx, &viewer, &p.rows).await?;
        told_hidden |= !left.is_empty();
        let nothing = Left::default();
        for (row, parent) in p.rows.iter().zip(parent_ids) {
            let left = left.get(&(row.partition, row.offset)).unwrap_or(&nothing);
            let mut r = revision_row(ctx, page, row, left, &props, in_slots, v2);
            if want("ids") {
                r["parentid"] = json!(parent);
            }
            revs.push(with_content(ctx, page, r, left, &props, in_slots, v2).await?);
        }
        let mut pg = Value::Object(page.entry());
        pg[field] = Value::Array(revs);
        out.push(pg);
        if let Some(next) = p.next {
            body.insert(
                "continue".into(),
                json!({"rvcontinue": next.token(), "continue": "||"}),
            );
            break;
        }
    }
    query.insert("pages".into(), pages_value(out, v2));
    Ok(told_hidden)
}

/// `pages` as `formatversion` shapes it: an array, or an object keyed by page ID.
fn pages_value(pages: Vec<Value>, v2: bool) -> Value {
    if v2 {
        return Value::Array(pages);
    }
    let mut m = Map::new();
    let mut negative = -1i64;
    for p in pages {
        let key = if let Some(id) = p.get("pageid").and_then(Value::as_u64) {
            id.to_string()
        } else {
            let k = negative.to_string();
            negative -= 1;
            k
        };
        m.insert(key, p);
    }
    Value::Object(m)
}

/// The `contentformat` of a model, from the content-model registry.
pub(crate) fn format_of(model: &str) -> String {
    scatter_pages::ContentModels::embedded()
        .get(model)
        .and_then(|m| m.format.clone())
        .unwrap_or_else(|| "application/json".into())
}

/// A revision row, from the activity row: MediaWiki's fields. A hidden part is its flag,
/// with the part itself beside it where that is `left` to the caller.
#[allow(clippy::too_many_lines)]
fn revision_row(
    ctx: &Ctx,
    page: &PageAsk,
    row: &feed::Row,
    left: &Left,
    props: &[String],
    in_slots: bool,
    v2: bool,
) -> Value {
    let mut m = Map::new();
    let flag = |m: &mut Map<String, Value>, name: &str, on: bool| {
        if v2 {
            m.insert(name.into(), json!(on));
        } else if on {
            m.insert(name.into(), json!(""));
        }
    };
    let want = |p: &str| props.iter().any(|x| x == p);
    if want("ids") {
        m.insert("revid".into(), json!(row.revid.unwrap_or(0)));
        m.insert("parentid".into(), json!(0));
    }
    if want("flags") {
        flag(&mut m, "minor", row.minor);
    }
    if want("user") || want("userid") {
        crate::activity::write_user(
            &mut m,
            left.user.as_ref().or(row.actor.as_ref()),
            left.user.is_none() && row.actor_hidden(),
            crate::activity::UserFields {
                user: want("user"),
                userid: want("userid"),
                erased: Some("(erased)"),
                v2,
                ..Default::default()
            },
        );
        if left.user.is_some() {
            flag(&mut m, "userhidden", true);
        }
    }
    if want("timestamp") {
        m.insert("timestamp".into(), json!(iso8601(row.time)));
    }
    if want("size") {
        m.insert("size".into(), json!(row.size.unwrap_or(0)));
    }
    if want("comment") || want("parsedcomment") {
        let hidden = row.visibility & visibility::COMMENT != 0;
        if hidden {
            flag(&mut m, "commenthidden", true);
        }
        if !hidden || left.bits & visibility::COMMENT != 0 {
            let text = comment_text(row);
            if want("comment") {
                m.insert("comment".into(), json!(text));
            }
            if want("parsedcomment") {
                m.insert("parsedcomment".into(), json!(crate::html_escape(&text)));
            }
        }
    }
    if want("tags") {
        m.insert("tags".into(), json!(row.tags));
    }
    if want("contentmodel") && !in_slots {
        let model = page.content_model();
        m.insert("contentformat".into(), json!(format_of(&model)));
        m.insert("contentmodel".into(), json!(model));
    }
    if row.kind == "erased" {
        flag(&mut m, "texthidden", true);
    }
    // A part erased in the log (01 §5.3): its own hidden flag is set by its bit below and
    // above, and `erased` says no one can read it, administrators included. A move's text is
    // that of the record it names, and its flags are that record's (0006 A78).
    if row.kind == "erased" || row.text_bits() & visibility::ERASED != 0 {
        flag(&mut m, "erased", true);
    }
    // A `record` ACL that hides the text (0023 §5): the flag, with the content beside it
    // for a reader the hiding leaves it to alone (`with_content`; 0126 A63).
    if row.text_bits() & visibility::CONTENT != 0 {
        flag(&mut m, "texthidden", true);
    }
    if row.text_bits() & visibility::SUPPRESSED != 0 {
        flag(&mut m, "suppressed", true);
    }
    if want("record") {
        m.insert(
            "record".into(),
            json!({"partition": row.partition, "offset": row.offset}),
        );
    }
    // Triplespace's additions, as on `list=recentchanges`.
    // Only the keys below are read, none of which is a title, so the registry's
    // namespaces serve.
    let extra = mw_row(
        ctx,
        scatter_titles::Namespaces::embedded(),
        row,
        props,
        "revisions",
    );
    for key in [
        "source",
        "job",
        "operator",
        "operatorid",
        "operatorhidden",
        "upstream",
    ] {
        if let Some(v) = extra.get(key) {
            m.insert(key.into(), v.clone());
        }
    }
    m.insert("_offset".into(), json!(row.offset));
    m.insert("_revid".into(), json!(row.revid));
    Value::Object(m)
}

/// Adds the content to a revision row when asked for, and drops the private `_offset`. A
/// hidden text is added only where it is `left` to the caller.
async fn with_content(
    ctx: &Ctx,
    page: &PageAsk,
    mut row: Value,
    left: &Left,
    props: &[String],
    in_slots: bool,
    v2: bool,
) -> Result<Value, ApiError> {
    let offset = row["_offset"].as_u64().unwrap_or(0);
    let revid = row["_revid"].as_u64();
    let m = row.as_object_mut().expect("an object");
    m.remove("_offset");
    m.remove("_revid");
    let want = |p: &str| props.iter().any(|x| x == p);
    let hidden = m.contains_key("texthidden");
    let left = left.bits & visibility::CONTENT != 0;
    if !want("content") || (hidden && !left) {
        return Ok(row);
    }
    // A thread's and a talk page's bodies are composed for the viewer, whom they give a
    // post's hidden text on the same terms; a document's stored text is read past its bit.
    let document = page.id.is_none() && !is_discussion(&page.content_model());
    let text = match revid {
        Some(r) if hidden && document => {
            crate::pages::left_text_at(ctx.db(), &ctx.tenant.slug, page.page_id, r).await?
        }
        _ => content_at(ctx, page, offset, revid).await?,
    };
    let Some(text) = text else {
        if page.doc.is_some() {
            let v2 = ctx.formatversion == 2;
            m.insert(
                "texthidden".into(),
                if v2 { json!(true) } else { json!("") },
            );
        }
        return Ok(row);
    };
    let model = page.content_model();
    let format = format_of(&model);
    if in_slots {
        let mut slot = Map::new();
        slot.insert("contentmodel".into(), json!(model));
        slot.insert("contentformat".into(), json!(format));
        if v2 {
            slot.insert("content".into(), json!(text));
        } else {
            slot.insert("*".into(), json!(text));
        }
        if hidden {
            // Where MediaWiki says it of a slot.
            slot.insert(
                "texthidden".into(),
                if v2 { json!(true) } else { json!("") },
            );
        }
        m.insert("slots".into(), json!({"main": Value::Object(slot)}));
    } else {
        m.insert("contentmodel".into(), json!(model));
        m.insert("contentformat".into(), json!(format));
        if v2 {
            m.insert("content".into(), json!(text));
        } else {
            m.insert("*".into(), json!(text));
        }
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_models_follow_the_namespace() {
        assert_eq!(content_model(120), "wikibase-item");
        assert_eq!(content_model(122), "wikibase-property");
        assert_eq!(content_model(210), "triplespace-domain");
    }

    #[test]
    fn pages_are_keyed_by_id_in_formatversion_1() {
        let v = pages_value(
            vec![
                json!({"pageid": 7, "title": "Item:Q7"}),
                json!({"title": "Item:Q404", "missing": true}),
            ],
            false,
        );
        assert_eq!(v["7"]["title"], "Item:Q7");
        assert_eq!(v["-1"]["missing"], true);
        let v = pages_value(vec![json!({"pageid": 7})], true);
        assert!(v.is_array());
    }
}
