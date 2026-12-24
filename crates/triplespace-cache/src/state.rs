//! The keys of 03 §12.3 that are not caches: counters whose window is their TTL, and
//! short-lived marks (0119 §2, §3). They carry neither the epoch nor the tenant prefix of
//! [`crate::key`]: a projection rebuild does not reset a rate limit or unspend a challenge.
//!
//! Each operation answers [`Unavailable`] where Valkey is absent or does not answer, so
//! that its caller can fall back as 03 §9.8 says: the `rl:` counters to the per-process
//! counters, the `createaccount` and `badlogin` counters and the spent challenges to their
//! `private` tables.

use std::time::Duration;

use crate::{L1, Unavailable};

/// A rate-limit counter: `rl:{class}:{key}` (07 §6.3). `key` is the actor key or the
/// address key, after the tenant where the class is counted per tenant.
#[must_use]
pub fn rate(class: &str, key: &str) -> String {
    format!("rl:{class}:{key}")
}

/// A spent challenge: `ch:{tenant}:{mac}` (0087 §3).
#[must_use]
pub fn spent(tenant: &str, mac: &str) -> String {
    format!("ch:{tenant}:{mac}")
}

/// Failed `password` logins by address key: `ch:{tenant}:bad:{key}` (0087 §2).
#[must_use]
pub fn badlogin_address(tenant: &str, address: &str) -> String {
    format!("ch:{tenant}:bad:{address}")
}

/// Failed `password` logins by account: `ch:{tenant}:badu:{account}` (0087 §2).
#[must_use]
pub fn badlogin_account(tenant: &str, account: &str) -> String {
    format!("ch:{tenant}:badu:{account}")
}

/// An external-login flow by the hash of its `state`: `oauthc:{state hash}` (03 §4.16;
/// 0088 §5).
#[must_use]
pub fn login_flow(state_hash: &str) -> String {
    format!("oauthc:{state_hash}")
}

/// The flow a session keeps as its pending identity (0088 §6), by tenant and session:
/// `oauthc:pending:{tenant}:{session}`, whose value is the flow's state hash. A state
/// hash is hexadecimal, so no flow's key begins `oauthc:pending:`.
#[must_use]
pub fn pending_flow(tenant: &str, session: &str) -> String {
    format!("oauthc:pending:{tenant}:{session}")
}

/// The lock on computing the cache key `cached` between servers: `lock:{cached}` (03 §9.4,
/// §12.3). It is not itself a cache key, so it begins with neither prefix, and a purge's
/// patterns, which begin `c{epoch}:`, never find it; it outlives nothing but its TTL.
#[must_use]
pub fn lock(cached: &crate::key::Key) -> String {
    format!("lock:{cached}")
}

/// Releases a lock only where it is still the holder's: a lock that expired and was taken
/// by another server is left to that one.
const UNLOCK: &str = "if redis.call('GET', KEYS[1]) == ARGV[1] then
  return redis.call('DEL', KEYS[1])
end
return 0";

/// A lock this process holds in Valkey ([`L1::lock`]), until [`L1::unlock`] or its TTL.
#[derive(Debug)]
#[must_use = "a lock is released with L1::unlock, or else lasts its TTL"]
pub struct Lock {
    key: String,
    token: String,
}

/// A token no other holder of a lock has: this process, a count within it, and the time.
fn token() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}.{n}.{nanos}", std::process::id())
}

impl L1 {
    /// Deletes the state keys `keys` (03 §12.3), which are not caches and so are no
    /// [`crate::Key`]. Returns how many existed.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer.
    pub async fn forget(&self, keys: &[String]) -> Result<u64, Unavailable> {
        if keys.is_empty() {
            return Ok(0);
        }
        self.command::<u64>(redis::cmd("UNLINK").arg(keys).clone())
            .await
    }

    /// Takes the lock `key` ([`lock`]) for `ttl`, unless another holder has it. Returns
    /// the lock, or `None` where it is held.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer: the caller goes on
    /// without the lock (03 §9.8).
    pub async fn lock(&self, key: &str, ttl: Duration) -> Result<Option<Lock>, Unavailable> {
        if !self.configured() {
            return Err(Unavailable);
        }
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX).max(1);
        let token = token();
        let set: Option<String> = self
            .command(
                redis::cmd("SET")
                    .arg(key)
                    .arg(&token)
                    .arg("NX")
                    .arg("PX")
                    .arg(ms)
                    .clone(),
            )
            .await?;
        Ok(set.map(|_| Lock {
            key: key.to_string(),
            token,
        }))
    }

    /// Releases `lock` where it is still this holder's. A Valkey that does not answer
    /// leaves it to its TTL.
    pub async fn unlock(&self, lock: Lock) {
        let _: Result<i64, _> = self
            .command(
                redis::cmd("EVAL")
                    .arg(UNLOCK)
                    .arg(1)
                    .arg(&lock.key)
                    .arg(&lock.token)
                    .clone(),
            )
            .await;
    }
}

