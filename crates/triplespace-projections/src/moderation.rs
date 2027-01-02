//! What an ACL does to the views (0023 §4–§5; 09 §6.2–§6.3), after [`crate::actors::AclProjection`]
//! has written `view.acl`:
//!
//! - **A page or thread** with a moderation `read` restriction is deleted:
//!   `view.page.deleted` is set, so it leaves the title index, listings and search, and its
//!   title can be taken. With `talk: true` its talk page goes with it. Retiring the ACL
//!   clears both, the talk page only where no ACL of its own still deletes it; and a talk
//!   page's own ACL retired, or changed, leaves it deleted while its subject's has taken it.
//! - **A local entity** likewise sets `view.entity.deleted`, and its talk page, which is a
//!   page, goes and comes back with it as a page's does (0023 A35).
//! - **A record** with a `record` ACL gets the visibility bits of 0023 §5 on its
//!   `view.activity` row: content (or a thread's or page's `text`), comment, attestation,
//!   and suppressed when the writer marked the record a suppression. The bits are the
//!   ACL's together with those the record carries itself (an adopted revision's withheld
//!   parts, 0035 A14), so retiring the ACL leaves the record's own.
//! - **A reserved title** (create-protection, 09 §4.8): an ACL carrying `reserved` holds
//!   the title with a `view.page` row that has no revision (`reserved`, `latest_offset`
//!   NULL), so the title index refuses any other page there and a `create` takes the
//!   reserved ID. Retiring the ACL before the page exists frees the title.
//!
//! **Suppression** is a restriction naming the tenant's `moderation.suppress_group`, a
//! setting a projection does not resolve; the ACL writer resolves it and marks the record
//! (`suppress: true` in the attestation map, [`marked_suppression`]).
//!
//! **An `erase` record** that took a page, a thread or an entity whole says what the thing
//! was under, which this writes to `view.gone` before its rows go ([`crate::gone`]; 0126
//! A83), so that an ACL on any of it goes on hiding what is left.
//!
//! The log event each ACL record projects as is [`crate::activity`]'s. All of the above is
//! the `moderation` handler of a hiding (`flag`), which the projection calls through the
//! dispatch of its step ([`crate::hiding`]; 03 §9.10). What each read ACL makes stale is
//! reported to that dispatch, which queues the cache purges of 09 §6.3 with the generation
//! bumps of 03 §9.6 step 1; its search re-sends wait for that subsystem.

use scatter_actors::acl::{Acl, ReadKind, Target};
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use triplespace_cache_control::{Subject, Tag};

use scatter_log::cbor::Value;

use crate::actors::payload;
use crate::backend::PgCx;
use crate::common::{attestation, content, tenant_of, to_jsonb};
use crate::hiding::{Hiding, Shown};

fn sql(e: &tokio_postgres::Error) -> String {
    crate::common::describe(e)
}

/// Whether the ACL writer marked the record a suppression: `suppress: true` in its
/// attestation map. For a retirement, whether what it retired was one.
#[must_use]
pub fn marked_suppression(record: &Record) -> bool {
    attestation(record)
        .as_ref()
        .and_then(|a| a.get("suppress"))
        .is_some_and(|v| matches!(v, Value::Bool(true)))
}

/// The visibility bits, as MediaWiki numbers them.
pub(crate) mod bits {
    pub const CONTENT: i16 = 1;
    pub const COMMENT: i16 = 2;
    pub const USER: i16 = 4;
    pub const SUPPRESSED: i16 = 8;
}

/// The bits a `record` ACL sets; `suppressed` is [`marked_suppression`] of its record.
#[must_use]
pub fn visibility_bits(acl: &Acl, suppressed: bool) -> i16 {
    let Some(read) = acl.restrictions.get(scatter_actors::acl::READ) else {
        return 0;
    };
    let mut v = 0;
    if acl.parts.is_empty() {
        v = bits::CONTENT | bits::COMMENT | bits::USER;
    }
    for p in &acl.parts {
        v |= match p.as_str() {
            "content" | "text" => bits::CONTENT,
            "comment" => bits::COMMENT,
            "attestation" => bits::USER,
            _ => 0,
        };
    }
    if suppressed || read.group.is_none() {
        v |= bits::SUPPRESSED;
    }
    v
}

