//! The purge queue's one writer (03 §9.6 steps 2 and 3, §10.5; 0127 §2).
//!
//! Every row of `ops.purge` is a [`Tag`], written by [`queue`]. What restricts, erases or
//! purges a subject queues the tags [`Subject::tags`] gives, which are the tags every
//! response about the subject carries, so that no answer about it is carried under a tag
//! its purge left out. What restricts an enclosing target (a namespace, a graph, a set,
//! the tenant), or one that no response is about (an actor, a statement, a property, a
//! takedown), queues that target's own tag.

use scatter_log_postgres::PgClient;
use triplespace_cache_control::{Subject, Tag};

use crate::backend::PgCx;
use crate::common::describe;

/// Why a tag is queued: the `reason` of its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A `read` restriction written, changed or retired (03 §9.6).
    Acl,
    /// An erasure.
    Erase,
    /// A reader's `action=purge`, which no record caused (0057 A11).
    Purge,
    /// A dump found withdrawn (09 §9.7; 0118 A28).
    Withdraw,
    /// A setting that decides what every answer of a wiki says, as the hosts its items may
    /// link to do (06 §4.4; 0026 A18).
    Setting,
    /// A page moved, which the entities that link to it name by its title (06 §4.6; 0038
    /// A20).
    Move,
}

impl Reason {
    /// The reason as the queue holds it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acl => "acl",
            Self::Erase => "erase",
            Self::Purge => "purge",
            Self::Withdraw => "withdraw",
            Self::Setting => "setting",
            Self::Move => "move",
        }
    }
}

/// Reaches the answers that say an interface message of `tenant`'s that was taken from its
/// readers or given back (03 §9.6; 0126 A68, A76), which carry their wiki's tag alone:
/// queues that tag, and where `tenant` is the instance's primary wiki, whose messages are
/// every wiki's, each other wiki's as its own, and moves that wiki's L0 epoch, under which
/// its L1 keeps the posts it drew. The tenant's own epoch is the caller's to move.
///
/// # Errors
///
/// The database's.
pub(crate) async fn message(
    cx: &PgCx,
    tenant: &str,
    reason: Reason,
    cause: (u64, u64),
) -> Result<(), String> {
    let tag = |slug: &str| [Tag::Tenant(slug.to_owned())];
    queue(cx, tenant, &tag(tenant), reason, Some(cause)).await?;
    let others = crate::tenants::sharing_messages_of(cx.conn(), tenant)
        .await
        .map_err(|e| describe(&e))?;
    for other in &others {
        crate::common::bump_l0_epoch(cx, other).await?;
        queue(cx, other, &tag(other), reason, Some(cause)).await?;
    }
    Ok(())
}

/// Queues `tags` on `tenant` for the purge consumers (the purge hook and L1; 03 §9.6
/// steps 2 and 3), each once, as the purge the record at `cause` (its partition and
/// offset) made, or a reader's with no record.
///
/// This is the only statement that writes the queue, so that it holds nothing but what
/// the one type wrote: implements 0127 §2 (A15).
///
/// # Errors
///
/// The database's.
pub async fn queue<C: PgClient>(
    cx: &C,
    tenant: &str,
    tags: &[Tag],
    reason: Reason,
    cause: Option<(u64, u64)>,
) -> Result<(), String> {
    let cause = match cause {
        Some((partition, offset)) => Some((
            scatter_log_postgres::ids::partition_to_db(partition),
            i64::try_from(offset).map_err(|e| e.to_string())?,
        )),
        None => None,
    };
    let mut seen: Vec<&Tag> = Vec::with_capacity(tags.len());
    for tag in tags {
        if seen.contains(&tag) {
            continue;
        }
        seen.push(tag);
        cx.execute(
            "INSERT INTO ops.purge (tenant, tag, reason, partition, \"offset\")
             VALUES ($1, $2, $3, $4, $5)",
            &[
                &tenant,
                &tag.to_string(),
                &reason.as_str(),
                &cause.map(|c| c.0),
                &cause.map(|c| c.1),
            ],
        )
        .await
        .map_err(|e| describe(&e))?;
    }
    Ok(())
}

