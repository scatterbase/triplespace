//! Echo's modules over the inbox (0021 §7; 18 §2.4): `meta=notifications`,
//! `action=echomarkread` and `action=echomarkseen`, in Echo's shapes, reading and marking
//! the caller's own inbox ([`triplespace_notify::inbox`]).
//!
//! - **`meta=notifications`**: `notprop` (`list`, `count`, `seenTime`; `list` by default),
//!   `notfilter` (`read`, `!read`, both by default), `notsections` (`alert`, `message`),
//!   `notlimit` (20, at most 50) and `notcontinue`. Each item is Echo's model: `id`,
//!   `type`, `category`, `section`, `timestamp`, `title`, `agent`, `read`; Triplespace adds
//!   `ts-reason` (16 §5.2) and `ts-params`, the activity's parameters (for `rights`, the
//!   group, whether it was an addition or a removal, and the expiry). `rights` is Echo's
//!   `user-rights`, `talk` its `edit-user-talk` and `mention` its `mention`; reasons Echo
//!   lacks are `ts-{reason}`. As in Echo, `talk` is a message and every other reason an
//!   alert. An item about a page has its `title` and the `revid` of the record; one about a
//!   thread also `ts-thread`, the thread's subject and the talk page it is on.
//!   `notgroupbysection` gives each section its own list and counts, as Echo does.
//!   `nottsreasons` narrows the list and the count to the reasons it names (`talk`,
//!   `mention`, …), where the sections are not grouped.
//!
//!   **What the reader may no longer see is left out** (16 §5.2; 0021 A20): an item about a
//!   thread they may not read now, whose talk page is hidden from them (a confidential
//!   page's, or a hidden user's), or whose record is hidden in any part or erased. The
//!   counts leave the same items out, so they are counted up to 100.
//! - **`action=echomarkread`**: `list` (IDs), `unreadlist` (IDs to mark unread) or `all`,
//!   which `sections` may narrow to alerts or messages.
//! - **`action=echomarkseen`**: `type` (`alert`, `message`, `all`) sets the seen time;
//!   there is one seen time per account, whichever type is named.

use serde_json::{Map, Value, json};
use triplespace_notify::inbox::{self, Filter, Item, Reasons};
use triplespace_projections::common::target_kind;
use triplespace_projections::feed::{iso8601, mw_timestamp};
use triplespace_projections::queries;

use crate::api::Ctx;
use crate::response::{ApiError, ApiResponse};

fn login_required() -> ApiError {
    ApiError::says("login-required", "apierror-mustbeloggedin-generic", &[])
}

fn caller(ctx: &Ctx) -> Result<String, ApiError> {
    ctx.caller
        .identity
        .actor_key
        .clone()
        .ok_or_else(login_required)
}

/// Echo's type for a reason.
fn echo_type(reason: &str) -> String {
    match reason {
        "rights" => "user-rights".into(),
        "mention" => "mention".into(),
        "talk" => "edit-user-talk".into(),
        other => format!("ts-{other}"),
    }
}

/// What an activity row says of an item: performer, parameters and revision ID, keyed by
/// `(partition, offset)`.
type Acts = std::collections::HashMap<(i64, i64), (Option<String>, Value, Option<i64>)>;

/// The reasons Echo files under `message`; every other reason is an `alert`.
const MESSAGES: &[&str] = &["talk"];

fn section(reason: &str) -> &'static str {
    if MESSAGES.contains(&reason) {
        "message"
    } else {
        "alert"
    }
}

/// The rows of one section.
fn reasons_of(section: &str) -> Reasons<'static> {
    if section == "message" {
        Reasons::Only(MESSAGES)
    } else {
        Reasons::Except(MESSAGES)
    }
}

/// The most unread items counted; Echo shows more as `99+`.
const COUNT_CAP: usize = 100;

/// How many unread rows a count reads at most, where the reader may see too few of them to
/// reach [`COUNT_CAP`]: the bell is on every page.
const COUNT_READS: usize = 2_000;

