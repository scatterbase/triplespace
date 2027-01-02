//! Records as the activity projection wrote them: `view.activity` and `view.partition`.
//!
//! **A revision ID is resolved by [`revisions`]**, the one statement that reads the rows a
//! revision ID names; [`page_of_revid`] and [`target_of_revid`] choose among them. What a
//! row names is not thereby the viewer's to read: each function here returns the row's own
//! columns, and the caller decides the target's chain before it tells any of them (09
//! §5.3). The lists of rows a viewer may read are the feed's ([`crate::feed`]).

use std::collections::HashSet;

use scatter_log_postgres::PgClient;
use scatter_log_postgres::ids::{partition_from_db, partition_to_db};
use scatter_log_postgres::reads::Slice;
use serde_json::Value;
use tokio_postgres::Error;

use crate::common::{PartitionInfo, Partitions, attested, describe, partition_info, target_kind};
use crate::erasure;

fn db(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn un(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// One record a revision ID or a log ID names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// Its partition.
    pub partition: u64,
    /// Its offset.
    pub offset: u64,
    /// The graph it is in: its partition's name.
    pub source: String,
    /// What it is about: [`target_kind`].
    pub target_kind: Option<i16>,
    /// The page ID, entity ID or actor key it is about.
    pub target_id: Option<String>,
    /// Its visibility bits (0023 §5).
    pub visibility: i16,
    /// The log type of a log event.
    pub log_type: Option<String>,
}

fn named_of(r: &tokio_postgres::Row) -> Named {
    Named {
        partition: partition_from_db(r.get(0)),
        offset: un(r.get(1)),
        source: r.get(2),
        target_kind: r.get(3),
        target_id: r.get(4),
        visibility: r.get(5),
        log_type: r.get(6),
    }
}

/// The columns [`named_of`] reads, in its order.
macro_rules! named_columns {
    () => {
        "partition, \"offset\", source, target_kind, target_id, visibility, log_type"
    };
}

/// The records of the tenant with a revision ID, the newest first. A revision ID is the
/// tenant's own counter, so there is one, but for a record a mirror's partition wrote
/// under the same number.
///
/// # Errors
///
/// The database's.
pub async fn revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Vec<Named>, Error> {
    Ok(client
        .query(
            concat!(
                "SELECT ",
                named_columns!(),
                " FROM view.activity WHERE tenant = $1 AND revid = $2 ORDER BY \"offset\" DESC"
            ),
            &[&tenant, &db(revid)],
        )
        .await?
        .iter()
        .map(named_of)
        .collect())
}

/// The record of a page that a revision ID names: its offset and the page's ID.
///
/// # Errors
///
/// The database's.
pub async fn page_of_revid<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Option<(u64, Option<u64>)>, Error> {
    Ok(revisions(client, tenant, revid)
        .await?
        .into_iter()
        .find(|r| r.target_kind == Some(target_kind::PAGE))
        .map(|r| (r.offset, r.target_id.and_then(|id| id.parse().ok()))))
}

/// The entity or page a revision ID of the tenant's own graphs names: the kind
/// ([`target_kind`]) and the ID.
///
/// # Errors
///
/// The database's.
pub async fn target_of_revid<C: PgClient>(
    client: &C,
    tenant: &str,
    revid: u64,
) -> Result<Option<(Option<i16>, Option<String>)>, Error> {
    Ok(revisions(client, tenant, revid)
        .await?
        .into_iter()
        .find(|r| {
            matches!(r.source.as_str(), "local" | "pages")
                && matches!(r.target_kind, Some(target_kind::ENTITY | target_kind::PAGE))
        })
        .map(|r| (r.target_kind, r.target_id)))
}

/// The newest record of the tenant with a log ID.
///
/// # Errors
///
/// The database's.
pub async fn event<C: PgClient>(
    client: &C,
    tenant: &str,
    logid: u64,
) -> Result<Option<Named>, Error> {
    let row = client
        .query_opt(
            concat!(
                "SELECT ",
                named_columns!(),
                " FROM view.activity
                 WHERE tenant = $1 AND logid = $2 ORDER BY \"offset\" DESC LIMIT 1"
            ),
            &[&tenant, &db(logid)],
        )
        .await?;
    Ok(row.as_ref().map(named_of))
}

/// The page a record is about, when it is about a page.
///
/// # Errors
///
/// The database's.
pub async fn page_of_record<C: PgClient>(
    client: &C,
    partition: u64,
    offset: u64,
) -> Result<Option<u64>, Error> {
    let row = client
        .query_opt(
            "SELECT target_id FROM view.activity
             WHERE partition = $1 AND \"offset\" = $2 AND target_kind = $3",
            &[&partition_to_db(partition), &db(offset), &target_kind::PAGE],
        )
        .await?;
    Ok(row.and_then(|r| r.get::<_, Option<String>>(0)?.parse::<u64>().ok()))
}

/// The page or the entity a record of the tenant was written to, or for the event of a
/// revision deletion or of an erasure what its record was (`params.of`), as the subject its
/// answers are about: an answer that shows the record carries that subject's tag beside
/// the record's, so that what restricts the page or the entity reaches it (03 §10.5; 0127
/// A14). `None` for a record that was written to neither.
///
/// # Errors
///
/// The database's.
pub async fn written_to<C: PgClient>(
    client: &C,
    tenant: &str,
    partition: u64,
    offset: u64,
) -> Result<Option<triplespace_cache_control::Subject>, Error> {
    use triplespace_cache_control::Subject;
    let row = client
        .query_opt(
            "SELECT CASE WHEN target_kind = $4 THEN (params->'of'->>'kind')::smallint
                         ELSE target_kind END,
                    CASE WHEN target_kind = $4 THEN params->'of'->>'id' ELSE target_id END
             FROM view.activity
             WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
            &[
                &tenant,
                &partition_to_db(partition),
                &db(offset),
                &target_kind::RECORD,
            ],
        )
        .await?;
    Ok(row.and_then(|r| {
        let id = r.get::<_, Option<String>>(1)?;
        match r.get::<_, Option<i16>>(0)? {
            target_kind::ENTITY => Some(Subject::Entity(id)),
            target_kind::PAGE => id.parse().ok().map(Subject::Page),
            _ => None,
        }
    }))
}

/// The activity row of one record, for the parts a diff of it does not hold.
#[derive(Debug, Clone)]
pub struct Facts {
    /// The graph it is in.
    pub source: String,
    /// The kind of change.
    pub kind: String,
    /// What it is about.
    pub target_id: Option<String>,
    /// Its revision ID.
    pub revid: Option<i64>,
    /// The size after it.
    pub size: Option<i32>,
    /// The change in size.
    pub delta: Option<i32>,
    /// Its summary of changes.
    pub changes: Option<Value>,
    /// The job that wrote it.
    pub job: Option<i64>,
}

/// The activity row of a record, the tenant's before the instance's.
///
/// # Errors
///
/// The database's.
pub async fn facts<C: PgClient>(
    client: &C,
    tenant: &str,
    partition: u64,
    offset: u64,
) -> Result<Option<Facts>, Error> {
    let row = client
        .query_opt(
            "SELECT source, kind, target_id, revid, size, delta, changes, job_id
             FROM view.activity WHERE tenant IN ($1, '') AND partition = $2 AND \"offset\" = $3
             ORDER BY (tenant = $1) DESC LIMIT 1",
            &[&tenant, &partition_to_db(partition), &db(offset)],
        )
        .await?;
    Ok(row.map(|r| Facts {
        source: r.get(0),
        kind: r.get(1),
        target_id: r.get(2),
        revid: r.get(3),
        size: r.get(4),
        delta: r.get(5),
        changes: r.get(6),
        job: r.get(7),
    }))
}

/// A partition, if it is the tenant's or the instance's.
///
/// # Errors
///
/// The database's.
pub async fn partition_here<C: PgClient>(
    client: &C,
    tenant: &str,
    partition: u64,
) -> Result<Option<PartitionInfo>, Error> {
    let row = client
        .query_opt(
            "SELECT tenant, name FROM view.partition WHERE partition = $1 AND tenant IN ($2, '')",
            &[&partition_to_db(partition), &tenant],
        )
        .await?;
    Ok(row.map(|r| PartitionInfo {
        tenant: r.get(0),
        name: r.get(1),
    }))
}

/// One revision of a page or an entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRevision {
    /// Its revision ID.
    pub revid: u64,
    /// Its record's partition.
    pub partition: u64,
    /// Its record's offset.
    pub offset: u64,
    /// The graph the record is in.
    pub source: String,
    /// When, µs since the epoch.
    pub time: u64,
}

