//! The shared state: the pool, the write store and its pipeline, the token secret, the
//! farm, and the deployment settings of 0056 §10.

use std::sync::Arc;

use deadpool_postgres::Pool;
use scatter_projection::{Pipeline, QueueLag, Ran, Worker};
use scatter_providers::Registry;
use triplespace_accounts::Secret;
use triplespace_accounts::oauth::{HttpUpstream, Upstream};
use triplespace_api_ingest::PgIngest;
use triplespace_db::pool::Pools;
use triplespace_projections::{EntityProjection, Farm, PgBackend, milestone_pipeline};

use crate::forwarded::{KeyCache, TrustList};

/// `server.mode` (0056 §10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Refuses insecure settings; serves only registered hosts.
    Production,
    /// Starts anyway, marks `siprop=triplespace` with `insecure: true`, and may serve an
    /// unregistered host as the fallback tenant.
    Development,
}

impl Mode {
    /// Parses `production` or `development`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "production" => Some(Self::Production),
            "development" => Some(Self::Development),
            _ => None,
        }
    }
}

/// What the server is configured with.
#[derive(Debug, Clone)]
pub struct Config {
    /// The mode.
    pub mode: Mode,
    /// Proxies whose `X-Forwarded-*` headers are trusted, as the operator wrote them:
    /// addresses and CIDR ranges (0057 §10).
    pub trusted_proxies: Vec<String>,
    /// In development mode, the tenant an unregistered host is served as.
    pub dev_tenant: Option<String>,
    /// The farm.
    pub farm: Farm,
    /// The auth host, `server.auth_base` (0089 §1): required once there is a second
    /// tenant, and never a tenant base or the farm base.
    pub auth_base: Option<String>,
    /// `MediaWiki`-compatible `generator` string.
    pub generator: String,
    /// The binary's `version.json` (0077 §15), which its build script writes; `None` in
    /// tests, which then report a stub build.
    pub version: Option<&'static str>,
}

/// What the handlers know of the instance's mail (0100 §5; 16 §5.7): whether it sends
/// any, from which address, and the secret its webhook is authenticated with. The
/// transport itself belongs to the delivery worker, not to the handlers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailSettings {
    /// `mail.transport`: `none`, `log`, `smtp` or `postmark`.
    pub transport: String,
    /// `mail.from`: the instance's one sender address; `None` with `none`.
    pub from: Option<String>,
    /// The secret Postmark's webhook presents as its HTTP Basic password
    /// (`mail.postmark.webhook_secret_file`).
    pub postmark_webhook_secret: Option<String>,
}

impl MailSettings {
    /// Whether the instance sends mail: a transport other than `none` with a sender.
    #[must_use]
    pub fn sends(&self) -> bool {
        !self.transport.is_empty() && self.transport != "none" && self.from.is_some()
    }
}

/// The state behind every handler.
#[derive(Clone)]
pub struct App {
    inner: Arc<Inner>,
}

