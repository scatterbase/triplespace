//! `ops.rebuild`, the mark of a rebuild that has begun and not finished, and the lock that
//! puts every unit of work before a rebuild or after it (03 §6.1; 0013 A133, A134, A144).
//!
//! A rebuild empties every view in one transaction and replays the log in many. Until the
//! last of them commits, and for as long as a rebuild that stopped is not run again, the
//! views can hold a page and not yet the record that hides it, so nothing may be served
//! from them and nothing may be worked out from them. The mark says so. It is set and
//! committed before the views are emptied, so no reader sees them emptied without it, and
//! taken away once they are whole and the caches of what they held are gone.
//!
//! **What was being read.** A request reads the mark once, as it finds its tenant, and the
//! views in many statements after it. So between the mark and the emptying the rebuild waits
//! ([`READS`]): what was being answered goes on from whole views, and nothing new
//! is begun on them.
//!
//! **What reads it.** The lookup of a request's tenant, in the statement that reads the
//! tenants (`triplespace_projections::tenants::served`), so an instance under the mark has
//! none to answer for; every unit of work ([`begin`]), so nothing is composed, written or
//! queued; every command's connection, but for those that work from the log; and the
//! server's background work, which waits.
//!
//! **The lock.** The mark keeps out what begins after the views are emptied. What had begun
//! before would commit beside the replay: a record the replay had read past, or an erasure
//! of one it had read. So every unit of work shares [`LOCK`] until it ends, taken before it
//! reads the mark, and a rebuild takes the lock alone before it sets the mark
//! ([`alone`]): it waits for what is open. A unit of work never waits for the lock, since it
//! may be opened inside another that the rebuild waits for: one that is not given it, while
//! a rebuild waits or empties, is refused as under the mark.
//!
//! **Which rebuild.** Each has a name of its own ([`set`]), so that where a second begins
//! while a first is still at work, the first cannot take away the second's mark, nor go on
//! filling the views the second emptied. A rebuild's own units of work hold its mark and not
//! the lock.
//!
//! **Whose.** A restore sets the mark before it writes anything the views are made of, and
//! holds it to its last step ([`Mark::restore`]): its own rebuild works under it, and no
//! other takes it over, since what a restore that stopped has left is half an instance,
//! which no rebuild completes.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, GenericClient, Row, SimpleQueryMessage};

/// The advisory lock every unit of work shares and a rebuild takes alone: `rebuilds` as a
/// number. It is held to the end of the transaction that took it.
pub const LOCK: i64 = 0x7265_6275_696c_6473;

/// What [`begin`] sends, [`LOCK`] written out.
const BEGIN: &str = "BEGIN; SELECT pg_try_advisory_xact_lock_shared(8243102949390967923); \
                     SELECT run, restore FROM ops.rebuild";

/// What it sends for the units of work of the rebuild that set the mark.
const BEGIN_OURS: &str = "BEGIN; SELECT run, restore FROM ops.rebuild FOR SHARE";

/// What refuses to work while the mark stands says why, and what to run.
pub const STANDING: &str = "the views are not whole, or about to be emptied: a rebuild has \
                            begun and has not made them all again, so nothing reads them or \
                            writes to them until it has; if none is running, one stopped \
                            before its end: run `triplespace rebuild`, which starts over from \
                            the log";

/// What it says where the mark is a restore's.
pub const RESTORING: &str = "the instance is not whole: a restore has not come to its end, so \
                             nothing reads it or writes to it until it has; if none is \
                             running, one stopped before its end, and what it left is half an \
                             instance, which no rebuild completes: run `triplespace restore` \
                             again, into an empty database";

/// What a unit of work is told that is not given the [`LOCK`]: there is no mark yet, and a
/// rebuild is about to set it.
pub const BEGINNING: &str = "a `triplespace rebuild` is about to empty the views: it waits for \
                             what was open before it, and nothing else opens until it has ended";

/// What a rebuild says that finds the mark to be another's since.
pub const SUPERSEDED: &str = "another `triplespace rebuild` has begun since this one did, and \
                              makes the views now; this one stops";

/// Whether an error is, or passes on, the refusal of a unit of work or of a connection
/// because of a rebuild or a restore: it will be given once that has ended, and was refused
/// for nothing that the caller did.
#[must_use]
pub fn refused(error: &str) -> bool {
    [STANDING, RESTORING, BEGINNING]
        .iter()
        .any(|why| error.contains(why))
}