/// The items the caller may still see (16 §5.2): an item is left out when its record is
/// hidden in any part or erased, whatever it is about, and one about a thread also when the
/// thread does not read to them now.
async fn visible(ctx: &Ctx, mut items: Vec<Item>) -> Result<Vec<Item>, ApiError> {
    if items.is_empty() {
        return Ok(items);
    }
    // The hiding takes the item from the inbox as well, when it is addressed; until then,
    // and where addressing came to the two in another order, it is withheld here (0126
    // A73).
    let parts: Vec<i64> = items.iter().map(|i| i.partition).collect();
    let offs: Vec<i64> = items.iter().map(|i| i.offset).collect();
    let hidden = queries::activity::withheld_among(ctx.db(), &parts, &offs).await?;
    items.retain(|i| !hidden.contains(&(i.partition, i.offset)));
    let threads: Vec<&Item> = items
        .iter()
        .filter(|i| i.target_kind == Some(target_kind::PAGE))
        .collect();
    if threads.is_empty() {
        return Ok(items);
    }
    // What the reader may not see by page: a confidential page's, and a hidden user's
    // talk page, which a thread's home may be (09 §5.3, §6.3).
    let absent = &ctx.viewer().await?.hidden;
    let ids: Vec<i64> = threads
        .iter()
        .filter_map(|i| i.target_id.as_deref()?.parse().ok())
        .collect();
    let pages: std::collections::HashMap<String, Vec<(i32, i64)>> =
        queries::threads::homed(ctx.db(), &ctx.tenant.slug, &ids)
            .await?
            .into_iter()
            .filter(|p| !p.deleted)
            .map(|p| {
                let mut v = vec![(p.ns, p.page_id)];
                if let Some((ns, talk, _)) = p.home {
                    v.push((ns, talk));
                }
                (p.page_id.to_string(), v)
            })
            .collect();
    let mut readable: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(items.len());
    for i in items {
        if i.target_kind == Some(target_kind::PAGE) {
            let id = i.target_id.clone().unwrap_or_default();
            let shown = pages.get(&id).is_some_and(|ps| {
                ps.iter()
                    .all(|(ns, p)| !absent.page(*ns, u64::try_from(*p).unwrap_or(0)))
            });
            if !shown {
                continue;
            }
            let ok = if let Some(ok) = readable.get(&id) {
                *ok
            } else {
                let ok = match id.parse::<u64>() {
                    Ok(thread) => triplespace_projections::acl_read::page_readable(
                        ctx.accounts().await?,
                        &ctx.tenant.slug,
                        &ctx.caller.effective,
                        thread,
                    )
                    .await
                    .map_err(ApiError::internal)?,
                    Err(_) => false,
                };
                readable.insert(id, ok);
                ok
            };
            if !ok {
                continue;
            }
        }
        out.push(i);
    }
    Ok(out)
}

/// The unread items of a section the caller may see, up to [`COUNT_CAP`]: rows are read on
/// past those left out, as the list reads them ([`list_of`]), so that the count is not less
/// than what the list shows, until the inbox ends or [`COUNT_READS`] are read (0126 A79).
async fn unread(ctx: &Ctx, me: &str, reasons: Reasons<'_>) -> Result<i64, ApiError> {
    let chunk = i64::try_from(COUNT_CAP).unwrap_or(i64::MAX);
    let (mut seen, mut read, mut before) = (0, 0, None);
    while seen < COUNT_CAP && read < COUNT_READS {
        let db = ctx.accounts().await?;
        let rows = inbox::list(db, me, Filter::Unread, reasons, chunk, before).await?;
        let last = rows.len() < COUNT_CAP;
        read += rows.len();
        before = rows.last().map(|r| r.id);
        seen += visible(ctx, rows).await?.len();
        if last {
            break;
        }
    }
    Ok(i64::try_from(seen.min(COUNT_CAP)).unwrap_or(i64::MAX))
}

fn count_json(n: i64) -> Value {
    json!(if n > 99 {
        "99+".to_string()
    } else {
        n.to_string()
    })
}

/// What a thread item names: the thread's title and subject, and the talk page it is on.
async fn threads_of(
    ctx: &Ctx,
    items: &[Item],
) -> Result<std::collections::HashMap<String, Value>, ApiError> {
    let ids: Vec<i64> = items
        .iter()
        .filter(|i| i.target_kind == Some(target_kind::PAGE))
        .filter_map(|i| i.target_id.as_deref()?.parse().ok())
        .collect();
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let site = crate::pages::Site::load_for(ctx.accounts().await?, &ctx.tenant.slug).await?;
    let rows = queries::threads::homed(ctx.db(), &ctx.tenant.slug, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|p| {
            let (ns, title) = (p.ns, p.title);
            let talk = match p.home {
                Some((ns, _, t)) => json!({"full": site.prefixed(ns, &t), "namespace-key": ns}),
                None => Value::Null,
            };
            (
                p.page_id.to_string(),
                json!({
                    "title": {
                        "full": site.prefixed(ns, &title),
                        "namespace": site.prefixed(ns, "x").trim_end_matches(":x"),
                        "namespace-key": ns,
                        "text": title,
                    },
                    "subject": p.subject,
                    "talk": talk,
                }),
            )
        })
        .collect())
}

