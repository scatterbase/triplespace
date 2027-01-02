//! `triplespace status`, `triplespace migrate` and `triplespace rebuild`: the partitions,
//! their heads, how far each is signed (01 §4.2) and every projection's lag, with the
//! migrations the database has not applied; the migrations applied; and a replay of the
//! projections from offset 0 in dependency order (0013 §7, A28).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use scatter_log::Lost;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log_postgres::PgLog;
use scatter_projection::PassedOver;
use triplespace_db::migrate::Beside;
use triplespace_db::rebuild::Mark;
use triplespace_rdf::bundle::PartitionRow;

use crate::common::{
    NO_INSTANCE, ahead_of_clock, connect_to_log, instance_in, say_waiting, store,
    store_in_any_state,
};
use crate::loss::{Accepted, Loss, meaning, passed_over};

/// The database `status` reads.
#[derive(Debug, Args)]
pub struct Target {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
}

/// `rebuild`.
#[derive(Debug, Args)]
pub struct Rebuild {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// Rebuild though the log has lost records, which a rebuild refuses otherwise: what the
    /// views still show of them is dropped from the site for good, and so is what a record
    /// that is left says where it rests on one that is lost, such as the end of a job whose
    /// start is gone. The rebuild names what it passed over. What a lost record deleted, hid
    /// or restricted shows again. Of a partition that is gone whole, rows may stay in the
    /// views, such as its entries among the recent changes: a restore of a backup made since
    /// is without them.
    #[arg(long)]
    pub accept_lost: bool,
    /// How many seconds the rebuild waits before it empties the views, with the site already
    /// answering 503, so that the requests being answered by then end on whole views. One
    /// that takes longer can show what is hidden, or lack what is there, and a cache in
    /// front of the site may keep that answer. 0 where no server runs on the database.
    #[arg(long, value_name = "SECONDS", default_value_t = triplespace_db::rebuild::READS)]
    pub wait_for_reads: u64,
}

/// `status`.
#[derive(Debug, Args)]
pub struct Status {
    /// The database.
    #[command(flatten)]
    pub of: Target,
    /// Print one line that says whether the views are whole, for a script to read, and
    /// nothing else: `whole`; or `rebuilding` or `restoring`, and what that means.
    #[arg(long)]
    pub views: bool,
}

/// Runs `triplespace status`.
///
/// # Errors
///
/// As [`status`] and [`views`].
pub async fn run_status(args: Status) -> Result<()> {
    if args.views {
        println!("{}", views(&args.of.database).await?);
        return Ok(());
    }
    status(args.of).await
}