/// The mark: a rebuild that has not finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// When it began, as Postgres writes it.
    pub started: String,
    /// Whether it is a restore's, which only that restore takes away.
    pub restore: bool,
}

impl Mark {
    /// What refuses to work while it stands says.
    #[must_use]
    pub fn why(&self) -> &'static str {
        why(self.restore)
    }
}

const fn why(restore: bool) -> &'static str {
    if restore { RESTORING } else { STANDING }
}

/// The mark, and `None` where the views are whole. A database without the table, one no
/// migration has reached, has no mark.
///
/// # Errors
///
/// The database's.
pub async fn standing<C: GenericClient>(client: &C) -> Result<Option<Mark>, tokio_postgres::Error> {
    // Asked first, and not found out by a failure, which would end a caller's transaction.
    let made: bool = client
        .query_one("SELECT to_regclass('ops.rebuild') IS NOT NULL", &[])
        .await?
        .get(0);
    if !made {
        return Ok(None);
    }
    Ok(client
        .query_opt("SELECT started::text, restore FROM ops.rebuild", &[])
        .await?
        .map(|r| Mark {
            started: r.get(0),
            restore: r.get(1),
        }))
}

/// How a unit of work finds the views as it opens ([`begin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Whole, and no rebuild empties them before it ends.
    Whole,
    /// Under the mark of the rebuild `run`; `why` refuses whatever is not its own.
    Marked {
        /// Its name.
        run: String,
        /// [`STANDING`] or [`RESTORING`].
        why: &'static str,
    },
    /// Whole, and about to be emptied.
    Beginning,
}

/// Opens a transaction on `client`, takes its share of the [`LOCK`] without waiting, and
/// then reads the mark, in one round trip and three statements: the mark is read in a
/// snapshot from after the lock, so that a rebuild that had it before has either left its
/// mark to be seen or changed nothing. With `ours`, which is for the units of work of the
/// rebuild that set the mark, no share is taken, and the mark is held as it is until the
/// transaction ends, so that another rebuild empties the views before this unit of work or
/// after it.
///
/// Unless what it finds is [`Found::Whole`], or a mark of the caller's own, the transaction
/// is the caller's to roll back.
///
/// # Errors
///
/// The database's.
pub async fn begin(client: &Client, ours: bool) -> Result<Found, tokio_postgres::Error> {
    let answer = client
        .simple_query(if ours { BEGIN_OURS } else { BEGIN })
        .await?;
    let mut found = Found::Whole;
    for m in &answer {
        let SimpleQueryMessage::Row(row) = m else {
            continue;
        };
        match (row.get(0), row.len()) {
            // The mark says more than the lock: it is taken away under the lock, too.
            (Some(run), 2) => {
                found = Found::Marked {
                    run: run.to_owned(),
                    why: why(row.get(1) == Some("t")),
                };
            }
            (Some("f"), 1) => found = Found::Beginning,
            _ => {}
        }
    }
    Ok(found)
}

/// Takes a share of the [`LOCK`] on `client` without waiting, and then reads the mark: `None`
/// where a unit of work may go on, and otherwise why not. Inside a transaction, which is for
/// one that writes the log or goes by the views and is not a [`begin`]'s, the share is held
/// until it ends; outside one it is given back at once, and the answer says how things stand.
///
/// # Errors
///
/// The database's.
pub async fn share<C: GenericClient>(
    client: &C,
) -> Result<Option<&'static str>, tokio_postgres::Error> {
    let given: bool = client
        .query_one("SELECT pg_try_advisory_xact_lock_shared($1)", &[&LOCK])
        .await?
        .get(0);
    if let Some(mark) = standing(client).await? {
        return Ok(Some(mark.why()));
    }
    Ok((!given).then_some(BEGINNING))
}

/// [`share`] in the statement that opens a transaction, for a caller that takes nothing but
/// the database's error: the refusal is raised as one ([`refused`] knows it), and the
/// transaction is then the caller's to roll back.
pub(crate) fn begin_or_raise() -> String {
    // Each statement of the block has a snapshot of its own, as in `begin`.
    format!(
        "BEGIN; DO $rebuild$
         DECLARE given boolean := pg_try_advisory_xact_lock_shared({LOCK}); theirs boolean;
         BEGIN
           SELECT restore INTO theirs FROM ops.rebuild;
           IF theirs THEN RAISE EXCEPTION USING MESSAGE = '{RESTORING}'; END IF;
           IF NOT theirs THEN RAISE EXCEPTION USING MESSAGE = '{STANDING}'; END IF;
           IF NOT given THEN RAISE EXCEPTION USING MESSAGE = '{BEGINNING}'; END IF;
         END $rebuild$"
    )
}