fn micros(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn timestamp(us: i64) -> Value {
    let secs = us / 1_000_000;
    json!({
        "utciso8601": iso8601(micros(us)),
        "utcunix": secs.to_string(),
        "unix": secs.to_string(),
        "utcmw": mw_timestamp(micros(us)),
        "mw": mw_timestamp(micros(us)),
    })
}

/// What the activity rows behind the items say: performer and parameters, keyed by
/// `(partition, offset)`; and the names of the accounts involved, those whose names the
/// caller may not see left out.
async fn activity_of(
    ctx: &Ctx,
    items: &[Item],
) -> Result<(Acts, std::collections::HashMap<String, String>), ApiError> {
    let parts: Vec<i64> = items.iter().map(|i| i.partition).collect();
    let offs: Vec<i64> = items.iter().map(|i| i.offset).collect();
    let rows = queries::activity::acts(ctx.db(), &ctx.tenant.slug, &parts, &offs).await?;
    let mut acts = std::collections::HashMap::new();
    let mut keys: Vec<String> = items
        .iter()
        .filter(|i| i.target_kind == Some(target_kind::ACTOR))
        .filter_map(|i| i.target_id.clone())
        .collect();
    for r in rows {
        if let Some(a) = &r.actor {
            keys.push(a.clone());
        }
        acts.insert(
            (r.partition, r.offset),
            (r.actor, r.params.unwrap_or(Value::Null), r.revid),
        );
    }
    keys.sort();
    keys.dedup();
    // Each account as the caller may see it (09 §9.9; 0128 §1): one hidden from them has
    // no name here.
    let names = ctx
        .viewer()
        .await?
        .actors(ctx.db(), &keys)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter_map(|(key, actor)| Some((key, actor.name()?.to_string())))
        .collect();
    Ok((acts, names))
}

/// One item in Echo's model.
fn item_json(
    i: &Item,
    acts: &Acts,
    names: &std::collections::HashMap<String, String>,
    threads: &std::collections::HashMap<String, Value>,
    wiki: &str,
) -> Value {
    let (agent, params, revid) =
        acts.get(&(i.partition, i.offset))
            .cloned()
            .unwrap_or((None, Value::Null, None));
    let mut v = json!({
        "wiki": wiki,
        "id": i.id,
        "type": echo_type(&i.reason),
        "category": echo_type(&i.reason),
        "section": section(&i.reason),
        "timestamp": timestamp(i.published),
        "ts-reason": i.reason,
        "ts-params": params,
    });
    match i.target_kind {
        Some(target_kind::ACTOR) => {
            if let Some(name) = i.target_id.as_ref().and_then(|k| names.get(k)) {
                v["title"] = json!({
                    "full": format!("User:{name}"),
                    "namespace": "User",
                    "namespace-key": 2,
                    "text": name,
                });
            }
        }
        Some(target_kind::PAGE) => {
            if let Some(t) = i.target_id.as_ref().and_then(|k| threads.get(k)) {
                v["title"] = t["title"].clone();
                if !t["subject"].is_null() {
                    v["ts-thread"] = json!({"subject": t["subject"], "talk": t["talk"]});
                }
            }
            if let Some(r) = revid {
                v["revid"] = json!(r);
            }
        }
        // A job: its page (0104 §9).
        Some(target_kind::JOB) => {
            if let Some(id) = &i.target_id {
                v["title"] = json!({
                    "full": format!("Special:Jobs/{id}"),
                    "namespace": "Special",
                    "namespace-key": -1,
                    "text": format!("Jobs/{id}"),
                });
                v["ts-job"] = json!(id.parse::<u64>().unwrap_or(0));
            }
        }
        _ => {}
    }
    v["agent"] = match agent.as_deref() {
        // An instance act names the operator, not an account (16 §5.2).
        Some(k) if k.starts_with("instance:") => {
            json!({"id": 0, "name": Value::Null, "ts-instance": true})
        }
        Some(k) => match names.get(k) {
            Some(n) => json!({"id": crate::activity::user_id(Some(k)), "name": n}),
            None => json!({"id": 0, "name": Value::Null, "hidden": true}),
        },
        None => json!({"id": 0, "name": Value::Null, "hidden": true}),
    };
    if let Some(r) = i.read {
        v["read"] = json!(mw_timestamp(micros(r)));
    }
    v
}

/// One section's list, or every section's, with its continuation.
async fn list_of(
    ctx: &Ctx,
    me: &str,
    filter: Filter,
    reasons: Reasons<'_>,
) -> Result<Map<String, Value>, ApiError> {
    let limit = ctx.params.int("notlimit", 20, 1, 50)?;
    let limit = usize::try_from(limit).unwrap_or(50);
    let before = match ctx.params.get("notcontinue") {
        Some(c) => Some(
            c.rsplit('|')
                .next()
                .and_then(|n| n.parse::<i64>().ok())
                .ok_or_else(|| ApiError::bad_value("notcontinue", c))?,
        ),
        None => None,
    };
    // A page is of the items the reader may see, and so is its continuation (16 §5.2;
    // 0021 A29): rows are read until the page is full or the inbox is at its end, the
    // ones left out counting for nothing, so that neither `continue` nor an empty page
    // says that a row the reader may not see is there, or when it was written.
    let chunk = i64::try_from(limit + 1).unwrap_or(51);
    let mut items: Vec<Item> = Vec::with_capacity(limit);
    let mut more = false;
    let mut before = before;
    loop {
        let rows = inbox::list(ctx.accounts().await?, me, filter, reasons, chunk, before).await?;
        let last = rows.len() < usize::try_from(chunk).unwrap_or(usize::MAX);
        before = rows.last().map(|r| r.id);
        for item in visible(ctx, rows).await? {
            if items.len() == limit {
                more = true;
                break;
            }
            items.push(item);
        }
        if more || last {
            break;
        }
    }
    let tail = items.last().map(|l| (l.published, l.id));
    let (acts, names) = activity_of(ctx, &items).await?;
    let threads = threads_of(ctx, &items).await?;
    let wiki = ctx.tenant.slug.clone();
    let list: Vec<Value> = items
        .iter()
        .map(|i| item_json(i, &acts, &names, &threads, &wiki))
        .collect();
    let mut out = Map::new();
    out.insert("list".into(), Value::Array(list));
    if more && let Some((published, id)) = tail {
        out.insert(
            "continue".into(),
            json!(format!("{}|{id}", published / 1_000_000)),
        );
    }
    Ok(out)
}

/// The reasons `nottsreasons` names (16 §5.2), within the sections asked for: empty where
/// the parameter is absent, and a name that matches nothing where every reason it names
/// lies outside those sections.
fn named_reasons(ctx: &Ctx, sections: &[String]) -> Result<Vec<&'static str>, ApiError> {
    let asked = ctx.params.list("nottsreasons");
    let both = sections.len() > 1;
    let mut named = Vec::new();
    for a in &asked {
        let Some(r) = triplespace_notify::matrix::REASONS
            .iter()
            .find(|r| **r == a.as_str())
        else {
            return Err(ApiError::bad_value("nottsreasons", a));
        };
        if both || (sections[0] == "message") == MESSAGES.contains(r) {
            named.push(*r);
        }
    }
    if !asked.is_empty() && named.is_empty() {
        named.push("");
    }
    Ok(named)
}

