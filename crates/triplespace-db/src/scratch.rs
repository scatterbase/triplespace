//! Scratch databases for tests: a test that makes one registers it here, and it is dropped
//! when the test's thread ends, whether the test passed or panicked. The test harness runs
//! each test on a thread of its own, so the thread's end is the test's.
//!
//! The databases are on the server `TRIPLESPACE_TEST_DATABASE_URL` names, which is also the
//! connection the drop uses.
//!
//! A test names its database with [`name`], which adds the run's process ID: two runs of the
//! tests on one server, from two worktrees or two sessions, then have databases of their
//! own, where a name shared between them had each run drop the other's
//! (`docs/testing/gotchas.md`). A run that is killed leaves its databases behind, and the
//! next run of the same test drops them once it sees that their process is gone.

use std::cell::RefCell;

/// The databases this thread made, dropped with it.
#[derive(Default)]
struct Made(Vec<String>);

impl Drop for Made {
    fn drop(&mut self) {
        let names = std::mem::take(&mut self.0);
        if names.is_empty() {
            return;
        }
        let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
            return;
        };
        // The test's runtime is gone by now: drop them on a thread with one of its own.
        let _ = std::thread::spawn(move || drop_now(&url, &names)).join();
    }
}

thread_local! {
    static MADE: RefCell<Made> = RefCell::new(Made::default());
}

/// Drops `names` on the server at `url`, ignoring failures: a database already gone is
/// what was wanted.
fn drop_now(url: &str, names: &[String]) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    runtime.block_on(async {
        let Ok((client, connection)) = tokio_postgres::connect(url, tokio_postgres::NoTls).await
        else {
            return;
        };
        tokio::spawn(connection);
        for name in names {
            let _ = client
                .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                .await;
        }
        // What a killed run of the same tests left: databases of the same base whose
        // process is gone.
        for name in names {
            let Some((base, _)) = name.rsplit_once(RUN) else {
                continue;
            };
            let pattern = format!("{}{RUN}%", base.replace('_', "\\_"));
            let Ok(rows) = client
                .query(
                    "SELECT datname::text FROM pg_database WHERE datname LIKE $1",
                    &[&pattern],
                )
                .await
            else {
                continue;
            };
            for row in rows {
                let left: String = row.get(0);
                let gone = left
                    .rsplit_once(RUN)
                    .and_then(|(_, pid)| pid.parse::<u32>().ok())
                    .is_some_and(|pid| !running(pid));
                if gone {
                    let _ = client
                        .batch_execute(&format!("DROP DATABASE IF EXISTS {left} WITH (FORCE)"))
                        .await;
                }
            }
        }
    });
}

/// What separates a database's base name from its run's process ID.
const RUN: &str = "_p";

/// This run's database for `base`: `{base}_p{process ID}`, so that two runs of the tests on
/// one server do not drop each other's databases.
#[must_use]
pub fn name(base: &str) -> String {
    format!("{base}{RUN}{}", std::process::id())
}

/// Whether a process with this ID is running, as far as this one can tell: where that
/// cannot be asked, it is taken to be, so that nothing of a live run is dropped.
fn running(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    if !cfg!(unix) {
        return true;
    }
    // `kill -0` signals nothing: it fails only when there is no such process (a process of
    // another user answers "not permitted", which `kill` reports on stderr and by status,
    // so such a database is dropped; the tests' server is the developer's own).
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .map_or(true, |s| s.success())
}

/// Drops the database `name` when this thread ends: call it right after creating one.
pub fn drop_at_thread_end(name: &str) {
    MADE.with_borrow_mut(|m| m.0.push(name.to_string()));
}

/// `url` connecting as `role`: the role is set when each connection opens (`-c role=…`), as
/// a login granted it would be. The test user needs `SET` on the role
/// (`docs/testing/gotchas.md`).
#[must_use]
pub fn as_role(url: &str, role: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}options=-c%20role%3D{role}")
}

/// The server's pools for a test against `url`, each part connecting as its own role
/// (0013 §4, A99), so that a test fails where a part reaches a table its role may not.
///
/// # Panics
///
/// If a pool cannot be built from the URL.
#[must_use]
pub fn pools(url: &str, size: usize) -> crate::pool::Pools {
    use crate::grants::role;
    crate::pool::Pools::new(
        &as_role(url, role::SERVER),
        Some(&as_role(url, role::ACCOUNTS)),
        Some(&as_role(url, role::NOTIFY)),
        size,
    )
    .expect("pools")
}