/// A page's revisions, oldest first: every record of the page with a revision ID. A
/// write's read of its target.
pub async fn page_revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Vec<TargetRevision>, Error> {
    target_revisions(client, tenant, target_kind::PAGE, &page_id.to_string()).await
}

/// The revisions a tenant's own records made of an entity, oldest first, so not those of a
/// mirror it has the entity from. A write's read of its target.
pub async fn entity_revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    id: &str,
) -> Result<Vec<TargetRevision>, Error> {
    target_revisions(client, tenant, target_kind::ENTITY, id).await
}

/// A talk page's revisions, oldest first: those of the threads attached to it that are not
/// deleted themselves (16 §6.1), as `prop=revisions` and `prop=deletedrevisions` list them.
/// A write's read of its target.
///
/// # Errors
///
/// The database's.
pub async fn talk_revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    talk: u64,
) -> Result<Vec<TargetRevision>, Error> {
    Ok(client
        .query(
            "SELECT a.revid, a.partition, a.\"offset\", a.source,
                    (EXTRACT(EPOCH FROM a.time) * 1000000)::bigint
             FROM view.activity a
             WHERE a.tenant = $1 AND a.target_kind = $2 AND a.revid IS NOT NULL
               AND a.target_id IN (
                 SELECT t.thread_id::text FROM view.thread_attachment t
                 JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.thread_id
                 WHERE t.tenant = $1 AND t.talk_page_id = $3 AND NOT p.deleted)
             ORDER BY a.\"offset\"",
            &[&tenant, &target_kind::PAGE, &db(talk)],
        )
        .await?
        .iter()
        .map(target_revision)
        .collect())
}

