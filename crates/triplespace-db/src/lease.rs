//! One connection per pool for each request (0013 §4, A118).
//!
//! A request that held a pooled connection and took a second from the same pool, as
//! every write did when its unit of work opened, deadlocked the pool once as many such
//! requests were in flight as it had connections: each held one and waited for another.
//! Inside a [`scoped`] request, [`get`] instead hands every acquisition from a pool the
//! same connection, a lease shared by the request's handles to it, and a unit of work
//! runs `BEGIN … COMMIT` on that connection ([`Conn::begin_unit`]) rather than on one of
//! its own. A request therefore holds at most one connection of each pool, and waiting
//! for it never waits on itself.
//!
//! The lease is kept while any handle to it is: a request that lets go of its connection
//! between steps gives it back to the pool, as before. Outside a scope (the command
//! line, the worker, a task a request spawned) [`get`] takes a connection of the
//! caller's own, as [`Pool::get`] does.
//!
//! While a unit of work is open on the lease, the request's other reads on it run inside
//! that transaction and see what it has written so far. A unit of work opened while
//! another is open on the lease cannot share it and takes a connection of its own, as
//! every unit of work did before. A lease left inside a transaction, because a unit of
//! work on it ended without `COMMIT` or `ROLLBACK`, is discarded when the request lets go
//! of it rather than given back to the pool.
//!
//! The scope also keeps what became of the request's units of work where a rebuild stands in
//! their way ([`refused`]), so that a request that could do nothing for it is answered as one
//! under the mark is, whatever its handler made of the error (03 §6.1; 0013 A134).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use deadpool_postgres::{ClientWrapper, Object, Pool, PoolError};

/// A connection shared by a request's handles to it.
#[derive(Debug)]
struct Lease {
    object: Option<Object>,
    /// A unit of work is open on it.
    in_unit: AtomicBool,
    /// A unit of work ended on it without `COMMIT` or `ROLLBACK`: it is inside a
    /// transaction, and is not given back to the pool.
    abandoned: AtomicBool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(object) = self.object.take()
            && self.abandoned.load(Ordering::Acquire)
        {
            drop(Object::take(object));
        }
    }
}

/// A pooled connection: the caller's own, or the request's lease of it ([`get`]). It
/// dereferences as [`Object`] does.
#[derive(Debug)]
pub struct Conn(Inner);

#[derive(Debug)]
enum Inner {
    Own(Box<Object>),
    Leased(Arc<Lease>),
}

impl std::ops::Deref for Conn {
    type Target = ClientWrapper;

    fn deref(&self) -> &ClientWrapper {
        match &self.0 {
            Inner::Own(object) => object,
            Inner::Leased(lease) => lease.object.as_ref().expect("held until dropped"),
        }
    }
}

impl From<Object> for Conn {
    fn from(object: Object) -> Self {
        Self(Inner::Own(Box::new(object)))
    }
}

impl Conn {
    /// Marks a unit of work as open on this connection. `false` for a request's lease
    /// that already has one open: the unit of work must take a connection of its own.
    #[must_use]
    pub fn begin_unit(&self) -> bool {
        match &self.0 {
            Inner::Own(_) => true,
            Inner::Leased(lease) => !lease.in_unit.swap(true, Ordering::AcqRel),
        }
    }

    /// Marks the unit of work as ended with `COMMIT` or `ROLLBACK`.
    pub fn end_unit(&self) {
        if let Inner::Leased(lease) = &self.0 {
            lease.in_unit.store(false, Ordering::Release);
        }
    }

    /// Opens a transaction on this connection as a unit of work, for a caller that holds
    /// it through `&` and so cannot use [`tokio_postgres::Client::transaction`]. `false`,
    /// opening none, when a unit of work is open on it already. End it with
    /// [`Self::finish`].
    ///
    /// It shares the lock every unit of work shares ([`crate::rebuild::LOCK`]), and is
    /// refused where a rebuild has the views, or waits for them.
    ///
    /// # Errors
    ///
    /// The database's, the refusal among them ([`crate::rebuild::refused`]); no unit of work
    /// is then open.
    pub async fn begin(&self) -> Result<bool, tokio_postgres::Error> {
        self.open(&crate::rebuild::begin_or_raise()).await
    }