/// `meta=notifications`.
pub async fn meta(ctx: &mut Ctx, query: &mut Map<String, Value>) -> Result<(), ApiError> {
    let me = caller(ctx)?;
    ctx.cache_class = crate::http_cache::Keep::Private;
    // Addressing runs behind the write path; reading the inbox brings it up to date, so
    // the bell never lags a write the reader has just seen.
    // Where a rebuild is about to empty the views nothing is brought up to date any more,
    // and the inbox is shown as it stands (0013 A134).
    if let Err(e) = ctx.app.catch_up_async().await
        && !triplespace_db::rebuild::refused(&e)
    {
        return Err(ApiError::internal(e));
    }
    let mut props = ctx.params.list("notprop");
    if props.is_empty() {
        props.push("list".into());
    }
    let mut filter: Vec<String> = ctx.params.list("notfilter");
    filter.sort();
    let filter = match filter.as_slice() {
        [f] if f == "!read" => Filter::Unread,
        [f] if f == "read" => Filter::Read,
        _ => Filter::All,
    };
    let mut sections = ctx.params.list("notsections");
    for s in &sections {
        if s != "alert" && s != "message" {
            return Err(ApiError::bad_value("notsections", s));
        }
    }
    if sections.is_empty() {
        sections = vec!["alert".into(), "message".into()];
    }
    let both = sections.len() > 1;
    let named = named_reasons(ctx, &sections)?;
    let reasons = if !named.is_empty() {
        Reasons::Only(&named)
    } else if both {
        Reasons::All
    } else {
        reasons_of(&sections[0])
    };
    let wants = |p: &str| props.iter().any(|x| x == p);
    let seen = if wants("seenTime") {
        Some(
            inbox::seen_at(ctx.accounts().await?, &me)
                .await?
                .map_or(Value::Null, |t| json!(iso8601(micros(t)))),
        )
    } else {
        None
    };
    let mut out = Map::new();
    if ctx.params.flag("notgroupbysection") {
        let mut total = 0;
        for s in &sections {
            let mut group = if wants("list") {
                list_of(ctx, &me, filter, reasons_of(s)).await?
            } else {
                Map::new()
            };
            if wants("count") {
                let n = unread(ctx, &me, reasons_of(s)).await?;
                total += n;
                group.insert("rawcount".into(), json!(n));
                group.insert("count".into(), count_json(n));
            }
            if let Some(seen) = &seen {
                group.insert("seenTime".into(), seen.clone());
            }
            out.insert(s.clone(), Value::Object(group));
        }
        if wants("count") {
            out.insert("rawcount".into(), json!(total));
            out.insert("count".into(), count_json(total));
        }
    } else {
        if wants("list") {
            out.extend(list_of(ctx, &me, filter, reasons).await?);
        }
        if wants("count") {
            let n = unread(ctx, &me, reasons).await?;
            out.insert("rawcount".into(), json!(n));
            out.insert("count".into(), count_json(n));
        }
        if let Some(seen) = seen {
            out.insert(
                "seenTime".into(),
                json!({"alert": seen.clone(), "message": seen}),
            );
        }
    }
    query.insert("notifications".into(), Value::Object(out));
    Ok(())
}