/// How long something that needs a lock waits for what others have open: a rebuild for the
/// units of work that are open before it, and a migration for its tables ([`crate::migrate`]).
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// After this, and each time it has passed again, it leaves the lock's queue, and a
    /// rebuild says what it waits for.
    pub each: Duration,
    /// After this it gives up.
    pub whole: Duration,
}

/// How many seconds a rebuild leaves the views whole under its mark, where nobody says
/// otherwise, for the requests that were being answered from them to end (0013 A144).
/// Nothing says when the last of them has; this is some thirty times the slowest answer
/// measured beside a rebuild.
pub const READS: u64 = 10;

impl Default for Patience {
    /// A unit of work is a request's, or a block of a load's: seconds at most. Until the
    /// wait is given up, nothing is written, so it is minutes and not hours.
    fn default() -> Self {
        Self {
            each: Duration::from_secs(5),
            whole: Duration::from_mins(10),
        }
    }
}

/// Why a rebuild has not the views to itself.
#[derive(Debug, thiserror::Error)]
pub enum AloneError {
    /// The database's.
    #[error(transparent)]
    Database(#[from] tokio_postgres::Error),
    /// Something that was open before it did not end.
    #[error(
        "waited {} s for what was open before, and gave up: {holders}. If that is work, let it \
         end; if it is stuck, end it with `SELECT pg_terminate_backend(<pid>)`; then run this \
         again",
        .waited.as_secs()
    )]
    Held {
        /// How long it waited.
        waited: Duration,
        /// What holds the lock.
        holders: String,
    },
}

/// Takes the [`LOCK`] alone, in the caller's transaction, which holds nothing yet: it waits
/// for every unit of work that is open, and from then on none is given a share. `say` is
/// told, now and then, what it waits for.
///
/// # Errors
///
/// The database's, or `patience` ran out: the caller's transaction has then changed nothing.
pub async fn alone<C: GenericClient>(
    client: &C,
    patience: Patience,
    mut say: impl FnMut(&str),
) -> Result<(), AloneError> {
    let began = Instant::now();
    loop {
        let each = patience
            .each
            .min(patience.whole.saturating_sub(began.elapsed()))
            .as_millis()
            .max(1);
        // Waited for in the lock's queue, and not by trying, or units of work that follow
        // each other closely would keep it for ever; and a turn at a time, so that what has
        // it can be named, and a rebuild that was killed does not stay in the queue.
        client
            .batch_execute(&format!(
                "SAVEPOINT alone; SET LOCAL lock_timeout = '{each}ms'"
            ))
            .await?;
        let taken = client
            .execute("SELECT pg_advisory_xact_lock($1)", &[&LOCK])
            .await;
        match taken {
            Ok(_) => {
                client
                    .batch_execute("SET LOCAL lock_timeout TO DEFAULT; RELEASE SAVEPOINT alone")
                    .await?;
                return Ok(());
            }
            Err(e) if e.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => {
                client
                    .batch_execute("ROLLBACK TO SAVEPOINT alone; RELEASE SAVEPOINT alone")
                    .await?;
            }
            Err(e) => return Err(e.into()),
        }
        let holders = holders(client).await?;
        let waited = began.elapsed();
        if waited >= patience.whole {
            return Err(AloneError::Held { waited, holders });
        }
        say(&holders);
    }
}

/// What holds the [`LOCK`], a clause for each connection: its process, what it calls itself,
/// how long it has been open, and what it does.
async fn holders<C: GenericClient>(client: &C) -> Result<String, tokio_postgres::Error> {
    let rows = client
        .query(
            "SELECT a.pid, coalesce(nullif(a.application_name, ''), a.usename::text, ''),
                    extract(epoch FROM clock_timestamp() - a.xact_start)::bigint,
                    a.state, left(regexp_replace(a.query, '\\s+', ' ', 'g'), 60)
             FROM pg_locks l JOIN pg_stat_activity a USING (pid)
             WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND (l.classid::bigint << 32) | l.objid::bigint = $1
             ORDER BY a.xact_start",
            &[&LOCK],
        )
        .await?;
    if rows.is_empty() {
        // Ended since, and another given its turn before this was.
        return Ok("units of work that came between".into());
    }
    Ok(clauses(&rows))
}