    /// [`Self::begin`] whatever state the views are in, for a transaction that neither
    /// writes the log nor reads or writes a view: an account's preferences.
    ///
    /// # Errors
    ///
    /// The database's; no unit of work is then open.
    pub async fn begin_beside(&self) -> Result<bool, tokio_postgres::Error> {
        self.open("BEGIN").await
    }

    async fn open(&self, begin: &str) -> Result<bool, tokio_postgres::Error> {
        if !self.begin_unit() {
            return Ok(false);
        }
        if let Err(e) = self.batch_execute(begin).await {
            if e.as_db_error()
                .is_some_and(|e| crate::rebuild::refused(e.message()))
            {
                note_refused();
            }
            // Refused inside the transaction it had opened.
            let _ = self.batch_execute("ROLLBACK").await;
            self.end_unit();
            return Err(e);
        }
        Ok(true)
    }

    /// Ends the transaction [`Self::begin`] opened: committed if `commit`, else rolled back.
    ///
    /// # Errors
    ///
    /// The database's, or a commit asked for after a statement of the transaction had failed
    /// ([`scatter_log_postgres::client::commit`]). The unit of work is over either way.
    pub async fn finish(&self, commit: bool) -> Result<(), tokio_postgres::Error> {
        let ended = if commit {
            let ended = scatter_log_postgres::client::commit(self).await;
            if ended.is_ok() {
                note_committed();
            }
            ended
        } else {
            self.batch_execute("ROLLBACK").await
        };
        self.end_unit();
        ended
    }

    /// Lets go of a connection whose unit of work ended without `COMMIT` or `ROLLBACK`:
    /// one of the caller's own is closed at once, a lease when the request lets go of it.
    /// Either way it never returns to the pool inside a transaction.
    pub fn abandon(self) {
        match self.0 {
            Inner::Own(object) => drop(Object::take(*object)),
            Inner::Leased(lease) => lease.abandoned.store(true, Ordering::Release),
        }
    }
}

impl scatter_log_postgres::PgClient for Conn {
    fn raw(&self) -> &tokio_postgres::Client {
        self
    }

    fn statement(
        &self,
        sql: &str,
    ) -> impl Future<Output = Result<tokio_postgres::Statement, tokio_postgres::Error>> + Send {
        ClientWrapper::prepare_cached(self, sql)
    }
}

/// The leases of one request, by pool.
#[derive(Default)]
struct Scope {
    leases: Mutex<Vec<(usize, Weak<Lease>)>>,
    /// Held while a connection is taken for a lease, so that two of the request's
    /// futures asking at once share one connection rather than each waiting for one.
    taking: tokio::sync::Mutex<()>,
    /// A unit of work, or the tenant, was refused because of a rebuild.
    refused: AtomicBool,
    /// A unit of work committed.
    committed: AtomicBool,
}

impl Scope {
    fn find(&self, pool: usize) -> Option<Arc<Lease>> {
        let mut leases = self.leases.lock().expect("lease table");
        leases.retain(|(_, lease)| lease.strong_count() > 0);
        leases
            .iter()
            .find(|(id, _)| *id == pool)
            .and_then(|(_, lease)| lease.upgrade())
    }
}

tokio::task_local! {
    static SCOPE: Arc<Scope>;
}

/// Runs `work` as one request: every [`get`] inside it, on the same task, shares one
/// connection per pool.
pub async fn scoped<F: Future>(work: F) -> F::Output {
    SCOPE.scope(Arc::default(), work).await
}

/// Notes that a unit of work was refused because of a rebuild, or that the request found no
/// tenant because of one; nothing outside [`scoped`].
pub fn note_refused() {
    let _ = SCOPE.try_with(|scope| scope.refused.store(true, Ordering::Relaxed));
}

/// Notes that a unit of work committed; nothing outside [`scoped`].
pub fn note_committed() {
    let _ = SCOPE.try_with(|scope| scope.committed.store(true, Ordering::Relaxed));
}

