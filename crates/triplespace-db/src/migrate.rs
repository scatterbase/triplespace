//! The migration runner (0005 rule 9; 0033 §4): each crate embeds its SQL files, this
//! applies them in build order and records each in `ops.migration` with a checksum. A
//! migration is applied once; a recorded migration whose SQL has changed is an error,
//! since a change to a schema is a new migration, never an edit.
//!
//! A migrator made `with_grants` then runs [`crate::grants::ensure`] on every run, applied
//! or not: roles belong to the server, not the database, so a database restored onto
//! another server has its `ops.migration` rows but not the roles `0004_roles` made, and
//! one restored with `--no-privileges` has neither its grants (0013 §4; 08 §6.7).
//!
//! **Beside a server that runs** (0013 A142). A migration that alters a table needs the
//! table to itself, and while it waits for that, everything that comes to the table after it
//! waits behind it, so one open transaction would stop a whole server. Each step of a run,
//! the bookkeeping table, a migration, the grants, is a transaction that waits for a lock
//! no longer than [`PATIENCE`] says at a time. Then it is rolled back, which lets go of
//! everything, and is tried again as long after. Once that has gone on for a while the run
//! stops with [`MigrateError::Held`], which names what has the lock, and a later run goes on
//! from there. How long a migration works once it has its locks is not limited: some read
//! the whole log. A run with nothing to do reads, and locks nothing else.
//!
//! **Beside another run.** A run has the lock [`LOCK`] to itself, which only runs, restores
//! and the making of an instance take ([`alone`]), so they come one after the other, and the
//! later finds applied what the earlier applied. That wait has no limit: what has the lock
//! works, or waits with a limit of its own, and nobody queues behind it.

use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, GenericClient};

use scatter_log_postgres::Migration;

use crate::rebuild::{Patience, clauses};

/// The advisory lock of whatever makes or changes the schema: `migrates` as a number. Its
/// connection holds it until [`release`], or until it closes.
pub const LOCK: i64 = 0x6d69_6772_6174_6573;

/// How long a step waits for a lock at a time, and how long after the first time it could
/// not have one it is given up. The turn is longer than Postgres's `deadlock_timeout`, one
/// second unless it is set, after which a vacuum that Postgres began by itself gives way.
pub const PATIENCE: Patience = Patience {
    each: Duration::from_secs(2),
    whole: Duration::from_mins(1),
};

/// How often [`Beside`] looks whether the run waits, and how often it says so.
const LOOK: Duration = Duration::from_millis(500);
const SAY: Duration = Duration::from_secs(10);

/// Why migrating stopped.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MigrateError {
    /// The database refused.
    #[error("{crate_name}/{name}: {source}")]
    Sql {
        /// The crate.
        crate_name: String,
        /// The migration.
        name: String,
        /// What Postgres said.
        #[source]
        source: tokio_postgres::Error,
    },
    /// Creating the roles or giving the grants failed (0013 §4).
    #[error("roles and grants: {source}")]
    Grants {
        /// What Postgres said.
        #[source]
        source: tokio_postgres::Error,
    },
    /// The bookkeeping table could not be reached.
    #[error("ops.migration: {0}")]
    Bookkeeping(#[from] tokio_postgres::Error),
    /// A recorded migration's SQL has changed since it was applied.
    #[error(
        "{crate_name}/{name} was applied with checksum {recorded}, but its SQL now hashes to {current}"
    )]
    Changed {
        /// The crate.
        crate_name: String,
        /// The migration.
        name: String,
        /// The checksum in `ops.migration`.
        recorded: String,
        /// The checksum of the embedded SQL.
        current: String,
    },
    /// The database has applied migrations this binary does not have: a newer binary
    /// migrated it, and this one does not know its schema (0033 A31).
    #[error(
        "the database has applied {}, which this binary does not have: a newer version \
         migrated it, so run that version or a newer one",
        .0.iter().map(|(c, n)| format!("{c}/{n}")).collect::<Vec<_>>().join(", ")
    )]
    Newer(Vec<(String, String)>),
    /// Something has a lock that a step needs, and did not let go of it in the time there
    /// is ([`PATIENCE`]). The step is rolled back, and the steps before it stay.
    #[error(
        "{step}: waited {} s for {on} and gave up. It is held by {holders}. Stop the server and \
         the provisioner, let whatever else is named here end, and run this again: it goes \
         on from here, and nothing is half done",
        .waited.as_secs()
    )]
    Held {
        /// The step: a migration's `crate/name`, or what the run does besides.
        step: String,
        /// How long it waited, in turns.
        waited: Duration,
        /// What it waited for.
        on: String,
        /// The connections that have it.
        holders: String,
    },
    /// A backup names a migration this binary does not have: a newer binary wrote it.
    #[error(
        "the backup was written under {crate_name}/{name}, a migration this binary does not \
         have: restore it with the version that wrote it, or a newer one"
    )]
    Unknown {
        /// The crate.
        crate_name: String,
        /// The migration.
        name: String,
    },
}