/// Counts one act under `key` and returns the count with the time left in its window. The
/// window starts at the first act and lasts `window`, the key's TTL; a key found with no
/// TTL (written by hand, say) is given one, so no counter outlives its window.
const HIT: &str = "local n = redis.call('INCR', KEYS[1])
local ttl = redis.call('PTTL', KEYS[1])
if n == 1 or ttl < 0 then
  redis.call('PEXPIRE', KEYS[1], ARGV[1])
  ttl = tonumber(ARGV[1])
end
return {n, ttl}";

/// What a counter holds after an act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    /// The acts in the window, this one included.
    pub count: u64,
    /// The time until the window ends.
    pub left: Duration,
}

impl L1 {
    /// Counts one act under the counter `key`, whose window is `window` (03 §12.3).
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer; nothing was counted, or
    /// the count is unknown.
    pub async fn hit(&self, key: &str, window: Duration) -> Result<Counted, Unavailable> {
        let ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX).max(1);
        let (count, left): (u64, i64) = self
            .command(redis::cmd("EVAL").arg(HIT).arg(1).arg(key).arg(ms).clone())
            .await?;
        Ok(Counted {
            count,
            left: Duration::from_millis(u64::try_from(left).unwrap_or(0)),
        })
    }

    /// The acts the counter `key` holds in its window, 0 where it has none.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer.
    pub async fn count(&self, key: &str) -> Result<u64, Unavailable> {
        let n: Option<u64> = self.command(redis::cmd("GET").arg(key).clone()).await?;
        Ok(n.unwrap_or(0))
    }

    /// Marks `key` until `until_ms`, milliseconds since the epoch, unless it is marked
    /// already. Returns whether this call marked it: `false` where it was marked before,
    /// as a challenge spent once is (0087 §3). A time already past marks nothing and
    /// answers `true`, since nothing is left to guard.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer; whether the key is
    /// marked is then unknown.
    pub async fn mark(&self, key: &str, until_ms: u64) -> Result<bool, Unavailable> {
        if !self.configured() {
            return Err(Unavailable);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        if until_ms <= now {
            return Ok(true);
        }
        let set: Option<String> = self
            .command(
                redis::cmd("SET")
                    .arg(key)
                    .arg(1)
                    .arg("NX")
                    .arg("PXAT")
                    .arg(until_ms)
                    .clone(),
            )
            .await?;
        Ok(set.is_some())
    }
}

impl L1 {
    /// The body stored under `key`, or `None` where it has none or the body is unreadable.
    /// Unlike [`L1::get`], a Valkey that does not answer is told apart from a miss, so that
    /// the caller can look in Postgres instead (03 §9.8).
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer.
    pub async fn fetch(&self, key: &str) -> Result<Option<Vec<u8>>, Unavailable> {
        let stored: Option<Vec<u8>> = self.command(redis::cmd("GET").arg(key).clone()).await?;
        Ok(stored.as_deref().and_then(crate::value::decode))
    }

    /// Stores `body` under `key` for `ttl`, as [`L1::set`] does, but answers whether it
    /// was stored.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer, or the body cannot be
    /// kept ([`crate::value::MAX_STORED`]).
    pub async fn put(&self, key: &str, body: &[u8], ttl: Duration) -> Result<(), Unavailable> {
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX).max(1);
        let stored = crate::value::encode(body).ok_or(Unavailable)?;
        self.command::<()>(
            redis::cmd("SET")
                .arg(key)
                .arg(stored)
                .arg("PX")
                .arg(ms)
                .clone(),
        )
        .await
    }

    /// Replaces the body under `key`, keeping its TTL, where it has one. Returns whether
    /// it did: `false` where `key` was not there.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer, or the body cannot be
    /// kept.
    pub async fn replace(&self, key: &str, body: &[u8]) -> Result<bool, Unavailable> {
        let stored = crate::value::encode(body).ok_or(Unavailable)?;
        let set: Option<String> = self
            .command(
                redis::cmd("SET")
                    .arg(key)
                    .arg(stored)
                    .arg("XX")
                    .arg("KEEPTTL")
                    .clone(),
            )
            .await?;
        Ok(set.is_some())
    }

    /// The time `key` has left, `None` where it is not there or has no TTL.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent or does not answer.
    pub async fn left(&self, key: &str) -> Result<Option<Duration>, Unavailable> {
        let ms: i64 = self.command(redis::cmd("PTTL").arg(key).clone()).await?;
        Ok(u64::try_from(ms).ok().map(Duration::from_millis))
    }
}

#[cfg(test)]
mod tests {
    use super::{badlogin_account, badlogin_address, login_flow, pending_flow, rate, spent};

    // 03 §12.3: the counters and marks carry neither the epoch nor the tenant prefix.
    #[test]
    fn keys() {
        assert_eq!(rate("read", "wiki:a1"), "rl:read:wiki:a1");
        assert_eq!(spent("wiki", "ab12"), "ch:wiki:ab12");
        assert_eq!(
            badlogin_address("wiki", "192.0.2.7"),
            "ch:wiki:bad:192.0.2.7"
        );
        assert_eq!(badlogin_account("wiki", "alice"), "ch:wiki:badu:alice");
        assert_eq!(login_flow("ab12"), "oauthc:ab12");
        assert_eq!(pending_flow("wiki", "s1"), "oauthc:pending:wiki:s1");
    }
}