fn target_revision(r: &tokio_postgres::Row) -> TargetRevision {
    TargetRevision {
        revid: un(r.get(0)),
        partition: partition_from_db(r.get(1)),
        offset: un(r.get(2)),
        source: r.get(3),
        time: un(r.get(4)),
    }
}

async fn target_revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: i16,
    target_id: &str,
) -> Result<Vec<TargetRevision>, Error> {
    Ok(client
        .query(
            "SELECT revid, partition, \"offset\", source,
                    (EXTRACT(EPOCH FROM time) * 1000000)::bigint
             FROM view.activity
             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3 AND revid IS NOT NULL
             ORDER BY \"offset\"",
            &[&tenant, &kind, &target_id],
        )
        .await?
        .iter()
        .map(target_revision)
        .collect())
}

/// A page's latest revision ID, at or before `upto` when given.
///
/// # Errors
///
/// The database's.
pub async fn latest_page_revid<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
    upto: Option<u64>,
) -> Result<Option<u64>, Error> {
    let revid: Option<i64> = client
        .query_one(
            "SELECT max(revid) FROM view.activity
             WHERE tenant = $1 AND target_kind = 2 AND target_id = $2 AND revid IS NOT NULL
               AND ($3::bigint IS NULL OR revid <= $3)",
            &[
                &tenant,
                &page_id.to_string(),
                &upto.and_then(|u| i64::try_from(u).ok()),
            ],
        )
        .await?
        .get(0);
    Ok(revid.and_then(|r| u64::try_from(r).ok()))
}

/// The offset of the record of a page that `actor` names as its base by a time (µs): the
/// latest at or before it in the tenant's `pages`, where a page's edits, moves and uploads
/// are. What protects, deletes or restores it is in the tenant's `log`, whose offsets are
/// not to be compared with these.
///
/// A time is shown to the second, so a whole second names every record in it, or a base
/// would come out as the revision before the one that was read. That holds once the second
/// is over by the database's clock. Until then somebody may write into it after the page was
/// read, for as long as it takes the clock to reach a log that is ahead of it (03 §2.1), so
/// it names the first of its records and what `actor` itself wrote next: another's edit
/// after that is a conflict, and is not written over (0013 A137).
///
/// # Errors
///
/// The database's.
pub async fn page_offset_at<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
    at: u64,
    actor: Option<&str>,
) -> Result<Option<u64>, Error> {
    let pages = scatter_log_postgres::registry::join("p", "a.partition");
    if at.is_multiple_of(1_000_000) {
        let within = client
            .query(
                &format!(
                    "SELECT a.\"offset\", a.actor_key IS NOT DISTINCT FROM $4,
                            clock_timestamp() >= $3::timestamptz + interval '1 second'
                       FROM view.activity a {pages}
                      WHERE a.tenant = $1 AND a.target_kind = 2 AND a.target_id = $2
                        AND p.name = 'pages'
                        AND a.time >= $3 AND a.time < $3::timestamptz + interval '1 second'
                      ORDER BY a.\"offset\""
                ),
                &[
                    &tenant,
                    &page_id.to_string(),
                    &crate::common::time_of(at),
                    &actor,
                ],
            )
            .await?;
        let named = within
            .iter()
            .enumerate()
            .take_while(|(i, r)| *i == 0 || r.get(1) || r.get(2))
            .last();
        if let Some((_, r)) = named {
            return Ok(Some(un(r.get(0))));
        }
    }
    let row = client
        .query_opt(
            &format!(
                "SELECT a.\"offset\" FROM view.activity a {pages}
                  WHERE a.tenant = $1 AND a.target_kind = 2 AND a.target_id = $2
                    AND p.name = 'pages' AND a.time <= $3
                  ORDER BY a.time DESC, a.\"offset\" DESC LIMIT 1"
            ),
            &[&tenant, &page_id.to_string(), &crate::common::time_of(at)],
        )
        .await?;
    Ok(row.map(|r| un(r.get(0))))
}

