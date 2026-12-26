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
        }
    }
}

/// Queues `tags` on `tenant` for the purge consumers (the purge hook and L1; 03 §9.6
/// steps 2 and 3), each once, as the purge the record at `cause` (its partition and
/// offset) made, or a reader's with no record.
///
/// This is the only statement that writes the queue, so that it holds nothing but what
/// the one type wrote: implements 0127 §2 (A9).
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
