//! Single flight (03 §9.4; 0014 §4): concurrent requests in one process for a key that is
//! not cached share one computation of it, rather than each computing it again.
//!
//! The first caller for a key computes; every caller that comes while it does waits for
//! its answer. Where the computation fails, or the caller computing it goes away (its
//! request cancelled), the next waiter computes instead, so a failure is never handed to
//! a request that did not meet it. Once the answer is in, the key is forgotten: a later
//! caller looks in the cache again rather than here. This holds whether or not Valkey
//! answers (03 §9.8).
//!
//! implements 0119 §6 (A6): with the lock key of [`crate::L1::lock`] between servers.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::OnceCell;

/// The computations in flight in this process, by key, each answering with a `V`.
pub struct Flights<V> {
    inflight: Mutex<HashMap<String, Arc<OnceCell<V>>>>,
}

impl<V> Default for Flights<V> {
    fn default() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }
}

impl<V: Clone> Flights<V> {
    /// `compute`'s answer for `key`, computed by this caller or by the one already
    /// computing it.
    ///
    /// # Errors
    ///
    /// `compute`'s, where this caller ran it; a waiter whose computer failed runs its
    /// own.
    pub async fn run<E, F, Fut>(&self, key: &str, compute: F) -> Result<V, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<V, E>>,
    {
        let cell = {
            let mut inflight = self
                .inflight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inflight.entry(key.to_string()).or_default().clone()
        };
        let answer = cell.get_or_try_init(compute).await.cloned();
        // Forget the key once the answer is in, or once it failed with no one else
        // waiting, unless another flight has replaced it. Callers join under this lock,
        // so the count of holders is exact here.
        let mut inflight = self
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inflight.get(key).is_some_and(|c| Arc::ptr_eq(c, &cell))
            && (cell.initialized() || Arc::strong_count(&cell) == 2)
        {
            inflight.remove(key);
        }
        answer
    }

    /// How many keys are in flight.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inflight.lock().map_or(0, |m| m.len())
    }

    /// Whether no key is in flight.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::Flights;

    // 03 §9.4: concurrent misses for one key compute it once, and the key is forgotten
    // once answered.
    #[tokio::test]
    async fn concurrent_callers_share_one_computation() {
        let flights = Arc::new(Flights::<u32>::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let (flights, runs) = (flights.clone(), runs.clone());
            handles.push(tokio::spawn(async move {
                flights
                    .run("k", || async {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Ok::<_, ()>(7)
                    })
                    .await
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), Ok(7));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(flights.is_empty());

        // Once answered, a later caller computes again: the cache, not this, keeps it.
        let again = flights.run("k", || async { Ok::<_, ()>(8) }).await;
        assert_eq!(again, Ok(8));
    }

    // A failure is not handed to a waiter: the next one computes.
    #[tokio::test]
    async fn a_failure_is_not_shared() {
        let flights = Arc::new(Flights::<u32>::default());
        let first = {
            let flights = flights.clone();
            tokio::spawn(async move {
                flights
                    .run("k", || async {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Err::<u32, _>("down")
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let second = flights.run("k", || async { Ok::<_, &str>(9) }).await;
        assert_eq!(first.await.unwrap(), Err("down"));
        assert_eq!(second, Ok(9));
        assert!(flights.is_empty());
    }

    // A computer that goes away hands the computation to a waiter.
    #[tokio::test]
    async fn a_cancelled_computer_hands_over() {
        let flights = Arc::new(Flights::<u32>::default());
        let first = {
            let flights = flights.clone();
            tokio::spawn(async move {
                flights
                    .run("k", || async {
                        tokio::time::sleep(Duration::from_mins(1)).await;
                        Ok::<_, ()>(1)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let second = {
            let flights = flights.clone();
            tokio::spawn(async move { flights.run("k", || async { Ok::<_, ()>(2) }).await })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        first.abort();
        assert_eq!(second.await.unwrap(), Ok(2));
    }
}