/// A table of names built of a tenant's `entity-source` records, with what it is current to:
/// the tenant's `config` partition and the newest offset of such a record in it.
type BuiltRegistry = ((u64, i64), &'static Registry);

struct Inner {
    pools: Pools,
    /// Held by [`App::catch_up_async`]: one at a time.
    catch_up: tokio::sync::Mutex<()>,
    store: PgIngest,
    /// The write store over the accounts service's pool: writes to the accounts partition.
    accounts_store: PgIngest,
    /// The write store over the notifier's pool: addressing writes inboxes.
    notify_store: PgIngest,
    pipeline: Pipeline<PgIngest>,
    worker: Worker<PgIngest>,
    order: EntityProjection,
    secret: Secret,
    config: Config,
    trust: TrustList,
    forwarder_keys: KeyCache,
    l0: crate::l0::L0,
    build: crate::version::BuildInfo,
    probes: crate::version::Probes,
    upstream: Arc<dyn Upstream>,
    /// The mail settings, set once by the server after the transport is built.
    mail: std::sync::OnceLock<MailSettings>,
    dumps_dir: std::sync::OnceLock<std::path::PathBuf>,
    /// The blob store, set once by the server where it keeps one.
    blobs: std::sync::OnceLock<scatter_blob::BlobStore>,
    /// The instance key, set once by the server: it signs the instance acts the server
    /// writes itself (08 §8.3).
    instance_key: std::sync::OnceLock<ed25519_dalek::SigningKey>,
    /// Each tenant's table of names (0078 §3), leaked for the adapters' `'static`
    /// borrows and rebuilt when the tenant's `entity-source` records move.
    registries: std::sync::Mutex<std::collections::HashMap<String, BuiltRegistry>>,
    /// The rate-limit policy (07 §6.1): the defaults, until the server sets another.
    rate_limits: std::sync::OnceLock<scatter_actors::ratelimit::RateLimitPolicy>,
    /// `cache.s_maxage` (03 §9.6 step 3): the default, until the server sets another.
    s_maxage: std::sync::OnceLock<u32>,
    /// Whether the proxy is sent the purge queue (`purge.url`): not, until the server
    /// says so.
    purges: std::sync::OnceLock<bool>,
    /// L1 (0119 §1): absent, until the server sets one.
    l1: std::sync::OnceLock<triplespace_cache::L1>,
    /// The entities being composed for L1 in this process (03 §9.4): single flight.
    entity_flights: triplespace_cache::Flights<Option<crate::entity_json::Composed>>,
    /// The answers kept in L1 as JSON being computed in this process (03 §9.4).
    json_flights: triplespace_cache::Flights<Option<serde_json::Value>>,
    /// The reports being computed live in this process ([`crate::reports`]).
    report_flights: triplespace_cache::Flights<crate::reports::Rows>,
    /// The in-process rate counters (07 §6.3).
    rates: crate::rate::Counters,
    stats: Arc<crate::rate::Stats>,
}

impl App {
    /// Builds the state over the server's pools ([`Pools`]; a single pool serves every
    /// part). An entry of `trusted_proxies` that is not an address or a CIDR range is an
    /// error.
    pub fn new(pools: impl Into<Pools>, secret: Secret, config: Config) -> Result<Self, String> {
        let agent = format!(
            "Triplespace/{} (+{})",
            env!("CARGO_PKG_VERSION"),
            config.farm.base.trim_end_matches('/')
        );
        let upstream = HttpUpstream::new(&agent).map_err(|e| e.to_string())?;
        Self::with_upstream(pools, secret, config, Arc::new(upstream))
    }

    /// Builds the state with what flows ask of the world outside (0088 §2, §8): the
    /// providers and source wikis. [`Self::new`] reaches them over HTTP; tests put a
    /// fake here.
    pub fn with_upstream(
        pools: impl Into<Pools>,
        secret: Secret,
        config: Config,
        upstream: Arc<dyn Upstream>,
    ) -> Result<Self, String> {
        let pools = pools.into();
        let pool = pools.server.clone();
        let trust = TrustList::parse(&config.trusted_proxies)
            .map_err(|e| format!("trusted proxies: {e}"))?;
        let store = PgIngest::new(PgBackend::new(pool.clone()));
        let accounts_store = PgIngest::new(PgBackend::new(pools.accounts.clone()));
        let notify_store = PgIngest::new(PgBackend::new(pools.notify.clone()));
        let registry = Registry::default_registry();
        let build = || {
            milestone_pipeline(
                scatter_actors::issuer::IssuerRegistry::default_registry().clone(),
                config.farm.clone(),
            )
            .and_then(triplespace_notify::with_addressing)
            .map_err(|e| e.to_string())
        };
        let pipeline = build()?;
        // A write is two transactions (03 §6.2; 0083 A9): the appending one records, and
        // each store composes what it wrote when that commits, before it answers.
        for s in [&store, &accounts_store, &notify_store] {
            s.compose_after_commit(build()?);
        }
        // The worker: every projection's fan-out, then the tier-3 consumers (03 §6.1).
        let worker =
            triplespace_api_ingest::worker::worker(&pipeline).map_err(|e| e.to_string())?;
        // Mirror order: every registered provider, registry order (the tenant's opt-in
        // order is a later refinement, 0018 §6).
        let slugs: Vec<&str> = registry
            .providers()
            .iter()
            .map(|p| p.slug.as_str())
            .collect();
        let order = EntityProjection::new(&slugs, registry);
        let build = crate::version::BuildInfo::parse(config.version);
        Ok(Self {
            inner: Arc::new(Inner {
                pools,
                catch_up: tokio::sync::Mutex::new(()),
                store,
                accounts_store,
                notify_store,
                pipeline,
                worker,
                order,
                secret,
                config,
                trust,
                forwarder_keys: KeyCache::default(),
                l0: crate::l0::L0::default(),
                build,
                probes: crate::version::Probes::default(),
                upstream,
                mail: std::sync::OnceLock::new(),
                dumps_dir: std::sync::OnceLock::new(),
                blobs: std::sync::OnceLock::new(),
                instance_key: std::sync::OnceLock::new(),
                registries: std::sync::Mutex::new(std::collections::HashMap::new()),
                rate_limits: std::sync::OnceLock::new(),
                s_maxage: std::sync::OnceLock::new(),
                purges: std::sync::OnceLock::new(),
                l1: std::sync::OnceLock::new(),
                entity_flights: triplespace_cache::Flights::default(),
                json_flights: triplespace_cache::Flights::default(),
                report_flights: triplespace_cache::Flights::default(),
                rates: crate::rate::Counters::default(),
                stats: Arc::default(),
            }),
        })
    }

    /// The rate-limit policy in force (07 §6.1): by action class and group.
    #[must_use]
    pub fn rate_limits(&self) -> &scatter_actors::ratelimit::RateLimitPolicy {
        self.inner
            .rate_limits
            .get_or_init(scatter_actors::ratelimit::RateLimitPolicy::defaults)
    }

    /// Sets the rate-limit policy, once, before the first request; a second call, or one
    /// after the defaults were read, changes nothing and returns `false`.
    pub fn set_rate_limits(&self, policy: scatter_actors::ratelimit::RateLimitPolicy) -> bool {
        self.inner.rate_limits.set(policy).is_ok()
    }

    /// How long a proxy keeps a public answer (`cache.s_maxage`; 03 §9.6 step 3, §10.1).
    #[must_use]
    pub fn s_maxage(&self) -> u32 {
        *self
            .inner
            .s_maxage
            .get_or_init(|| crate::http_cache::S_MAXAGE)
    }

    /// Sets `cache.s_maxage`, once, before the first request; a second call, or one after
    /// the default was read, changes nothing and returns `false`.
    pub fn set_s_maxage(&self, seconds: u32) -> bool {
        self.inner.s_maxage.set(seconds).is_ok()
    }

    /// The cache in front of the instance, as an answer's caching is written for it (03
    /// §9.6 step 3): `cache.s_maxage`, and whether a purge address is set (`purge.url`),
    /// without which no answer takes a life that rests on a purge (0127 A10).
    #[must_use]
    pub fn proxy(&self) -> triplespace_cache_control::Proxy {
        triplespace_cache_control::Proxy {
            s_maxage: self.s_maxage(),
            purges: *self.inner.purges.get_or_init(|| false),
        }
    }

    /// Says that the proxy is sent the purge queue (`purge.url` is set), once, before the
    /// first request; a second call, or one after it was read, changes nothing and
    /// returns `false`.
    pub fn set_purges(&self, purges: bool) -> bool {
        self.inner.purges.set(purges).is_ok()
    }

    /// L1, the shared cache in Valkey (0119 §1; 03 §9.2): absent unless the server set one.
    #[must_use]
    pub fn l1(&self) -> &triplespace_cache::L1 {
        static ABSENT: std::sync::LazyLock<triplespace_cache::L1> =
            std::sync::LazyLock::new(triplespace_cache::L1::absent);
        self.inner.l1.get().unwrap_or(&ABSENT)
    }

    /// Sets L1, once, before the first request, and has L0's listener keep its cache epoch
    /// current (03 §9.4). A second call is refused and returns false.
    pub fn set_l1(&self, l1: triplespace_cache::L1) -> bool {
        self.inner.l0.follow_cache_epoch(l1.clone());
        self.inner.l1.set(l1).is_ok()
    }

    /// The entities being composed for L1 in this process, by key (03 §9.4).
    #[must_use]
    pub(crate) fn entity_flights(
        &self,
    ) -> &triplespace_cache::Flights<Option<crate::entity_json::Composed>> {
        &self.inner.entity_flights
    }

    /// The answers kept in L1 as JSON being computed in this process, by key (03 §9.4):
    /// the families of key other than `e:` (`prov:`, …).
    #[must_use]
    pub fn json_flights(&self) -> &triplespace_cache::Flights<Option<serde_json::Value>> {
        &self.inner.json_flights
    }

    /// The reports being computed live in this process, by what is computed (21 §2.5).
    #[must_use]
    pub(crate) fn report_flights(&self) -> &triplespace_cache::Flights<crate::reports::Rows> {
        &self.inner.report_flights
    }

    /// The in-process rate counters (07 §6.3).
    #[must_use]
    pub fn rates(&self) -> &crate::rate::Counters {
        &self.inner.rates
    }

    /// What the server counts of itself.
    #[must_use]
    pub fn stats(&self) -> &Arc<crate::rate::Stats> {
        &self.inner.stats
    }

    /// The public API's pool, `ts_server` (0013 §4): it cannot read `private`, nor a
    /// private partition, the accounts' or the logins', through `log.record`.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.inner.pools.server
    }

    /// The accounts service's pool, `ts_accounts`: what reads or writes `private` on an
    /// account's behalf (credentials, sessions, preferences, the watch set), and writes to
    /// the private partitions.
    #[must_use]
    pub fn accounts_pool(&self) -> &Pool {
        &self.inner.pools.accounts
    }

    /// The notifier's pool, `ts_notify`: addressing, inboxes and delivery.
    #[must_use]
    pub fn notify_pool(&self) -> &Pool {
        &self.inner.pools.notify
    }

    /// Every pool.
    #[must_use]
    pub fn pools(&self) -> &Pools {
        &self.inner.pools
    }

    /// The write store, over the public API's pool.
    #[must_use]
    pub fn store(&self) -> &PgIngest {
        &self.inner.store
    }

    /// The write store over the accounts service's pool (0013 §4, A99): what appends to an
    /// accounts partition or to the instance's logins, which the public API's role may not
    /// write (0013 A98, A139).
    #[must_use]
    pub fn accounts_store(&self) -> &PgIngest {
        &self.inner.accounts_store
    }

    /// The write store over the notifier's pool: addressing, which writes inboxes.
    #[must_use]
    pub fn notify_store(&self) -> &PgIngest {
        &self.inner.notify_store
    }

    /// The pipeline.
    #[must_use]
    pub fn pipeline(&self) -> &Pipeline<PgIngest> {
        &self.inner.pipeline
    }

    /// Brings the asynchronous projection steps up to date (0013 §7: what the write path
    /// does not apply inline), which today is addressing ([`triplespace_notify`]). Addressing
    /// reads membership and block records, in `actors` partitions; thread records, in
    /// `pages`; and the ACL records that hide a post or delete a thread, in a tenant's
    /// `log`. Only those partitions are replayed; every other partition's addressing
    /// position is moved to its head in one statement. Cheap when nothing is behind: one
    /// query. Returns the records read.
    ///
    /// # Errors
    ///
    /// The store's or a projection's error.
    pub async fn catch_up_async(&self) -> Result<u64, String> {
        // Addressing writes inboxes in `private`: the notifier's pool (0013 §4, A99).
        // One catch-up at a time: each replays everything behind, so a second at once
        // would only repeat the first. It also bounds the connections they take: this
        // one reads the log while the catch-up's units of work take theirs, from the same
        // pool. It is in no transaction: a unit of work waits for whoever composes the
        // partition, and what this one held meanwhile that writer might wait for, a ring
        // the database cannot see (03 §6.2; 0013 A138).
        let _one = self.inner.catch_up.lock().await;
        let mut client = self.notify_pool().get().await.map_err(|e| e.to_string())?;
        let behind = triplespace_projections::queries::addressing::behind(&**client)
            .await
            .map_err(|e| e.to_string())?;
        if behind.is_empty() {
            return Ok(0);
        }
        let addressed = |name: &str| matches!(name, "actors" | "pages" | "log");
        let skipped: Vec<i64> = behind
            .iter()
            .filter(|(_, name)| !addressed(name))
            .map(|(p, _)| *p)
            .collect();
        if !skipped.is_empty() {
            triplespace_projections::queries::addressing::skip(&**client, &skipped)
                .await
                .map_err(|e| e.to_string())?;
        }
        let log = scatter_log_postgres::PgLog::new(&mut **client);
        let mut read = 0;
        for (p, name) in &behind {
            if addressed(name) {
                read += self
                    .pipeline()
                    .catch_up(
                        self.notify_store(),
                        &log,
                        scatter_log_postgres::ids::partition_from_db(*p),
                        500,
                    )
                    .await
                    .map_err(|e| e.to_string())?
                    .records;
            }
        }
        Ok(read)
    }

    /// [`App::catch_up_async`] for a request whose act is committed, so that what it took out
    /// or addressed is in the inboxes when it is answered. The act is in the log and is
    /// answered as done whatever becomes of this step (0013 A134): what fails is printed, and
    /// is done by the server's next look at what is behind, or by the rebuild that refused it.
    pub async fn catch_up_committed(&self) {
        if let Err(e) = self.catch_up_async().await {
            eprintln!("addressing what was just written: {e}; it is caught up later");
        }
    }

    /// Composes every partition whose composed projections are behind its head (03 §6.2;
    /// 0083 A9, A11). A write composes what it wrote when it commits; this is for what a
    /// request that died between its two transactions left, and for a composition that
    /// failed. A partition stopped at a record is tried again once its backoff has passed
    /// (`ops.composition_failure.next_attempt`), and one that fails again neither stops
    /// the others nor is printed again: the store notes it. Rows of partitions that have
    /// passed their record are deleted. Cheap when nothing is behind: two queries.
    /// Returns the records composed.
    ///
    /// # Errors
    ///
    /// The store's, reading what is behind or clearing what has passed; a partition's
    /// failure is noted, not returned.
    pub async fn compose_behind(&self) -> Result<usize, String> {
        let client = crate::lease::get(self.pool())
            .await
            .map_err(|e| e.to_string())?;
        // A private partition, a tenant's accounts or the instance's logins, is composed by
        // the one role that reads and writes it (0013 A99, A139).
        triplespace_api_ingest::composition::compose_behind(&client, |partition| {
            if partition.export == triplespace_db::grants::PRIVATE_EXPORT {
                self.accounts_store()
            } else {
                self.store()
            }
        })
        .await
        .map_err(|e| e.to_string())
    }

    /// The partitions whose composition has stopped at a record (0083 A11).
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn stalled(
        &self,
    ) -> Result<Vec<triplespace_api_ingest::composition::Stalled>, String> {
        let client = crate::lease::get(self.pool())
            .await
            .map_err(|e| e.to_string())?;
        triplespace_api_ingest::composition::stalled(&client)
            .await
            .map_err(|e| e.to_string())
    }

    /// The queued work that keeps failing and is not given up (03 §6.1; 0126 A75).
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn stalled_work(
        &self,
    ) -> Result<Vec<triplespace_api_ingest::worker::Stalled>, String> {
        let client = crate::lease::get(self.pool())
            .await
            .map_err(|e| e.to_string())?;
        triplespace_api_ingest::worker::stalled(&client, self.inner.worker.max_attempts)
            .await
            .map_err(|e| e.to_string())
    }

    /// The worker over the work queue (03 §6.1): every projection's queued fan-out and
    /// the tier-3 consumers, reports among them.
    #[must_use]
    pub fn worker(&self) -> &Worker<PgIngest> {
        &self.inner.worker
    }

    /// One pass of the worker: at most one batch per tenant per consumer. The server's
    /// worker tasks call this in a loop; a test calls it to bring the queues up to date.
    ///
    /// # Errors
    ///
    /// The store's; a consumer's failures are in the result.
    pub async fn work_once(&self) -> Result<Ran, String> {
        self.inner
            .worker
            .run_once(self.store())
            .await
            .map_err(|e| e.to_string())
    }

    /// The worker until every queue is empty or `limit` items are applied.
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn work_until_idle(&self, limit: usize) -> Result<Ran, String> {
        self.inner
            .worker
            .run_until_idle(self.store(), limit)
            .await
            .map_err(|e| e.to_string())
    }

    /// What waits in every queue, by consumer and tenant: the lag `GET /version` reports.
    /// The objects waiting to be destroyed are a queue among them, so that a deletion the
    /// blob store keeps refusing is seen (03 §9.9; 0126 A39).
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn queue_lag(&self) -> Result<Vec<QueueLag>, String> {
        use scatter_projection::Backend as _;
        let store = self.store();
        let max = self.inner.worker.max_attempts;
        let mut cx = store.begin().await.map_err(|e| e.to_string())?;
        let lag = store.queue_lag(&mut cx, max).await;
        let deletions = triplespace_projections::files::delete_lag(&cx, max).await;
        store.rollback(cx).await.map_err(|e| e.to_string())?;
        let mut lag = lag.map_err(|e| e.to_string())?;
        lag.extend(deletions?);
        Ok(lag)
    }

    /// The mirror order for resolution.
    #[must_use]
    pub fn order(&self) -> &EntityProjection {
        &self.inner.order
    }

    /// The token secret.
    #[must_use]
    pub fn secret(&self) -> &Secret {
        &self.inner.secret
    }

    /// The mail settings (0100 §5): what the server set, or no mail at all.
    #[must_use]
    pub fn mail(&self) -> MailSettings {
        self.inner.mail.get().cloned().unwrap_or_default()
    }

    /// Sets the mail settings, once, as the server does after building the transport. A
    /// second call changes nothing.
    pub fn set_mail(&self, settings: MailSettings) {
        let _ = self.inner.mail.set(settings);
    }

    /// Sets `dumps.dir`, the directory `triplespace dump` writes into and `{base}/dumps/`
    /// serves from, once. A second call changes nothing.
    pub fn set_dumps_dir(&self, dir: std::path::PathBuf) {
        let _ = self.inner.dumps_dir.set(dir);
    }

    /// `dumps.dir`, if set.
    #[must_use]
    pub fn dumps_dir(&self) -> Option<&std::path::Path> {
        self.inner.dumps_dir.get().map(std::path::PathBuf::as_path)
    }

    /// Sets the blob store (03 §8), where a queued export's file is kept (0104 A9), once.
    /// A second call changes nothing.
    pub fn set_blobs(&self, blobs: scatter_blob::BlobStore) {
        let _ = self.inner.blobs.set(blobs);
    }

    /// Gives the server the instance key, which signs the instance acts it writes itself
    /// (08 §8.3; 0040 A10, A11). The first key given stays.
    pub fn set_instance_key(&self, key: ed25519_dalek::SigningKey) {
        let _ = self.inner.instance_key.set(key);
    }

    /// The instance key, where the server has given it one.
    #[must_use]
    pub fn instance_key(&self) -> Option<&ed25519_dalek::SigningKey> {
        self.inner.instance_key.get()
    }

    /// The blob store, if this server keeps one.
    #[must_use]
    pub fn blobs(&self) -> Option<&scatter_blob::BlobStore> {
        self.inner.blobs.get()
    }

    /// The settings.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// The provider registry.
    #[must_use]
    pub fn registry(&self) -> &'static Registry {
        Registry::default_registry()
    }

    /// A tenant's table of names (0078 §3): the registry with the tenant's entity
    /// sources. The registry itself for a tenant that declares none. Answered from L0
    /// while its listener is connected ([`crate::l0`]); otherwise one indexed query per
    /// call tells whether the cached table is current.
    ///
    /// # Errors
    ///
    /// If the store fails, or a declared source clashes with the registry.
    pub async fn registry_for<C: scatter_log_postgres::PgClient>(
        &self,
        client: &C,
        tenant: &str,
    ) -> Result<&'static Registry, String> {
        Ok(self.registry_stamped(client, tenant).await?.1)
    }

    /// [`Self::registry_for`], with the frontier it was read at (the newest offset of the
    /// tenant's `entity-source` rows; `None` for the default table), which a version
    /// `ETag` carries (03 §9.3).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn registry_stamped<C: scatter_log_postgres::PgClient>(
        &self,
        client: &C,
        tenant: &str,
    ) -> Result<crate::l0::Stamped, String> {
        if let Some(r) = self.inner.l0.registry(tenant).await {
            return Ok(r);
        }
        let mark = self.inner.l0.registry_mark();
        let r = self.registry_by_frontier(client, tenant).await?;
        self.inner.l0.keep_registry(mark, tenant, r).await;
        Ok(r)
    }

    async fn registry_by_frontier<C: scatter_log_postgres::PgClient>(
        &self,
        client: &C,
        tenant: &str,
    ) -> Result<crate::l0::Stamped, String> {
        let frontier = triplespace_projections::queries::registry::frontier(
            client,
            tenant,
            triplespace_projections::entity_sources::KIND,
        )
        .await
        .map_err(|e| e.to_string())?;
        let Some(frontier) = frontier else {
            return Ok((None, Registry::default_registry()));
        };
        // An offset is one of the tenant's `config`, and a new tenant with an erased one's
        // slug has its own (0111 A6).
        let config = scatter_log_postgres::registry::find(client, Some(tenant), "config")
            .await
            .map_err(|e| e.to_string())?
            .map_or(0, |p| p.partition);
        if let Ok(cache) = self.inner.registries.lock()
            && let Some((at, r)) = cache.get(tenant)
            && *at == (config, frontier)
        {
            return Ok((Some(frontier), r));
        }
        let built = triplespace_projections::entity_sources::registry_for(client, tenant).await?;
        let leaked: &'static Registry = Box::leak(Box::new(built));
        if let Ok(mut cache) = self.inner.registries.lock() {
            cache.insert(tenant.to_string(), ((config, frontier), leaked));
        }
        Ok((Some(frontier), leaked))
    }

    /// The proxies trusted by address (0057 §10).
    #[must_use]
    pub fn trust(&self) -> &TrustList {
        &self.inner.trust
    }

    /// The cache of forwarder key checks.
    #[must_use]
    pub fn forwarder_keys(&self) -> &KeyCache {
        &self.inner.forwarder_keys
    }

    /// The process's in-process cache ([`crate::l0`]).
    #[must_use]
    pub fn l0(&self) -> &crate::l0::L0 {
        &self.inner.l0
    }

    /// This binary's build and components (0077 §15).
    #[must_use]
    pub fn build(&self) -> &crate::version::BuildInfo {
        &self.inner.build
    }

    /// What login flows ask of providers and source wikis (0088 §2, §8).
    #[must_use]
    pub fn upstream(&self) -> &dyn Upstream {
        self.inner.upstream.as_ref()
    }

    /// The services' last known states (0077 §4).
    #[must_use]
    pub fn probes(&self) -> &crate::version::Probes {
        &self.inner.probes
    }
}