fn deletes(acl: &Acl) -> bool {
    acl.restrictions.contains_key(scatter_actors::acl::READ)
        && acl.read_kind == Some(ReadKind::Moderation)
}

/// The SQL that is true where a deletion stands on the entity of the ID expression `id`, as
/// [`deletes`] has it: for a row that is made after the deletion, whose own went with its
/// mirror.
pub(crate) fn entity_deleted(tenant: &str, id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM view.acl d WHERE d.tenant = {tenant} AND d.target = 'acl:entity:' || {id}
                  AND d.restrictions ? 'read' AND d.read_kind = 'moderation')"
    )
}

/// The views an ACL changes.
#[derive(Debug, Default, Clone, Copy)]
pub struct ModerationProjection;

impl<B: Backend<Cx = PgCx>> Projection<B> for ModerationProjection {
    fn name(&self) -> &'static str {
        "moderation"
    }

    fn step(&self) -> Step {
        Step::Sources
    }

    fn accepts(&self, header: &Header) -> bool {
        header.payload_type == payload::ACL || header.payload_type == crate::erasure::PAYLOAD
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            if h.payload_type == crate::erasure::PAYLOAD {
                return Ok(Applied::rows(crate::gone::apply(cx, record).await?));
            }
            let tenant = tenant_of(cx, h.partition).await?;
            let key = h
                .key
                .as_deref()
                .ok_or("an acl record is keyed by its target")?;
            let target = Target::parse(key).map_err(|e| e.to_string())?;
            // This step's handlers of a hiding, from the registry's list (03 §9.10): the
            // flags below ([`flag`]), and the update stream's queue.
            let hiding = Hiding::new(&tenant, record, target);
            let shown = crate::hiding::dispatch(cx, Step::Sources, &hiding).await?;
            Ok(Applied::rows(shown.rows))
        })
    }

    fn reset<'a>(&'a self, cx: &'a mut PgCx, partition: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { crate::gone::reset(cx, partition).await })
    }
}