fn ids(ctx: &Ctx, name: &str) -> Result<Vec<i64>, ApiError> {
    ctx.params
        .list(name)
        .iter()
        .map(|s| s.parse().map_err(|_| ApiError::bad_value(name, s)))
        .collect()
}

/// `action=echomarkread`.
pub async fn markread(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    let me = caller(ctx)?;
    if ctx.params.flag("all") {
        // `sections` narrows `all` to alerts or messages, as in Echo.
        let sections = ctx.params.list("sections");
        let reasons = match sections.as_slice() {
            [s] if s == "alert" || s == "message" => reasons_of(s),
            [] => Reasons::All,
            [s, t] if s != t && [s, t].iter().all(|x| *x == "alert" || *x == "message") => {
                Reasons::All
            }
            [s, ..] => return Err(ApiError::bad_value("sections", s)),
        };
        inbox::mark(ctx.accounts().await?, &me, None, reasons, true).await?;
    } else {
        let read = ids(ctx, "list")?;
        let unread = ids(ctx, "unreadlist")?;
        if read.is_empty() && unread.is_empty() {
            return Err(ApiError::at_least_one_of(&["list", "unreadlist", "all"]));
        }
        inbox::mark(ctx.accounts().await?, &me, Some(&read), Reasons::All, true).await?;
        inbox::mark(
            ctx.accounts().await?,
            &me,
            Some(&unread),
            Reasons::All,
            false,
        )
        .await?;
    }
    let alerts = unread(ctx, &me, reasons_of("alert")).await?;
    let messages = unread(ctx, &me, reasons_of("message")).await?;
    let n = alerts + messages;
    Ok(ApiResponse::ok(json!({"echomarkread": {
        "result": "success",
        "count": count_json(n),
        "rawcount": n,
        "alert": {"count": count_json(alerts), "rawcount": alerts},
        "message": {"count": count_json(messages), "rawcount": messages},
    }})))
}

/// `action=echomarkseen`.
pub async fn markseen(ctx: &mut Ctx) -> Result<ApiResponse, ApiError> {
    ctx.caller.check_csrf(&ctx.app, &ctx.params)?;
    let me = caller(ctx)?;
    match ctx.params.get("type") {
        Some("alert" | "message" | "all") => {}
        Some(other) => return Err(ApiError::bad_value("type", other)),
        None => return Err(ApiError::missing_param("type")),
    }
    let t = inbox::mark_seen(ctx.accounts().await?, &me).await?;
    Ok(ApiResponse::ok(json!({"query": {"echomarkseen": {
        "result": "success",
        "timestamp": iso8601(micros(t)),
    }}})))
}