impl MigrateError {
    /// Whether a step failed for a lock it was not given: in its time, or because each of
    /// two sessions waited for the other.
    fn is_for_a_lock(&self) -> bool {
        let (Self::Sql { source, .. } | Self::Grants { source } | Self::Bookkeeping(source)) = self
        else {
            return false;
        };
        matches!(
            source.code(),
            Some(&SqlState::LOCK_NOT_AVAILABLE | &SqlState::T_R_DEADLOCK_DETECTED)
        )
    }
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    /// `(crate, name)` of each migration applied this run.
    pub applied: Vec<(String, String)>,
    /// `(crate, name)` of each already recorded.
    pub skipped: Vec<(String, String)>,
    /// What [`crate::grants::ensure`] did, for a migrator made `with_grants`.
    pub grants: Option<crate::grants::Ensured>,
}

/// The status of one migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The crate.
    pub crate_name: String,
    /// The migration.
    pub name: String,
    /// The checksum of the embedded SQL.
    pub checksum: String,
    /// Whether and when it was applied.
    pub applied_at: Option<std::time::SystemTime>,
}

/// Migrations from several crates, in order.
#[derive(Debug, Clone)]
pub struct Migrator {
    sets: Vec<(&'static str, &'static [Migration])>,
    grants: bool,
    patience: Patience,
}

impl Default for Migrator {
    fn default() -> Self {
        Self {
            sets: Vec::new(),
            grants: false,
            patience: PATIENCE,
        }
    }
}

/// Who is told what a run waits for.
pub type Say<'a> = &'a mut (dyn FnMut(&str) + Send);

/// What finds out, while a run waits, what it waits for, and says so: a second connection,
/// since one that waits answers nothing. Without one the run waits the same and cannot tell.
#[derive(Default)]
pub struct Beside<'a> {
    watch: Option<(&'a Client, Say<'a>)>,
    seen: Option<Waits>,
    said: Option<Instant>,
}

/// What a connection waits for, and who has it.
struct Waits {
    on: String,
    holders: String,
}

impl<'a> Beside<'a> {
    /// One that looks through `watch`, a connection to the same database that does nothing
    /// else, and tells `say` what the run waits for: at once, and then now and again.
    #[must_use]
    pub fn new(watch: &'a Client, say: Say<'a>) -> Self {
        Self {
            watch: Some((watch, say)),
            ..Self::default()
        }
    }

    /// `work`, which the connection of the process `pid` does, to its end.
    async fn over<T>(&mut self, pid: i32, work: impl Future<Output = T>) -> T {
        let Some((watch, say)) = &mut self.watch else {
            return work.await;
        };
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                () = tokio::time::sleep(LOOK) => {
                    // What cannot be found out is not said, and the run goes on.
                    let Ok(Some(waits)) = waits(watch, pid).await else {
                        continue;
                    };
                    if self.said.is_none_or(|at| at.elapsed() >= SAY) {
                        say(&format!("{}, held by {}", waits.on, waits.holders));
                        self.said = Some(Instant::now());
                    }
                    self.seen = Some(waits);
                }
            }
        }
    }
}