/// The `moderation` handler of a hiding (03 §9.10): sets the flags an ACL on a page, an
/// entity or a record stores (`view.page.deleted` and a reserved title, the talk page's
/// with it; `view.entity.deleted`; the visibility bits of an activity row and of its file
/// version), and reports what the ACL makes stale ([`stale`]).
///
/// # Errors
///
/// A content that does not decode, or the database's.
pub(crate) async fn flag(cx: &PgCx, hiding: &Hiding<'_>, shown: &mut Shown) -> Result<(), String> {
    let (tenant, record, target) = (hiding.tenant, hiding.record, &hiding.target);
    let h = record.header();
    let key = h
        .key
        .as_deref()
        .ok_or("an acl record is keyed by its target")?;
    let json = content(record)?.map(|v| to_jsonb(&v));
    let acl: Option<Acl> = match &json {
        Some(j) => Some(serde_json::from_value(j.clone()).map_err(|e| e.to_string())?),
        None => None,
    };
    let rows = match target {
        Target::Page(id) => {
            let rows = page(cx, tenant, *id, acl.as_ref()).await?;
            // A deleted page's file versions are unreadable and still count
            // (12 §5.3).
            if let Ok(page_id) = i64::try_from(*id) {
                let at = crate::common::time_of(h.appended_at);
                crate::files::page_changed(cx, tenant, page_id, at).await?;
            }
            rows
        }
        Target::Entity(id) => {
            let deleted = acl.as_ref().is_some_and(deletes);
            let n = crate::entities::set_deleted(cx, tenant, id, deleted).await?;
            // A read restriction changes what the public form holds, with or
            // without a deletion: the stream removes or restores it (02 §6.3).
            shown.stream.push(id.clone());
            n + match talk_page_of_entity(cx, tenant, id).await? {
                Some(talk) => talk_page(cx, tenant, talk).await?,
                None => 0,
            }
        }
        Target::Record { partition, offset } => {
            let own = crate::activity::own_visibility(cx, *partition, *offset).await?;
            let suppressed = marked_suppression(record);
            let v = own | acl.as_ref().map_or(0, |a| visibility_bits(a, suppressed));
            let p = scatter_log_postgres::ids::partition_to_db(*partition);
            let o = i64::try_from(*offset).map_err(|e| e.to_string())?;
            crate::activity::set_visibility(cx, tenant, p, o, v).await?
                // The same bits on the record's file version, where it is one.
                + crate::files::set_visibility(
                    cx,
                    tenant,
                    p,
                    o,
                    v,
                    crate::common::time_of(h.appended_at),
                )
                .await?
        }
        _ => 0,
    };
    shown.rows += usize::try_from(rows).unwrap_or(0);
    // What the ACL makes stale (03 §9.6; 0056 §7): every ACL record is a read
    // restriction written, changed or retired, or a protection, which purges
    // nothing. The hidden set is decided per request, so the purge is for the
    // layers that hold public forms: a proxy's tags, and the tenant epoch.
    let previous = previous_content(cx, h.partition, key, h.offset).await?;
    let now = json.as_ref().and_then(read_part);
    let before = previous.as_ref().and_then(read_part);
    if now.is_some() || before.is_some() {
        // An answer about one subject may hold another's label, which no tag of the
        // other reaches, and a list carries the tenant's tag alone (03 §10.3, §10.5): what
        // is hidden for privacy takes every public answer of the tenant with it. A
        // deletion and an ordinary hiding of a part are routine and can be undone, and
        // do not: the line a dump's withdrawal draws (09 §9.7; 0118 A24; 0126 A53).
        let previous: Option<Acl> = previous
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e: serde_json::Error| e.to_string())?;
        let at = scatter_actors::Timestamp(h.appended_at);
        if acl.is_some() && marked_suppression(record)
            || crate::activity::newly_confidential(acl.as_ref(), previous.as_ref(), at)
        {
            shown.tags.push(Tag::Tenant(tenant.to_owned()));
        }
        // A set whose restriction is as it was changed its members only, and those
        // are bumped and tagged at the step that writes the members (crate::actors).
        let restriction_changed = now != before;
        stale(cx, tenant, target, restriction_changed, shown).await?;
    }
    Ok(())
}

/// What of an ACL's content restricts reading: its `read` restriction and its
/// confidentiality, or `None` where it has neither.
fn read_part(j: &serde_json::Value) -> Option<serde_json::Value> {
    let read = j.get("restrictions").and_then(|r| r.get("read"));
    let confidential = j.get("confidential");
    (read.is_some() || confidential.is_some()).then(|| serde_json::json!([read, confidential]))
}

/// The content of the previous ACL record under the key: a retirement or a change of a
/// read restriction is a visibility change too.
async fn previous_content(
    cx: &PgCx,
    partition: u64,
    key: &str,
    offset: u64,
) -> Result<Option<serde_json::Value>, String> {
    let previous = scatter_log_postgres::log::read_by_key(cx, partition, key)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .rev()
        .find(|(o, _)| *o < offset)
        .map(|(_, r)| r);
    let Some(r) = previous else {
        return Ok(None);
    };
    Ok(content(&r)?.map(|v| to_jsonb(&v)))
}