/// Deletes the rows of the queue queued more than `age` ago that every consumer in
/// `consumers` has passed (0126 A29, A34), and answers how many. A consumer is a row of
/// `ops.purge_hook`, named by its `url`: the hook's URL, or L1's name. One with no row
/// has read nothing and begins at the queue's end, so it holds nothing back; with no
/// consumer at all the age alone decides.
///
/// A tag can name what an erasure took, as a file's does by its hash, so the queue is
/// not left to keep it (0126 §2, A34).
///
/// # Errors
///
/// The database's.
pub async fn prune<C: PgClient>(
    cx: &C,
    age: std::time::Duration,
    consumers: &[String],
) -> Result<u64, String> {
    let seconds = i64::try_from(age.as_secs()).map_err(|e| e.to_string())?;
    cx.execute(
        "DELETE FROM ops.purge
         WHERE at < now() - make_interval(secs => $1::bigint::double precision)
           AND id <= coalesce(
                 (SELECT min(position) FROM ops.purge_hook WHERE url = ANY($2)),
                 9223372036854775807)",
        &[&seconds, &consumers],
    )
    .await
    .map_err(|e| describe(&e))
}

/// Queues the tag of each dump of `tenant` among `names`, which were found withdrawn,
/// that has not been queued before (09 §9.7; 0118 A28): a proxy that kept a file of the
/// dump under its long life drops it. Returns the dumps queued. The record that a dump's
/// tag was queued is written after the tag, so a failure between the two queues it once
/// more and never leaves it out.
///
/// # Errors
///
/// The database's.
pub async fn withdraw_dumps<C: PgClient>(
    cx: &C,
    tenant: &str,
    names: &[String],
) -> Result<Vec<String>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let done: Vec<String> = cx
        .query(
            "SELECT name FROM ops.dump_withdrawn WHERE tenant = $1 AND name = ANY($2)",
            &[&tenant, &names],
        )
        .await
        .map_err(|e| describe(&e))?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut queued = Vec::new();
    for name in names.iter().filter(|n| !done.contains(n)) {
        let tag = Tag::Dump {
            tenant: tenant.to_owned(),
            name: name.clone(),
        };
        // 0118 §8 (A28)
        queue(cx, tenant, &[tag], Reason::Withdraw, None).await?;
        cx.execute(
            "INSERT INTO ops.dump_withdrawn (tenant, name) VALUES ($1, $2)
             ON CONFLICT (tenant, name) DO NOTHING",
            &[&tenant, name],
        )
        .await
        .map_err(|e| describe(&e))?;
        queued.push(name.clone());
    }
    Ok(queued)
}

/// The subjects a record's restriction or erasure reaches: the record; the page or the
/// entity it was written to, whose answers show it; and, for an upload's record that
/// still names its bytes, the file version, whose media answers carry the tags of the
/// bytes and of the file (12 §4.4; 0039 A24).
///
/// # Errors
///
/// The database's.
pub(crate) async fn subjects_of_record<C: PgClient>(
    cx: &C,
    tenant: &str,
    partition: u64,
    offset: u64,
) -> Result<Vec<Subject>, String> {
    let p = scatter_log_postgres::ids::partition_to_db(partition);
    let o = i64::try_from(offset).map_err(|e| e.to_string())?;
    let mut out = vec![Subject::Record { partition, offset }];
    let written_to = cx
        .query_opt(
            "SELECT target_kind, target_id FROM view.activity
              WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
            &[&tenant, &p, &o],
        )
        .await
        .map_err(|e| describe(&e))?
        .map(|r| (r.get::<_, Option<i16>>(0), r.get::<_, Option<String>>(1)));
    match written_to {
        Some((Some(crate::common::target_kind::ENTITY), Some(id))) => {
            out.push(Subject::Entity(id));
        }
        Some((Some(crate::common::target_kind::PAGE), Some(id))) => {
            out.extend(id.parse::<u64>().ok().map(Subject::Page));
        }
        _ => {}
    }
    // A file version has no activity row (0039 A21), and its page is its subject: the
    // page's answers, `prop=imageinfo` among them, show the version (0039 A24).
    let version = cx
        .query_opt(
            "SELECT tenant, page_id, sha256 FROM view.file_version
              WHERE partition = $1 AND \"offset\" = $2",
            &[&p, &o],
        )
        .await
        .map_err(|e| describe(&e))?
        .map(|r| {
            (
                r.get::<_, String>(0),
                r.get::<_, i64>(1),
                r.get::<_, Option<String>>(2),
            )
        });
    if let Some((tenant, page, sha256)) = version {
        let page = u64::try_from(page).map_err(|e| e.to_string())?;
        out.push(match sha256 {
            Some(sha256) => Subject::FileVersion {
                scope: crate::files::scope_of(&tenant).to_owned(),
                tenant,
                page,
                sha256,
                partition,
                offset,
            },
            None => Subject::Page(page),
        });
    }
    Ok(out)
}

