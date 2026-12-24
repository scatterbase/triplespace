//! The L1 handle (0119 §1, §2; 03 §9.2, §9.8).
//!
//! A configured Valkey that does not answer is treated as one that is not configured: a
//! read is a miss, a write is dropped, and a deletion reports that it did not happen, so
//! its caller can keep it for later. A command that fails to reach Valkey, or takes longer
//! than `cache.valkey_timeout`, marks Valkey down in this process. While it is down, calls
//! fail at once without being sent, except one probe at a time, at intervals doubling from
//! one second to thirty; the first that succeeds marks it up again. The process logs each
//! change, and [`L1::status`] reports the last it saw for `siprop=triplespace` (0119 A1).
//!
//! Nothing here sends anything to Valkey on its own: the handle connects at its first
//! command, and the server's start-up probe is the first.
//!
//! implements 0119 §2 (A7): with the fallbacks built on this handle, each beside what it
//! keeps: the rate counters (`triplespace-api-action`'s `rate`), the `createaccount` and
//! `badlogin` counters and spent challenges (`triplespace-accounts`' `challenge`), the
//! external-login flows (`flows`), single flight and the lock key (`entity_cache`), and
//! the purge queue's consumer (`l1_purge`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use redis::aio::ConnectionManager;

use crate::key::Key;
use crate::settings::{Checked, SettingsError};
use crate::value;

/// The first wait after Valkey stops answering.
const FIRST_RETRY: Duration = Duration::from_secs(1);
/// The longest wait between probes.
const LAST_RETRY: Duration = Duration::from_secs(30);
/// Keys asked for in each step of a scan.
const SCAN_COUNT: usize = 1000;
/// Keys unlinked in one command.
const UNLINK_BATCH: usize = 500;

/// What `siprop=triplespace` reports of L1 (0119 A1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No Valkey is configured.
    Absent,
    /// The last command this process sent was answered.
    Answering,
    /// The last command this process sent was not answered, or none has been yet.
    NotAnswering,
}

/// Valkey did not answer, or is marked down: the command was not carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the cache's Valkey is not answering")]
pub struct Unavailable;

/// The L1 handle: cheap to clone, shared by every request of the process.
#[derive(Clone)]
pub struct L1 {
    inner: Option<Arc<Inner>>,
    epoch: Arc<AtomicI64>,
}

struct Inner {
    client: redis::Client,
    timeout: Duration,
    connection: tokio::sync::Mutex<Option<ConnectionManager>>,
    /// Whether the last command was answered.
    up: AtomicBool,
    /// Whether a probe is out while Valkey is marked down.
    probing: AtomicBool,
    /// When the next probe may go, and the wait after it.
    retry: std::sync::Mutex<(Instant, Duration)>,
}

impl std::fmt::Debug for L1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("L1")
            .field("status", &self.status())
            .field("epoch", &self.epoch())
            .finish()
    }
}

impl Default for L1 {
    fn default() -> Self {
        Self::absent()
    }
}

/// How a command failed.
enum Failure {
    /// Not sent, or not answered: Valkey is down.
    Down,
    /// Answered with an error: Valkey is up, the command was refused.
    Refused,
}

impl L1 {
    /// No Valkey: every read misses and every write is dropped (03 §9.1 principle 5).
    #[must_use]
    pub fn absent() -> Self {
        Self {
            inner: None,
            epoch: Arc::default(),
        }
    }

    /// The handle for the checked settings. Sends nothing: the first command connects.
    ///
    /// # Errors
    /// A URL or certificate the client cannot use.
    pub fn new(settings: &Checked) -> Result<Self, SettingsError> {
        let wrong = |e: redis::RedisError| SettingsError::Wrong(format!("--cache-valkey-url: {e}"));
        let mut info = redis::IntoConnectionInfo::into_connection_info(settings.url.as_str())
            .map_err(wrong)?;
        if let Some(p) = &settings.password {
            let redis_settings = info.redis_settings().clone().set_password(p);
            info = info.set_redis_settings(redis_settings);
        }
        let client = match &settings.ca {
            Some(pem) => redis::Client::build_with_tls(
                info,
                redis::TlsCertificates {
                    client_tls: None,
                    root_cert: Some(pem.clone()),
                },
            ),
            None => redis::Client::open(info),
        }
        .map_err(wrong)?;
        Ok(Self {
            inner: Some(Arc::new(Inner {
                client,
                timeout: settings.timeout,
                connection: tokio::sync::Mutex::new(None),
                up: AtomicBool::new(false),
                probing: AtomicBool::new(false),
                retry: std::sync::Mutex::new((Instant::now(), FIRST_RETRY)),
            })),
            epoch: Arc::default(),
        })
    }