/// Reports what a read ACL on `target` makes stale (03 §9.6), for the dispatch of the
/// hiding to bump and tag, with the pages that show what they hold
/// ([`crate::hiding::dispatch`]; [`crate::purges::listed`]): the entities and pages whose
/// public form it changes, whose generations go up so that no cache key for the old form
/// is reachable, and whose tags are queued for the proxy. The
/// target's own tag goes with them; a statement's entity, and a record's page or entity,
/// are tagged too, since their answers carry those tags and not the statement's or the
/// record's. A namespace, a graph or the tenant moves the tenant's visibility epoch instead,
/// beside the tenant's tag, `tenant:{slug}`, which every public answer of the tenant
/// carries, so that the proxy drops what the epoch makes unreachable in L1 (0014 A36),
/// and, for a namespace or a graph whose `read` restriction changed, the update stream
/// begins a new epoch, with no entity queued (09 §9.7; 0118 A11); a
/// set reports every member when its restriction changed, and otherwise only its
/// own tag, since the members it added or removed are bumped and tagged at the step that
/// writes them (crate::actors); a property bumps every entity that uses it and queues
/// the tenant's tag rather than one per entity (0014 A37); an actor bumps nothing, since
/// no entity or page is the account, and queues the tenant's tag beside its own, since
/// the answers that show an account carry their own subjects' tags and none the
/// account's (0014 A50). A page's talk page, and an entity's, is bumped and tagged whether
/// or not the ACL changed its deletion (0127 A15).
///
/// What may hold a title or an entity's terms that a suggestion list held, a page, an
/// entity, a set and whatever encloses them, reports the tenant's suggestions' tag too:
/// every ACL moves the tenant's L0 epoch, which a list's key names, so no read asks for a
/// kept list again, and the tag deletes it (03 §9.6 step 2; 0126 A52).
async fn stale(
    cx: &PgCx,
    tenant: &str,
    target: &Target,
    restriction_changed: bool,
    shown: &mut Shown,
) -> Result<(), String> {
    match target {
        Target::Page(_)
        | Target::Entity(_)
        | Target::Set(_)
        | Target::Namespace(_)
        | Target::Graph(_)
        | Target::Tenant(_) => shown.tags.push(Tag::Suggest(tenant.to_owned())),
        // No list holds a part of a record, an account, a statement or a file.
        Target::Record { .. }
        | Target::Actor(_)
        | Target::Statement(_)
        | Target::Property(_)
        | Target::Blob(_) => {}
    }
    match target {
        Target::Page(_) | Target::Entity(_) => {
            // Its talk page too, whether or not its deletion changed: a restriction may
            // take the talk page with its subject (`talk`; 09 §4.4), and one written,
            // changed or retired then hides or shows the talk page, its subpages and
            // its threads, whose answers carry their own tags. It is bumped and tagged
            // for every restriction on its subject, since what the restriction before
            // this one took is not kept here (0127 A15).
            let (mut subjects, talk) = match target {
                Target::Page(p) => (vec![Subject::Page(*p)], talk_page_of(cx, tenant, *p).await?),
                Target::Entity(e) => (
                    vec![Subject::Entity(e.clone())],
                    talk_page_of_entity(cx, tenant, e).await?,
                ),
                _ => (Vec::new(), None),
            };
            subjects.extend(talk.and_then(|t| u64::try_from(t).ok()).map(Subject::Page));
            // The subpages and the threads the page encloses are hidden or shown with
            // it, and answer under their own tags (03 §10.5; 0127 A14).
            crate::purges::enclosed(cx, tenant, &mut subjects).await?;
            shown.subjects.extend(subjects);
        }
        Target::Actor(a) => {
            shown.tags.push(Tag::Actor(a.to_string()));
            // A history, a thread, a diff and the account's own pages show the account
            // and are kept by a proxy under their subjects' tags and the tenant's: the
            // tenant's is the one that reaches them all (03 §9.6; 0014 A50).
            shown.tags.push(Tag::Tenant(tenant.to_owned()));
        }
        Target::Record { partition, offset } => {
            // The record, the page or entity it was written to and, for an upload's, the
            // file version: each queues the tags its answers carry (03 §10.5).
            shown
                .subjects
                .extend(crate::purges::subjects_of_record(cx, tenant, *partition, *offset).await?);
        }
        Target::Namespace(n) => {
            shown.messages |= *n == i64::from(scatter_titles::INTERFACE);
            shown.tags.push(Tag::Ns(*n));
            shown.tags.push(Tag::Tenant(tenant.to_owned()));
            shown.epoch = true;
            shown.refill |= restriction_changed;
        }
        Target::Tenant(t) => {
            shown.tags.push(Tag::Tenant(t.clone()));
            if t.as_str() != tenant {
                shown.tags.push(Tag::Tenant(tenant.to_owned()));
            }
            shown.epoch = true;
        }
        Target::Graph(g) => {
            shown.messages |= g == "pages";
            shown.tags.push(Tag::Graph(g.clone()));
            shown.tags.push(Tag::Tenant(tenant.to_owned()));
            shown.epoch = true;
            shown.refill |= restriction_changed;
        }
        Target::Set(id) => {
            shown.tags.push(Tag::Set(id.to_string()));
            // A set whose restriction is as it was changed its members only: those added
            // or removed are bumped and tagged at the step that writes the members
            // (crate::actors), and no other member's answer changed, so none is reported
            // here (03 §9.6: a set's purges are exact).
            if restriction_changed {
                let members = cx
                    .query(
                        "SELECT kind, id FROM view.set_member WHERE tenant = $1 AND set_id = $2",
                        &[&tenant, &i64::try_from(*id).map_err(|e| e.to_string())?],
                    )
                    .await
                    .map_err(|e| sql(&e))?;
                let mut subjects = Vec::new();
                for m in &members {
                    let Some(subject) = member_subject(&m.get::<_, String>(0), m.get(1)) else {
                        continue;
                    };
                    // The update stream holds the public form of each member, which the
                    // set's restriction has just changed (09 §9.7; 0118 §8).
                    if let Subject::Entity(id) = &subject {
                        shown.stream.push(id.clone());
                    }
                    subjects.push(subject);
                }
                // What a member page encloses answers under its own tags (03 §10.5; 0127
                // A14).
                crate::purges::enclosed(cx, tenant, &mut subjects).await?;
                shown.subjects.extend(subjects);
            }
        }
        Target::Statement(guid) => {
            shown.tags.push(Tag::Statement(guid.clone()));
            shown
                .subjects
                .extend(crate::generation::statement_entity(guid).map(Subject::Entity));
        }
        Target::Property(property) => {
            shown.tags.push(Tag::Property(property.clone()));
            crate::generation::bump_users_of(cx, tenant, property).await?;
            shown.tags.push(Tag::Tenant(tenant.to_owned()));
        }
        Target::Blob(takedown) => shown.tags.push(Tag::Takedown(*takedown)),
    }
    Ok(())
}