/// Adds to `subjects` the pages whose answers show what the subjects among them hold,
/// under a tag of their own, so each is bumped and tagged as its subject is. Its callers
/// are the dispatch of an erasure ([`crate::erasure`]) and that of a hiding
/// ([`crate::hiding::dispatch`]), each for every subject its handlers reported:
///
/// - the talk pages that list each thread among them, or ever did: a record of a thread
///   is written to the thread, and the talk pages draw its posts in their own answers,
///   their histories among them (03 §9.10; 0019 A45; 0127 A7). A page that is no thread
///   adds none;
/// - the page each entity among them is filed under: an answer about that page, as a
///   comparison of two of its revisions is, shows the entity's change sets and carries
///   the page's tag and not the entity's (03 §10.5; 0127 A13). An entity with no row,
///   or no page, adds none, so an erasure calls this before it takes an entity's row.
///
/// # Errors
///
/// The database's.
pub(crate) async fn listed(
    cx: &PgCx,
    tenant: &str,
    subjects: &mut Vec<Subject>,
) -> Result<(), String> {
    let mut listing = Vec::new();
    for s in subjects.iter() {
        match s {
            Subject::Page(thread) => {
                for talk in crate::threads::talks(cx, tenant, *thread).await? {
                    listing.extend(u64::try_from(talk).ok().map(Subject::Page));
                }
            }
            Subject::Entity(id) => {
                let page: Option<i64> = cx
                    .query_opt(
                        "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2",
                        &[&tenant, id],
                    )
                    .await
                    .map_err(|e| describe(&e))?
                    .and_then(|r| r.get(0));
                listing.extend(page.and_then(|p| u64::try_from(p).ok()).map(Subject::Page));
            }
            Subject::Record { .. } | Subject::FileVersion { .. } => {}
        }
    }
    for page in listing {
        if !subjects.contains(&page) {
            subjects.push(page);
        }
    }
    Ok(())
}

/// Adds to `subjects` what the pages among them enclose (09 §4.4), for a `read`
/// restriction written on a page or on a set that holds one: the page's subpages, where
/// its namespace has them, and the threads whose home the page is. The restriction hides
/// each with the page, and each one's answers carry its own tag and not the page's, so
/// each is bumped and tagged as the page is (03 §10.5; 0127 A14). Its callers are what a
/// restriction on a page or a set makes stale (`crate::moderation`) and the members a
/// set took or gave up ([`crate::hiding::dispatch`]); a restriction on a record or an
/// erasure, which reach one page and nothing it encloses, do not call it. What is gone and
/// was under one of them is among what it encloses ([`crate::gone`]): an answer that
/// shows a record of it carries its tag.
///
/// # Errors
///
/// The database's.
pub(crate) async fn enclosed(
    cx: &PgCx,
    tenant: &str,
    subjects: &mut Vec<Subject>,
) -> Result<(), String> {
    let pages: Vec<u64> = subjects
        .iter()
        .filter_map(|s| match s {
            Subject::Page(p) => Some(*p),
            _ => None,
        })
        .collect();
    if pages.is_empty() {
        return Ok(());
    }
    let mut found: Vec<u64> = crate::acl_read::subpages(cx, tenant, pages.iter().copied())
        .await?
        .into_iter()
        .map(|(_, sub)| sub)
        .collect();
    let mut homes: Vec<i64> = pages
        .iter()
        .chain(&found)
        .filter_map(|p| i64::try_from(*p).ok())
        .collect();
    // A talk page that has no title may be home to threads still (0126 A85).
    for (page, _) in crate::gone::under(cx, tenant, &homes, &homes, &[]).await? {
        homes.extend(i64::try_from(page).ok());
        found.push(page);
    }
    let threads = cx
        .query(
            "SELECT page_id FROM view.thread WHERE tenant = $1 AND talk_page_id = ANY($2)",
            &[&tenant, &homes],
        )
        .await
        .map_err(|e| describe(&e))?;
    found.extend(
        threads
            .iter()
            .filter_map(|r| u64::try_from(r.get::<_, i64>(0)).ok()),
    );
    for page in found.into_iter().map(Subject::Page) {
        if !subjects.contains(&page) {
            subjects.push(page);
        }
    }
    Ok(())
}

/// Bumps the generation of the entities and pages among `subjects`, a file version's
/// page with them, so that no cache key for their old form is reachable (03 §9.4).
///
/// # Errors
///
/// The database's.
pub(crate) async fn bump(cx: &PgCx, tenant: &str, subjects: &[Subject]) -> Result<(), String> {
    let (mut entities, mut pages) = (Vec::new(), Vec::new());
    for s in subjects {
        match s {
            Subject::Entity(id) => entities.push(id.clone()),
            Subject::Page(page) | Subject::FileVersion { page, .. } => {
                pages.push(i64::try_from(*page).map_err(|e| e.to_string())?);
            }
            Subject::Record { .. } => {}
        }
    }
    crate::generation::bump(cx, tenant, &entities, &pages).await?;
    Ok(())
}
