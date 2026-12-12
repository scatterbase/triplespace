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
use serde_json::Value;
use tokio_postgres::Error;

use crate::common::{PartitionInfo, target_kind};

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

/// One revision of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRevision {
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
///
/// # Errors
///
/// The database's.
pub async fn page_revisions<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
) -> Result<Vec<PageRevision>, Error> {
    Ok(client
        .query(
            "SELECT revid, partition, \"offset\", source,
                    (EXTRACT(EPOCH FROM time) * 1000000)::bigint
             FROM view.activity
             WHERE tenant = $1 AND target_kind = $2 AND target_id = $3 AND revid IS NOT NULL
             ORDER BY \"offset\"",
            &[&tenant, &target_kind::PAGE, &page_id.to_string()],
        )
        .await?
        .iter()
        .map(|r| PageRevision {
            revid: un(r.get(0)),
            partition: partition_from_db(r.get(1)),
            offset: un(r.get(2)),
            source: r.get(3),
            time: un(r.get(4)),
        })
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

/// The offset of a page's latest record at or before a time (µs): the base an edit names
/// by timestamp.
///
/// # Errors
///
/// The database's.
pub async fn page_offset_at<C: PgClient>(
    client: &C,
    tenant: &str,
    page_id: u64,
    at: u64,
) -> Result<Option<u64>, Error> {
    let row = client
        .query_opt(
            "SELECT \"offset\" FROM view.activity
             WHERE tenant = $1 AND target_kind = 2 AND target_id = $2 AND time <= $3
             ORDER BY time DESC, \"offset\" DESC LIMIT 1",
            &[&tenant, &page_id.to_string(), &crate::common::time_of(at)],
        )
        .await?;
    Ok(row.map(|r| un(r.get(0))))
}

/// The author of the latest edit to a target in a graph that is not by `but`: whom a
/// rollback of `but` restores. `kind` is a [`target_kind`].
///
/// # Errors
///
/// The database's.
pub async fn last_other_author<C: PgClient>(
    client: &C,
    tenant: &str,
    kind: i16,
    target: &str,
    graph: &str,
    but: &str,
) -> Result<Option<String>, Error> {
    let row = client
        .query_opt(
            "SELECT a.actor_key FROM view.activity a
             WHERE a.tenant = $1 AND a.target_kind = $2 AND a.target_id = $3 AND a.source = $4
               AND a.kind IN ('edit', 'erased') AND a.actor_key IS DISTINCT FROM $5
             ORDER BY a.\"offset\" DESC LIMIT 1",
            &[&tenant, &kind, &target, &graph, &but],
        )
        .await?;
    Ok(row.and_then(|r| r.get(0)))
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