/// A clause for each connection: its process, what it calls itself, how many seconds its
/// transaction has been open, its state and what it does, in that order in `rows`. A role
/// that is no superuser's and has not `pg_read_all_stats` sees the first two of another
/// role's connection, and no more.
pub(crate) fn clauses(rows: &[Row]) -> String {
    let clause = |r: &Row| {
        let (pid, name) = (r.get::<_, i32>(0), r.get::<_, String>(1));
        let mut said = format!("process {pid} ({name})");
        if let Some(seconds) = r.get::<_, Option<i64>>(2) {
            let _ = write!(said, ", open for {seconds} s");
        }
        if let (Some(state), Some(query)) =
            (r.get::<_, Option<String>>(3), r.get::<_, Option<String>>(4))
        {
            let _ = write!(said, ", {state}: `{query}`");
        }
        said
    };
    rows.iter().map(clause).collect::<Vec<_>>().join("; ")
}

/// The mark as a rebuild has just set it ([`set`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// This rebuild's name.
    pub run: String,
    /// Whether no mark stood before it. The views were then whole, and until this rebuild
    /// empties them the mark can be taken away again; under an earlier rebuild's they may be
    /// as that one left them.
    pub first: bool,
}

/// Sets the mark, before the views are emptied, in place of one an earlier rebuild left.
/// `None` where a restore's stands in the way, which only that restore takes away.
///
/// # Errors
///
/// The database's.
pub async fn set<C: GenericClient>(client: &C) -> Result<Option<Set>, tokio_postgres::Error> {
    Ok(client
        .query_opt(
            // What is asked beside the insert is answered as things were before it.
            "INSERT INTO ops.rebuild DEFAULT VALUES
             ON CONFLICT (one) DO UPDATE SET run = EXCLUDED.run, started = EXCLUDED.started
               WHERE NOT ops.rebuild.restore
             RETURNING run::text, NOT EXISTS (SELECT 1 FROM ops.rebuild)",
            &[],
        )
        .await?
        .map(|r| Set {
            run: r.get(0),
            first: r.get(1),
        }))
}

/// Whether the mark is that of the rebuild `run`.
///
/// # Errors
///
/// The database's.
pub async fn stands<C: GenericClient>(
    client: &C,
    run: &str,
) -> Result<bool, tokio_postgres::Error> {
    client
        .query_opt("SELECT 1 FROM ops.rebuild WHERE run::text = $1", &[&run])
        .await
        .map(|r| r.is_some())
}

/// Sets a restore's mark, on a database that has none. Returns the restore's name.
///
/// # Errors
///
/// The database's.
pub async fn set_for_restore<C: GenericClient>(
    client: &C,
) -> Result<String, tokio_postgres::Error> {
    Ok(client
        .query_one(
            "INSERT INTO ops.rebuild (restore) VALUES (true) RETURNING run::text",
            &[],
        )
        .await?
        .get(0))
}

/// Takes the mark of the rebuild `run` away: the views are whole, made again or not emptied.
/// `false` where it is no longer that rebuild's.
///
/// # Errors
///
/// The database's.
pub async fn clear<C: GenericClient>(client: &C, run: &str) -> Result<bool, tokio_postgres::Error> {
    client
        .execute("DELETE FROM ops.rebuild WHERE run::text = $1", &[&run])
        .await
        .map(|n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_known_wherever_it_is_passed_on() {
        for why in [STANDING, RESTORING, BEGINNING] {
            assert!(refused(&format!("backend: {why}")), "{why}");
            // Quoted by `begin_or_raise`.
            assert!(!why.contains('\''), "{why}");
        }
        assert!(!refused(SUPERSEDED), "that rebuild does not go on");
        assert!(!refused("connection closed"));
    }

    #[test]
    fn the_lock_is_the_one_every_unit_of_work_shares() {
        assert_eq!(LOCK, i64::from_be_bytes(*b"rebuilds"));
        assert!(BEGIN.contains(&format!("({LOCK})")), "{BEGIN}");
    }
}