/// Those of some records, given as parallel partition and offset columns, that are
/// withheld: a part hidden (0023 §5) or erased.
///
/// # Errors
///
/// The database's.
pub async fn withheld_among<C: PgClient>(
    client: &C,
    partitions: &[i64],
    offsets: &[i64],
) -> Result<HashSet<(i64, i64)>, Error> {
    Ok(client
        .query(
            "SELECT a.partition, a.\"offset\" FROM view.activity a
             JOIN unnest($1::bigint[], $2::bigint[]) AS k(p, o)
               ON a.partition = k.p AND a.\"offset\" = k.o
             WHERE a.visibility <> 0 OR a.kind = 'erased'",
            &[&partitions, &offsets],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// What a record's row says of who acted and how.
#[derive(Debug, Clone)]
pub struct Act {
    /// Its partition, as stored.
    pub partition: i64,
    /// Its offset.
    pub offset: i64,
    /// Who acted.
    pub actor: Option<String>,
    /// The event's parameters.
    pub params: Option<Value>,
    /// Its revision ID.
    pub revid: Option<i64>,
}

/// The rows of some of the tenant's records, given as parallel partition and offset
/// columns. For records the caller holds already: an inbox's.
///
/// # Errors
///
/// The database's.
pub async fn acts<C: PgClient>(
    client: &C,
    tenant: &str,
    partitions: &[i64],
    offsets: &[i64],
) -> Result<Vec<Act>, Error> {
    Ok(client
        .query(
            "SELECT a.partition, a.\"offset\", a.actor_key, a.params, a.revid
             FROM view.activity a
             JOIN unnest($2::bigint[], $3::bigint[]) AS k(p, o)
               ON a.partition = k.p AND a.\"offset\" = k.o
             WHERE a.tenant = $1",
            &[&tenant, &partitions, &offsets],
        )
        .await?
        .iter()
        .map(|r| Act {
            partition: r.get(0),
            offset: r.get(1),
            actor: r.get(2),
            params: r.get(3),
            revid: r.get(4),
        })
        .collect())
}

/// Whether every change set in a partition is an adoption: its operation is `adopt` (a
/// `--current-only` record) or an adoption job wrote it, since a revision adopted with
/// its history shows the source's summary and names no operation (0035 A12). The write
/// path projects inline, so the activity rows are current for what this instance wrote.
///
/// A change set whose attestation was erased names no job any more, and is not held
/// against the partition: an erasure of an adopted entity takes all its parts, and the
/// adoption is run again after one (0035 A17).
///
/// # Errors
///
/// The database's.
pub async fn only_adoptions<C: PgClient>(client: &C, partition: u64) -> Result<bool, Error> {
    Ok(client
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM view.activity a WHERE a.partition = $1 AND a.kind IN ('edit', 'erased')
                                AND a.visibility & 64 = 0
                                AND a.summary_op IS DISTINCT FROM 'adopt'
                                AND NOT EXISTS (SELECT 1 FROM view.job j
                                                WHERE j.tenant = a.tenant AND j.job_id = a.job_id AND j.mode = 'adopt'))",
            &[&partition_to_db(partition)],
        )
        .await?
        .get(0))
}

/// The condition that makes an activity row `a` a Nuke target's (0047 §7), over `$2` (the
/// actor keys), `$3` (the tag), `$4` and `$5` (the window, µs). A record whose author is
/// hidden is no account's ([`AUTHOR`]).
const THEIRS: &str = "a.time >= to_timestamp($4::bigint / 1000000.0)
       AND a.time < to_timestamp($5::bigint / 1000000.0)
       AND (($3::text IS NULL AND a.actor_key = ANY($2) AND a.visibility & 4 = 0)
            OR ($3::text IS NOT NULL AND a.tags @> ARRAY[$3::text]))";

/// What a Nuke's target is: the actor keys it stands for, or a change tag, within a
/// window in µs since the epoch (0047 §7).
#[derive(Debug, Clone, Copy)]
pub struct Theirs<'a> {
    /// The actor keys, used when there is no tag.
    pub actors: &'a [String],
    /// The change tag.
    pub tag: Option<&'a str>,
    /// The window's start.
    pub from: i64,
    /// The window's end.
    pub until: i64,
}