    /// Whether a Valkey is configured.
    #[must_use]
    pub fn configured(&self) -> bool {
        self.inner.is_some()
    }

    /// What this process last saw of Valkey (0119 A1). Sends nothing.
    #[must_use]
    pub fn status(&self) -> Status {
        match &self.inner {
            None => Status::Absent,
            Some(i) if i.up.load(Ordering::Acquire) => Status::Answering,
            Some(_) => Status::NotAnswering,
        }
    }

    /// The cache epoch every key is written under ([`crate::epoch`]).
    #[must_use]
    pub fn epoch(&self) -> i64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Sets the cache epoch, as read from `ops.cache_epoch` or heard of a rebuild.
    pub fn set_epoch(&self, epoch: i64) {
        self.epoch.store(epoch, Ordering::Release);
    }

    /// Sends `PING`: whether Valkey answers. The server's start-up probe.
    pub async fn probe(&self) -> bool {
        self.command::<String>(redis::cmd("PING")).await.is_ok()
    }

    /// The server's version from `INFO server`: `valkey_version`, or `redis_version` from
    /// a Redis server, for `Special:Version` (0077 §4). Called on the server's probe timer,
    /// never while answering a request.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey does not answer.
    pub async fn server_version(&self) -> Result<Option<String>, Unavailable> {
        let info: String = self
            .command(redis::cmd("INFO").arg("server").clone())
            .await?;
        let field = |name: &str| {
            info.lines().find_map(|l| {
                l.strip_prefix(name)?
                    .strip_prefix(':')
                    .map(|v| v.trim().to_string())
            })
        };
        Ok(field("valkey_version").or_else(|| field("redis_version")))
    }

    /// The body stored under `key`, or `None`: absent, expired, unreadable, or Valkey not
    /// answering, all of which are a miss.
    pub async fn get(&self, key: &Key) -> Option<Vec<u8>> {
        let stored: Option<Vec<u8>> = self
            .command(redis::cmd("GET").arg(key.as_str()).clone())
            .await
            .ok()?;
        value::decode(&stored?)
    }

    /// The bodies stored under `keys`, in order, in one round trip: each `None` where
    /// [`L1::get`] would miss, and every one `None` where Valkey does not answer.
    pub async fn get_many(&self, keys: &[Key]) -> Vec<Option<Vec<u8>>> {
        if keys.is_empty() {
            return Vec::new();
        }
        let names: Vec<&str> = keys.iter().map(Key::as_str).collect();
        let stored: Vec<Option<Vec<u8>>> = self
            .command(redis::cmd("MGET").arg(names).clone())
            .await
            .unwrap_or_default();
        let mut out: Vec<Option<Vec<u8>>> = stored
            .into_iter()
            .map(|v| v.and_then(|b| value::decode(&b)))
            .collect();
        out.resize(keys.len(), None);
        out
    }

    /// Stores `body` under `key` for `ttl`, the key's ceiling (03 §12.1). Returns whether
    /// it was stored: not when Valkey does not answer, the body is too large to keep
    /// ([`value::MAX_STORED`]), or `ttl` is under a millisecond, since no key is written
    /// without a TTL (0119 §6).
    pub async fn set(&self, key: &Key, body: &[u8], ttl: Duration) -> bool {
        let ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        if ms == 0 || self.inner.is_none() {
            return false;
        }
        let Some(stored) = value::encode(body) else {
            return false;
        };
        self.command::<()>(
            redis::cmd("SET")
                .arg(key.as_str())
                .arg(stored)
                .arg("PX")
                .arg(ms)
                .clone(),
        )
        .await
        .is_ok()
    }

