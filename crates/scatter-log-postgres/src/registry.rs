//! The partition registry, `log.partition`, as other crates read it (22 §1.2 rule 13;
//! 0006 A62): which partitions there are, whose, under what name and how far each runs.
//!
//! These read the registry's row only, never a record, so they hash nothing and check no
//! hash function; the reads of records are in [`crate::reads`]. A statement of another
//! crate that needs a partition's name beside its own rows joins the registry through
//! [`join`] or tests it with [`named`], so that the table is named here, where it is
//! defined (as `held_in` and `home_stands!` are for `view`).

use tokio_postgres::Error;

use crate::client::PgClient;
use crate::ids::{from_db, partition_from_db, partition_to_db};

/// A partition as the registry describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    /// The partition ID.
    pub partition: u64,
    /// The tenant; none for an instance partition.
    pub tenant: Option<String>,
    /// The graph name.
    pub name: String,
    /// The offset the next record takes: the partition's length.
    pub next_offset: u64,
    /// `logged` or `hashed`.
    pub integrity: String,
    /// `public`, `internal` or `private`.
    pub export: String,
    /// The origin line recorded at creation (01 §4.2; 0006 A29), where one was.
    pub origin: Option<String>,
    /// The graph IRI.
    pub graph_iri: String,
    /// `full` or `latest`.
    pub history: String,
    /// The hash function's name (01 §1.2).
    pub hash: String,
}

const COLUMNS: &str =
    "partition, tenant, name, next_offset, integrity, export, origin, graph_iri, history, hash";

fn registered(r: &tokio_postgres::Row) -> Registered {
    Registered {
        partition: partition_from_db(r.get(0)),
        tenant: r.get(1),
        name: r.get(2),
        next_offset: from_db(r.get(3)).unwrap_or(0),
        integrity: r.get(4),
        export: r.get(5),
        origin: r.get(6),
        graph_iri: r.get(7),
        history: r.get(8),
        hash: r.get(9),
    }
}

async fn rows<C: PgClient>(
    client: &C,
    filter: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<Vec<Registered>, Error> {
    let sql = format!("SELECT {COLUMNS} FROM log.partition {filter} ORDER BY partition");
    Ok(client
        .query(&sql, params)
        .await?
        .iter()
        .map(registered)
        .collect())
}

/// Whether the database has the registry at all: one the schema was never applied to
/// holds no instance. Changes nothing.
///
/// # Errors
///
/// The database's.
pub async fn present<C: PgClient>(client: &C) -> Result<bool, Error> {
    let table: Option<String> = client
        .query_one("SELECT to_regclass('log.partition')::text", &[])
        .await?
        .get(0);
    Ok(table.is_some())
}

/// Every partition, ascending by ID as the database orders them.
///
/// # Errors
///
/// The database's.
pub async fn all<C: PgClient>(client: &C) -> Result<Vec<Registered>, Error> {
    rows(client, "", &[]).await
}

/// One partition, where it is registered.
///
/// # Errors
///
/// The database's.
pub async fn describe<C: PgClient>(
    client: &C,
    partition: u64,
) -> Result<Option<Registered>, Error> {
    Ok(rows(
        client,
        "WHERE partition = $1",
        &[&partition_to_db(partition)],
    )
    .await?
    .pop())
}

/// The partition of a graph: the tenant's, or with none the instance's.
///
/// # Errors
///
/// The database's.
pub async fn find<C: PgClient>(
    client: &C,
    tenant: Option<&str>,
    name: &str,
) -> Result<Option<Registered>, Error> {
    Ok(rows(
        client,
        "WHERE tenant IS NOT DISTINCT FROM $1 AND name = $2",
        &[&tenant, &name],
    )
    .await?
    .pop())
}

/// A tenant's own partitions.
///
/// # Errors
///
/// The database's.
pub async fn of_tenant<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<Registered>, Error> {
    rows(client, "WHERE tenant = $1", &[&tenant]).await
}

/// The partitions a tenant reads: its own and the instance's. An empty slug names no
/// tenant, so it gives the instance's alone.
///
/// # Errors
///
/// The database's.
pub async fn read_by<C: PgClient>(client: &C, tenant: &str) -> Result<Vec<Registered>, Error> {
    rows(client, "WHERE tenant = $1 OR tenant IS NULL", &[&tenant]).await
}

/// The SQL that joins the registry's row, under `alias`, to the partition ID `on` names:
/// for a statement of another crate that needs a partition's name or tenant beside its own
/// rows. The registry's row holds no record, so nothing is hashed through it.
#[must_use]
pub fn join(alias: &str, on: &str) -> String {
    format!("JOIN log.partition {alias} ON {alias}.partition = {on}")
}

/// The SQL that is true where a tenant has the slug that the expression `slug` gives: one has
/// partitions from the unit of work that makes it until the one that erases it, whatever a
/// projection says of it meanwhile.
#[must_use]
pub fn in_use(slug: &str) -> String {
    format!("EXISTS (SELECT 1 FROM log.partition in_use WHERE in_use.tenant = {slug})")
}

/// The SQL that is true where the partition that the expression `on` gives is registered: one
/// is from the unit of work that makes it until the one that erases its tenant.
#[must_use]
pub fn exists(on: &str) -> String {
    format!("EXISTS (SELECT 1 FROM log.partition known WHERE known.partition = {on})")
}

/// The SQL that is true where the partition `on` names is registered under one of the
/// names in the text array `names` (a parameter or an array expression).
#[must_use]
pub fn named(on: &str, names: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM log.partition named_p
                 WHERE named_p.partition = {on} AND named_p.name = ANY({names}))"
    )
}