/// The first (`newest` false) or the last record under each of the keys, by
/// `(partition, key)`: its offset and its author, `None` where that is hidden or erased.
///
/// # Errors
///
/// The database's.
pub async fn ends<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    partitions: &[i64],
    keys: &[String],
    newest: bool,
) -> Result<Vec<((i64, String), (i64, Option<String>))>, Error> {
    let order = if newest { "DESC" } else { "ASC" };
    Ok(client
        .query(
            &format!(
                "SELECT DISTINCT ON (a.partition, a.target_id)
                        a.partition, a.target_id, a.\"offset\", {AUTHOR}
                 FROM view.activity a
                 WHERE a.tenant = $1 AND a.kind IN ('edit', 'erased')
                   AND a.partition = ANY($2) AND a.target_id = ANY($3)
                 ORDER BY a.partition, a.target_id, a.\"offset\" {order}"
            ),
            &[&tenant, &partitions, &keys],
        )
        .await?
        .iter()
        .map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3))))
        .collect())
}

/// The subjects a Nuke's target edited: each key of the `local` or `pages` partition,
/// with its partition, the partition's name, how many of the records are theirs and the
/// first of them.
///
/// # Errors
///
/// The database's.
pub async fn touched<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    theirs: Theirs<'_>,
) -> Result<Vec<(i64, String, String, i64, i64)>, Error> {
    let p = scatter_log_postgres::registry::join("p", "a.partition");
    Ok(client
        .query(
            &format!(
                "SELECT a.partition, p.name, a.target_id, count(*)::bigint, min(a.\"offset\")
                 FROM view.activity a {p}
                 WHERE a.tenant = $1 AND a.kind = 'edit' AND a.target_id IS NOT NULL
                   AND ((a.target_kind = 1 AND p.name = 'local')
                        OR (a.target_kind = 2 AND p.name = 'pages'))
                   AND {THEIRS}
                 GROUP BY a.partition, p.name, a.target_id"
            ),
            &[
                &tenant,
                &theirs.actors,
                &theirs.tag,
                &theirs.from,
                &theirs.until,
            ],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect())
}

/// The target's posts in the given threads that are not erased, oldest first: each
/// record's partition and offset, its thread, and whether the post or its record is
/// hidden.
///
/// # Errors
///
/// The database's.
pub async fn posts_in<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    theirs: Theirs<'_>,
    threads: &[i64],
) -> Result<Vec<(i64, i64, i64, bool)>, Error> {
    Ok(client
        .query(
            &format!(
                "SELECT a.partition, a.\"offset\", po.thread_id,
                        (po.hidden <> 0 OR a.visibility <> 0)
                 FROM view.post po
                 JOIN view.activity a ON a.tenant = po.tenant AND a.revid = po.revid
                 WHERE po.tenant = $1 AND po.thread_id = ANY($6) AND NOT po.erased
                   AND {THEIRS}
                 ORDER BY a.\"offset\""
            ),
            &[
                &tenant,
                &theirs.actors,
                &theirs.tag,
                &theirs.from,
                &theirs.until,
                &threads,
            ],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect())
}

/// The target's edits to the given keys of `local` and `pages` that carry a comment, in
/// order: each record's partition and offset.
///
/// # Errors
///
/// The database's.
pub async fn commented<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    theirs: Theirs<'_>,
    keys: &[String],
) -> Result<Vec<(i64, i64)>, Error> {
    let p = scatter_log_postgres::registry::join("p", "a.partition");
    Ok(client
        .query(
            &format!(
                "SELECT a.partition, a.\"offset\"
                 FROM view.activity a {p}
                 WHERE a.tenant = $1 AND a.kind = 'edit' AND a.target_id = ANY($6)
                   AND p.name IN ('local', 'pages') AND coalesce(a.comment, '') <> ''
                   AND {THEIRS}
                 ORDER BY a.partition, a.\"offset\""
            ),
            &[
                &tenant,
                &theirs.actors,
                &theirs.tag,
                &theirs.from,
                &theirs.until,
                &keys,
            ],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// One record a job wrote, as a revert reads it.
#[derive(Debug, Clone)]
pub struct JobRecord {
    /// Its partition, in the database's form.
    pub partition: i64,
    /// Its offset.
    pub offset: i64,
    /// The activity row's kind.
    pub kind: String,
    /// The partition's name.
    pub graph: String,
    /// The kind of its target.
    pub target_kind: Option<i16>,
    /// Its target's ID.
    pub target_id: Option<String>,
    /// Its log type and action, `type/action`.
    pub log: Option<String>,
}

/// The records a job wrote, the job's own records left out, newest first.
///
/// # Errors
///
/// The database's.
pub async fn job_records<C: tokio_postgres::GenericClient>(
    client: &C,
    tenant: &str,
    job_id: i64,
) -> Result<Vec<JobRecord>, Error> {
    let p = scatter_log_postgres::registry::join("p", "a.partition");
    Ok(client
        .query(
            &format!(
                "SELECT a.partition, a.\"offset\", a.kind, p.name, a.target_kind, a.target_id,
                        a.log_type || '/' || a.log_action
                 FROM view.activity a {p}
                 WHERE a.tenant = $1 AND a.job_id = $2 AND a.kind <> 'job'
                 ORDER BY a.time DESC, a.\"offset\" DESC"
            ),
            &[&tenant, &job_id],
        )
        .await?
        .iter()
        .map(|r| JobRecord {
            partition: r.get(0),
            offset: r.get(1),
            kind: r.get(2),
            graph: r.get(3),
            target_kind: r.get(4),
            target_id: r.get(5),
            log: r.get(6),
        })
        .collect())
}

/// Who wrote the record of an activity row `a`, as an act on an author's records takes it
/// (09 §6.7): nobody where the author is hidden on that record, by the user bit of
/// `visibility`, which a suppression of the author sets too, or is erased, which leaves no
/// key. To name the author of such a record, or to act on it as theirs, would tell whose
/// it is.
const AUTHOR: &str = "CASE WHEN a.visibility & 4 = 0 THEN a.actor_key END";

/// The rows of a subject's revisions before an offset (`$5`): what every read of them
/// shares.
const REVISIONS: &str = "FROM view.activity a
     WHERE a.tenant = $1 AND a.target_kind = $2 AND a.target_id = $3 AND a.partition = $4
       AND a.kind IN ('edit', 'erased') AND a.\"offset\" < $5";

/// A page or an entity under its key in a partition: what a rollback's reads of its
/// history share.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    /// The tenant.
    pub tenant: &'a str,
    /// The kind of target.
    pub kind: i16,
    /// The key.
    pub key: &'a str,
    /// The partition.
    pub partition: u64,
}

/// One revision of a subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectRevision {
    /// Its record's offset.
    pub offset: u64,
    /// Its revision ID.
    pub revid: Option<u64>,
    /// Who wrote it; `None` where that is hidden or erased.
    pub actor: Option<String>,
}

fn subject_revision(r: &tokio_postgres::Row) -> SubjectRevision {
    SubjectRevision {
        offset: un(r.get(0)),
        revid: r.get::<_, Option<i64>>(1).map(un),
        actor: r.get(2),
    }
}

/// A subject's revisions as the log has them, and not only as this view does.
///
/// A record's row is written after its transaction has committed (0083 A9), a moment later,
/// or as much later as the partition's composition stays stopped at a record that cannot be
/// applied (0083 A11). An act that asks who wrote a subject last, and writes over what it
/// finds, may not miss a revision that is in the log and not yet here. So the rows answer
/// for the records before the offset this view has read up to, and the log for those from
/// it on. Read under the partition's lock, in the unit of work that writes, nothing can be
/// added to either while the act goes on (0117 §1, A8).
#[derive(Debug)]
pub struct History<'a> {
    subject: Subject<'a>,
    /// This view has the rows of the records before this offset.
    composed: i64,
    /// The revisions from that offset on, oldest first.
    beyond: Vec<SubjectRevision>,
}