    /// Unlinks `keys`, returning how many existed.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey did not answer, or is absent; some keys may then have
    /// gone and others not.
    pub async fn unlink(&self, keys: &[Key]) -> Result<u64, Unavailable> {
        let mut gone = 0;
        for chunk in keys.chunks(UNLINK_BATCH) {
            let names: Vec<&str> = chunk.iter().map(Key::as_str).collect();
            gone += self
                .command::<u64>(redis::cmd("UNLINK").arg(names).clone())
                .await?;
        }
        Ok(gone)
    }

    /// Every key matching `pattern` ([`crate::key::matches`]), by one scan of the keyspace:
    /// for operators' tools and tests, never a request's path.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey stopped answering before the scan finished.
    pub async fn keys_matching(&self, pattern: &str) -> Result<Vec<Key>, Unavailable> {
        let mut cursor: u64 = 0;
        let mut out = Vec::new();
        loop {
            let (next, keys): (u64, Vec<String>) = self
                .command(
                    redis::cmd("SCAN")
                        .arg(cursor)
                        .arg("COUNT")
                        .arg(SCAN_COUNT)
                        .clone(),
                )
                .await?;
            out.extend(
                keys.into_iter()
                    .filter(|k| crate::key::matches(pattern, k))
                    .map(Key::stored),
            );
            if next == 0 {
                return Ok(out);
            }
            cursor = next;
        }
    }

    /// Unlinks every key matching any of `patterns` ([`crate::key::matches`]), in one scan
    /// of the keyspace for the whole batch (03 §9.6 step 2). Returns how many went.
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey stopped answering before the scan finished; the
    /// caller keeps the batch and tries again.
    pub async fn unlink_matching(&self, patterns: &[String]) -> Result<u64, Unavailable> {
        if patterns.is_empty() {
            return Ok(0);
        }
        let mut cursor: u64 = 0;
        let mut gone = 0;
        loop {
            let (next, keys): (u64, Vec<String>) = self
                .command(
                    redis::cmd("SCAN")
                        .arg(cursor)
                        .arg("COUNT")
                        .arg(SCAN_COUNT)
                        .clone(),
                )
                .await?;
            let matched: Vec<Key> = keys
                .into_iter()
                .filter(|k| patterns.iter().any(|p| crate::key::matches(p, k)))
                .map(Key::stored)
                .collect();
            gone += self.unlink(&matched).await?;
            if next == 0 {
                return Ok(gone);
            }
            cursor = next;
        }
    }

    /// Sends `cmd`, for the counters and short-lived state built on this handle (03 §12.3).
    ///
    /// # Errors
    /// [`Unavailable`] where Valkey is absent, marked down, does not answer in time, or
    /// refuses the command.
    pub async fn command<T: redis::FromRedisValue>(
        &self,
        cmd: redis::Cmd,
    ) -> Result<T, Unavailable> {
        let inner = self.inner.as_ref().ok_or(Unavailable)?;
        inner.send(&cmd).await.map_err(|_| Unavailable)
    }
}