/// A set's member as the subject its answers are about: an entity by its ID, a page by
/// its number. `None` for a page whose ID is no number.
pub(crate) fn member_subject(kind: &str, id: String) -> Option<Subject> {
    match kind {
        "entity" => Some(Subject::Entity(id)),
        _ => id.parse().ok().map(Subject::Page),
    }
}

/// Queues `tags` for the purge consumers as the ACL `record`'s (03 §9.6 steps 2 and 3).
pub(crate) async fn queue_acl_purges(
    cx: &PgCx,
    tenant: &str,
    tags: &[Tag],
    record: &Record,
) -> Result<(), String> {
    let h = record.header();
    crate::purges::queue(
        cx,
        tenant,
        tags,
        crate::purges::Reason::Acl,
        Some((h.partition, h.offset)),
    )
    .await
}

/// Moves the tenant's visibility epoch (03 §9.6): what a restriction on a namespace, on a
/// graph or on the tenant does in place of reaching each thing under it.
pub(crate) async fn bump_epoch(cx: &PgCx, tenant: &str) -> Result<(), String> {
    cx.execute(
        "INSERT INTO ops.visibility_epoch (tenant, epoch) VALUES ($1, 1)
         ON CONFLICT (tenant) DO UPDATE SET epoch = ops.visibility_epoch.epoch + 1",
        &[&tenant],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// The talk page of page `id`, where it has one that is not itself; `id` is the page ID of
/// a page or of an entity.
async fn talk_page_of(cx: &PgCx, tenant: &str, id: u64) -> Result<Option<i64>, String> {
    let page = i64::try_from(id).map_err(|e| e.to_string())?;
    Ok(cx
        .query_opt(
            "SELECT page_id FROM view.talk_page WHERE tenant = $1 AND target_kind = 1 AND target_id = $2",
            &[&tenant, &id.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?
        .map(|r| r.get::<_, i64>(0))
        .filter(|t| *t != page))
}

/// The talk page of an entity, where a thread was begun on it, and one that was erased
/// whole since.
pub(crate) async fn talk_page_of_entity(
    cx: &PgCx,
    tenant: &str,
    id: &str,
) -> Result<Option<i64>, String> {
    match crate::acl_read::entity_page(cx, tenant, id).await? {
        Some(page) => talk_page_of(cx, tenant, page).await,
        None => Ok(None),
    }
}

/// Applies a page ACL; returns the rows changed.
async fn page(cx: &PgCx, tenant: &str, id: u64, acl: Option<&Acl>) -> Result<u64, String> {
    let page = i64::try_from(id).map_err(|e| e.to_string())?;
    let mut rows = reserve(cx, tenant, page, acl).await?;
    // A talk page that its subject's deletion took stays deleted whatever its own ACL says.
    let deleted = acl.is_some_and(deletes) || taken_with_subject(cx, tenant, id).await?;
    rows += crate::pages::set_deleted(cx, tenant, page, deleted).await?;
    rows += crate::gone::set_deleted(cx, tenant, page, deleted).await?;
    if let Some(talk) = talk_page_of(cx, tenant, id).await? {
        rows += talk_page(cx, tenant, talk).await?;
    }
    Ok(rows)
}

/// Marks a talk page deleted or not once its subject's ACL has changed: it goes with its
/// subject where the deletion said so, and comes back with it, or where the deletion no
/// longer says so, unless its own ACL deletes it. Returns the rows changed.
async fn talk_page(cx: &PgCx, tenant: &str, talk: i64) -> Result<u64, String> {
    let id = u64::try_from(talk).map_err(|e| e.to_string())?;
    let deleted = is_deleted(cx, tenant, id).await?;
    let gone = crate::gone::set_deleted(cx, tenant, talk, deleted).await?;
    let stands = crate::pages::change_deleted(cx, tenant, talk, deleted).await?;
    Ok(gone + u64::from(stands))
}

/// Whether a page is deleted by the ACLs in force: its own, or for a talk page its
/// subject's where that took the talk page with it. It is what [`page`] has made of them,
/// for a page whose row is not there to say it.
pub(crate) async fn is_deleted(cx: &PgCx, tenant: &str, page: u64) -> Result<bool, String> {
    let own = crate::acl_read::current(cx, tenant, &[Target::Page(page)]).await?;
    Ok(own.iter().any(deletes) || taken_with_subject(cx, tenant, page).await?)
}

/// Whether a page is a talk page that the deletion of its subject, a page or an entity,
/// took with it.
async fn taken_with_subject(cx: &PgCx, tenant: &str, page: u64) -> Result<bool, String> {
    let Some(subject) = crate::acl_read::talk_subject(cx, tenant, page).await? else {
        return Ok(false);
    };
    Ok(crate::acl_read::current(cx, tenant, &[subject])
        .await?
        .iter()
        .any(|a| a.talk && deletes(a)))
}

/// Holds or frees a reserved title (09 §4.8). A row that already exists, the page itself
/// once created, is left alone; one that no revision has filled is freed when the ACL no
/// longer reserves it. A page that filled its reservation and was then erased whole holds
/// no title (0023 A34): the erasure freed it, for a new page to take, and the ACL that
/// reserved it stands in the log still, where a replay meets it before that page.
async fn reserve(cx: &PgCx, tenant: &str, page: i64, acl: Option<&Acl>) -> Result<u64, String> {
    match acl.and_then(|a| a.reserved.as_ref()) {
        Some(_) if erased_whole(cx, tenant, page).await? => Ok(0),
        Some(r) => {
            let ns = i32::try_from(r.namespace).map_err(|e| e.to_string())?;
            crate::pages::reserve(cx, tenant, page, ns, &r.title).await
        }
        None => crate::pages::unreserve(cx, tenant, page).await,
    }
}

/// Whether every record of page `page` has lost its content (0006 A39): what an erasure of
/// the page as a whole leaves, whose rows went with it. A page ID that no page has taken yet
/// has no record, and was not.
async fn erased_whole(cx: &PgCx, tenant: &str, page: i64) -> Result<bool, String> {
    let Some(partition) = crate::common::partition_of(cx, tenant, "pages").await? else {
        return Ok(false);
    };
    scatter_log_postgres::reads::erased_whole(
        cx,
        partition,
        &page.to_string(),
        &[scatter_pages::PAYLOAD_PAGE],
    )
    .await
    .map(|newest| newest.is_some())
    .map_err(|e| e.to_string())
}