/// Whether this request was refused a unit of work or its tenant because of a rebuild and has
/// committed nothing: it did nothing, and may be sent again once the rebuild has ended.
#[must_use]
pub fn refused() -> bool {
    SCOPE
        .try_with(|scope| {
            scope.refused.load(Ordering::Relaxed) && !scope.committed.load(Ordering::Relaxed)
        })
        .unwrap_or(false)
}

/// Whether this request was refused a unit of work because of a rebuild, whatever it had
/// committed before: from then on the views do not show what it wrote.
#[must_use]
pub fn cut_off() -> bool {
    SCOPE
        .try_with(|scope| scope.refused.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// The pools' identity: the manager inside the pool, which every clone of it shares.
fn identity(pool: &Pool) -> usize {
    std::ptr::from_ref(pool.manager()).addr()
}

/// A connection from `pool`: the request's lease of it inside [`scoped`], the caller's
/// own outside.
///
/// # Errors
///
/// The pool's, when it gives no connection.
pub async fn get(pool: &Pool) -> Result<Conn, PoolError> {
    let Ok(scope) = SCOPE.try_with(Arc::clone) else {
        return Ok(Conn(Inner::Own(Box::new(pool.get().await?))));
    };
    let id = identity(pool);
    if let Some(lease) = scope.find(id) {
        return Ok(Conn(Inner::Leased(lease)));
    }
    let _taking = scope.taking.lock().await;
    if let Some(lease) = scope.find(id) {
        return Ok(Conn(Inner::Leased(lease)));
    }
    let lease = Arc::new(Lease {
        object: Some(pool.get().await?),
        in_unit: AtomicBool::new(false),
        abandoned: AtomicBool::new(false),
    });
    scope
        .leases
        .lock()
        .expect("lease table")
        .push((id, Arc::downgrade(&lease)));
    Ok(Conn(Inner::Leased(lease)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(size: usize) -> Option<Pool> {
        let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
        Some(crate::pool::pool(&url, size).expect("pool"))
    }

    /// Inside a request, a second acquisition from a pool of one does not wait for the
    /// first: it is the same connection.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_shares_one_connection_per_pool() {
        let Some(pool) = pool(1) else {
            eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
            return;
        };
        scoped(async {
            let a = get(&pool).await.unwrap();
            let b = get(&pool.clone()).await.unwrap();
            let sql = "SELECT pg_backend_pid()";
            let pa: i32 = a.query_one(sql, &[]).await.unwrap().get(0);
            let pb: i32 = b.query_one(sql, &[]).await.unwrap().get(0);
            assert_eq!(pa, pb);
            // A unit of work on the lease, and another opened meanwhile, which may not
            // share it.
            assert!(a.begin_unit());
            assert!(!b.begin_unit());
            a.end_unit();
            assert!(b.begin_unit());
            b.end_unit();
        })
        .await;
        // Given back once the request has let go of it.
        assert_eq!(pool.status().available, 1);
    }

    /// Two of a request's futures asking at once share one connection.
    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_asks_in_a_request_share_one_connection() {
        let Some(pool) = pool(1) else {
            eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
            return;
        };
        scoped(async {
            let (a, b) = tokio::join!(get(&pool), get(&pool));
            drop((a.unwrap(), b.unwrap()));
        })
        .await;
    }

    /// Outside a request, each acquisition is the caller's own.
    #[tokio::test(flavor = "multi_thread")]
    async fn outside_a_request_each_connection_is_its_own() {
        let Some(pool) = pool(2) else {
            eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
            return;
        };
        let a = get(&pool).await.unwrap();
        let _b = get(&pool).await.unwrap();
        assert_eq!(pool.status().size, 2);
        drop(a);
    }

    /// A lease left inside a transaction is closed, not given back.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_abandoned_lease_does_not_return_to_the_pool() {
        let Some(pool) = pool(1) else {
            eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
            return;
        };
        scoped(async {
            let c = get(&pool).await.unwrap();
            assert!(c.begin_unit());
            c.batch_execute("BEGIN").await.unwrap();
            c.abandon();
        })
        .await;
        assert_eq!(pool.status().size, 0);
    }
}