impl Inner {
    /// Whether a command may be sent now: Valkey is up, or this is the one probe allowed
    /// while it is down.
    fn may_send(&self) -> bool {
        if self.up.load(Ordering::Acquire) {
            return true;
        }
        let due = self.retry.lock().map_or(true, |r| Instant::now() >= r.0);
        due && self
            .probing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    async fn send<T: redis::FromRedisValue>(&self, cmd: &redis::Cmd) -> Result<T, Failure> {
        if !self.may_send() {
            return Err(Failure::Down);
        }
        let mut manager = match self.manager().await {
            Ok(m) => m,
            Err(e) => {
                self.down(&e);
                return Err(Failure::Down);
            }
        };
        match tokio::time::timeout(self.timeout, cmd.query_async::<T>(&mut manager)).await {
            Ok(Ok(v)) => {
                self.answered();
                Ok(v)
            }
            Ok(Err(e)) if unreachable(&e) => {
                self.down(&e.to_string());
                Err(Failure::Down)
            }
            Ok(Err(e)) => {
                // Answered, with an error: Valkey is up and refused this command.
                self.answered();
                eprintln!("valkey: {e}");
                Err(Failure::Refused)
            }
            Err(_) => {
                self.down(&format!("no answer within {:?}", self.timeout));
                Err(Failure::Down)
            }
        }
    }

    /// The connection, made at the first command and remade after it fails to connect.
    async fn manager(&self) -> Result<ConnectionManager, String> {
        let mut slot = self.connection.lock().await;
        if let Some(m) = slot.as_ref() {
            return Ok(m.clone());
        }
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_connection_timeout(Some(self.timeout.max(Duration::from_secs(1))))
            .set_response_timeout(Some(self.timeout))
            .set_number_of_retries(1);
        let m = ConnectionManager::new_with_config(self.client.clone(), config)
            .await
            .map_err(|e| e.to_string())?;
        *slot = Some(m.clone());
        Ok(m)
    }

    fn answered(&self) {
        if !self.up.swap(true, Ordering::AcqRel) {
            eprintln!("valkey: answering");
        }
        if let Ok(mut r) = self.retry.lock() {
            r.1 = FIRST_RETRY;
        }
        self.probing.store(false, Ordering::Release);
    }

    fn down(&self, why: &str) {
        let was_up = self.up.swap(false, Ordering::AcqRel);
        if let Ok(mut r) = self.retry.lock() {
            let wait = if was_up { FIRST_RETRY } else { r.1 };
            *r = (Instant::now() + wait, (wait * 2).min(LAST_RETRY));
            if was_up {
                eprintln!("valkey: not answering ({why}); caches miss until it does (03 §9.8)");
            }
        }
        self.probing.store(false, Ordering::Release);
    }
}

/// Whether an error means Valkey was not reached or did not answer, as opposed to
/// answering with an error. A refused password is counted as not answering: no command
/// can be carried out until the configuration changes.
fn unreachable(e: &redis::RedisError) -> bool {
    e.is_io_error()
        || e.is_timeout()
        || e.is_connection_dropped()
        || e.is_connection_refusal()
        || e.kind() == redis::ErrorKind::AuthenticationFailed
}

#[cfg(test)]
mod tests {
    use super::{Key, L1, Status};
    use crate::settings::{Checked, DEFAULT_TIMEOUT};
    use std::time::Duration;

    fn nowhere() -> L1 {
        // Nothing listens on port 1 of the loopback address.
        L1::new(&Checked {
            url: "redis://127.0.0.1:1/0".into(),
            password: None,
            ca: None,
            timeout: DEFAULT_TIMEOUT,
            failures: vec![],
        })
        .unwrap()
    }

    fn k() -> Key {
        Key::stored("k".into())
    }

    // 03 §9.1 principle 5: with no Valkey, reads miss and writes are dropped.
    #[tokio::test]
    async fn absent_misses_and_drops() {
        let l1 = L1::absent();
        assert_eq!(l1.status(), Status::Absent);
        assert!(!l1.set(&k(), b"v", Duration::from_secs(1)).await);
        assert!(l1.get(&k()).await.is_none());
        assert!(l1.unlink(&[k()]).await.is_err());
    }

    // 0119 §2; 03 §9.8: a Valkey that does not answer is a miss, a dropped write and a
    // deletion that reports it did not happen; after the first failure calls fail at once,
    // without waiting for a connection.
    #[tokio::test]
    async fn a_valkey_that_does_not_answer_is_absent_and_costs_nothing_after_the_first() {
        let l1 = nowhere();
        assert_eq!(l1.status(), Status::NotAnswering);
        assert!(!l1.probe().await);
        assert!(l1.get(&k()).await.is_none());
        let t = std::time::Instant::now();
        for _ in 0..100 {
            assert!(!l1.set(&k(), b"v", Duration::from_secs(1)).await);
            assert!(l1.get(&k()).await.is_none());
        }
        assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());
        assert!(l1.unlink_matching(&["c0:*".into()]).await.is_err());
        assert_eq!(l1.status(), Status::NotAnswering);
    }

    // 0119 §6: no key is written without a TTL.
    #[tokio::test]
    async fn no_key_without_a_ttl() {
        assert!(!nowhere().set(&k(), b"v", Duration::ZERO).await);
    }
}