/// What the process `b.pid`, which has a lock, is called, of its row `a` of
/// `pg_stat_activity`. Process 0 is how Postgres gives a prepared transaction, which has no
/// process. What Postgres does by itself, a vacuum above all, has no role, and its kind is
/// shown to a superuser and to a member of `pg_read_all_stats` alone.
const CALLED: &str = "CASE WHEN b.pid = 0 THEN 'a prepared transaction, in pg_prepared_xacts'
         WHEN a.pid IS NULL THEN 'ended since'
         ELSE coalesce(nullif(a.application_name, ''), a.usename::text, a.backend_type,
                       'a process of Postgres itself, such as an autovacuum worker')
    END";

/// What the process `pid` waits for, if it waits for a lock, and the connections that have
/// it. Those that wait for it too, ahead of this one, are left out: they go when it does.
async fn waits(watch: &Client, pid: i32) -> Result<Option<Waits>, tokio_postgres::Error> {
    let holders = watch
        .query(
            &format!(
                "SELECT b.pid, {CALLED},
                    extract(epoch FROM clock_timestamp() - a.xact_start)::bigint,
                    a.state, left(regexp_replace(a.query, '\\s+', ' ', 'g'), 60),
                    w.locktype, w.relation::regclass::text,
                    (w.classid::bigint << 32) | w.objid::bigint = $2
             FROM (SELECT * FROM pg_locks WHERE pid = $1 AND NOT granted LIMIT 1) w
                  CROSS JOIN (SELECT DISTINCT unnest(pg_blocking_pids($1)) AS pid) b
                  LEFT JOIN pg_stat_activity a ON a.pid = b.pid
             WHERE EXISTS (SELECT 1 FROM pg_locks h
                           WHERE h.granted AND coalesce(h.pid, 0) = b.pid
                             AND h.locktype = w.locktype
                             AND (h.relation, h.page, h.tuple, h.transactionid,
                                  h.classid, h.objid, h.objsubid)
                                 IS NOT DISTINCT FROM
                                 (w.relation, w.page, w.tuple, w.transactionid,
                                  w.classid, w.objid, w.objsubid))
             ORDER BY a.xact_start"
            ),
            &[&pid, &LOCK],
        )
        .await?;
    let Some(first) = holders.first() else {
        return Ok(None);
    };
    let on = match (
        first.get::<_, &str>(5),
        first.get::<_, Option<String>>(6),
        first.get::<_, Option<bool>>(7),
    ) {
        ("advisory", _, Some(true)) => {
            "another run of the migrations, a restore or an `instance create`".to_owned()
        }
        (_, Some(relation), _) => relation,
        // A row's, which Postgres has as the transaction that changed it.
        ("transactionid", ..) => "a row that another transaction has changed".to_owned(),
        (kind, ..) => format!("a lock ({kind})"),
    };
    Ok(Some(Waits {
        on,
        holders: clauses(&holders),
    }))
}

/// Takes the [`LOCK`] on `client`, for as long as its connection lasts or until
/// [`release`], and waits for whatever has it, which `beside` says. A connection that has
/// it is given it again. A run of the migrator takes it itself; what makes an instance or
/// fills an empty database takes it around the whole of that.
///
/// # Errors
///
/// The database's.
pub async fn alone(client: &Client, beside: &mut Beside<'_>) -> Result<(), MigrateError> {
    let pid = pid(client).await?;
    loop {
        let taken = client.execute("SELECT pg_advisory_lock($1)", &[&LOCK]);
        match beside.over(pid, taken).await {
            // A `lock_timeout` of the role's or the database's own.
            Err(e) if e.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => {}
            done => return Ok(done.map(|_| ())?),
        }
    }
}

/// How many connections to this database may be a server's or a worker's, beside this program's
/// own two, `client` and `watch`: those with a name of Triplespace's; those with the name these
/// have, which the database's URL may give to every program; and those with none, which is what
/// the releases gave that named no connection (03 §1.4). One of an older release composes what
/// a migration left to be composed, and does it as that release did. Another migration is none.
///
/// # Errors
///
/// The database's.
pub async fn others<C: GenericClient>(client: &C, watch: &C) -> Result<i64, tokio_postgres::Error> {
    let own: i32 = watch
        .query_one("SELECT pg_backend_pid()", &[])
        .await?
        .get(0);
    Ok(client
        .query_one(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND usename IS NOT NULL
               AND pid NOT IN (pg_backend_pid(), $1)
               AND (coalesce(application_name, '') = '' OR application_name LIKE 'triplespace%'
                    OR application_name = current_setting('application_name'))
               AND application_name IS DISTINCT FROM 'triplespace migrate'",
            &[&own],
        )
        .await?
        .get(0))
}