/// Whether the views of the database at `database` are whole, in a line whose first word is
/// the answer (0013 A134): `whole`, or `rebuilding` or `restoring` where a rebuild or a
/// restore has not ended, or is about to begin, and the instance answers 503. It opens one
/// connection and asks twice, whatever the instance holds. A database this version's
/// migrations have not reached is asked too, and has no mark to find.
///
/// # Errors
///
/// The database's.
pub async fn views(database: &str) -> Result<String> {
    let client = connect_to_log(database).await?;
    let mark = triplespace_db::rebuild::standing(&client).await?;
    let word = match &mark {
        Some(mark) if mark.restore => "restoring",
        _ => "rebuilding",
    };
    let since = mark.map(|m| format!(" since {}", m.started));
    Ok(match triplespace_db::rebuild::share(&client).await? {
        None => "whole".into(),
        Some(why) => format!("{word}{}: {why}", since.unwrap_or_default()),
    })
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
/// `first_seen` and `resolved_version` come out as live composition left them.
///
/// Records one transaction appended to several partitions share an append time, and replay
/// in the order the group lists the partitions: **a partition comes before those whose
/// records depend on it** (0013 A131). The instance's come before every tenant's, and
/// within each the order is what [`place`] says of the partitions' names. It never comes
/// from a partition's ID, which is random.
fn grouped(partitions: &[Partition]) -> Vec<Vec<u64>> {
    let mut ordered: Vec<&Partition> = partitions.iter().collect();
    ordered.sort_by_key(|p| (p.tenant.as_deref(), place(&p.name), p.name.as_str(), p.id));
    vec![ordered.into_iter().map(|p| p.id).collect()]
}

/// Where a partition of this name stands among those of its tenant, or of the instance, in
/// [`grouped`]'s order: after every partition its records can depend on.
fn place(name: &str) -> u8 {
    match name.split('/').next().unwrap_or(name) {
        // What every other record is read under.
        "config" => 0,
        // Who the other records name.
        "actors" | "accounts" | "logins" => 1,
        // The surrogate a keyed subject is written under, the deletion that frees the title
        // a move takes, the start of the job a load's records were written by.
        "log" => 2,
        // What was loaded from elsewhere, which the tenant's own edits lie over.
        "mirror" | "source" => 3,
        // Entities, pages and files made here.
        _ => 4,
    }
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
/// Then creates any role the server lacks and gives every grant it lacks, so that a database
/// restored from a dump onto another server is whole (0013 §4; 08 §6.7). Last, a keyed type
/// registered since the instance was created gets its surrogate counter (0110 A8).
///
/// The server and the provisioner are stopped first. Where one runs on, this waits for what
/// it has open a moment at a time, says so, and gives up after a minute rather than stop the
/// server (0013 A142). With nothing to do it stops nobody.
pub async fn migrate(args: Database) -> Result<()> {
    let mut client = connect_to_log(&args.database).await?;
    let watch = connect_to_log(&args.database).await?;
    let applied = triplespace_db::migrator()
        .apply_beside(&mut client, &mut Beside::new(&watch, &mut say_waiting))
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
    if !applied.applied.is_empty() {
        // A note, so what fails here does not fail a migration that is done.
        if let Ok(others @ 1..) = triplespace_db::migrate::others(&client, &watch).await {
            println!(
                "note: something else is connected ({others}), which may be a server or a \
                 worker. One of an older release that runs on does again in its own way what \
                 was put right here: stop it, and run `triplespace rebuild`"
            );
        }
    }
    // 0013 §4: the roles are the server's, so a restored database may lack them.
    if let Some(grants) = &applied.grants {
        if !grants.created_roles.is_empty() {
            println!("created roles {}", grants.created_roles.join(", "));
        }
        if grants.policies {
            println!("gave log.record the row-level security it lacked");
        }
        match grants.given.len() {
            0 => println!("no grant was missing"),
            n => println!("{n} grants put right"),
        }
    }
    // A keyed type registered since the instance was created has no surrogate counter yet
    // (0110 A8).
    let made = triplespace_api_ingest::PgIngest::ensure_keyed_sequences(&client)
        .await
        .context("keyed types' surrogate counters")?;
    if !made.is_empty() {
        println!("created surrogate counters for {}", made.join(", "));
    }
    if scatter_log_postgres::registry::describe(&client, CONFIG_PARTITION)
        .await?
        .is_some()
    {
        let standing = crate::signer::Standing::of(&client).await?;
        if standing != crate::signer::Standing::Here {
            println!("note: {standing}");
        }
        // What erased tenants have left in `private` (0111 A8). The migrations are applied,
        // so a failure here is said and is none of theirs: an update is rolled back where
        // this command fails (`docs/guides/updating-automatically.md`).
        match crate::lifecycle::forget_erased(&client).await {
            Ok(0) => {}
            Ok(gone) => println!("{}", crate::lifecycle::forgotten(gone)),
            Err(e) => println!("note: {}", crate::lifecycle::left(&e)),
        }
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
    if let Some(warning) = ahead_of_clock(&client).await? {
        println!("{warning}");
    }
    Ok(())
}

/// Prints every partition with its head, how many of its records a checkpoint or a segment
/// manifest covers (01 §4.2), and each projection's lag, and the migrations the database has
/// not applied. Says so where the log is ahead of the database's clock (03 §2.1).
pub async fn status(args: Target) -> Result<()> {
    let client = connect_to_log(&args.database).await?;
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
    } else if let Some(warning) = ahead_of_clock(&client).await? {
        println!("{warning}");
    }
    let parts = partitions(&client).await?;
    if let Some(mark) = triplespace_db::rebuild::standing(&client).await? {
        println!(
            "since {}: {}. The server answers 503 until then",
            mark.started,
            mark.why()
        );
    }
    let log_store = PgLog::new(client);
    // From the log and not from the views, which a rebuild that stopped leaves without one.
    let farm = instance_in(&log_store).await?;
    let (store, pipeline) = store_in_any_state(&args.database, &farm)?;
    println!(
        "{:<18} {:<14} {:<24} {:>10} {:>10}  lags",
        "partition", "tenant", "graph", "head", "signed"
    );
    for p in &parts {
        let lags = pipeline.lags(&store, &log_store, p.id).await?;
        let behind: Vec<String> = lags
            .iter()
            .filter(|l| l.behind() > 0)
            .map(|l| format!("{} -{}", l.projection, l.behind()))
            .collect();
        println!(
            "{:#018x} {:<14} {:<24} {:>10} {:>10}  {}",
            p.id,
            p.tenant.as_deref().unwrap_or("(instance)"),
            p.name,
            p.size,
            scatter_log_postgres::signer::covered(log_store.client(), p.id).await?,
            if behind.is_empty() {
                "current".to_string()
            } else {
                behind.join(", ")
            }
        );
    }
    println!(
        "signing: {}",
        crate::signer::Standing::of(log_store.client()).await?
    );
    Ok(())
}

/// Replays every projection from offset 0, in replay order (03 §6.1). The views are
/// emptied first, so a replay that stops leaves them short of the log, marked so that
/// nothing is served from them (0013 A133), and the error says which partitions they lack
/// and what to run (0013 A131). A log that has lost records is not replayed unless
/// `accept_lost` says so, since the views may be the last to show what they held (0006 A83);
/// and not at all where the `farm` record is one of them.
///
/// # Errors
///
/// As above; and a database that lacks migrations, or whose restore has not ended.
pub async fn rebuild(args: Rebuild) -> Result<()> {
    let mut client = connect_to_log(&args.database).await?;
    // Asked again as the views are emptied, which a restore begun since then stops.
    if let Some(mark) = triplespace_db::rebuild::standing(&client).await?
        && mark.restore
    {
        bail!("nothing was rebuilt: {}", mark.why());
    }
    let pending = triplespace_db::migrator()
        .pending(&client)
        .await
        .context("migrations")?;
    if !pending.is_empty() {
        bail!(
            "the database lacks {} migrations of this version, and a rebuild fills the tables \
             they make: run `triplespace migrate` first",
            pending.len()
        );
    }
    let Accepted {
        farm,
        lost,
        unregistered,
    } = losses(&mut client).await?.accept(
        args.accept_lost,
        "nothing was rebuilt: the log has lost records",
        "The views may still show what they held, and a rebuild would drop it. An earlier \
             backup may hold them; to rebuild without them, pass --accept-lost",
    )?;
    let reads = Duration::from_secs(args.wait_for_reads);
    let replayed = async {
        let mut replayed =
            Replayed::from_the_log(&args.database, &farm, BATCH, None, !lost.is_empty(), reads)
                .await?;
        replayed.end().await?;
        anyhow::Ok(replayed)
    };
    let done = match replayed.await {
        Ok(done) => done,
        Err(e) => {
            let left = left(&args.database, &farm).await.ok();
            return Err(e.context(stopped(left.as_ref())));
        }
    };
    for (id, records, rows) in &done.progress {
        println!("{id:#018x}: {records} records, {rows} rows");
    }
    if !lost.is_empty() {
        println!(
            "note: rebuilt without what the log has lost: {}.{}",
            Lost::list(&lost),
            meaning(&lost, &unregistered)
        );
    }
    for line in passed_over(&done.passed_over) {
        println!("note: passed over, for want of what is lost: {line}");
    }
    Ok(())
}

/// What the instance's log lacks, from one snapshot: a server or a provisioner may be making
/// a tenant or a source meanwhile, whose partition and whose registration are committed
/// together, and one seen without the other would look lost.
async fn losses(client: &mut tokio_postgres::Client) -> Result<Loss> {
    let snapshot = client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let rows = triplespace_rdf::bundle::partition_rows(&snapshot, None)
        .await
        .map_err(anyhow::Error::msg)?;
    let lost = triplespace_rdf::bundle::lost_from(&snapshot, &rows, &|_, _| true)
        .await
        .map_err(anyhow::Error::msg)?;
    let held: Vec<(Option<&str>, &str)> = rows.iter().map(PartitionRow::whose).collect();
    let found = Loss::of(&PgLog::new(&snapshot), lost, &held)
        .await
        .context(NO_INSTANCE)?;
    snapshot.commit().await?;
    Ok(found)
}

/// The state a rebuild that did not finish left the views in.
struct Left {
    /// Whether they are marked as not whole ([`triplespace_db::rebuild`]), and whose the
    /// mark is.
    mark: Option<Mark>,
    /// The partitions some projection has not applied to their heads, as `(tenant, name)`,
    /// in replay order.
    behind: Vec<(Option<String>, String)>,
}

async fn left(database: &str, farm: &triplespace_projections::Farm) -> Result<Left> {
    let client = connect_to_log(database).await?;
    let mark = triplespace_db::rebuild::standing(&client).await?;
    let (store, pipeline) = store_in_any_state(database, farm)?;
    let parts = partitions(&client).await?;
    let log_store = PgLog::new(client);
    let mut behind = Vec::new();
    for p in parts {
        let lags = pipeline.lags(&store, &log_store, p.id).await?;
        if lags.iter().any(|l| l.behind() > 0) {
            behind.push((p.tenant, p.name));
        }
    }
    Ok(Left { mark, behind })
}

/// What a rebuild that did not finish says of the state it left, and what to run (03 §6.1;
/// 0013 A131, A133): `left` is `None` when it could not be read. Of what is behind the log,
/// the first few tenants are named.
fn stopped(left: Option<&Left>) -> String {
    const NAMED: usize = 5;
    let Some(left) = left else {
        return "the rebuild did not finish, and how far it came could not be read; the log is \
                untouched, and holds everything. If it had emptied the views, the server answers \
                503 (Service Unavailable) until a rebuild ends. Fix the cause this error names, \
                and run `triplespace rebuild` again, which starts over from the log; `triplespace \
                status` says how the views stand"
            .to_string();
    };
    let Some(mark) = &left.mark else {
        // Taken away again, since the transaction that empties them did not commit.
        return "the rebuild did not finish; the log is untouched, and the views are as they were \
                before it, since it stopped before it emptied them, so the instance is served as \
                it was. Fix the cause this error names, and run `triplespace rebuild` again"
            .to_string();
    };
    if mark.restore {
        return format!("nothing was rebuilt: {}", mark.why());
    }
    let mut said = "the rebuild did not finish; the log is untouched, and holds everything. The \
                    views were emptied before the replay and are not whole, so the server answers \
                    503 (Service Unavailable) to everyone, for every wiki, and no command that \
                    reads them runs, until a rebuild ends. Fix the cause this error names, and \
                    run `triplespace rebuild` again, which starts over from the log; `triplespace \
                    status` lists how far each view stands"
        .to_string();
    let mut whose: Vec<(&Option<String>, Vec<String>)> = Vec::new();
    for (tenant, name) in &left.behind {
        let name = format!("`{name}`");
        match whose.last_mut() {
            Some((t, names)) if *t == tenant => names.push(name),
            _ => whose.push((tenant, vec![name])),
        }
    }
    if !whose.is_empty() {
        let named: Vec<String> = whose
            .iter()
            .take(NAMED)
            .map(|(tenant, names)| {
                let names = names.join(", ");
                match tenant {
                    Some(t) => format!("tenant `{t}`: {names}"),
                    None => format!("the instance: {names}"),
                }
            })
            .collect();
        said.push_str(". Behind the log: ");
        said.push_str(&named.join("; "));
        if whose.len() > NAMED {
            let _ = write!(said, "; and {} more tenants", whose.len() - NAMED);
        }
    }
    said
}

/// Rebuilds every projection of the database at `database` from its log, in the replay
/// order of 03 §6.1, under `farm`, as `triplespace rebuild` does, but without its wait for
/// what is being read: nothing may be served from the database as it begins. Returns, per
/// partition, the records replayed and the rows written.
///
/// # Errors
///
/// The store's or a projection's.
pub async fn rebuild_database(
    database: &str,
    farm: &triplespace_projections::Farm,
) -> Result<Vec<(u64, u64, u64)>> {
    rebuild_in(database, farm, BATCH).await
}

/// The records a rebuild replays in one unit of work.
pub(crate) const BATCH: usize = 500;

/// [`rebuild_database`], `batch` records to a unit of work: what a rebuild that stops has
/// replayed is every unit before the one that failed.
///
/// # Errors
///
/// As [`rebuild_database`].
pub async fn rebuild_in(
    database: &str,
    farm: &triplespace_projections::Farm,
    batch: usize,
) -> Result<Vec<(u64, u64, u64)>> {
    let mut replayed =
        Replayed::from_the_log(database, farm, batch, None, false, Duration::ZERO).await?;
    replayed.end().await?;
    Ok(replayed.progress)
}

/// How often the end of a rebuild goes back to what was written to the log while it ran,
/// before it says that it cannot keep up.
const ROUNDS: usize = 3;

/// The views as a replay has made them, with the mark still on them.
pub(crate) struct Replayed {
    store: triplespace_api_ingest::PgIngest,
    pipeline: scatter_projection::Pipeline<triplespace_api_ingest::PgIngest>,
    log: PgLog<tokio_postgres::Client>,
    batch: usize,
    /// Per partition, the records replayed and the rows written.
    progress: Vec<(u64, u64, u64)>,
    /// What some projection could not apply of a log with losses, by partition.
    pub(crate) passed_over: Vec<(u64, PassedOver)>,
}

impl Replayed {
    /// Empties the views of the database at `database`, once what was open before has ended,
    /// and replays its log. `restore` names the mark of the restore whose rebuild this is.
    /// `lossy` says that the log is known to have lost records, and that what cannot be
    /// applied without them is passed over (03 §6.1; 0006 A83). `reads` is how long it
    /// waits for what is being read ([`triplespace_db::rebuild::READS`]).
    pub(crate) async fn from_the_log(
        database: &str,
        farm: &triplespace_projections::Farm,
        batch: usize,
        restore: Option<&str>,
        lossy: bool,
        reads: Duration,
    ) -> Result<Self> {
        let client = connect_to_log(database).await?;
        let (store, mut pipeline) = store(database, farm)?;
        let store = store.waits_for_reads(reads);
        if lossy {
            pipeline = pipeline.passing_over();
        }
        if let Some(run) = restore {
            store.backend().restoring(run);
        }
        let groups = grouped(&partitions(&client).await?);
        let log = PgLog::new(client);
        let mut progress = Vec::new();
        let mut passed_over = Vec::new();
        for (id, p) in pipeline
            .rebuild_grouped(&store, &log, &groups, batch)
            .await
            .context("rebuild")?
        {
            progress.push((id, p.records, u64::try_from(p.rows).unwrap_or(u64::MAX)));
            passed_over.extend(p.passed_over.into_iter().map(|passed| (id, passed)));
        }
        Ok(Self {
            store,
            pipeline,
            log,
            batch,
            progress,
            passed_over,
        })
    }

    /// Takes the mark away, once every projection stands at the head of every partition: the
    /// views are whole (0013 A133, A134). No unit of work has written to the log since the
    /// views were emptied, but what appends without being one may have, such as a process of
    /// a version that did not know the mark. What it wrote is applied here, and where more
    /// keeps coming the mark stays, since views that lack it are not whole.
    ///
    /// # Errors
    ///
    /// The store's or a projection's; or records were still being written after [`ROUNDS`].
    pub(crate) async fn end(&mut self) -> Result<()> {
        let names = self.pipeline.names();
        let mut behind =
            triplespace_db::projection_state::behind(self.log.client(), &names).await?;
        for _ in 0..ROUNDS {
            if !behind.is_empty() {
                let late: BTreeSet<u64> = behind.iter().map(|(partition, ..)| *partition).collect();
                let mut groups = grouped(&partitions(self.log.client()).await?);
                for group in &mut groups {
                    group.retain(|partition| late.contains(partition));
                }
                let late = self
                    .pipeline
                    .catch_up_grouped(&self.store, &self.log, &groups, self.batch)
                    .await
                    .context("what was written to the log while the rebuild ran")?;
                for (id, p) in late {
                    let passed = p.passed_over.into_iter().map(|passed| (id, passed));
                    self.passed_over.extend(passed);
                }
            }
            // Every L1 key from before the rebuild is unreachable from here (03 §9.4), and
            // every server's L0 drops what it held.
            triplespace_cache::epoch::bump(
                self.log.client(),
                triplespace_projections::common::L0_CHANNEL,
            )
            .await
            .context("the cache epoch")?;
            // Last, once nothing kept from before can be served beside what is.
            behind = self
                .store
                .backend()
                .rebuilt(&names)
                .await
                .context("the mark of the rebuild")?;
            if behind.is_empty() {
                return Ok(());
            }
        }
        bail!(
            "the views were brought to the end of the log {ROUNDS} times and are behind it \
             again: something writes to the log that does not wait for a rebuild, such as a \
             server or a command of an earlier version. Stop it first"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Left, Mark, Partition, grouped, stopped};

    fn part(id: u64, tenant: Option<&str>, name: &str) -> Partition {
        Partition {
            id,
            tenant: tenant.map(str::to_string),
            name: name.into(),
            size: 0,
        }
    }

    // 03 §6.1 (0013 A116, A131): every partition in one group, listed for records appended
    // together so that a partition comes before those whose records depend on it: the
    // instance's, then each tenant's, and in each the settings, the accounts, the log, what
    // was loaded and what was made here. The IDs, which are random, decide nothing.
    #[test]
    fn every_partition_replays_as_one_group_in_dependency_order_whatever_the_ids() {
        let expected = [
            (None, "config"),
            (None, "actors/commons"),
            (None, "logins"),
            (None, "log"),
            (None, "log/commons"),
            (None, "mirror/wikidata"),
            (None, "files/commons"),
            (None, "pages/commons"),
            (Some("cu"), "config"),
            (Some("cu"), "log"),
            (Some("cu"), "local"),
            (Some("lb"), "config"),
            (Some("lb"), "accounts"),
            (Some("lb"), "actors"),
            (Some("lb"), "log"),
            (Some("lb"), "source/mhc"),
            (Some("lb"), "local"),
            (Some("lb"), "pages"),
        ];
        let n = expected.len() as u64;
        let rising: Vec<u64> = (1..=n).collect();
        let falling: Vec<u64> = (1..=n).rev().collect();
        // Every pair of partitions has its IDs in each order.
        for ids in [rising, falling] {
            let mut parts: Vec<Partition> = expected
                .iter()
                .zip(&ids)
                .map(|((tenant, name), id)| part(*id, *tenant, name))
                .collect();
            parts.sort_by_key(|p| p.id);
            assert_eq!(grouped(&parts), vec![ids]);
        }
    }

    // 03 §6.1 (0013 A131, A133): what a rebuild that stopped left, by tenant, a farm's many
    // tenants cut short; and that the instance is served only where the mark is not set,
    // however far the views have come.
    #[test]
    fn a_stopped_rebuild_names_what_is_behind_and_whether_anything_is_served() {
        let part = |tenant: Option<&str>, name: &str| (tenant.map(str::to_string), name.into());
        let mark = |restore| {
            Some(Mark {
                started: "2026-12-30 00:00:00+00".into(),
                restore,
            })
        };
        let mut left = Left {
            mark: mark(false),
            behind: vec![
                part(None, "log"),
                part(Some("t0"), "config"),
                part(Some("t0"), "pages"),
            ],
        };
        let said = stopped(Some(&left));
        assert!(
            said.contains("were emptied") && said.contains("503"),
            "{said}"
        );
        assert!(
            said.ends_with(". Behind the log: the instance: `log`; tenant `t0`: `config`, `pages`"),
            "{said}"
        );
        for n in 1..=9 {
            left.behind.push(part(Some(&format!("t{n}")), "log"));
        }
        let said = stopped(Some(&left));
        assert!(
            said.ends_with("tenant `t3`: `log`; and 6 more tenants"),
            "{said}"
        );
        // Every record replayed, and what follows failed: not served all the same.
        left.behind.clear();
        let said = stopped(Some(&left));
        assert!(
            said.contains("503") && !said.contains("Behind the log"),
            "{said}"
        );
        // A restore's, set since this began: it emptied nothing, and is not to be run again.
        left.mark = mark(true);
        let said = stopped(Some(&left));
        assert!(
            said.starts_with("nothing was rebuilt") && said.contains("triplespace restore"),
            "{said}"
        );
        assert!(!said.contains("triplespace rebuild"), "{said}");
        left.mark = None;
        let said = stopped(Some(&left));
        assert!(
            said.contains("as they were") && !said.contains("503"),
            "{said}"
        );
        assert!(stopped(None).contains("could not be read"));
    }
}
