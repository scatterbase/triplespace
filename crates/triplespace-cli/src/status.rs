//! `triplespace status`, `triplespace migrate` and `triplespace rebuild`: the partitions,
//! their heads and every projection's lag, with the migrations the database has not
//! applied; the migrations applied; and a replay of the projections from offset 0 in
//! dependency order (0013 §7, A28).

use anyhow::{Context, Result};
use clap::Args;
use scatter_log_postgres::PgLog;

use crate::common::{connect, farm_of, store};

/// `status` / `rebuild`.
#[derive(Debug, Args)]
pub struct Target {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
}

/// A partition as the registry describes it.
struct Partition {
    id: u64,
    tenant: Option<String>,
    name: String,
    size: u64,
}

async fn partitions(client: &tokio_postgres::Client) -> Result<Vec<Partition>> {
    let mut rows: Vec<Partition> = scatter_log_postgres::registry::all(client)
        .await?
        .into_iter()
        .map(|r| Partition {
            id: r.partition,
            tenant: r.tenant,
            name: r.name,
            size: r.next_offset,
        })
        .collect();
    // The instance's first, then by tenant and name.
    rows.sort_by(|a, b| {
        (a.tenant.is_some(), &a.tenant, &a.name).cmp(&(b.tenant.is_some(), &b.tenant, &b.name))
    });
    Ok(rows)
}

/// The replay order of a rebuild (03 §6.1; 0013 A116): every partition, the instance's and
/// every tenant's, as one group, replayed interleaved by append time, the order the write
/// path appended them in. A record then meets the rows other partitions' records made as it
/// did when written: a deletion in a tenant's `log` meets the page its `pages` made, a
/// tenant's edit over a mirrored entity meets the shared row as synced by then, and an
/// upstream change after the edit fans out to the tenant's overlay, so an overlay's
/// `first_seen` and `resolved_version` come out as live composition left them. Records one
/// transaction appended to several partitions replay in the group's order, which lists a
/// partition before those that depend on it: the instance `config`, the instance `log`
/// (surrogates), mirrors, the instance's other partitions, then each tenant's.
fn grouped(partitions: &[Partition]) -> Vec<Vec<u64>> {
    fn rank(p: &Partition) -> (u8, &str) {
        match (&p.tenant, p.name.as_str()) {
            (None, "config") => (0, ""),
            (None, "log") => (1, ""),
            (None, n) if n.starts_with("mirror/") => (2, ""),
            (None, _) => (3, ""),
            (Some(t), _) => (4, t.as_str()),
        }
    }
    let mut ordered: Vec<&Partition> = partitions.iter().collect();
    ordered.sort_by_key(|p| (rank(p), p.id));
    vec![ordered.into_iter().map(|p| p.id).collect()]
}

/// A database URL alone.
#[derive(Debug, Args)]
pub struct Database {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
}

/// Applies every migration the database has not applied, in build order (0033 §4), and
/// prints each; a database an older binary created gains the tables a newer one reads.
/// Then creates any role the server lacks and gives every grant, so that a database
/// restored from a dump onto another server is whole (0013 §4; 08 §6.7). Last, a keyed type
/// registered since the instance was created gets its surrogate counter (0110 A8).
pub async fn migrate(args: Database) -> Result<()> {
    let mut client = connect(&args.database).await?;
    let applied = triplespace_db::migrator()
        .apply(&mut client)
        .await
        .context("migrate")?;
    for (c, name) in &applied.applied {
        println!("applied {c}/{name}");
    }
    println!(
        "{} applied, {} already recorded",
        applied.applied.len(),
        applied.skipped.len()
    );
    // 0013 §4: the roles are the server's, so a restored database may lack them.
    if let Some(grants) = &applied.grants {
        if !grants.created_roles.is_empty() {
            println!("created roles {}", grants.created_roles.join(", "));
        }
        println!(
            "grants given on the schemas and {} log partitions",
            grants.partitions
        );
    }
    // A keyed type registered since the instance was created has no surrogate counter yet
    // (0110 A8).
    let made = triplespace_api_ingest::PgIngest::ensure_keyed_sequences(&client)
        .await
        .context("keyed types' surrogate counters")?;
    if !made.is_empty() {
        println!("created surrogate counters for {}", made.join(", "));
    }
    if crate::logins::pending(&client).await? {
        println!(
            "note: credentials are still keyed by tenant accounts, or the instance has no logins \
             partition; run `triplespace logins migrate --key-file <instance key>` (0089 §15)"
        );
    }
    if applied
        .applied
        .iter()
        .any(|(_, name)| name.starts_with("0010_"))
    {
        println!(
            "note: view.graph_state and view.entity_revision are filled by writes from now on; \
             `triplespace rebuild` fills them for earlier revisions (0083 A2)"
        );
    }
    Ok(())
}