impl<'a> History<'a> {
    /// Reads how far this view has read the subject's partition, and from the log the
    /// subject's revisions beyond.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn read<C: PgClient>(client: &C, subject: Subject<'a>) -> Result<Self, String> {
        // In this order: what is composed in between is then read from the log, and is not
        // asked of the rows. A record beyond is not hidden: what hides one finds it by its
        // row, and an adopted one, whose source may have withheld its author, has its row
        // from the transaction that wrote it.
        let composed =
            triplespace_db::projection_state::applied(client, "activity", subject.partition)
                .await
                .map_err(|e| describe(&e))?;
        let beyond = scatter_log_postgres::log::read_by_key_from(
            client,
            subject.partition,
            subject.key,
            composed,
        )
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, record)| crate::activity::is_revision(record.header()))
        .map(|(offset, record)| SubjectRevision {
            offset,
            revid: record.header().revid,
            actor: attested(&record).actor,
        })
        .collect();
        Ok(Self {
            subject,
            composed: db(composed),
            beyond,
        })
    }

    /// The newest revision by none of those actors. One whose author is hidden or erased
    /// is nobody's, and so by none of them.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn newest<C: PgClient>(
        &self,
        client: &C,
        not_by: &[String],
    ) -> Result<Option<SubjectRevision>, String> {
        let theirs = |r: &SubjectRevision| r.actor.as_ref().is_some_and(|a| not_by.contains(a));
        if let Some(found) = self.beyond.iter().rev().find(|r| !theirs(r)) {
            return Ok(Some(found.clone()));
        }
        let Subject {
            tenant,
            kind,
            key,
            partition,
        } = self.subject;
        Ok(client
            .query_opt(
                &format!(
                    "SELECT a.\"offset\", a.revid, {AUTHOR} {REVISIONS}
                       AND ({AUTHOR} <> ALL($6)) IS NOT FALSE
                     ORDER BY a.\"offset\" DESC LIMIT 1"
                ),
                &[
                    &tenant,
                    &kind,
                    &key,
                    &partition_to_db(partition),
                    &self.composed,
                    &not_by,
                ],
            )
            .await
            .map_err(|e| describe(&e))?
            .as_ref()
            .map(subject_revision))
    }

    /// Holds the rows from an offset on, or all of them, as they are until the unit of work
    /// ends: what hides an author writes the author's row, and is then either seen by what
    /// is read next or waits.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn hold<C: PgClient>(&self, client: &C, offset: Option<u64>) -> Result<(), String> {
        let Subject {
            tenant,
            kind,
            key,
            partition,
        } = self.subject;
        client
            .query(
                &format!(
                    "SELECT 1 {REVISIONS} AND ($6::bigint IS NULL OR a.\"offset\" >= $6)
                     ORDER BY a.\"offset\" FOR SHARE OF a"
                ),
                &[
                    &tenant,
                    &kind,
                    &key,
                    &partition_to_db(partition),
                    &self.composed,
                    &offset.map(db),
                ],
            )
            .await
            .map_err(|e| describe(&e))?;
        Ok(())
    }

    /// The revisions above an offset, or all of them, oldest first.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn after<C: PgClient>(
        &self,
        client: &C,
        offset: Option<u64>,
    ) -> Result<Vec<SubjectRevision>, String> {
        let Subject {
            tenant,
            kind,
            key,
            partition,
        } = self.subject;
        let mut out: Vec<SubjectRevision> = client
            .query(
                &format!(
                    "SELECT a.\"offset\", a.revid, {AUTHOR} {REVISIONS}
                       AND ($6::bigint IS NULL OR a.\"offset\" > $6)
                     ORDER BY a.\"offset\""
                ),
                &[
                    &tenant,
                    &kind,
                    &key,
                    &partition_to_db(partition),
                    &self.composed,
                    &offset.map(db),
                ],
            )
            .await
            .map_err(|e| describe(&e))?
            .iter()
            .map(subject_revision)
            .collect();
        let above = |r: &&SubjectRevision| offset.is_none_or(|o| r.offset > o);
        out.extend(self.beyond.iter().filter(above).cloned());
        Ok(out)
    }

    /// The first revision above an offset, or of all, that the log holds and that has no
    /// row here though this view has read past it: with one, this view is short of the
    /// log, and does not say who wrote the subject since that offset. A record's offset can
    /// have a row and no record any more (a compaction's); that is not missed.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn missed<C: PgClient>(
        &self,
        client: &C,
        offset: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let partitions = [partition_to_db(self.subject.partition)];
        let from = offset.map(|o| db(o + 1));
        Ok(Slice::new(1, 2, 3, 4)
            .query(
                client,
                |records| {
                    format!(
                        "SELECT r.partition, min(r.\"offset\") FROM {records} r
                         WHERE r.key = $5 AND r.payload_type = ANY($6)
                           AND NOT EXISTS (SELECT 1 FROM view.activity a
                                           WHERE a.tenant = $7 AND a.partition = r.partition
                                             AND a.\"offset\" = r.\"offset\")
                         GROUP BY r.partition"
                    )
                },
                &[
                    &&partitions[..],
                    &from,
                    &Some(self.composed),
                    &None::<Vec<i64>>,
                    &self.subject.key,
                    &&crate::activity::REVISIONS[..],
                    &self.subject.tenant,
                ],
            )
            .await
            .map_err(|e| e.to_string())?
            .first()
            .map(|r| un(r.get(Slice::FIRST + 1))))
    }
}

