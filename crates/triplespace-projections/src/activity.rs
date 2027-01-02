//! `view.activity` (step 5; 0010 §13; 0012 §3; 0013 §5.5): one row per change-set record
//! and log event in the tenant, mirror and page partitions, except the mirror records of a
//! load, which is its `job` row alone (`is_load`). It is the time-ordered index history,
//! contributions and recent changes read.
//!
//! The row's `kind` is `edit` for a local or page change set, `sync` for a mirror one,
//! `job` for a job event, `log` for any other event, and `erased` when the content part
//! is gone. The performer is the attestation's `actor` and nowhere else, so an erased
//! attestation leaves `actor_key` null. Patrol, visibility and read groups (0023 §5–6;
//! 0056 §14) are left at their defaults until those projections exist, except the bits
//! for the parts an adopted revision's source withheld (0035 A14). An adopted revision
//! that kept the source's revision ID shows at its source time (0035 A12).
//!
//! A document page's record (`scatter:v0/page`) is an `edit` row on the page, with the
//! text's length as its size and the difference from the page's previous row as its delta
//! (19 §3.3: a page's history is its activity rows).
//!
//! A thread record (`scatter:v0/thread`) is an `edit` row on the thread's page ID, and the
//! operations that are also log events carry their log type and action and the record's
//! log ID on the same row (16 §6.1), which `list=logevents` reads beside the `log` rows.

/// The observer of log events a process may install (0107 §3): called with `type/action` for
/// every log event the activity projection writes.
static OBSERVER: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Installs the observer of log events, once per process (implements 0107 §3): the binaries set it when
/// asked to probe, so that the events the code writes can be compared with `log-events.toml`.
/// False if one was already installed. Nothing is observed until one is.
pub fn observe_log_events(observer: fn(&str)) -> bool {
    OBSERVER.set(observer).is_ok()
}

/// Reports a row's log event, if it is one, to the observer (0107 §3).
fn report_log_event(log_type: Option<&str>, log_action: Option<&str>) {
    if let (Some(observe), Some(t), Some(a)) = (OBSERVER.get(), log_type, log_action) {
        observe(&format!("{t}/{a}"));
    }
}

use scatter_log::cbor::Value;
use scatter_log::header::{CONFIG_PARTITION, Header};
use scatter_log::record::Record;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use scatter_wikibase_changeset::Operation;
use scatter_wikibase_model::id::{EntityId, Subject};

use crate::backend::PgCx;
use crate::common::{
    PAYLOAD_CHANGESET, PAYLOAD_LOGEVENT, PAYLOAD_RECLAIM, attested, comment, content, indexable,
    operation, partition_info, target_kind, time_of, to_jsonb,
};
use scatter_log_postgres::PgClient;

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// `view.activity`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ActivityProjection;

/// The target columns of a row.
#[derive(Debug, Default)]
struct Target {
    kind: Option<i16>,
    id: Option<String>,
    member: Option<String>,
}

impl Target {
    /// An entity as a row's target.
    fn entity(id: &EntityId) -> Self {
        Self {
            kind: Some(target_kind::ENTITY),
            id: Some(id.as_str().to_string()),
            member: None,
        }
    }
}

/// A row's content-derived columns.
#[derive(Debug, Default)]
struct Columns {
    kind: &'static str,
    target: Target,
    summary_op: Option<String>,
    summary_args: Option<String>,
    new: Option<bool>,
    size: Option<i32>,
    delta: Option<i32>,
    changes: Option<serde_json::Value>,
    log_type: Option<String>,
    log_action: Option<String>,
    params: Option<serde_json::Value>,
    /// The time the row shows, when it is not the record's: an adopted revision's
    /// source time (0035 A12).
    time: Option<u64>,
    minor: Option<bool>,
    bot: Option<bool>,
    /// Visibility bits a record carries itself: the parts an adopted revision's source
    /// withheld (0035 A14), until the `record` ACL projection sets them.
    visibility: i16,
}

/// The visibility bits of 0023 §5, as the Action API reads them.
pub(crate) mod visibility {
    pub const CONTENT: i16 = 1;
    pub const COMMENT: i16 = 2;
    pub const USER: i16 = 4;
    pub const SUPPRESSED: i16 = 8;
}

/// The bits of `view.activity.visibility` for erased parts (01 §5.3; 0006 A38): a part
/// erased in the log sets its MediaWiki bit, since it is hidden from everyone, and one of
/// these beside it, which no ACL sets, so the API can say `erased` as well.
pub mod erased {
    /// The content part is erased.
    pub const CONTENT: i16 = 16;
    /// The comment part is erased.
    pub const COMMENT: i16 = 32;
    /// The attestation part is erased.
    pub const USER: i16 = 64;
    /// Any part is erased.
    pub const ANY: i16 = CONTENT | COMMENT | USER;
}

/// The MediaWiki bits of the parts that these visibility bits say are hidden and still in
/// the log: those whose [`erased`] bit is not beside them.
#[must_use]
pub(crate) fn hidden_parts(visibility: i16) -> i16 {
    [
        (visibility::CONTENT, erased::CONTENT),
        (visibility::COMMENT, erased::COMMENT),
        (visibility::USER, erased::USER),
    ]
    .into_iter()
    .filter(|(part, gone)| visibility & part != 0 && visibility & gone == 0)
    .fold(0, |bits, (part, _)| bits | part)
}

/// The visibility bits of a record's erased parts: for its text (the content part, or a
/// part its type adds such as a page record's `text`), its comment and its attestation,
/// each erased in its body, the MediaWiki bit and the [`erased`] bit. What the log
/// says, so a rebuild sets the same bits as the erasure did.
#[must_use]
pub fn erased_bits(record: &Record) -> i16 {
    let body = record.body();
    let mut bits = 0;
    if crate::erasure::text_erased(record) {
        bits |= visibility::CONTENT | erased::CONTENT;
    }
    for (part, hidden, gone) in [
        (body.comment(), visibility::COMMENT, erased::COMMENT),
        (body.attestation(), visibility::USER, erased::USER),
    ] {
        if part.is_erased() {
            bits |= hidden | gone;
        }
    }
    bits
}

/// The bits for the parts an adopted revision's source withheld, each restricted to
/// `suppress` (0035 A14).
fn withheld_bits(withheld: &[String]) -> i16 {
    let mut bits = 0;
    for w in withheld {
        bits |= match w.as_str() {
            "content" | "text" => visibility::CONTENT,
            "comment" => visibility::COMMENT,
            "attestation" => visibility::USER,
            _ => 0,
        };
    }
    if bits == 0 {
        0
    } else {
        bits | visibility::SUPPRESSED
    }
}

/// The visibility bits a record carries itself, without any `record` ACL: the parts an
/// adopted revision's source withheld (0035 A14). What retiring a `record` ACL leaves,
/// and what a `record` ACL's bits are added to.
pub(crate) async fn own_visibility(cx: &PgCx, partition: u64, offset: u64) -> Result<i16, String> {
    let slot = match scatter_log_postgres::log::read(cx, partition, offset).await {
        Ok(s) => s,
        Err(scatter_log::store::StoreError::NoOffset { .. }) => return Ok(0),
        Err(e) => return Err(e.to_string()),
    };
    let Some(record) = slot.record() else {
        return Ok(0);
    };
    let h = record.header();
    let own = if h.payload_type == PAYLOAD_CHANGESET {
        let mirror = partition_info(cx, h.partition).await?.is_mirror();
        changeset_columns(record, mirror)?.visibility
    } else if h.payload_type == scatter_pages::PAYLOAD_PAGE {
        page_columns(cx, record).await?.visibility
    } else {
        0
    };
    Ok(own | erased_bits(record))
}

