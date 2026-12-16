//! How a key of 03 §12.1 is read and written: from L1 where it holds the key, else computed
//! once and kept there (03 §9.4). Every family of key goes through [`through`]:
//!
//! 1. **Look.** A readable entry under the key is the answer.
//! 2. **Single flight.** Concurrent misses for the key in this process share one
//!    computation ([`triplespace_cache::Flights`]).
//! 3. **The lock between servers.** The one computing takes `lock:{key}` for [`LOCK_TTL`],
//!    looks once more, computes and writes the entry, and lets go; a server that finds the
//!    lock held looks for the entry at intervals doubling from 10 to 250 milliseconds while
//!    the lock lasts, then computes it itself (0119 A6).
//! 4. **Kept** for the key's TTL ceiling. An answer of `None` is not kept.
//!
//! A Valkey that does not answer makes every look a miss and every write a no-op, and the
//! lock is skipped; single flight still holds (03 §9.8). A value is JSON; one this process
//! cannot read is a miss, so a release that changes a value's shape needs no flush.

use std::future::Future;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use triplespace_cache::{Flights, L1};

/// How long the lock on computing an entry lasts, and so the longest a server waits for
/// another's entry before it computes it itself (03 §9.4).
pub const LOCK_TTL: Duration = Duration::from_secs(5);

/// The first wait between looks for the entry another server is computing; each doubles,
/// up to [`LAST_LOOK`].
const FIRST_LOOK: Duration = Duration::from_millis(10);
const LAST_LOOK: Duration = Duration::from_millis(250);

/// The entry under `key`, where L1 has a readable one.
pub async fn kept<V: DeserializeOwned>(l1: &L1, key: &str) -> Option<V> {
    serde_json::from_slice(&l1.get(key).await?).ok()
}

/// The value under `key`: from L1, or computed by `compute` under single flight and the
/// lock between servers, and kept for `ttl`.
///
/// # Errors
///
/// `compute`'s.
pub async fn through<V, E, F, Fut>(
    l1: &L1,
    flights: &Flights<Option<V>>,
    key: &str,
    ttl: Duration,
    compute: F,
) -> Result<Option<V>, E>
where
    V: Clone + Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Option<V>, E>>,
{
    // Boxed: a Valkey command's future is large, and this one is held by every read's.
    if let Some(v) = Box::pin(kept(l1, key)).await {
        return Ok(Some(v));
    }
    Box::pin(flights.run(key, || fill(l1, key, ttl, compute))).await
}

/// The value for a key L1 missed, computed under the lock between servers or taken from the
/// entry its holder writes.
async fn fill<V, E, F, Fut>(l1: &L1, key: &str, ttl: Duration, compute: F) -> Result<Option<V>, E>
where
    V: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Option<V>, E>>,
{
    let lock_key = triplespace_cache::state::lock(key);
    match l1.lock(&lock_key, LOCK_TTL).await {
        Ok(Some(lock)) => {
            // Another server may have written it between the miss and the lock.
            let answer = match kept(l1, key).await {
                Some(v) => Ok(Some(v)),
                None => compute_and_keep(l1, key, ttl, compute).await,
            };
            l1.unlock(lock).await;
            answer
        }
        Ok(None) => {
            let until = tokio::time::Instant::now() + LOCK_TTL;
            let mut wait = FIRST_LOOK;
            while tokio::time::Instant::now() < until {
                tokio::time::sleep(wait).await;
                if let Some(v) = kept(l1, key).await {
                    return Ok(Some(v));
                }
                wait = (wait * 2).min(LAST_LOOK);
            }
            compute_and_keep(l1, key, ttl, compute).await
        }
        Err(_) => compute_and_keep(l1, key, ttl, compute).await,
    }
}

/// `compute`'s value, kept under `key` for `ttl` where it is one.
async fn compute_and_keep<V, E, F, Fut>(
    l1: &L1,
    key: &str,
    ttl: Duration,
    compute: F,
) -> Result<Option<V>, E>
where
    V: Serialize,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Option<V>, E>>,
{
    let value = compute().await?;
    if let Some(v) = &value
        && let Ok(body) = serde_json::to_vec(v)
    {
        let _ = l1.set(key, &body, ttl).await;
    }
    Ok(value)
}

/// A tenant's key of 03 §12.1 under the instance's cache epoch, from its segments in order,
/// each written by [`triplespace_cache::key::segment`], so that a segment holding `:` or
/// `*` stays one segment wherever it stands (`c{epoch}:{tenant}:{family}:…`).
#[must_use]
pub fn key(l1: &L1, tenant: &str, segments: &[&str]) -> String {
    let (family, rest) = segments
        .split_first()
        .map_or(("", &[][..]), |(f, r)| (*f, r));
    let mut k = family.to_string();
    for s in rest {
        k.push(':');
        k.push_str(&triplespace_cache::key::segment(s));
    }
    triplespace_cache::key::cached(l1.epoch(), Some(tenant), &k)
}