/// Whether an erasure took the content of the entity `key` by naming it (0006 A39), after
/// the record at `offset` of the tenant's partition the entity is in: the entity is gone
/// then, and not one of its change sets alone. As in [`History`], the rows answer for the
/// `erase` records before the offset this view has read up to, and the log for those from
/// it on, so an erasure is found as soon as it is committed.
///
/// # Errors
///
/// The database's, or an `erase` record that cannot be read.
pub async fn entity_erased_after<C: Partitions>(
    client: &C,
    partition: u64,
    key: &str,
    offset: u64,
) -> Result<bool, String> {
    let composed = triplespace_db::projection_state::applied(client, "activity", partition)
        .await
        .map_err(|e| describe(&e))?;
    let beyond = scatter_log_postgres::reads::of_payload_from(
        client,
        partition,
        erasure::PAYLOAD,
        composed.max(offset),
    )
    .await
    .map_err(|e| e.to_string())?;
    for record in &beyond {
        if erasure::Erase::read(record)?.is_some_and(|erase| erase.took_entity(key)) {
            return Ok(true);
        }
    }
    let tenant = partition_info(client, partition).await?.tenant;
    client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM view.activity
                             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3
                               AND partition = $4 AND \"offset\" > $5
                               AND log_type = 'erase' AND params -> 'parts' ? 'content')",
            &[
                &tenant,
                &target_kind::ENTITY,
                &key,
                &partition_to_db(partition),
                &db(offset),
            ],
        )
        .await
        .map(|r| r.get(0))
        .map_err(|e| describe(&e))
}

