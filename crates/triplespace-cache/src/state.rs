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

#[cfg(test)]
mod tests {
    use super::{badlogin_account, badlogin_address, rate, spent};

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
    }
}