/// Prints every partition with its head and each projection's lag, and the migrations the
/// database has not applied.
pub async fn status(args: Target) -> Result<()> {
    let client = connect(&args.database).await?;
    let pending = triplespace_db::migrator()
        .pending(&client)
        .await
        .context("migrations")?;
    if !pending.is_empty() {
        println!(
            "pending migrations (run `triplespace migrate`): {}",
            pending
                .iter()
                .map(|(c, n)| format!("{c}/{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let farm = farm_of(&client).await?;
    let (store, pipeline) = store(&args.database, &farm)?;
    let parts = partitions(&client).await?;
    let log_store = PgLog::new(client);
    println!(
        "{:<18} {:<14} {:<24} {:>10}  lags",
        "partition", "tenant", "graph", "head"
    );
    for p in &parts {
        let lags = pipeline.lags(&store, &log_store, p.id).await?;
        let behind: Vec<String> = lags
            .iter()
            .filter(|l| l.behind() > 0)
            .map(|l| format!("{} -{}", l.projection, l.behind()))
            .collect();
        println!(
            "{:#018x} {:<14} {:<24} {:>10}  {}",
            p.id,
            p.tenant.as_deref().unwrap_or("(instance)"),
            p.name,
            p.size,
            if behind.is_empty() {
                "current".to_string()
            } else {
                behind.join(", ")
            }
        );
    }
    Ok(())
}

/// Replays every projection from offset 0, in replay order (03 §6.1).
pub async fn rebuild(args: Target) -> Result<()> {
    let farm = farm_of(&connect(&args.database).await?).await?;
    for (id, records, rows) in rebuild_database(&args.database, &farm).await? {
        println!("{id:#018x}: {records} records, {rows} rows");
    }
    Ok(())
}

/// Rebuilds every projection of the database at `database` from its log, in the replay
/// order of 03 §6.1, under `farm`: what `triplespace rebuild` and `triplespace restore` run.
/// Returns, per partition, the records replayed and the rows written.
///
/// # Errors
///
/// The store's or a projection's.
pub async fn rebuild_database(
    database: &str,
    farm: &triplespace_projections::Farm,
) -> Result<Vec<(u64, u64, u64)>> {
    let client = connect(database).await?;
    let (store, pipeline) = store(database, farm)?;
    let parts = partitions(&client).await?;
    let groups = grouped(&parts);
    let log_store = PgLog::new(client);
    let progress = pipeline
        .rebuild_grouped(&store, &log_store, &groups, 500)
        .await
        .context("rebuild")?;
    // Every L1 key from before the rebuild is unreachable from here (03 §9.4), and every
    // server's L0 drops what it held.
    triplespace_cache::epoch::bump(
        &connect(database).await?,
        triplespace_projections::common::L0_CHANNEL,
    )
    .await
    .context("the cache epoch")?;
    Ok(progress
        .into_iter()
        .map(|(id, p)| (id, p.records, u64::try_from(p.rows).unwrap_or(u64::MAX)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{Partition, grouped};

    fn part(id: u64, tenant: Option<&str>, name: &str) -> Partition {
        Partition {
            id,
            tenant: tenant.map(str::to_string),
            name: name.into(),
            size: 0,
        }
    }

    // 03 §6.1 (0013 A116): every partition in one group, listed in dependency order for
    // records appended together: the instance's (config, log, mirrors, the rest), then each
    // tenant's.
    #[test]
    fn every_partition_replays_as_one_group() {
        let parts = vec![
            part(9, Some("lb"), "pages"),
            part(5, None, "mirror/wikidata"),
            part(7, Some("lb"), "log"),
            part(2, None, "log"),
            part(1, None, "config"),
            part(8, Some("lb"), "config"),
            part(3, Some("cu"), "local"),
        ];
        assert_eq!(grouped(&parts), vec![vec![1, 2, 5, 3, 7, 8, 9]]);
    }
}