/// Gives back a [`LOCK`] that [`alone`] took.
///
/// # Errors
///
/// The database's.
pub async fn release(client: &Client) -> Result<(), MigrateError> {
    client
        .execute("SELECT pg_advisory_unlock($1)", &[&LOCK])
        .await?;
    Ok(())
}

async fn pid(client: &Client) -> Result<i32, tokio_postgres::Error> {
    Ok(client
        .query_one("SELECT pg_backend_pid()", &[])
        .await?
        .get(0))
}

/// One step of a run: a transaction.
#[derive(Clone, Copy)]
enum Step<'a> {
    /// The table `ops.migration`.
    Bookkeeping,
    /// A migration, with its row there.
    Migration(&'a str, &'a Migration),
    /// What is missing of the roles and grants.
    Grants,
}

impl std::fmt::Display for Step<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bookkeeping => f.write_str("the table `ops.migration`"),
            Self::Migration(crate_name, m) => write!(f, "{crate_name}/{}", m.name),
            Self::Grants => f.write_str("the grants"),
        }
    }
}

/// SHA-256 of the SQL, lower-case hex.
#[must_use]
pub fn checksum(sql: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(sql.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// `(crate, name, checksum)` of every migration the database records, in the order
/// applied, whether or not a binary at hand has it: what a backup records (0103 A11), so
/// that a backup of a database a newer binary migrated says so. Reads only; a database
/// without `ops.migration` has applied nothing.
///
/// # Errors
///
/// The database's.
pub async fn recorded<C: GenericClient>(
    client: &C,
) -> Result<Vec<(String, String, String)>, MigrateError> {
    let exists: bool = client
        .query_one("SELECT to_regclass('ops.migration') IS NOT NULL", &[])
        .await?
        .get(0);
    if !exists {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT crate_name, name, checksum FROM ops.migration
             ORDER BY applied_at, crate_name, name",
            &[],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// Carries out one step, in a transaction that waits for no lock longer than `each`. The
/// grants it gave are empty for the other steps.
async fn attempt(
    client: &mut Client,
    step: Step<'_>,
    each: Duration,
) -> Result<crate::grants::Ensured, MigrateError> {
    let tx = client.transaction().await?;
    tx.batch_execute(&format!(
        "SET LOCAL lock_timeout = '{}ms'",
        each.as_millis().max(1)
    ))
    .await?;
    let mut ensured = crate::grants::Ensured::default();
    match step {
        Step::Bookkeeping => tx.batch_execute(BOOKKEEPING).await?,
        Step::Migration(crate_name, m) => {
            tx.batch_execute(m.sql)
                .await
                .map_err(|source| MigrateError::Sql {
                    crate_name: crate_name.into(),
                    name: m.name.into(),
                    source,
                })?;
            tx.execute(
                "INSERT INTO ops.migration (crate_name, name, checksum) VALUES ($1, $2, $3)",
                &[&crate_name, &m.name, &checksum(m.sql)],
            )
            .await?;
        }
        Step::Grants => {
            ensured = crate::grants::ensure(&tx)
                .await
                .map_err(|source| MigrateError::Grants { source })?;
        }
    }
    tx.commit().await?;
    Ok(ensured)
}

const BOOKKEEPING: &str = "
CREATE SCHEMA IF NOT EXISTS ops;
CREATE TABLE IF NOT EXISTS ops.migration (
  crate_name text NOT NULL,
  name       text NOT NULL,
  checksum   text NOT NULL,
  applied_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (crate_name, name)
);";

impl Migrator {
    /// No migrations yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a crate's migrations after the ones so far.
    #[must_use]
    pub fn with(mut self, crate_name: &'static str, migrations: &'static [Migration]) -> Self {
        self.sets.push((crate_name, migrations));
        self
    }

    /// Runs [`crate::grants::ensure`] after every [`Migrator::apply`]: for a set that
    /// includes `triplespace-db`'s `0004_roles` and the migrations its grants name.
    #[must_use]
    pub fn with_grants(mut self) -> Self {
        self.grants = true;
        self
    }

    /// Every migration in order.
    pub fn migrations(&self) -> impl Iterator<Item = (&'static str, &'static Migration)> + '_ {
        self.sets
            .iter()
            .flat_map(|(c, ms)| ms.iter().map(move |m| (*c, m)))
    }

    /// Waits as `patience` says, in place of [`PATIENCE`].
    #[must_use]
    pub fn with_patience(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    /// Applies every migration not yet recorded, in order, each in its own transaction
    /// with its bookkeeping row; stops at the first failure. Then, for a migrator made
    /// `with_grants`, creates any missing role and gives every missing grant, in one
    /// transaction. Waits for other runs, and no longer than [`PATIENCE`] for anything else
    /// (see the module's documentation).
    ///
    /// # Errors
    ///
    /// The database's; [`MigrateError::Changed`] and [`MigrateError::Newer`], before
    /// anything is applied; [`MigrateError::Held`].
    pub async fn apply(&self, client: &mut Client) -> Result<Applied, MigrateError> {
        self.apply_beside(client, &mut Beside::default()).await
    }

    /// [`Migrator::apply`], with what it waits for found out and said by `beside`.
    ///
    /// # Errors
    ///
    /// As [`Migrator::apply`].
    pub async fn apply_beside(
        &self,
        client: &mut Client,
        beside: &mut Beside<'_>,
    ) -> Result<Applied, MigrateError> {
        alone(client, beside).await?;
        let done = self.run(client, beside).await;
        // One that failed has said why; a connection that is gone has no lock.
        let released = release(client).await;
        let done = done?;
        released?;
        Ok(done)
    }

    async fn run(
        &self,
        client: &mut Client,
        beside: &mut Beside<'_>,
    ) -> Result<Applied, MigrateError> {
        self.prepare(client, beside).await?;
        // A changed migration first, as the more particular complaint; then a database
        // ahead of this binary. Neither applies anything.
        let recorded = recorded(&*client).await?;
        for (crate_name, m) in self.migrations() {
            let current = checksum(m.sql);
            if let Some((_, _, sum)) = recorded
                .iter()
                .find(|(c, n, _)| c == crate_name && n == m.name)
                && *sum != current
            {
                return Err(MigrateError::Changed {
                    crate_name: crate_name.into(),
                    name: m.name.into(),
                    recorded: sum.clone(),
                    current,
                });
            }
        }
        let newer = self.unknown(&*client).await?;
        if !newer.is_empty() {
            return Err(MigrateError::Newer(newer));
        }
        // Roles first, outside the migrations' transactions, so that `0004_roles` finds
        // them made rather than racing another database's run to make them.
        let created_roles = self.roles(client).await?;
        let mut report = Applied::default();
        for (crate_name, m) in self.migrations() {
            let of = (crate_name.to_owned(), m.name.to_owned());
            if recorded.iter().any(|(c, n, _)| (c, n) == (&of.0, &of.1)) {
                report.skipped.push(of);
                continue;
            }
            self.step(client, beside, Step::Migration(crate_name, m))
                .await?;
            report.applied.push(of);
        }
        if self.grants {
            let mut ensured = self.step(client, beside, Step::Grants).await?;
            ensured.created_roles = created_roles;
            report.grants = Some(ensured);
        }
        Ok(report)
    }

    /// Creates the bookkeeping table if there is none.
    async fn prepare(
        &self,
        client: &mut Client,
        beside: &mut Beside<'_>,
    ) -> Result<(), MigrateError> {
        let made: bool = client
            .query_one("SELECT to_regclass('ops.migration') IS NOT NULL", &[])
            .await?
            .get(0);
        if !made {
            self.step(client, beside, Step::Bookkeeping).await?;
        }
        Ok(())
    }

    /// Creates the roles the server lacks, for a migrator made `with_grants`.
    async fn roles(&self, client: &Client) -> Result<Vec<String>, MigrateError> {
        if !self.grants {
            return Ok(Vec::new());
        }
        crate::grants::ensure_roles(client)
            .await
            .map_err(|source| MigrateError::Grants { source })
    }

    /// Carries out one step, tried again for as long as the patience lasts where it was not
    /// given a lock. The first time does not count as waiting: a migration may have worked
    /// for hours before it came to the lock.
    async fn step(
        &self,
        client: &mut Client,
        beside: &mut Beside<'_>,
        step: Step<'_>,
    ) -> Result<crate::grants::Ensured, MigrateError> {
        let Patience { each, whole } = self.patience;
        let pid = pid(client).await?;
        beside.seen = None;
        let mut first = None;
        loop {
            match beside.over(pid, attempt(client, step, each)).await {
                Err(e) if e.is_for_a_lock() => {}
                done => return done,
            }
            let since = first.get_or_insert_with(Instant::now).elapsed();
            if since >= whole {
                let (on, holders) = match beside.seen.take() {
                    Some(seen) => (seen.on, seen.holders),
                    None => ("a lock".into(), "another connection".into()),
                };
                return Err(MigrateError::Held {
                    step: step.to_string(),
                    waited: each + since,
                    on,
                    holders,
                });
            }
            // What came behind it has its turn.
            tokio::time::sleep(each).await;
        }
    }

    /// Brings an empty database to the schema a backup was written under (0103 §4, A11):
    /// applies, in this binary's order, exactly the migrations `recorded` names, each
    /// `(crate, name, checksum)`, and none of the later ones, which [`Migrator::apply`]
    /// then runs over the backup's rows as it would have over the live database's. Makes
    /// the roles, for a migrator made `with_grants`, but gives no grants: they name tables
    /// later migrations make. Returns whether this binary has migrations the backup lacks.
    ///
    /// # Errors
    ///
    /// [`MigrateError::Unknown`] for a migration this binary lacks, and
    /// [`MigrateError::Changed`] for one whose SQL differs from what the backup recorded.
    pub async fn apply_recorded(
        &self,
        client: &mut tokio_postgres::Client,
        recorded: &[(String, String, String)],
    ) -> Result<bool, MigrateError> {
        // Before anything is made: a backup this binary cannot restore, for a migration
        // it lacks or one whose SQL has changed since, leaves the database as it was.
        for (crate_name, name, sum) in recorded {
            let Some((_, m)) = self
                .migrations()
                .find(|(c, m)| c == crate_name && m.name == name)
            else {
                return Err(MigrateError::Unknown {
                    crate_name: crate_name.clone(),
                    name: name.clone(),
                });
            };
            let current = checksum(m.sql);
            if *sum != current {
                return Err(MigrateError::Changed {
                    crate_name: crate_name.clone(),
                    name: m.name.into(),
                    recorded: sum.clone(),
                    current,
                });
            }
        }
        // The database is empty, or the restore's own: nothing else has a lock in it.
        let beside = &mut Beside::default();
        alone(client, beside).await?;
        let done = self.run_recorded(client, beside, recorded).await;
        let released = release(client).await;
        let done = done?;
        released?;
        Ok(done)
    }

    async fn run_recorded(
        &self,
        client: &mut Client,
        beside: &mut Beside<'_>,
        recorded: &[(String, String, String)],
    ) -> Result<bool, MigrateError> {
        self.prepare(client, beside).await?;
        self.roles(client).await?;
        let mut older = false;
        for (crate_name, m) in self.migrations() {
            if !recorded
                .iter()
                .any(|(c, n, _)| c == crate_name && n == m.name)
            {
                older = true;
                continue;
            }
            let applied = client
                .query_opt(
                    "SELECT 1 FROM ops.migration WHERE crate_name = $1 AND name = $2",
                    &[&crate_name, &m.name],
                )
                .await?;
            if applied.is_none() {
                self.step(client, beside, Step::Migration(crate_name, m))
                    .await?;
            }
        }
        Ok(older)
    }

    /// The `(crate, name)` of every migration the database records that this binary does
    /// not have, in the order applied: none, unless a newer binary migrated the database
    /// (0033 A31). [`Migrator::status`] and [`Migrator::pending`] see only this binary's
    /// migrations, so a database ahead of the binary looks to them like one in step.
    pub async fn unknown<C: GenericClient>(
        &self,
        client: &C,
    ) -> Result<Vec<(String, String)>, MigrateError> {
        Ok(recorded(client)
            .await?
            .into_iter()
            .filter(|(c, n, _)| !self.migrations().any(|(mc, m)| mc == c && m.name == n))
            .map(|(c, n, _)| (c, n))
            .collect())
    }

    /// The `(crate, name)` of every migration the database has not applied, in order:
    /// what `triplespace migrate` would apply, and what a server refuses to start over.
    pub async fn pending<C: GenericClient>(
        &self,
        client: &C,
    ) -> Result<Vec<(String, String)>, MigrateError> {
        Ok(self
            .status(client)
            .await?
            .into_iter()
            .filter(|s| s.applied_at.is_none())
            .map(|s| (s.crate_name, s.name))
            .collect())
    }

    /// The status of every migration against the database. Reads only: a database without
    /// `ops.migration` has applied nothing, and the server, which asks before it starts,
    /// connects as a login that may not create the table (0013 §4, A99).
    pub async fn status<C: GenericClient>(&self, client: &C) -> Result<Vec<Status>, MigrateError> {
        let recorded: bool = client
            .query_one("SELECT to_regclass('ops.migration') IS NOT NULL", &[])
            .await?
            .get(0);
        let rows = if recorded {
            client
                .query(
                    "SELECT crate_name, name, applied_at FROM ops.migration",
                    &[],
                )
                .await?
        } else {
            Vec::new()
        };
        let mut out = Vec::new();
        for (crate_name, m) in self.migrations() {
            let applied_at = rows
                .iter()
                .find(|r| r.get::<_, String>(0) == crate_name && r.get::<_, String>(1) == m.name)
                .map(|r| r.get::<_, std::time::SystemTime>(2));
            out.push(Status {
                crate_name: crate_name.into(),
                name: m.name.into(),
                checksum: checksum(m.sql),
                applied_at,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_checksums() {
        let m = crate::migrator();
        let names: Vec<_> = m
            .migrations()
            .map(|(c, m)| format!("{c}/{}", m.name))
            .collect();
        assert_eq!(names[0], "scatter-log-postgres/0001_log");
        assert_eq!(names[1], "scatter-log-postgres/0002_partition_origin");
        assert_eq!(names[2], "scatter-log-postgres/0003_record_autovacuum");
        assert_eq!(names[3], "scatter-log-postgres/0004_manifest_key");
        assert_eq!(names[4], "scatter-log-postgres/0005_append_only");
        assert_eq!(names[5], "scatter-log-postgres/0006_newest_at");
        assert_eq!(names[6], "scatter-log-postgres/0007_partition_attached");
        assert_eq!(names[7], "scatter-log-postgres/0008_partition_truncate");
        assert_eq!(names[8], "triplespace-db/0001_ops");
        assert!(names.last().unwrap().ends_with("0113_source_types"));
        assert_eq!(LOCK, i64::from_be_bytes(*b"migrates"));
        assert_eq!(checksum("").len(), 64);
        assert_ne!(checksum("a"), checksum("b"));
    }

    /// 0013 A142: what has a lock is called what it is, also where it is no connection of a
    /// role's, of which Postgres says less.
    #[tokio::test]
    async fn what_has_a_lock_is_called_what_it_is() {
        let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
            eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
            return;
        };
        let pool = crate::pool::pool(&url, 1).unwrap();
        let client = pool.get().await.unwrap();
        for (blocking, activity, called) in [
            (7, "7, 'psql', 'ts_owner', 'client backend'", "psql"),
            (7, "7, '', 'ts_owner', 'client backend'", "ts_owner"),
            (7, "7, '', NULL, 'autovacuum worker'", "autovacuum worker"),
            // As a role that is no superuser sees it.
            (
                7,
                "7, '', NULL, NULL",
                "a process of Postgres itself, such as an autovacuum worker",
            ),
            (7, "NULL::int, NULL, NULL, NULL", "ended since"),
            (
                0,
                "NULL::int, NULL, NULL, NULL",
                "a prepared transaction, in pg_prepared_xacts",
            ),
        ] {
            let row = client
                .query_one(
                    &format!(
                        "SELECT {CALLED} FROM (VALUES ({blocking})) b (pid),
                                (VALUES ({activity})) a
                                (pid, application_name, usename, backend_type)"
                    ),
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(row.get::<_, String>(0), called, "{activity}");
        }
    }
}