/// Whether the activity row of a record is hidden in any part, or erased. The
/// notification consumer's read of whether a record may be told of.
///
/// # Errors
///
/// The database's.
pub async fn withheld<C: PgClient>(client: &C, partition: i64, offset: i64) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.activity WHERE partition = $1 AND \"offset\" = $2
               AND (visibility <> 0 OR kind = 'erased')",
            &[&partition, &offset],
        )
        .await?
        .is_some())
}

/// Whether the activity row of a record is a rename's. The notification consumer's read
/// of what an account record did.
///
/// # Errors
///
/// The database's.
pub async fn is_rename<C: PgClient>(
    client: &C,
    partition: i64,
    offset: i64,
) -> Result<bool, Error> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM view.activity WHERE partition = $1 AND \"offset\" = $2
               AND log_type = 'renameuser' AND log_action = 'renameuser'",
            &[&partition, &offset],
        )
        .await?
        .is_some())
}

/// What is hidden of these records of one partition, and who made each, whoever asks: the
/// offset, the visibility bits (0023 §5) and the actor's key. An activity row answers for
/// a record that has one, and a file version's row for an upload's record, which has none
/// (12 §9). For a reader the hiding leaves the parts to
/// ([`crate::acl_read::Viewer::left_parts`]; 0126 A63).
///
/// # Errors
///
/// The database's.
pub async fn hiding_of<C: PgClient>(
    client: &C,
    tenant: &str,
    partition: u64,
    offsets: &[u64],
) -> Result<Vec<(u64, i16, Option<String>)>, Error> {
    let offsets: Vec<i64> = offsets
        .iter()
        .map(|o| i64::try_from(*o).unwrap_or(i64::MAX))
        .collect();
    let rows = client
        .query(
            "SELECT a.\"offset\", a.visibility, a.actor_key FROM view.activity a
             WHERE a.tenant = $1 AND a.partition = $2 AND a.\"offset\" = ANY($3)
             UNION ALL
             SELECT v.\"offset\", v.visibility, v.actor_key FROM view.file_version v
             WHERE v.tenant = $1 AND v.partition = $2 AND v.\"offset\" = ANY($3)",
            &[
                &tenant,
                &scatter_log_postgres::ids::partition_to_db(partition),
                &offsets,
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                u64::try_from(r.get::<_, i64>(0)).unwrap_or_default(),
                r.get(1),
                r.get(2),
            )
        })
        .collect())
}