fn i32_of(n: u64) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// A short account of what an `add` or `remove` touched: `claims:P31,P50 labels:en,fr`.
fn summarize(op: &Operation) -> Option<String> {
    let mut parts = Vec::new();
    let list = |name: &str, items: Vec<String>| {
        (!items.is_empty()).then(|| format!("{name}:{}", items.join(",")))
    };
    match op {
        Operation::Add {
            labels,
            descriptions,
            aliases,
            claims,
            sitelinks,
            references,
            qualifiers,
            ..
        } => {
            parts.extend(list(
                "claims",
                claims.keys().map(ToString::to_string).collect(),
            ));
            parts.extend(list("labels", labels.keys().cloned().collect()));
            parts.extend(list("descriptions", descriptions.keys().cloned().collect()));
            parts.extend(list("aliases", aliases.keys().cloned().collect()));
            parts.extend(list("sitelinks", sitelinks.keys().cloned().collect()));
            parts.extend(list(
                "references",
                references.keys().map(ToString::to_string).collect(),
            ));
            parts.extend(list(
                "qualifiers",
                qualifiers.keys().map(ToString::to_string).collect(),
            ));
        }
        Operation::Remove {
            statements,
            labels,
            descriptions,
            aliases,
            sitelinks,
            references,
            qualifiers,
            link,
            ..
        } => {
            parts.extend(list(
                "statements",
                statements.iter().map(ToString::to_string).collect(),
            ));
            parts.extend(list("labels", labels.clone()));
            parts.extend(list("descriptions", descriptions.clone()));
            parts.extend(list("aliases", aliases.keys().cloned().collect()));
            parts.extend(list("sitelinks", sitelinks.clone()));
            parts.extend(list(
                "references",
                references.keys().map(ToString::to_string).collect(),
            ));
            parts.extend(list(
                "qualifiers",
                qualifiers.keys().map(ToString::to_string).collect(),
            ));
            if let Some(l) = link {
                parts.push(format!("link:{}", l.op()));
            }
        }
        Operation::Override {
            statement,
            rank,
            suppress,
            ..
        } => {
            parts.push(statement.to_string());
            if let Some(r) = rank {
                parts.push(format!("rank:{}", serde_json::to_value(r).ok()?.as_str()?));
            }
            if suppress.is_some() {
                parts.push("suppress".to_string());
            }
        }
        Operation::Retain { policy, .. } => {
            parts.push(serde_json::to_value(policy).ok()?.as_str()?.to_string());
        }
        Operation::Redirect { to, .. } => parts.push(format!("to:{to}")),
        Operation::Convert { local, .. } => parts.push(format!("local:{local}")),
        Operation::SameAs { ids, .. }
        | Operation::DifferentFrom { ids, .. }
        | Operation::EquivalentProperty { ids, .. } => {
            parts.push(
                ids.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        _ => {}
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn changeset_columns(record: &Record, mirror: bool) -> Result<Columns, String> {
    let Some(op) = operation(record)? else {
        // The header outlives the content (01 §5.3): an entity's key is its ID, so its
        // history keeps the gap row (09 §6.6). A keyed entity's key is a surrogate, which
        // names no entity without a lookup ([`apply_record`] makes it).
        let id = record
            .header()
            .key
            .as_deref()
            .and_then(crate::common::entity_of_key);
        return Ok(Columns {
            kind: "erased",
            target: id.map_or_else(Target::default, |id| Target::entity(&id)),
            ..Columns::default()
        });
    };
    let target = match op.subject() {
        Some(Subject::Entity(id)) => Target::entity(&id),
        Some(Subject::Page(p)) => Target {
            kind: Some(target_kind::PAGE),
            id: Some(p.to_string()),
            member: None,
        },
        // A hold carries no key, and is about its entity all the same (01 §5.4).
        None => match &*op {
            Operation::Hold { id, .. } => Target::entity(id),
            _ => Target::default(),
        },
    };
    let content_len = record
        .body()
        .content()
        .bytes()
        .map(|b| i32_of(b.len() as u64));
    let (size, delta, changes) = match &*op {
        Operation::Put {
            size,
            prev_size,
            changes,
            ..
        } => {
            let size = size.map(i32_of).or(content_len);
            let delta = match (size, prev_size) {
                (Some(s), Some(p)) => Some(s.saturating_sub(i32_of(*p))),
                _ => None,
            };
            let changes = changes
                .as_ref()
                .map(|c| serde_json::to_value(c).map_err(|e| e.to_string()))
                .transpose()?;
            (size, delta, changes)
        }
        _ => (content_len, None, None),
    };
    // An adopted revision that kept the source's revision ID is history: it shows at its
    // source time, `new` only on the first revision adopted, with its minor flag and the
    // bot flag, and with the source's edit summary as the source showed it, with no
    // automatic summary of the `adopt` before it (0035 A12). A `--current-only` record is
    // the job's own revision, summarized as `adopt`.
    let history = matches!(&*op, Operation::Adopt { source_revid, .. }
        if record.header().revid == Some(*source_revid));
    let (new, time, minor, bot, visibility) = match &*op {
        Operation::Adopt {
            source_parentid,
            minor,
            withheld,
            ..
        } => (
            Some(!history || source_parentid.is_none()),
            crate::entities::source_time(record.header(), &op),
            Some(*minor),
            Some(true),
            withheld_bits(withheld),
        ),
        Operation::Create { .. } => (Some(true), None, None, None, 0),
        _ => (Some(false), None, None, None, 0),
    };
    Ok(Columns {
        kind: if mirror { "sync" } else { "edit" },
        target,
        summary_op: (!history).then(|| op.name().to_string()),
        summary_args: if history { None } else { summarize(&op) },
        new,
        size,
        delta,
        changes,
        time,
        minor,
        bot,
        visibility,
        ..Columns::default()
    })
}

/// What `view.activity` would say of a mirror's change-set record, for the record of a
/// **load**, which has no row (`is_load`; 03 §4.6): the REST change view answers from the
/// record itself (18 §5.1; 0012 A99), with the facts a follower's `sync` row holds.
#[derive(Debug, Clone, PartialEq)]
pub struct MirrorFacts {
    /// `sync`, or `erased` when the record's content is.
    pub kind: &'static str,
    /// The entity or page the record is about.
    pub target_id: Option<String>,
    /// The upstream revision ID the record carries.
    pub revid: Option<u64>,
    /// The size of the state the record put.
    pub size: Option<i32>,
    /// Its difference from the state before, where the record says.
    pub delta: Option<i32>,
    /// The per-property summary a sync stored (0012 §2.2).
    pub changes: Option<serde_json::Value>,
    /// The job that wrote the record.
    pub job: Option<u64>,
}

/// The facts of a mirror's change-set record; `None` for a record of another payload type.
///
/// # Errors
///
/// A record whose operation does not decode.
pub fn mirror_facts(record: &Record) -> Result<Option<MirrorFacts>, String> {
    if record.header().payload_type != PAYLOAD_CHANGESET {
        return Ok(None);
    }
    let columns = changeset_columns(record, true)?;
    Ok(Some(MirrorFacts {
        kind: columns.kind,
        target_id: columns.target.id,
        revid: record.header().revid,
        size: columns.size,
        delta: columns.delta,
        changes: columns.changes,
        job: attested(record).job,
    }))
}

/// The row of a page's or a thread's record whose content part is erased. The page ID is in
/// the header, which outlives the content (01 §5.3), so the row keeps its target: the
/// history keeps the gap (09 §6.6), and a restriction of the page or thread itself still
/// withholds the record.
fn erased_of_page(record: &Record) -> Columns {
    let page = record.header().page_id;
    Columns {
        kind: "erased",
        target: Target {
            kind: page.map(|_| target_kind::PAGE),
            id: page.map(|p| p.to_string()),
            member: None,
        },
        ..Columns::default()
    }
}

/// A page record as an activity row: an `edit` on the page, and for a `move` also the
/// `move/move` log event, or `move/move_redir` where the move displaced a redirect, whose
/// ID is then under `ts-displaced` (10 §2.5; 16 §2.3). Its params carry the new title as
/// MediaWiki's do (`target_ns`, `target_title`, `suppressredirect`, with the catalogue's
/// `noredirect` beside it), the old title under
/// `ts-from-ns` and `ts-from-title`, and the ID of the redirect left under `ts-redirect`.
/// The old title is the one the page's previous `create` or `move` record set: read from
/// the page's own history, since the move record names only where the page went.
async fn page_columns(cx: &PgCx, record: &Record) -> Result<Columns, String> {
    let page = crate::pages::PageRecord::read(record)?;
    let Some(op) = page.op else {
        return Ok(erased_of_page(record));
    };
    let h = record.header();
    // A page's first record is its `create`, adopted or not.
    let new = matches!(op, scatter_pages::PageOp::Create { .. });
    let (log, params) = match &op {
        scatter_pages::PageOp::Move {
            ns,
            title,
            redirect,
            displaced,
        } => {
            let from = title_before(cx, record).await?;
            // The tenant's namespaces, its own included (10 §1.3 rule 4).
            let tenant = partition_info(cx, h.partition).await?.tenant;
            let table = crate::pages::TenantNames::load(cx.conn(), &tenant)
                .await?
                .namespaces();
            let prefixed = |ns: i32, title: &str| match table.get(ns) {
                Some(n) if ns != 0 => {
                    format!("{}:{title}", n.name.as_ref().unwrap_or(&n.canonical))
                }
                _ => title.to_string(),
            };
            let mut params = serde_json::json!({
                "target_ns": ns,
                "target_title": prefixed(*ns, title),
            });
            if redirect.is_none() {
                // The catalogue's name (16 §2.3) and MediaWiki's, for clients that read
                // the latter.
                params["noredirect"] = serde_json::Value::Bool(true);
                params["suppressredirect"] = serde_json::Value::Bool(true);
            } else {
                params["ts-redirect"] = serde_json::json!(redirect);
            }
            if let Some((fns, ftitle)) = from {
                params["ts-from-ns"] = serde_json::json!(fns);
                params["ts-from-title"] = serde_json::json!(prefixed(fns, &ftitle));
            }
            // A move over a redirect has MediaWiki's own action (0051 §5, A10).
            let action = if let Some(d) = displaced {
                params["ts-displaced"] = serde_json::json!(d);
                "move_redir"
            } else {
                "move"
            };
            (Some(("move", action)), Some(params))
        }
        // An adopted or imported revision keeps the upstream revision it came from, for
        // the history's chip (0008 A50).
        _ => (
            None,
            op.source().map(
                |s| serde_json::json!({"source": {"revid": s.source_revid, "time": s.source_time}}),
            ),
        ),
    };
    Ok(Columns {
        kind: "edit",
        target: Target {
            kind: Some(target_kind::PAGE),
            id: h.page_id.map(|p| p.to_string()),
            member: None,
        },
        // A page revision's comment is the editor's own, as MediaWiki stores it (an adopted
        // one round-trips); only a move carries an automatic summary.
        summary_op: matches!(op, scatter_pages::PageOp::Move { .. }).then(|| op.name().to_string()),
        new: Some(new),
        size: page.text.as_ref().map(|t| i32_of(t.len() as u64)),
        time: Some(crate::pages::shown_time(h, &op)),
        minor: Some(op.minor()),
        bot: op.source().map(|_| true),
        visibility: op.source().map_or(0, |s| withheld_bits(&s.withheld)),
        log_type: log.map(|(t, _)| t.to_string()),
        log_action: log.map(|(_, a)| a.to_string()),
        params,
        ..Columns::default()
    })
}

/// The title a page had before one of its records: what its latest `create` or `move`
/// before that record set, or nothing for a page whose earlier records are erased.
async fn title_before(cx: &PgCx, record: &Record) -> Result<Option<(i32, String)>, String> {
    let h = record.header();
    let Some(key) = h.key.as_deref() else {
        return Ok(None);
    };
    let earlier = scatter_log_postgres::log::read_by_key(cx, h.partition, key)
        .await
        .map_err(|e| e.to_string())?;
    for (offset, r) in earlier.into_iter().rev() {
        // A file's uploads are records under its page's key too (12 §1.3), and name no title.
        if offset >= h.offset || r.header().payload_type != scatter_pages::PAYLOAD_PAGE {
            continue;
        }
        if let Some(
            scatter_pages::PageOp::Create { ns, title, .. }
            | scatter_pages::PageOp::Move { ns, title, .. },
        ) = crate::pages::PageRecord::read(&r)?.op
        {
            return Ok(Some((ns, title)));
        }
    }
    Ok(None)
}

/// A thread record as an activity row (16 §6.1): an `edit` on the thread's page ID with
/// the operation as the parsed summary, and for the operations that are also log events
/// their type and action (16 §2.3): `create/create`, `move/move` for a rename or a move,
/// `thread/attach`, `thread/detach`, `thread/pin`, `thread/unpin`. The params name what
/// the event touched, with the talk page IDs the record minted or found. A record whose
/// content part is erased is an `erased` row.
fn thread_columns(record: &Record) -> Result<Columns, String> {
    use scatter_threads::{Target as ThreadTarget, ThreadOp};
    let Some(rec) = crate::threads::read_record(record)? else {
        return Ok(erased_of_page(record));
    };
    let h = record.header();
    let minted = crate::threads::minted(record);
    let target = |t: &ThreadTarget| match t {
        ThreadTarget::Page(id) => serde_json::json!({"kind": "page", "id": id}),
        ThreadTarget::Actor(key) => serde_json::json!({"kind": "actor", "id": key}),
    };
    let arg = |t: &ThreadTarget| match t {
        ThreadTarget::Page(id) => format!("page:{id}"),
        ThreadTarget::Actor(key) => format!("actor:{key}"),
    };
    let (args, log, params) = match &rec.op {
        ThreadOp::Create {
            name,
            target: t,
            also,
            pinned,
            ..
        } => (
            Some(name.clone()),
            Some(("create", "create")),
            Some(serde_json::json!({
                "subject": name,
                "target": target(t),
                "talk": minted.talk,
                "also": also.iter().map(target).collect::<Vec<_>>(),
                "also_talk": minted.also,
                "pinned": pinned,
            })),
        ),
        ThreadOp::Rename { name } => (
            Some(name.clone()),
            Some(("move", "move")),
            Some(serde_json::json!({"subject": name})),
        ),
        ThreadOp::Move { target: t, keep } => (
            Some(arg(t)),
            Some(("move", "move")),
            Some(serde_json::json!({"target": target(t), "talk": minted.talk, "keep": keep})),
        ),
        ThreadOp::Attach { target: t }
        | ThreadOp::Detach { target: t }
        | ThreadOp::Pin { target: t }
        | ThreadOp::Unpin { target: t } => (
            Some(arg(t)),
            Some(("thread", rec.op.name())),
            Some(serde_json::json!({"target": target(t), "talk": minted.talk})),
        ),
        ThreadOp::Post { .. } | ThreadOp::Edit { .. } => (None, None, None),
    };
    // An imported post is history, as an adopted revision is (0035 A12): its row shows at
    // the post's original time, so a converted discussion stands in the past in recent
    // changes and contributions (0090 A10).
    let time = match &rec.op {
        ThreadOp::Create { imported_from, .. } | ThreadOp::Post { imported_from, .. } => {
            imported_from
                .as_ref()
                .and_then(|f| f.timestamp.as_deref())
                .and_then(crate::feed::parse_timestamp)
        }
        _ => None,
    };
    Ok(Columns {
        time,
        kind: "edit",
        target: Target {
            kind: Some(target_kind::PAGE),
            id: h.page_id.map(|p| p.to_string()),
            member: None,
        },
        summary_op: Some(rec.op.name().to_string()),
        summary_args: args,
        new: Some(matches!(rec.op, ThreadOp::Create { .. })),
        size: crate::threads::text_len(record).map(|n| i32_of(n as u64)),
        log_type: log.map(|(t, _)| t.to_string()),
        log_action: log.map(|(_, a)| a.to_string()),
        params,
        ..Columns::default()
    })
}

/// A thread's move names the talk page it left as well as the one it went to, so the
/// event appears in both pages' histories (14 §1.3; 16 §6.1): `from_talk`, the home the
/// thread's previous `create` or `move` row set. Those rows are earlier in the same
/// partition, so a replay finds them as the first projection did.
async fn moved_from(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    offset: u64,
    c: &mut Columns,
) -> Result<(), String> {
    let is_move = c.log_type.as_deref() == Some("move")
        && c.params.as_ref().is_some_and(|p| p.get("target").is_some());
    if !is_move {
        return Ok(());
    }
    let row = cx
        .query_opt(
            "SELECT params->'talk' FROM view.activity
             WHERE tenant = $1 AND partition = $2 AND target_kind = $3 AND target_id = $4
               AND \"offset\" < $5
               AND ((log_type = 'create' AND log_action = 'create')
                    OR (log_type = 'move' AND params ? 'target'))
             ORDER BY \"offset\" DESC LIMIT 1",
            &[
                &tenant,
                &scatter_log_postgres::ids::partition_to_db(partition),
                &target_kind::PAGE,
                &c.target.id,
                &i64::try_from(offset).map_err(|e| e.to_string())?,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    if let (Some(r), Some(params)) = (row, c.params.as_mut()) {
        let from: Option<serde_json::Value> = r.get(0);
        if let Some(f) = from.filter(|f| !f.is_null()) {
            params["from_talk"] = f;
        }
    }
    Ok(())
}

/// An `erase` record (01 §5.1) as `erase/erase` (16 §2.1), in the partitions whose
/// revisions the erase route reaches, `local` and `pages` (0006 A38). Its target is the
/// first record it names, its params the offsets and the parts erased; the reason class
/// and the authority are left out, since only `ts-viewerasures` may see them (09 §6.6) and
/// the row is read by everyone. An erasure by offset says in `of` what its record is about,
/// as a revision deletion does ([`about`]), so that whoever may not read the one is not
/// shown the other (0126 A83). An erasure in another partition, such as an account's
/// binding, has no row: those are the administrators' (16 §2.1).
async fn erase_columns(cx: &PgCx, record: &Record) -> Result<Option<Columns>, String> {
    let h = record.header();
    if !crate::erasure::reached(&partition_info(cx, h.partition).await?.name) {
        return Ok(None);
    }
    let Some(erase) = crate::erasure::Erase::read(record)? else {
        return Ok(Some(Columns {
            kind: "erased",
            ..Columns::default()
        }));
    };
    // By subject (0006 A39) the row is the entity's, by its key, or the page's, by the
    // page ID in the header; by offset, the first target record's.
    let offsets = erase.offsets();
    let (target, named) = match &erase.targets {
        crate::erasure::Targets::Key(k) => (
            Target {
                kind: Some(target_kind::ENTITY),
                id: Some(k.clone()),
                member: None,
            },
            serde_json::json!({"key": k}),
        ),
        crate::erasure::Targets::Offsets(_) => {
            let target = match (h.page_id, offsets.first()) {
                (Some(page), _) => Target {
                    kind: Some(target_kind::PAGE),
                    id: Some(page.to_string()),
                    member: None,
                },
                (None, Some(o)) => Target {
                    kind: Some(target_kind::RECORD),
                    id: Some(format!("{}:{o}", h.partition)),
                    member: None,
                },
                (None, None) => Target::default(),
            };
            (target, serde_json::json!({"offsets": offsets}))
        }
    };
    let mut params = named;
    params["parts"] = serde_json::json!(erase.part_names());
    if target.kind == Some(target_kind::RECORD)
        && let Some(o) = offsets.first()
        && let Some(of) = about(cx, h.partition, *o).await?
    {
        params["of"] = of;
    }
    Ok(Some(Columns {
        kind: "log",
        target,
        log_type: Some("erase".into()),
        log_action: Some("erase".into()),
        params: Some(params),
        ..Columns::default()
    }))
}

/// The header key of the event a save of the settings writes (16 §2.3).
pub const SETTINGS_EVENT: &str = "settings";

/// A log event's row. One that lost its content is `erased`, but for a change of the
/// settings, which its key still names: it keeps its place in the log as a change with no
/// setting named and no value (01 §5.1).
///
/// 0126 §2 (A59).
fn logevent_columns(record: &Record) -> Result<Columns, String> {
    let Some(event) = content(record)? else {
        if record.header().key.as_deref() == Some(SETTINGS_EVENT) {
            return Ok(Columns {
                kind: "log",
                log_type: Some("settings".into()),
                log_action: Some("change".into()),
                ..Columns::default()
            });
        }
        return Ok(Columns {
            kind: "erased",
            ..Columns::default()
        });
    };
    let log_type = event
        .get("type")
        .and_then(Value::as_text)
        .map(str::to_owned);
    let log_action = event
        .get("action")
        .and_then(Value::as_text)
        .map(str::to_owned);
    let target = match event.get("target") {
        Some(t) => {
            let kind = t.get("kind").and_then(Value::as_text);
            match kind {
                Some("entity") => Target {
                    kind: Some(target_kind::ENTITY),
                    id: t.get("id").and_then(Value::as_text).map(str::to_owned),
                    member: None,
                },
                Some("page") => Target {
                    kind: Some(target_kind::PAGE),
                    id: t.get("id").and_then(Value::as_u64).map(|n| n.to_string()),
                    member: None,
                },
                Some("actor") => Target {
                    kind: Some(target_kind::ACTOR),
                    id: t.get("key").and_then(Value::as_text).map(str::to_owned),
                    member: None,
                },
                Some("job") => Target {
                    kind: Some(target_kind::JOB),
                    id: t.get("id").and_then(Value::as_u64).map(|n| n.to_string()),
                    member: None,
                },
                Some("record") => Target {
                    kind: Some(target_kind::RECORD),
                    id: match (
                        t.get("partition").and_then(Value::as_u64),
                        t.get("offset").and_then(Value::as_u64),
                    ) {
                        (Some(p), Some(o)) => Some(format!("{p}:{o}")),
                        _ => None,
                    },
                    member: t
                        .get("revid")
                        .and_then(Value::as_u64)
                        .map(|r| r.to_string()),
                },
                _ => Target::default(),
            }
        }
        None => Target::default(),
    };
    Ok(Columns {
        kind: if log_type.as_deref() == Some("job") {
            "job"
        } else {
            "log"
        },
        target,
        params: if log_type.as_deref() == Some("job") {
            job_params(event.get("params"))
        } else {
            event.get("params").map(to_jsonb)
        },
        log_type,
        log_action,
        ..Columns::default()
    })
}

/// The parameters of a job's event that everyone may read (0118 A5): its counts, who
/// interrupted, rejected or reverted it and why. The feed is public, so the row holds no
/// others. Migration `0087_activity_job_params` names the same list for the rows written
/// before this (0118 A33).
const JOB_PARAMS_SHOWN: [&str; 7] = [
    "counts",
    "by",
    "reason",
    "revert",
    "reverted_by",
    "skipped",
    "idle",
];

/// A job event's parameters as the feed holds them.
///
/// 0118 §6 (A32): the job's own parameters, its errors and its rejected lines are
/// not copied into `view.activity`; they are read from the job, by whom 09 §9.5 allows.
fn job_params(params: Option<&Value>) -> Option<serde_json::Value> {
    let mut shown = to_jsonb(params?);
    if let Some(m) = shown.as_object_mut() {
        m.retain(|k, _| JOB_PARAMS_SHOWN.contains(&k.as_str()));
    }
    Some(shown)
}

/// A `scatter:v0/reclaim` record as `reclaim/reclaim` on the reclaimed account, with its
/// `method` (0088 §8).
fn reclaim_columns(record: &Record) -> Result<Columns, String> {
    let Some(content) = content(record)? else {
        return Ok(Columns {
            kind: "erased",
            ..Columns::default()
        });
    };
    let method = content
        .get("method")
        .and_then(Value::as_text)
        .unwrap_or("manual")
        .to_string();
    Ok(Columns {
        kind: "log",
        target: Target {
            kind: Some(target_kind::ACTOR),
            id: record.header().key.clone(),
            member: None,
        },
        log_type: Some("reclaim".into()),
        log_action: Some("reclaim".into()),
        params: Some(serde_json::json!({"method": method})),
        ..Columns::default()
    })
}

/// The log type and action of an ACL record: see [`acl_columns`]. `marked` is the
/// writer's suppression mark; `event` says a `record` target is a log event rather than a
/// revision.
fn acl_event(
    target: &scatter_actors::acl::Target,
    acl: Option<&scatter_actors::acl::Acl>,
    previous: Option<&scatter_actors::acl::Acl>,
    marked: bool,
    event: bool,
) -> (&'static str, &'static str) {
    use scatter_actors::acl::{Acl, ReadKind, Target as AclTarget};
    let moderation = |a: &Acl| {
        a.restrictions.contains_key(scatter_actors::acl::READ)
            && a.read_kind == Some(ReadKind::Moderation)
    };
    let suppressed = |a: &Acl| {
        marked
            || a.restrictions
                .get(scatter_actors::acl::READ)
                .is_some_and(|r| r.group.is_none())
    };
    // What the event is about: the ACL written, or for a retirement the one retired.
    let about = acl.or(previous);
    match (target, acl, about) {
        (AclTarget::Actor(_), _, _) => (
            "suppress",
            if acl.is_some() {
                "hide-user"
            } else {
                "unhide-user"
            },
        ),
        (AclTarget::Record { .. }, _, Some(a)) => (
            if suppressed(a) { "suppress" } else { "delete" },
            if event { "event" } else { "revision" },
        ),
        // An undeletion of the talk page that a deletion had taken changes the deletion, and
        // is no second one of the subject (09 §6.2).
        (_, Some(a), _)
            if moderation(a) && !a.talk && previous.is_some_and(|p| moderation(p) && p.talk) =>
        {
            ("protect", "modify")
        }
        (_, Some(a), _) if moderation(a) => {
            (if suppressed(a) { "suppress" } else { "delete" }, "delete")
        }
        (_, None, Some(a)) if moderation(a) => ("delete", "restore"),
        (_, Some(_), _) if previous.is_some() => ("protect", "modify"),
        (_, Some(_), _) => ("protect", "protect"),
        (_, None, _) => ("protect", "unprotect"),
    }
}

/// The parameters of an ACL record's log event (09 §4.3): the restrictions written and
/// those they replaced, the parts and the talk flag of the ACL the event is about, and
/// `confidential` where the record, written at `at`, put something behind a confidential
/// restriction that was not behind one before, which is what the dump routes read (09
/// §9.7; 0118 A24).
fn acl_params(
    acl: Option<&scatter_actors::acl::Acl>,
    previous: Option<&scatter_actors::acl::Acl>,
    at: scatter_actors::Timestamp,
) -> serde_json::Value {
    let about = acl.or(previous);
    let mut params = serde_json::json!({
        "restrictions": acl.map(|a| &a.restrictions),
        "previous": previous.map(|a| &a.restrictions),
        "parts": about.map(|a| &a.parts),
        "talk": about.is_some_and(|a| a.talk),
    });
    if newly_confidential(acl, previous, at) {
        params["confidential"] = serde_json::json!(true);
    }
    params
}

/// Whether an ACL record written at `at` puts something behind a confidential `read`
/// restriction that was not behind one before (09 §9.7; 0118 A24, A25): the restriction
/// is new, or it newly takes the talk page, or a set under one gained a member. A
/// restriction that had lapsed by `at` was hiding nothing, so one written over it is new.
/// A deleted confidential target keeps its restriction (`confidential`), so deleting and
/// restoring it is neither. The purge of a hiding asks it too: what it answers yes to is
/// what a tenant's kept public answers are dropped for ([`crate::moderation`]; 0126 A53).
pub(crate) fn newly_confidential(
    acl: Option<&scatter_actors::acl::Acl>,
    previous: Option<&scatter_actors::acl::Acl>,
    at: scatter_actors::Timestamp,
) -> bool {
    use scatter_actors::acl::{Acl, READ, ReadKind};
    let confidential = |a: &&Acl| match &a.confidential {
        Some(kept) => kept.active_at(at),
        None => {
            a.read_kind == Some(ReadKind::Confidential)
                && a.restrictions.get(READ).is_some_and(|r| r.active_at(at))
        }
    };
    let talk = |a: &Acl| {
        if a.confidential.is_some() {
            a.confidential_talk
        } else {
            a.talk
        }
    };
    let Some(a) = acl.filter(confidential) else {
        return false;
    };
    previous
        .filter(confidential)
        .is_none_or(|p| (talk(a) && !talk(p)) || a.members.iter().any(|m| !p.members.contains(m)))
}

/// An ACL record as the log event of 09 §4.3: `protect/protect`, `protect/modify` or
/// `protect/unprotect`; `delete/delete` or `delete/restore`, and `protect/modify` where the
/// talk page alone comes back from a deletion; `delete/revision` for a
/// `record` target; `suppress/…` when the writer marked the record a suppression; and
/// `suppress/hide-user` for an actor. The previous record under the key tells a change
/// from a first restriction, and what a retirement undid.
async fn acl_columns(cx: &PgCx, record: &Record) -> Result<Columns, String> {
    use scatter_actors::acl::{Acl, Target as AclTarget};
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("an acl record is keyed by its target")?;
    let target = AclTarget::parse(key).map_err(|e| e.to_string())?;
    let decode = |r: &Record| -> Result<Option<Acl>, String> {
        match content(r)? {
            Some(v) => serde_json::from_value(to_jsonb(&v))
                .map(Some)
                .map_err(|e| e.to_string()),
            None => Ok(None),
        }
    };
    let acl = decode(record)?;
    let previous = scatter_log_postgres::log::read_by_key(cx, h.partition, key)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .rev()
        .find(|(o, _)| *o < h.offset)
        .map(|(_, r)| decode(&r))
        .transpose()?
        .flatten();
    let (log_type, log_action) = acl_event(
        &target,
        acl.as_ref(),
        previous.as_ref(),
        crate::moderation::marked_suppression(record),
        match &target {
            AclTarget::Record { partition, offset } => is_event(cx, *partition, *offset).await?,
            _ => false,
        },
    );
    let target_columns = match &target {
        AclTarget::Page(id) => Target {
            kind: Some(target_kind::PAGE),
            id: Some(id.to_string()),
            member: None,
        },
        AclTarget::Entity(id) => Target {
            kind: Some(target_kind::ENTITY),
            id: Some(id.clone()),
            member: None,
        },
        AclTarget::Actor(key) => Target {
            kind: Some(target_kind::ACTOR),
            id: Some(key.to_string()),
            member: None,
        },
        AclTarget::Record { partition, offset } => Target {
            kind: Some(target_kind::RECORD),
            id: Some(format!("{partition}:{offset}")),
            member: None,
        },
        other => Target {
            kind: None,
            id: Some(other.key()),
            member: None,
        },
    };
    let mut params = acl_params(
        acl.as_ref(),
        previous.as_ref(),
        scatter_actors::Timestamp(h.appended_at),
    );
    // A revision-deletion event names its record; what the record was about goes in `of`,
    // so that the event is restricted with that page or entity (09 §6.5, §5.3).
    if let AclTarget::Record { partition, offset } = &target
        && let Some(of) = about(cx, *partition, *offset).await?
    {
        params["of"] = of;
    }
    // A restore names the revisions that stay hidden under `record` ACLs, written before
    // it in a partial undeletion (09 §4.3).
    if (log_type, log_action) == ("delete", "restore")
        && let Some(kept) = kept_hidden(cx, h.partition, &target).await?
    {
        params["kept"] = serde_json::json!(kept);
    }
    Ok(Columns {
        kind: "log",
        target: target_columns,
        log_type: Some(log_type.into()),
        log_action: Some(log_action.into()),
        params: Some(params),
        ..Columns::default()
    })
}

/// What a record is about, for an event that names the record (`params.of`): the target of
/// its row; and for one that has none, as an uploaded version of a file has none
/// ([`has_row`]), the page or the entity its header names, which an erasure leaves.
async fn about(
    cx: &PgCx,
    partition: u64,
    offset: u64,
) -> Result<Option<serde_json::Value>, String> {
    let of = |kind: i16, id: &str| Some(serde_json::json!({"kind": kind, "id": id}));
    let row = cx
        .query_opt(
            "SELECT target_kind, target_id FROM view.activity
             WHERE partition = $1 AND \"offset\" = $2",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &i64::try_from(offset).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    if let Some(r) = row
        && let (Some(kind), Some(id)) = (r.get::<_, Option<i16>>(0), r.get::<_, Option<String>>(1))
    {
        return Ok(of(kind, &id));
    }
    let slot = match scatter_log_postgres::log::read(cx, partition, offset).await {
        Ok(slot) => slot,
        Err(scatter_log::store::StoreError::NoOffset { .. }) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let Some(h) = slot.record().map(Record::header) else {
        return Ok(None);
    };
    Ok(match (&h.key, h.page_id) {
        (Some(key), _) if h.payload_type == PAYLOAD_CHANGESET => {
            crate::common::entity_named(cx, key)
                .await?
                .and_then(|id| of(target_kind::ENTITY, id.as_str()))
        }
        (_, Some(page)) => of(target_kind::PAGE, &page.to_string()),
        _ => None,
    })
}

/// Whether a record is a log event and not a revision (a block, a membership, an ACL), so
/// that a `record` ACL on it is `delete/event` rather than `delete/revision` (09 §4.3).
async fn is_event(cx: &PgCx, partition: u64, offset: u64) -> Result<bool, String> {
    match scatter_log_postgres::log::read(cx, partition, offset).await {
        Ok(slot) => Ok(slot
            .record()
            .is_some_and(|r| r.header().revid.is_none() && r.header().logid.is_some())),
        Err(scatter_log::store::StoreError::NoOffset { .. }) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// The revisions of a page or an entity that stay hidden under `record` ACLs of their own:
/// what a restore leaves so, or `None` for a target of another kind. One that is erased and has no ACL is not the restore's to leave, and
/// a rebuild, which reads each record as erased from the start, could not tell whether the
/// erasure was before it (01 §5.3).
async fn kept_hidden(
    cx: &PgCx,
    partition: u64,
    target: &scatter_actors::acl::Target,
) -> Result<Option<Vec<i64>>, String> {
    use scatter_actors::acl::Target;
    let (kind, id) = match target {
        Target::Page(page) => (target_kind::PAGE, page.to_string()),
        Target::Entity(id) => (target_kind::ENTITY, id.clone()),
        _ => return Ok(None),
    };
    let info = partition_info(cx, partition).await?;
    let rows: Vec<(i64, String)> = cx
        .query(
            "SELECT revid, partition, \"offset\" FROM view.activity
             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3
               AND revid IS NOT NULL AND visibility & 7 <> 0
             ORDER BY revid",
            &[&info.tenant, &kind, &id],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .map(|r| {
            let record = Target::Record {
                partition: scatter_log_postgres::ids::partition_from_db(r.get(1)),
                offset: u64::try_from(r.get::<_, i64>(2)).unwrap_or_default(),
            };
            (r.get(0), record.key())
        })
        .collect();
    let keys: Vec<String> = rows.iter().map(|(_, key)| key.clone()).collect();
    let acls = crate::acl_read::acls_by_key(cx.conn(), &info.tenant, &keys).await?;
    Ok(Some(
        rows.into_iter()
            .filter(|(_, key)| acls.contains_key(key))
            .map(|(revid, _)| revid)
            .collect(),
    ))
}

/// A membership record as `rights/rights` (09 §3.3): public, on the account, with the
/// group, whether it was added or removed, and the expiry in `params`.
fn membership_columns(record: &Record) -> Result<Columns, String> {
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("a membership record is keyed by its actor")?;
    let params = match content(record)? {
        Some(v) => {
            let m: scatter_actors::membership::Membership =
                scatter_log::cbor::from_value(v).map_err(|e| e.to_string())?;
            serde_json::json!({
                "group": m.group,
                "action": match m.action {
                    scatter_actors::membership::MembershipAction::Add => "add",
                    scatter_actors::membership::MembershipAction::Remove => "remove",
                },
                "expires": m.expires.map(|t| t.0),
            })
        }
        None => serde_json::Value::Null,
    };
    Ok(Columns {
        kind: "log",
        target: Target {
            kind: Some(target_kind::ACTOR),
            id: Some(key.to_string()),
            member: None,
        },
        log_type: Some("rights".into()),
        log_action: Some("rights".into()),
        params: Some(params),
        ..Columns::default()
    })
}

/// A signing key's record as `key/register`, `key/rotate` or `key/revoke` (07 §5.4;
/// 16 §2.3), on the account, with the key ID in `params`: a revocation where the record
/// says so, a rotation where the actor holds another current key or the record changes
/// one already registered, and a registration otherwise. Public, as the operator
/// relation is. An erased record is no row.
async fn key_columns(cx: &PgCx, record: &Record) -> Result<Option<Columns>, String> {
    use scatter_actors::signing::{KeyRecord, current_keys};
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("a key record is keyed by its actor")?;
    let decode = |r: &Record| -> Result<Option<KeyRecord>, String> {
        match content(r)? {
            Some(v) => scatter_log::cbor::from_value(v)
                .map(Some)
                .map_err(|e| e.to_string()),
            None => Ok(None),
        }
    };
    let Some(this) = decode(record)? else {
        return Ok(None);
    };
    let action = if this.revoked {
        "revoke"
    } else {
        let mut earlier = Vec::new();
        for (offset, r) in scatter_log_postgres::log::read_by_key(cx, h.partition, key)
            .await
            .map_err(|e| e.to_string())?
        {
            if offset < h.offset && r.header().payload_type == crate::actors::payload::KEY {
                earlier.extend(decode(&r)?);
            }
        }
        if current_keys(&earlier).is_empty() {
            "register"
        } else {
            "rotate"
        }
    };
    Ok(Some(Columns {
        kind: "log",
        target: Target {
            kind: Some(target_kind::ACTOR),
            id: Some(key.to_string()),
            member: None,
        },
        log_type: Some("key".into()),
        log_action: Some(action.into()),
        params: Some(serde_json::json!({
            "key_id": this.key_id,
            "valid_until": this.valid_until.map(|t| t.0),
        })),
        ..Columns::default()
    }))
}

/// A block record as `block/block`, `block/reblock` (a block where the previous record
/// under the key is one too) or `block/unblock` (09 §3.3), on the account, with what it
/// removes and its expiry in `params`. Public, as MediaWiki's block log is.
async fn block_columns(cx: &PgCx, record: &Record) -> Result<Columns, String> {
    use scatter_actors::membership::{Block, BlockScope};
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("a block record is keyed by its actor")?;
    let decode = |r: &Record| -> Result<Option<Block>, String> {
        match content(r)? {
            Some(v) => scatter_log::cbor::from_value(v)
                .map(Some)
                .map_err(|e| e.to_string()),
            None => Ok(None),
        }
    };
    let block = decode(record)?;
    // The account's other actor records (its actor record, memberships) share the key.
    let previous = scatter_log_postgres::log::read_by_key(cx, h.partition, key)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .rev()
        .find(|(o, r)| *o < h.offset && r.header().payload_type == crate::actors::payload::BLOCK)
        .map(|(_, r)| decode(&r))
        .transpose()?
        .flatten();
    let (action, params) = match &block {
        Some(Block::Block {
            removes, expires, ..
        }) => (
            if matches!(previous, Some(Block::Block { .. })) {
                "reblock"
            } else {
                "block"
            },
            serde_json::json!({
                "removes": match removes {
                    BlockScope::AllButRead => serde_json::json!("all-but-read"),
                    BlockScope::Permissions(p) => serde_json::json!(p),
                },
                "expires": expires.map(|t| t.0),
            }),
        ),
        _ => ("unblock", serde_json::Value::Null),
    };
    Ok(Columns {
        kind: "log",
        target: Target {
            kind: Some(target_kind::ACTOR),
            id: Some(key.to_string()),
            member: None,
        },
        log_type: Some("block".into()),
        log_action: Some(action.into()),
        params: Some(params),
        ..Columns::default()
    })
}

/// An actor record with a new name as `renameuser/renameuser` (16 §2.3; 0011 §6.1): a
/// registered account's record whose previous record under the key, in the partition,
/// carried another name. Public, on the account; its parameters carry no name, so a
/// vanish that erases the account's records leaves no past name here, and `instance:
/// true` where the performer is the instance operator (0040 §7), as when the provider
/// renamed the person under strict names (0102 §3). Any other actor record, the first
/// one or a change of status, is no row (0010 §10).
async fn actor_columns(cx: &PgCx, record: &Record) -> Result<Option<Columns>, String> {
    use scatter_actors::actor::{ActorKind, ActorRecord};
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("an actor record is keyed by its actor")?;
    let decode = |r: &Record| -> Result<Option<ActorRecord>, String> {
        match content(r)? {
            Some(v) => scatter_log::cbor::from_value(v)
                .map(Some)
                .map_err(|e| e.to_string()),
            None => Ok(None),
        }
    };
    let Some(actor) = decode(record)? else {
        return Ok(None);
    };
    if actor.kind != ActorKind::Registered || actor.name.is_none() {
        return Ok(None);
    }
    let previous = scatter_log_postgres::log::read_by_key(cx, h.partition, key)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .rev()
        .find(|(o, r)| *o < h.offset && r.header().payload_type == crate::actors::payload::ACTOR)
        .map(|(_, r)| decode(&r))
        .transpose()?
        .flatten();
    let Some(previous) = previous else {
        return Ok(None);
    };
    if previous.name.is_none() || previous.name == actor.name {
        return Ok(None);
    }
    let instance = attested(record)
        .actor
        .as_deref()
        .and_then(|a| scatter_actors::key::ActorKey::parse(a).ok())
        .is_some_and(|k| k.is_instance());
    Ok(Some(Columns {
        kind: "log",
        target: Target {
            kind: Some(target_kind::ACTOR),
            id: Some(key.to_string()),
            member: None,
        },
        log_type: Some("renameuser".into()),
        log_action: Some("renameuser".into()),
        params: Some(if instance {
            serde_json::json!({"instance": true})
        } else {
            serde_json::json!({})
        }),
        ..Columns::default()
    }))
}

/// Whether a mirror record was written by a **load**, a dump sync or a crawl (05 §5.9),
/// rather than by the follower: a load is one `job` row and the job's own activity row,
/// never a row per entity (03 §4.6; 0013 §5.5, A61). The follower marks its jobs `follow` (0092 §5); a
/// record with no job, or whose job is not projected, keeps its row. On a rebuild the job
/// is projected before its records, as it was when they were written: a rebuild replays
/// the log in append order, the instance `log` before the mirrors, and a tenant's before
/// its entity sources, among records appended together (03 §6.1; 0013 A116; 0126 A64).
async fn is_load(cx: &PgCx, tenant: &str, job: Option<u64>) -> Result<bool, String> {
    let Some(job) = job.and_then(|j| i64::try_from(j).ok()) else {
        return Ok(false);
    };
    let row = cx
        .query_opt(
            "SELECT coalesce(params->'follow' = 'true'::jsonb, false) FROM view.job
             WHERE tenant = $1 AND job_id = $2",
            &[&tenant, &job],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.is_some_and(|r| !r.get::<_, bool>(0)))
}

/// The size of a page's row before a revision, 0 for its first.
async fn previous_size(
    cx: &PgCx,
    tenant: &str,
    page: Option<&String>,
    revid: u64,
) -> Result<i32, String> {
    let row = cx
        .query_opt(
            "SELECT size FROM view.activity WHERE tenant = $1 AND target_kind = $2 AND target_id = $3
               AND revid < $4 AND size IS NOT NULL
             ORDER BY revid DESC LIMIT 1",
            &[
                &tenant,
                &target_kind::PAGE,
                &page,
                &i64::try_from(revid).unwrap_or(i64::MAX),
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    Ok(row.and_then(|r| r.get::<_, Option<i32>>(0)).unwrap_or(0))
}

/// A record's comment as the feed holds it. A job's event has none here: the comment of a
/// job's start says why the job is run, which goes to the job's own actor and to holders
/// of `ts-viewrejects`, from the job itself (0118 §6; 09 §9.5), and everything that shows
/// this row shows its comment to everyone.
///
/// 0126 §2 (A60).
fn shown_comment(record: &Record, columns: &Columns) -> Option<String> {
    match columns.kind {
        "job" => None,
        // A log event whose content is erased no longer says whether it was a job's.
        "erased" if record.header().payload_type == PAYLOAD_LOGEVENT => None,
        _ => comment(record),
    }
}

/// Whether a record of this payload type is an act the table lists. A setting's record, a
/// link's, a binding's, a login's and an uploaded version's are not (0126 A66).
pub(crate) fn has_row(header: &Header) -> bool {
    header.partition != CONFIG_PARTITION
        && (header.payload_type == PAYLOAD_CHANGESET
            || header.payload_type == PAYLOAD_LOGEVENT
            || header.payload_type == PAYLOAD_RECLAIM
            || header.payload_type == scatter_pages::PAYLOAD_PAGE
            || header.payload_type == scatter_threads::PAYLOAD_THREAD
            || header.payload_type == crate::actors::payload::ACL
            || header.payload_type == crate::actors::payload::MEMBERSHIP
            || header.payload_type == crate::actors::payload::BLOCK
            || header.payload_type == crate::actors::payload::ACTOR
            || header.payload_type == crate::actors::payload::KEY
            || header.payload_type == crate::erasure::PAYLOAD)
}

/// The payload types of the records under a page's or an entity's key that are revisions of
/// it: a change set, a page's record and a thread's, whose row is an `edit`, or `erased`. An
/// uploaded version of a file is under its page's key too, has no row here ([`has_row`])
/// and is not one.
pub(crate) const REVISIONS: [&str; 3] = [
    PAYLOAD_CHANGESET,
    scatter_pages::PAYLOAD_PAGE,
    scatter_threads::PAYLOAD_THREAD,
];

/// Whether a record is a revision of what its key names ([`REVISIONS`]).
pub(crate) fn is_revision(header: &Header) -> bool {
    REVISIONS.contains(&header.payload_type.as_str())
}

/// Applies one record: its row in `view.activity`.
#[allow(clippy::too_many_lines)]
pub(crate) async fn apply_record(cx: &PgCx, record: &Record) -> Result<Applied, String> {
    let h = record.header();
    let info = partition_info(cx, h.partition).await?;
    if h.payload_type == PAYLOAD_CHANGESET
        && info.is_mirror()
        && is_load(cx, &info.tenant, attested(record).job).await?
    {
        return Ok(Applied::rows(0));
    }
    let mut columns = if h.payload_type == PAYLOAD_CHANGESET {
        let mut c = changeset_columns(record, info.is_mirror())?;
        if c.target.kind.is_none()
            && record.body().content().is_erased()
            && let Some(key) = h.key.as_deref()
            && let Some(id) = crate::common::entity_named(cx, key).await?
        {
            // A keyed entity's erased change set: its history keeps the gap row too.
            c.target = Target::entity(&id);
        }
        c
    } else if h.payload_type == scatter_pages::PAYLOAD_PAGE {
        page_columns(cx, record).await?
    } else if h.payload_type == PAYLOAD_RECLAIM {
        reclaim_columns(record)?
    } else if h.payload_type == scatter_threads::PAYLOAD_THREAD {
        let mut c = thread_columns(record)?;
        moved_from(cx, &info.tenant, h.partition, h.offset, &mut c).await?;
        c
    } else if h.payload_type == crate::actors::payload::ACL {
        acl_columns(cx, record).await?
    } else if h.payload_type == crate::actors::payload::MEMBERSHIP {
        membership_columns(record)?
    } else if h.payload_type == crate::actors::payload::BLOCK {
        block_columns(cx, record).await?
    } else if h.payload_type == crate::actors::payload::ACTOR {
        match actor_columns(cx, record).await? {
            Some(c) => c,
            None => return Ok(Applied::rows(0)),
        }
    } else if h.payload_type == crate::actors::payload::KEY {
        match key_columns(cx, record).await? {
            Some(c) => c,
            None => return Ok(Applied::rows(0)),
        }
    } else if h.payload_type == crate::erasure::PAYLOAD {
        match erase_columns(cx, record).await? {
            Some(c) => c,
            None => return Ok(Applied::rows(0)),
        }
    } else {
        logevent_columns(record)?
    };
    columns.visibility |= erased_bits(record);
    if h.payload_type == scatter_pages::PAYLOAD_PAGE
        && let (Some(size), Some(revid)) = (columns.size, h.revid)
    {
        columns.delta =
            Some(size - previous_size(cx, &info.tenant, columns.target.id.as_ref(), revid).await?);
    }
    report_log_event(columns.log_type.as_deref(), columns.log_action.as_deref());
    let attested = attested(record);
    let as_i64 = |n: Option<u64>| {
        n.map(i64::try_from)
            .transpose()
            .map_err(|e: std::num::TryFromIntError| e.to_string())
    };
    // The row of a target whose ID no index can hold names none (03 §4.3).
    let target_id = columns.target.id.as_ref().filter(|id| indexable(&[id]));
    let n = cx.execute(
            "INSERT INTO view.activity
               (tenant, time, partition, \"offset\", kind, source, revid, logid, target_kind, target_id, target_member,
                actor_key, job_id, summary_op, summary_args, comment, tags, new, size, delta,
                log_type, log_action, params, changes, minor, bot, visibility)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27)
             ON CONFLICT (tenant, partition, \"offset\") DO UPDATE SET
               time = EXCLUDED.time, kind = EXCLUDED.kind, target_kind = EXCLUDED.target_kind, target_id = EXCLUDED.target_id,
               target_member = EXCLUDED.target_member, actor_key = EXCLUDED.actor_key, job_id = EXCLUDED.job_id,
               summary_op = EXCLUDED.summary_op, summary_args = EXCLUDED.summary_args, comment = EXCLUDED.comment,
               tags = EXCLUDED.tags, new = EXCLUDED.new, size = EXCLUDED.size, delta = EXCLUDED.delta,
               log_type = EXCLUDED.log_type, log_action = EXCLUDED.log_action, params = EXCLUDED.params,
               changes = EXCLUDED.changes, minor = EXCLUDED.minor, bot = EXCLUDED.bot,
               visibility = view.activity.visibility | EXCLUDED.visibility",
            &[
                &info.tenant,
                &time_of(columns.time.unwrap_or(h.appended_at)),
                &scatter_log_postgres::ids::partition_to_db(h.partition),
                &as_i64(Some(h.offset))?,
                &columns.kind,
                &info.name,
                &as_i64(h.revid)?,
                &as_i64(h.logid)?,
                &columns.target.kind,
                &target_id,
                &columns.target.member,
                &attested.actor,
                &as_i64(attested.job)?,
                &columns.summary_op,
                &columns.summary_args,
                &shown_comment(record, &columns),
                &attested.tags,
                &columns.new,
                &columns.size,
                &columns.delta,
                &columns.log_type,
                &columns.log_action,
                &columns.params,
                &columns.changes,
                &columns.minor,
                &columns.bot,
                &columns.visibility,
            ],
        )
        .await
        .map_err(|e| sql(&e))?;
    mark_reverted(cx, record, &info.tenant, &columns.target, &attested.tags).await?;
    Ok(Applied::rows(usize::try_from(n).unwrap_or(0)))
}

/// An erasure's targets as their rows stand after it, which is as a rebuild derives them
/// (01 §5.3; 0126 §2, A70, A77). A target's row is made again from the erased record, which
/// says nothing of what other records say of the row or of what the row says to others:
///
/// - the mark of a record that took it back ([`mark_reverted`]), which is set again by
///   every record under the key that still says what it took back. One whose attestation
///   is erased says it no more, and what it marked is unmarked;
/// - the difference in size of the page's next revision, which was counted from the text
///   that is gone, and told its length.
pub(crate) async fn erased(cx: &PgCx, targets: &[Record]) -> Result<(), String> {
    let targets: Vec<&Record> = targets.iter().filter(|r| has_row(r.header())).collect();
    let mut marked: std::collections::BTreeMap<(u64, &str), std::collections::BTreeSet<u64>> =
        std::collections::BTreeMap::new();
    for record in &targets {
        let h = record.header();
        if let Some(key) = h.key.as_deref() {
            let rows = marked_beside(cx, h).await?;
            if !rows.is_empty() {
                marked.entry((h.partition, key)).or_default().extend(rows);
            }
        }
    }
    for record in &targets {
        apply_record(cx, record).await?;
    }
    for ((partition, key), rows) in marked {
        let records = scatter_log_postgres::log::read_by_key(cx, partition, key)
            .await
            .map_err(|e| e.to_string())?;
        // Unmarked first, and then marked by each in the order they were written.
        for (offset, record) in &records {
            if rows.contains(offset) {
                apply_record(cx, record).await?;
            }
        }
        for (_, record) in &records {
            if reverts(record).is_some() {
                apply_record(cx, record).await?;
            }
        }
    }
    for record in &targets {
        let h = record.header();
        if h.payload_type == scatter_pages::PAYLOAD_PAGE
            && let (Some(page), Some(revid)) = (h.page_id, h.revid)
        {
            let tenant = partition_info(cx, h.partition).await?.tenant;
            next_delta(cx, &tenant, &page.to_string(), revid).await?;
        }
    }
    Ok(())
}

/// The rows marked [`REVERTED`] among those of the target a record's row has, that row
/// with them: their offsets in the record's partition.
async fn marked_beside(cx: &PgCx, h: &Header) -> Result<Vec<u64>, String> {
    Ok(cx
        .query(
            "SELECT b.\"offset\" FROM view.activity a JOIN view.activity b
                 ON b.tenant = a.tenant AND b.partition = a.partition
                AND b.target_kind = a.target_kind AND b.target_id = a.target_id
              WHERE a.partition = $1 AND a.\"offset\" = $2 AND $3 = ANY(b.tags)",
            &[
                &scatter_log_postgres::ids::partition_to_db(h.partition),
                &i64::try_from(h.offset).map_err(|e| e.to_string())?,
                &REVERTED,
            ],
        )
        .await
        .map_err(|e| sql(&e))?
        .iter()
        .filter_map(|r| u64::try_from(r.get::<_, i64>(0)).ok())
        .collect())
}

/// Counts the difference in size of a page's next revision with a text after `revid` again,
/// from the rows as they stand ([`previous_size`]).
async fn next_delta(cx: &PgCx, tenant: &str, page: &str, revid: u64) -> Result<(), String> {
    cx.execute(
        "UPDATE view.activity n
            SET delta = n.size - coalesce(
                  (SELECT p.size FROM view.activity p
                    WHERE p.tenant = n.tenant AND p.target_kind = n.target_kind
                      AND p.target_id = n.target_id AND p.revid < n.revid AND p.size IS NOT NULL
                    ORDER BY p.revid DESC LIMIT 1), 0)
          WHERE n.tenant = $1 AND n.target_kind = $2 AND n.target_id = $3 AND n.revid =
                  (SELECT min(m.revid) FROM view.activity m
                    WHERE m.tenant = $1 AND m.target_kind = $2 AND m.target_id = $3
                      AND m.revid > $4 AND m.size IS NOT NULL)",
        &[
            &tenant,
            &target_kind::PAGE,
            &page,
            &i64::try_from(revid).unwrap_or(i64::MAX),
        ],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// The change tag the view gives a row a rollback undid: MediaWiki's own (0117 §1).
pub const REVERTED: &str = "mw-reverted";

/// Marks the rows a record takes back (0117 §1; 0104 §3; 09 §6.7). A rollback's first
/// record, and the first record of each inverse a job revert writes, names a run under
/// its key by its first and last offsets (`reverts` in the attestation); each edit row
/// of that run under the same target gains the tag [`REVERTED`], and where the record
/// is a bot edit (a rollback with `markbot`) becomes one too. The mark is this
/// view's: the records are not rewritten, a rebuild puts it back when it reaches the
/// rollback, and an erasure of what is marked leaves it ([`erased`]).
async fn mark_reverted(
    cx: &PgCx,
    record: &Record,
    tenant: &str,
    target: &Target,
    tags: &[String],
) -> Result<(), String> {
    let Some((first, last)) = reverts(record) else {
        return Ok(());
    };
    let h = record.header();
    let as_i64 = |n: u64| i64::try_from(n).map_err(|e| e.to_string());
    cx.execute(
        "UPDATE view.activity
            SET tags = CASE WHEN $7 = ANY(tags) THEN tags ELSE array_append(tags, $7) END,
                bot = coalesce(bot, false) OR $8
          WHERE tenant = $1 AND partition = $2 AND \"offset\" BETWEEN $3 AND $4
            AND kind = 'edit' AND target_kind IS NOT DISTINCT FROM $5
            AND target_id IS NOT DISTINCT FROM $6",
        &[
            &tenant,
            &scatter_log_postgres::ids::partition_to_db(h.partition),
            &as_i64(first)?,
            &as_i64(last)?,
            &target.kind,
            &target.id,
            &REVERTED,
            &tags.iter().any(|t| t == "bot"),
        ],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// The run of offsets under its key that a record says it takes back.
fn reverts(record: &Record) -> Option<(u64, u64)> {
    let Value::Array(range) = crate::common::attestation(record)?.get("reverts")?.clone() else {
        return None;
    };
    Some((
        range.first().and_then(Value::as_u64)?,
        range.get(1).and_then(Value::as_u64)?,
    ))
}

impl<B: Backend<Cx = PgCx>> Projection<B> for ActivityProjection {
    fn name(&self) -> &'static str {
        "activity"
    }

    /// A load's records, which are no rows (`is_load`), are left out with one look-up of
    /// the job per block rather than one per record (0013 §9). A change set's row is made
    /// from the record alone, and a page revision's from the record, the log before it
    /// and the page's earlier rows here, so a block of those is applied a key at a time,
    /// the keys together (`common::by_key`; 0013 A93); any other block record
    /// by record.
    fn apply_many<'a>(
        &'a self,
        cx: &'a mut PgCx,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let cx: &PgCx = cx;
            let mut loads: std::collections::BTreeMap<(String, u64), bool> =
                std::collections::BTreeMap::new();
            let mut kept: Vec<&Record> = Vec::with_capacity(records.len());
            for record in records {
                let h = record.header();
                if h.payload_type == PAYLOAD_CHANGESET
                    && let Some(job) = attested(record).job
                {
                    let info = partition_info(cx, h.partition).await?;
                    if info.is_mirror() {
                        let key = (info.tenant.clone(), job);
                        let load = if let Some(&load) = loads.get(&key) {
                            load
                        } else {
                            let load = is_load(cx, &info.tenant, Some(job)).await?;
                            loads.insert(key, load);
                            load
                        };
                        if load {
                            continue;
                        }
                    }
                }
                kept.push(record);
            }
            let keyed = kept.iter().all(|r| {
                let payload = &r.header().payload_type;
                payload == PAYLOAD_CHANGESET || payload == scatter_pages::PAYLOAD_PAGE
            });
            if keyed {
                return crate::common::by_key(kept, &|record| Box::pin(apply_record(cx, record)))
                    .await;
            }
            let mut out = Applied::default();
            for record in kept {
                let a = apply_record(cx, record).await?;
                out.rows += a.rows;
                out.fanout.extend(a.fanout);
            }
            Ok(out)
        })
    }

    fn step(&self) -> Step {
        Step::Activity
    }

    fn accepts(&self, header: &Header) -> bool {
        has_row(header)
    }

    /// A change-set's row is made from the record alone, and a page revision's from the
    /// record, the log before it and the page's earlier rows here, so their keys may
    /// repeat in a block (0013 A89). The other payloads' rows have not been shown to.
    fn repeats_in_block(&self, _earlier: &[&Record], later: &Record) -> bool {
        let payload = &later.header().payload_type;
        payload == PAYLOAD_CHANGESET || payload == scatter_pages::PAYLOAD_PAGE
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move { apply_record(cx, record).await })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let info = partition_info(cx, partition).await?;
            cx.execute(
                "DELETE FROM view.activity WHERE tenant = $1 AND partition = $2",
                &[
                    &info.tenant,
                    &scatter_log_postgres::ids::partition_to_db(partition),
                ],
            )
            .await
            .map(|_| ())
            .map_err(|e| sql(&e))
        })
    }
}

/// Sets a record's visibility bits on its row, for the moderation projection, which works
/// them out from the record's ACL (09 §6).
///
/// # Errors
///
/// The database's.
pub(crate) async fn set_visibility(
    cx: &PgCx,
    tenant: &str,
    partition: i64,
    offset: i64,
    visibility: i16,
) -> Result<u64, String> {
    cx.execute(
        "UPDATE view.activity SET visibility = $4
         WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
        &[&tenant, &partition, &offset, &visibility],
    )
    .await
    .map_err(|e| sql(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 01 §3.5: a post that the log took with a null character has the size it had then, and
    // not that of what is read in the character's place, so that a rebuild leaves its row.
    #[test]
    fn a_post_has_the_size_it_was_appended_with() {
        use scatter_log::body::{Body, Part};
        let op = Value::from_json(&json!({"op": "post", "parent": 7}));
        let mut body = Body::core(&op, &Value::Null, &Value::map(Vec::new())).unwrap();
        body.push(Part::of(&Value::text("p\0p")).unwrap()).unwrap();
        let record = scatter_log::store::Draft {
            appended_at: 1,
            payload_type: crate::threads::PAYLOAD.into(),
            key: Some("7".into()),
            revid: Some(8),
            logid: None,
            page_id: Some(7),
            body,
        }
        .seal(1, 0);
        assert_eq!(crate::threads::text(&record).as_deref(), Some("p\u{fffd}p"));
        assert_eq!(thread_columns(&record).unwrap().size, Some(3));
    }

    // 09 §4.4, §6.2 (0023 A36): what a deletion took beside its subject comes back with a
    // change of it, which is no second deletion of the subject and no undeletion.
    #[test]
    fn a_talk_page_undeleted_alone_changes_its_subjects_deletion() {
        use scatter_actors::acl::{Acl, Target as AclTarget};
        let deletion = |talk: bool, group: &str| -> Acl {
            serde_json::from_value(json!({
                "target": "acl:entity:Q7",
                "restrictions": {"read": {"group": group}},
                "read_kind": "moderation",
                "talk": talk,
            }))
            .unwrap()
        };
        let target = AclTarget::Entity("Q7".into());
        let event = |acl: Option<&Acl>, previous: Option<&Acl>| {
            acl_event(&target, acl, previous, false, false)
        };
        let (with, without) = (deletion(true, "sysop"), deletion(false, "sysop"));
        assert_eq!(event(Some(&with), None), ("delete", "delete"));
        assert_eq!(event(Some(&without), Some(&with)), ("protect", "modify"));
        // Taking the talk page after all is a deletion, of the talk page.
        assert_eq!(event(Some(&with), Some(&without)), ("delete", "delete"));
        assert_eq!(event(None, Some(&without)), ("delete", "restore"));
    }

    // 09 §9.7; 0118 A24, A25: an ACL record withdraws dumps when it puts something behind
    // a confidential restriction that was not behind one before.
    #[test]
    fn a_new_confidential_restriction_is_told_from_one_written_again() {
        use scatter_actors::Timestamp;
        let acl = |v: serde_json::Value| -> scatter_actors::acl::Acl {
            serde_json::from_value(v).unwrap()
        };
        let page = |talk: bool, expires: Option<u64>| {
            let mut read = json!({"group": "board"});
            if let Some(e) = expires {
                read["expires"] = json!(e);
            }
            acl(json!({
                "target": "acl:page:7",
                "restrictions": {"read": read},
                "read_kind": "confidential",
                "talk": talk,
            }))
        };
        let at = Timestamp(2_000);
        let new = |a: &scatter_actors::acl::Acl, p: Option<&scatter_actors::acl::Acl>| {
            newly_confidential(Some(a), p, at)
        };
        // New, and over a restriction that is not confidential.
        assert!(new(&page(false, None), None));
        let edit =
            acl(json!({"target": "acl:page:7", "restrictions": {"edit": {"group": "board"}}}));
        assert!(new(&page(false, None), Some(&edit)));
        // Written again, or its group changed: nothing new is behind it.
        assert!(!new(&page(false, None), Some(&page(false, None))));
        let other = acl(json!({
            "target": "acl:page:7",
            "restrictions": {"read": {"group": "vault"}},
            "read_kind": "confidential",
        }));
        assert!(!new(&other, Some(&page(false, None))));
        // It newly takes the talk page; giving the talk page back is not new.
        assert!(new(&page(true, None), Some(&page(false, None))));
        assert!(!new(&page(false, None), Some(&page(true, None))));
        // The one before had lapsed, so the page was public in between.
        assert!(new(&page(false, None), Some(&page(false, Some(1_000)))));
        assert!(!new(&page(false, None), Some(&page(false, Some(3_000)))));
        // A set gained a member; losing one is not new.
        let set = |members: serde_json::Value| {
            acl(json!({
                "target": "acl:set:3",
                "restrictions": {"read": {"group": "board"}},
                "read_kind": "confidential",
                "members": members,
            }))
        };
        let one = json!([{"kind": "page", "id": 1}]);
        let two = json!([{"kind": "page", "id": 1}, {"kind": "entity", "id": "Q2"}]);
        assert!(new(&set(two.clone()), Some(&set(one.clone()))));
        assert!(!new(&set(one), Some(&set(two))));
        // A moderation restriction, and the retiring of a confidential one, are neither.
        let deleted = acl(json!({
            "target": "acl:page:7",
            "restrictions": {"read": {"group": "sysop"}},
            "read_kind": "moderation",
        }));
        assert!(!new(&deleted, None));
        assert!(!newly_confidential(None, Some(&page(false, None)), at));
        // A confidential page deleted keeps its restriction, and restored is as it was.
        let kept = acl(json!({
            "target": "acl:page:7",
            "restrictions": {"read": {"group": "sysop"}},
            "read_kind": "moderation",
            "confidential": {"group": "board"},
        }));
        assert!(!new(&kept, Some(&page(false, None))));
        assert!(!new(&page(false, None), Some(&kept)));
    }

    // 0107 §3: a row with a log type and action reports `type/action`; an edit row does not.
    #[test]
    fn log_events_are_observed() {
        use std::sync::Mutex;
        static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn record(e: &str) {
            SEEN.lock().unwrap().push(e.to_owned());
        }
        observe_log_events(record);
        report_log_event(Some("block"), Some("reblock"));
        report_log_event(None, None);
        assert_eq!(SEEN.lock().unwrap().as_slice(), ["block/reblock"]);
    }

    #[test]
    fn summaries() {
        let op: Operation = serde_json::from_value(json!({"op": "add", "id": "Q1",
            "labels": {"en": "x", "fr": "y"},
            "claims": {"P31": [{"mainsnak": {"snaktype": "somevalue", "property": "P31"}, "type": "statement", "rank": "normal"}]}}))
        .unwrap();
        assert_eq!(summarize(&op).as_deref(), Some("claims:P31 labels:en,fr"));
        let op: Operation = serde_json::from_value(json!({"op": "override", "id": "OAW1",
            "statement": "OAW1$2F1C0000-0000-0000-0000-000000000000", "rank": "deprecated"}))
        .unwrap();
        assert_eq!(
            summarize(&op).as_deref(),
            Some("OAW1$2F1C0000-0000-0000-0000-000000000000 rank:deprecated")
        );
        let op: Operation =
            serde_json::from_value(json!({"op": "retain", "id": "WDQ1", "policy": "orphan"}))
                .unwrap();
        assert_eq!(summarize(&op).as_deref(), Some("orphan"));
        let op: Operation = serde_json::from_value(
            json!({"op": "tombstone", "id": "WDQ1", "upstream": {"revid": 1}}),
        )
        .unwrap();
        assert_eq!(summarize(&op), None);
    }
}
