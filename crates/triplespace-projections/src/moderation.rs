//! What an ACL does to the views (0023 §4–§5; 09 §6.2–§6.3), after [`crate::actors::AclProjection`]
//! has written `view.acl`:
//!
//! - **A page or thread** with a moderation `read` restriction is deleted:
//!   `view.page.deleted` is set, so it leaves the title index, listings and search, and its
//!   title can be taken. With `talk: true` its talk page goes with it. Retiring the ACL
//!   clears both, the talk page only where no ACL of its own still deletes it.
//! - **A local entity** likewise sets `view.entity.deleted`.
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
//! The log event each ACL record projects as is [`crate::activity`]'s. The cache purges of
//! 09 §6.3 are queued here as each read ACL is applied, with the generation bumps of
//! 03 §9.6 step 1; its search re-sends wait for that subsystem.

use scatter_actors::acl::{Acl, ReadKind, Target};
use scatter_log::header::Header;
use scatter_log::record::Record;
use scatter_log_postgres::PgClient;
use scatter_projection::{Applied, Backend, BoxFuture, Projection, Step};
use triplespace_cache_control::{Subject, Tag, tags_of};

use scatter_log::cbor::Value;

use crate::actors::payload;
use crate::backend::PgCx;
use crate::common::{attestation, content, tenant_of, to_jsonb};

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
        header.payload_type == payload::ACL
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut PgCx,
        record: &'a Record,
    ) -> BoxFuture<'a, Result<Applied, String>> {
        Box::pin(async move {
            let h = record.header();
            let tenant = tenant_of(cx, h.partition).await?;
            let key = h
                .key
                .as_deref()
                .ok_or("an acl record is keyed by its target")?;
            let target = Target::parse(key).map_err(|e| e.to_string())?;
            let json = content(record)?.map(|v| to_jsonb(&v));
            let acl: Option<Acl> = match &json {
                Some(j) => Some(serde_json::from_value(j.clone()).map_err(|e| e.to_string())?),
                None => None,
            };
            let mut talk = None;
            let rows = match &target {
                Target::Page(id) => {
                    let (rows, t) = page(cx, &tenant, *id, acl.as_ref()).await?;
                    talk = t;
                    // A deleted page's file versions are unreadable and still count
                    // (12 §5.3).
                    if let Ok(page_id) = i64::try_from(*id) {
                        let at = crate::common::time_of(h.appended_at);
                        crate::files::page_changed(cx, &tenant, page_id, at).await?;
                    }
                    rows
                }
                Target::Entity(id) => {
                    let deleted = acl.as_ref().is_some_and(deletes);
                    let n = cx
                        .execute(
                            "UPDATE view.entity SET deleted = $3 WHERE tenant = $1 AND id = $2",
                            &[&tenant, id, &deleted],
                        )
                        .await
                        .map_err(|e| sql(&e))?;
                    // A read restriction changes what the public form holds, with or
                    // without a deletion: the stream removes or restores it (02 §6.3).
                    crate::rdf_work::queue(cx, &tenant, &[id.as_str()]).await?;
                    n
                }
                Target::Record { partition, offset } => {
                    let own = crate::activity::own_visibility(cx, *partition, *offset).await?;
                    let suppressed = marked_suppression(record);
                    let v = own | acl.as_ref().map_or(0, |a| visibility_bits(a, suppressed));
                    let p = scatter_log_postgres::ids::partition_to_db(*partition);
                    let o = i64::try_from(*offset).map_err(|e| e.to_string())?;
                    cx.execute(
                        "UPDATE view.activity SET visibility = $4
                         WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
                        &[&tenant, &p, &o, &v],
                    )
                    .await
                    .map_err(|e| sql(&e))?
                        // The same bits on the record's file version, where it is one.
                        + crate::files::set_visibility(
                            cx,
                            &tenant,
                            p,
                            o,
                            v,
                            crate::common::time_of(h.appended_at),
                        )
                        .await?
                }
                _ => 0,
            };
            // What the ACL makes stale (03 §9.6; 0056 §7): every ACL record is a read
            // restriction written, changed or retired, or a protection, which purges
            // nothing. The hidden set is decided per request, so the purge is for the
            // layers that hold public forms: a proxy's tags, and the tenant epoch.
            let now = json.as_ref().and_then(read_part);
            let before = read_before(cx, h.partition, key, h.offset).await?;
            if now.is_some() || before.is_some() {
                // A set whose restriction is as it was changed its members only, and those
                // were bumped and tagged where the members are written (crate::actors).
                let restriction_changed = now != before;
                purge(cx, &tenant, &target, talk, restriction_changed, record).await?;
            }
            Ok(Applied::rows(usize::try_from(rows).unwrap_or(0)))
        })
    }

    fn reset<'a>(&'a self, _: &'a mut PgCx, _: u64) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// What of an ACL's content restricts reading: its `read` restriction and its
/// confidentiality, or `None` where it has neither.
fn read_part(j: &serde_json::Value) -> Option<serde_json::Value> {
    let read = j.get("restrictions").and_then(|r| r.get("read"));
    let confidential = j.get("confidential");
    (read.is_some() || confidential.is_some()).then(|| serde_json::json!([read, confidential]))
}

/// The read part ([`read_part`]) of the previous ACL record under the key: a retirement or
/// a change of a read restriction is a visibility change too.
async fn read_before(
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
    Ok(content(&r)?.and_then(|v| read_part(&to_jsonb(&v))))
}

/// Makes stale what a read ACL on `target` changes (03 §9.6): it bumps the generation of
/// the entities and pages whose public form it changes ([`crate::generation`]), so no
/// cache key for the old form is reachable, and queues their tags for the proxy. The
/// target's own tag goes with them; a statement's entity, and a record's page or entity,
/// are tagged too, since their answers carry those tags and not the statement's or the
/// record's. A namespace, a graph or the tenant bumps the tenant's visibility epoch instead,
/// beside the tenant's tag, `tenant:{slug}`, which every public answer of the tenant
/// carries, so that the proxy drops what the epoch makes unreachable in L1 (0014 A36); a
/// set bumps and tags every member when its restriction changed, and otherwise only its
/// own tag, since the members it added or removed are bumped and tagged where the members
/// are written (crate::actors); a property bumps every entity that uses it and queues
/// the tenant's tag rather than one per entity (0014 A37); an actor bumps nothing, since
/// no entity or page is the account, and queues the tenant's tag beside its own, since
/// the answers that show an account carry their own subjects' tags and none the
/// account's (0014 A50). `talk` is the talk page whose deletion the ACL changed with its
/// page, if any.
async fn purge(
    cx: &PgCx,
    tenant: &str,
    target: &Target,
    talk: Option<i64>,
    restriction_changed: bool,
    record: &Record,
) -> Result<(), String> {
    let mut tags: Vec<Tag> = Vec::new();
    match target {
        Target::Page(p) => {
            let subjects: Vec<Subject> = std::iter::once(Subject::Page(*p))
                .chain(talk.and_then(|t| u64::try_from(t).ok()).map(Subject::Page))
                .collect();
            crate::purges::bump(cx, tenant, &subjects).await?;
            tags.extend(tags_of(&subjects));
        }
        Target::Entity(e) => {
            let subjects = [Subject::Entity(e.clone())];
            crate::purges::bump(cx, tenant, &subjects).await?;
            tags.extend(tags_of(&subjects));
        }
        Target::Actor(a) => {
            tags.push(Tag::Actor(a.to_string()));
            // A history, a thread, a diff and the account's own pages show the account
            // and are kept by a proxy under their subjects' tags and the tenant's: the
            // tenant's is the one that reaches them all (03 §9.6; 0014 A50).
            tags.push(Tag::Tenant(tenant.to_owned()));
        }
        Target::Record { partition, offset } => {
            // The record, the page or entity it was written to and, for an upload's, the
            // file version: each queues the tags its answers carry (03 §10.5).
            let mut subjects =
                crate::purges::subjects_of_record(cx, tenant, *partition, *offset).await?;
            // A post's record is written to its thread, and the talk pages that list the
            // thread draw its posts in their own answers, their histories among them:
            // each is bumped and tagged as the thread is, as an erasure does (0127 A7;
            // 0019 A45).
            let mut listing = Vec::new();
            for s in &subjects {
                if let Subject::Page(thread) = s {
                    for talk in crate::threads::talks(cx, tenant, *thread).await? {
                        listing.extend(u64::try_from(talk).ok().map(Subject::Page));
                    }
                }
            }
            for talk in listing {
                if !subjects.contains(&talk) {
                    subjects.push(talk);
                }
            }
            crate::purges::bump(cx, tenant, &subjects).await?;
            tags.extend(tags_of(&subjects));
        }
        Target::Namespace(n) => {
            tags.push(Tag::Ns(*n));
            tags.push(Tag::Tenant(tenant.to_owned()));
            coarse(cx, tenant, restriction_changed).await?;
        }
        Target::Tenant(t) => {
            tags.push(Tag::Tenant(t.clone()));
            if t.as_str() != tenant {
                tags.push(Tag::Tenant(tenant.to_owned()));
            }
            bump_epoch(cx, tenant).await?;
        }
        Target::Graph(g) => {
            tags.push(Tag::Graph(g.clone()));
            tags.push(Tag::Tenant(tenant.to_owned()));
            coarse(cx, tenant, restriction_changed).await?;
        }
        Target::Set(id) => {
            tags.push(Tag::Set(id.to_string()));
            // A set whose restriction is as it was changed its members only: those added
            // or removed are bumped and tagged where the members are written
            // (crate::actors), and no other member's answer changed, so none is tagged
            // here (03 §9.6: a set's purges are exact).
            if restriction_changed {
                let members = cx
                    .query(
                        "SELECT kind, id FROM view.set_member WHERE tenant = $1 AND set_id = $2",
                        &[&tenant, &i64::try_from(*id).map_err(|e| e.to_string())?],
                    )
                    .await
                    .map_err(|e| sql(&e))?;
                let subjects: Vec<Subject> = members
                    .iter()
                    .filter_map(|m| member_subject(&m.get::<_, String>(0), m.get(1)))
                    .collect();
                crate::purges::bump(cx, tenant, &subjects).await?;
                tags.extend(tags_of(&subjects));
                // The update stream holds the public form of each member, which the
                // set's restriction has just changed (09 §9.7; 0118 §8).
                let ids: Vec<&str> = subjects
                    .iter()
                    .filter_map(|s| match s {
                        Subject::Entity(id) => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                crate::rdf_work::queue(cx, tenant, &ids).await?;
            }
        }
        Target::Statement(guid) => {
            tags.push(Tag::Statement(guid.clone()));
            if let Some(entity) = crate::generation::statement_entity(guid) {
                let subjects = [Subject::Entity(entity)];
                crate::purges::bump(cx, tenant, &subjects).await?;
                tags.extend(tags_of(&subjects));
            }
        }
        Target::Property(property) => {
            tags.push(Tag::Property(property.clone()));
            crate::generation::bump_users_of(cx, tenant, property).await?;
            tags.push(Tag::Tenant(tenant.to_owned()));
        }
        Target::Blob(takedown) => tags.push(Tag::Takedown(*takedown)),
    }
    queue_acl_purges(cx, tenant, &tags, record).await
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

/// A page's tag (03 §10.5), from its ID as the views hold it.
pub(crate) fn page_tag(page: i64) -> Result<Tag, String> {
    Ok(Tag::Page(u64::try_from(page).map_err(|e| e.to_string())?))
}

/// What a restriction on a namespace or on a graph does in place of reaching each thing
/// under it: the tenant's visibility epoch moves (03 §9.6) and, where the `read`
/// restriction changed, the update stream begins a new epoch, with no entity queued (09
/// §9.7; 0118 A11).
async fn coarse(cx: &PgCx, tenant: &str, restriction_changed: bool) -> Result<(), String> {
    bump_epoch(cx, tenant).await?;
    if restriction_changed {
        crate::rdf_work::refill(cx, tenant).await?;
    }
    Ok(())
}

async fn bump_epoch(cx: &PgCx, tenant: &str) -> Result<(), String> {
    cx.execute(
        "INSERT INTO ops.visibility_epoch (tenant, epoch) VALUES ($1, 1)
         ON CONFLICT (tenant) DO UPDATE SET epoch = ops.visibility_epoch.epoch + 1",
        &[&tenant],
    )
    .await
    .map_err(|e| sql(&e))?;
    Ok(())
}

/// Applies a page ACL; returns the rows changed, and the talk page whose deletion changed
/// with it, if any.
async fn page(
    cx: &PgCx,
    tenant: &str,
    id: u64,
    acl: Option<&Acl>,
) -> Result<(u64, Option<i64>), String> {
    let page = i64::try_from(id).map_err(|e| e.to_string())?;
    let mut rows = reserve(cx, tenant, page, acl).await?;
    let deleted = acl.is_some_and(deletes);
    rows += cx
        .execute(
            "UPDATE view.page SET deleted = $3 WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &page, &deleted],
        )
        .await
        .map_err(|e| sql(&e))?;
    // The talk page goes with it, or comes back unless its own ACL deletes it.
    let talk = cx
        .query_opt(
            "SELECT page_id FROM view.talk_page WHERE tenant = $1 AND target_kind = 1 AND target_id = $2",
            &[&tenant, &id.to_string()],
        )
        .await
        .map_err(|e| sql(&e))?
        .map(|r| r.get::<_, i64>(0))
        .filter(|t| *t != page);
    if let Some(t) = talk {
        let talk_deleted = if deleted {
            acl.is_some_and(|a| a.talk)
        } else {
            let own = crate::acl_read::current(
                cx,
                tenant,
                &[Target::Page(u64::try_from(t).map_err(|e| e.to_string())?)],
            )
            .await?;
            own.iter().any(deletes)
        };
        if deleted && !talk_deleted {
            return Ok((rows, None));
        }
        let changed = cx
            .query_opt(
                "UPDATE view.page SET deleted = $3
                  WHERE tenant = $1 AND page_id = $2 AND deleted IS DISTINCT FROM $3
                 RETURNING page_id",
                &[&tenant, &t, &talk_deleted],
            )
            .await
            .map_err(|e| sql(&e))?;
        if changed.is_some() {
            rows += 1;
            return Ok((rows, Some(t)));
        }
    }
    Ok((rows, None))
}

/// Holds or frees a reserved title (09 §4.8). A row that already exists, the page itself
/// once created, is left alone; one that no revision has filled is freed when the ACL no
/// longer reserves it.
async fn reserve(cx: &PgCx, tenant: &str, page: i64, acl: Option<&Acl>) -> Result<u64, String> {
    match acl.and_then(|a| a.reserved.as_ref()) {
        Some(r) => {
            let ns = i32::try_from(r.namespace).map_err(|e| e.to_string())?;
            cx.execute(
                concat!(
                    "INSERT INTO view.page (tenant, page_id, ns, title, content_model, reserved, random)
                 VALUES ($1, $2, $3, $4, '', true, ",
                    crate::page_random_sql!(),
                    ")
                 ON CONFLICT DO NOTHING"
                ),
                &[&tenant, &page, &ns, &r.title],
            )
            .await
            .map_err(|e| sql(&e))
        }
        None => cx
            .execute(
                "DELETE FROM view.page
                 WHERE tenant = $1 AND page_id = $2 AND reserved AND latest_offset IS NULL",
                &[&tenant, &page],
            )
            .await
            .map_err(|e| sql(&e)),
    }
}
