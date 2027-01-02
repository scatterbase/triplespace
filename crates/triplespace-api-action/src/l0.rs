//! L0, the in-process cache (0014 §2; 03 §9.2, §12.2): in each server process, what a read
//! asks of Postgres over and over and what changes rarely. The read path reaches it through
//! [`Reader`], a connection that answers [`Partitions`] from the cache; the write path's
//! unit of work never does, since it must read the rows it has just written.
//!
//! **What it holds**: the rows of `log.partition`, which are fixed at creation and so
//! never go stale; which partition a tenant's graph is, which changes only where a new
//! tenant is given an erased one's slug (0111 A6); the clusters entities are members of, as
//! [`Partitions::membership`], [`Partitions::canonical_map`] and
//! [`Partitions::exact_matches`] answer them; each tenant's table of names ([`crate::App::registry_for`]); and its ACLs and set members,
//! as [`Partitions::acls`] and [`Partitions::sets_of`] answer them, with the principals
//! for whom nothing on it is hidden ([`crate::pages::hidden`]).
//!
//! **How it learns of a change** (0014 A38, A39). Two ways. ACLs and sets are held under
//! the tenant's **L0 epoch** (`ops.visibility_epoch.l0_epoch`), which the ACL projection
//! moves on in the transaction that changes them, and an erasure in its own (0014 A52): a
//! [`Reader`] reads it once, on its first question about ACLs, and asks only for entries
//! held under it, so a change is seen by every process from the moment it commits, and by
//! the next request of the one that made it. Rows read after the epoch was are at least
//! as new as it, so an entry stored under an epoch never holds a state older than that
//! epoch's, and the epoch needs no counter against races. An entry under an older epoch
//! is never asked for again, and goes as the least recently used do.
//!
//! The rest learn of a change by notice. The projections say on
//! [`triplespace_projections::common::L0_CHANNEL`] what changed, `cluster:{tenant}` or
//! `registry:{tenant}`, and Postgres delivers it when their transaction commits.
//! [`listen`] holds a connection on the channel and drops the tenant's entries; the shared
//! view's (`cluster:` with no tenant) drops every tenant's, since every tenant reads it.
//! Entries that can go stale are served only while the listener is connected: before it
//! first connects, and from the moment it loses its connection until it has connected
//! again and dropped everything, a read asks Postgres. A notification reaches a process a
//! few milliseconds after the commit, which is the bound on staleness here; an ACL, whose
//! staleness would show what was just hidden, is held under the epoch instead.
//!
//! **A read that races a change.** A read that asked Postgres before a change committed
//! and stores its answer after the change's notification was handled would keep the old
//! answer. Each change moves a counter, and an answer is stored only if the counter has
//! not moved since its read began.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use moka::future::Cache;
use scatter_actors::Acl;
use scatter_actors::acl::SetMember;
use scatter_log_postgres::PgClient;
use tokio_postgres::{Error, Statement};
use triplespace_projections::common::{L0_CHANNEL, PartitionInfo, Partitions};
use triplespace_projections::identity::Membership;
use triplespace_projections::link_hosts::LinkRules;
use triplespace_projections::read::Version;

/// Entries each of L0's caches holds at most, before the least recently used go.
pub const ENTRIES: u64 = 100_000;

/// How long an entity's current versions are held for a request without credentials
/// (03 §9.2, §9.3; 0014 A40): what a version `ETag` is checked against there. A request
/// with credentials asks Postgres, so that an editor never gets a `304` for what they
/// have just changed. Neither an erasure nor a hiding waits for them: each moves the
/// tenant's L0 epoch, which the `ETag` hashes beside them and every request reads from
/// Postgres (0126 A55).
pub const VERSION_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// A key of an entry about one entity on one tenant.
type Key = (String, String);

/// A tenant's table of names, with the frontier it was read at: the newest offset of its
/// `entity-source` rows, or `None` for the instance's default table (a tenant with none).
pub type Stamped = (Option<i64>, &'static scatter_providers::Registry);

/// A key of an entry held under a tenant's L0 epoch: the tenant, the epoch, and what the
/// entry is about (an ACL's target key; `kind:id` for a set member; a set's number; a
/// principal; nothing for the tenant's enclosing ACLs).
type EpochKey = (String, i64, String);

/// The L0 epochs a request has read, by tenant: each is read once, on the first question
/// that needs it, and holds for the rest of the request. Shared by the readers one
/// request makes ([`L0::reader_in`]).
#[derive(Debug, Default)]
pub struct Epochs(Mutex<HashMap<String, i64>>);

impl Epochs {
    fn get(&self, tenant: &str) -> Option<i64> {
        self.0.lock().ok()?.get(tenant).copied()
    }

    fn set(&self, tenant: &str, epoch: i64) {
        if let Ok(mut m) = self.0.lock() {
            m.entry(tenant.to_string()).or_insert(epoch);
        }
    }
}

/// The process's L0. One per [`crate::App`]; cheap to clone.
#[derive(Clone)]
pub struct L0 {
    inner: Arc<Inner>,
}

struct Inner {
    /// Whether the listener is connected, so that entries that can go stale may be served.
    live: AtomicBool,
    /// Moves on every change the listener handles ([`L0`] on races).
    changes: AtomicU64,
    partition_info: Cache<u64, PartitionInfo>,
    partition_of: Cache<Key, u64>,
    membership: Cache<Key, Option<Membership>>,
    canonical: Cache<Key, Option<String>>,
    matches: Cache<Key, Vec<String>>,
    /// The property each retired local property stands for; `None` for one that stands for
    /// itself.
    retired: Cache<Key, Option<String>>,
    registries: Cache<String, Stamped>,
    acls: Cache<EpochKey, Option<Acl>>,
    sets: Cache<EpochKey, Vec<u64>>,
    /// The tenant's enclosing ACLs and each set's members: what a viewer's index is built
    /// from, as `acls` and `sets` are what a chain is (09 §9.2).
    enclosing: Cache<EpochKey, Arc<Vec<Acl>>>,
    members: Cache<EpochKey, Vec<SetMember>>,
    /// Which hosts a tenant's items may link to, and its site aliases (06 §4.3, §4.4): one
    /// entry a tenant and epoch, under the empty key.
    hosts: Cache<EpochKey, Arc<LinkRules>>,
    nothing_hidden: Cache<EpochKey, ()>,
    versions: Cache<Key, Vec<Version>>,
    drawn: Cache<Key, Arc<crate::version_etag::Drawn>>,
    /// The formatter URL one version of a property has, if any, by the key of its
    /// composition and the properties that play the role ([`crate::formatters`]).
    formatters: Cache<Key, Option<String>>,
    /// L1, whose cache epoch the listener keeps current (03 §9.4), where one is set.
    l1: std::sync::OnceLock<triplespace_cache::L1>,
}

impl std::fmt::Debug for L0 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("L0")
            .field("live", &self.live())
            .finish_non_exhaustive()
    }
}

impl Default for L0 {
    fn default() -> Self {
        Self::with_capacity(ENTRIES)
    }
}

fn cache<K, V>(capacity: u64) -> Cache<K, V>
where
    K: std::hash::Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    Cache::builder()
        .max_capacity(capacity)
        .support_invalidation_closures()
        .build()
}

impl L0 {
    /// An L0 whose caches hold at most `capacity` entries each.
    #[must_use]
    pub fn with_capacity(capacity: u64) -> Self {
        Self {
            inner: Arc::new(Inner {
                live: AtomicBool::new(false),
                changes: AtomicU64::new(0),
                partition_info: cache(capacity),
                partition_of: cache(capacity),
                membership: cache(capacity),
                canonical: cache(capacity),
                matches: cache(capacity),
                retired: cache(capacity),
                registries: cache(capacity),
                acls: cache(capacity),
                sets: cache(capacity),
                enclosing: cache(capacity),
                members: cache(capacity),
                hosts: cache(capacity),
                nothing_hidden: cache(capacity),
                versions: Cache::builder()
                    .max_capacity(capacity)
                    .time_to_live(VERSION_TTL)
                    .build(),
                drawn: cache(capacity),
                formatters: cache(capacity),
                l1: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Whether entries that can go stale are served: the listener is connected.
    #[must_use]
    pub fn live(&self) -> bool {
        self.inner.live.load(Ordering::Acquire)
    }

    /// The change counter, read before a read that may store its answer.
    fn mark(&self) -> u64 {
        self.inner.changes.load(Ordering::Acquire)
    }

    /// Whether an answer read since `mark` may be stored: no change came in between, and
    /// the listener is still connected.
    fn unchanged_since(&self, mark: u64) -> bool {
        self.live() && self.mark() == mark
    }

    /// Keeps `l1`'s cache epoch current: read whenever the listener connects, and taken
    /// from a rebuild's notice ([`triplespace_cache::epoch::NOTICE`]; 03 §9.4). Once.
    pub fn follow_cache_epoch(&self, l1: triplespace_cache::L1) {
        let _ = self.inner.l1.set(l1);
    }

    /// Drops every entry that can go stale, and stops serving them until [`Self::resume`].
    pub fn suspend(&self) {
        self.inner.live.store(false, Ordering::Release);
        self.inner.changes.fetch_add(1, Ordering::AcqRel);
        self.drop_all();
    }

    /// Serves entries again, after dropping whatever was stored while no change could be
    /// heard.
    pub fn resume(&self) {
        self.inner.changes.fetch_add(1, Ordering::AcqRel);
        self.drop_all();
        self.inner.live.store(true, Ordering::Release);
    }

    fn drop_all(&self) {
        self.inner.partition_of.invalidate_all();
        self.inner.membership.invalidate_all();
        self.inner.canonical.invalidate_all();
        self.inner.matches.invalidate_all();
        self.inner.retired.invalidate_all();
        self.inner.registries.invalidate_all();
    }

    /// Handles a notification: `cluster:{tenant}` drops the tenant's cluster entries, the
    /// shared view's (`cluster:`) every tenant's; `registry:{tenant}` drops the tenant's
    /// table of names, its partitions, since a new tenant with the slug has its own, and,
    /// since its reconcile policy decides them, its cluster entries. Anything else drops
    /// everything.
    pub fn changed(&self, payload: &str) {
        self.inner.changes.fetch_add(1, Ordering::AcqRel);
        // A rebuild: L1's keys move to the new epoch, and everything here goes, since a
        // rebuild changes what any of it was read from (03 §9.4).
        if let Some(epoch) = triplespace_cache::epoch::from_notice(payload) {
            if let Some(l1) = self.inner.l1.get() {
                l1.set_epoch(epoch);
            }
            self.drop_all();
            return;
        }
        let (kind, tenant) = payload.split_once(':').unwrap_or(("", ""));
        match kind {
            "cluster" | "registry" if !tenant.is_empty() => {
                let t = tenant.to_string();
                self.drop_clusters_of(&t);
                if kind == "registry" {
                    let t = t.clone();
                    let _ = self
                        .inner
                        .registries
                        .invalidate_entries_if(move |k, _| *k == t);
                    let t = tenant.to_string();
                    let _ = self
                        .inner
                        .partition_of
                        .invalidate_entries_if(move |k, _| k.0 == t);
                }
            }
            "cluster" | "registry" => {
                self.inner.membership.invalidate_all();
                self.inner.canonical.invalidate_all();
                self.inner.matches.invalidate_all();
                self.inner.retired.invalidate_all();
                if kind == "registry" {
                    self.inner.registries.invalidate_all();
                    self.inner.partition_of.invalidate_all();
                }
            }
            _ => self.drop_all(),
        }
    }

    fn drop_clusters_of(&self, tenant: &str) {
        let t = tenant.to_string();
        let _ = self
            .inner
            .membership
            .invalidate_entries_if(move |k, _| k.0 == t);
        let t = tenant.to_string();
        let _ = self
            .inner
            .canonical
            .invalidate_entries_if(move |k, _| k.0 == t);
        let t = tenant.to_string();
        let _ = self
            .inner
            .matches
            .invalidate_entries_if(move |k, _| k.0 == t);
        let t = tenant.to_string();
        let _ = self
            .inner
            .retired
            .invalidate_entries_if(move |k, _| k.0 == t);
    }

    /// The tenant's table of names and its frontier, if held and the listener is connected.
    pub async fn registry(&self, tenant: &str) -> Option<Stamped> {
        if !self.live() {
            return None;
        }
        self.inner.registries.get(tenant).await
    }

    /// The change counter for a read of the table of names that may be stored with
    /// [`Self::keep_registry`].
    #[must_use]
    pub fn registry_mark(&self) -> u64 {
        self.mark()
    }

    /// Stores the tenant's table of names read since `mark`, unless a change came in.
    pub async fn keep_registry(&self, mark: u64, tenant: &str, registry: Stamped) {
        if self.unchanged_since(mark) {
            self.inner
                .registries
                .insert(tenant.to_string(), registry)
                .await;
        }
    }

    /// A connection that answers [`Partitions`] from this cache, reading each tenant's
    /// epoch afresh.
    #[must_use]
    pub fn reader<'a, C: Partitions>(&'a self, client: &'a C) -> Reader<'a, C> {
        self.reader_in(client, &Arc::default())
    }

    /// A connection that answers [`Partitions`] from this cache under the epochs a
    /// request has read, or reads them into it.
    #[must_use]
    pub fn reader_in<'a, C: Partitions>(
        &'a self,
        client: &'a C,
        epochs: &Arc<Epochs>,
    ) -> Reader<'a, C> {
        Reader {
            client,
            l0: self,
            epochs: Arc::clone(epochs),
        }
    }

    /// The current versions of each of `ids` on `tenant` ([`triplespace_projections::read::versions`]):
    /// held for [`VERSION_TTL`] unless `exact`, which asks Postgres and holds the answer.
    /// An ID `view.entity` has no row for is not in the map, and is not held.
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn versions<C: PgClient>(
        &self,
        client: &C,
        tenant: &str,
        ids: &[String],
        exact: bool,
    ) -> Result<BTreeMap<String, Vec<Version>>, String> {
        let cache = &self.inner.versions;
        let mut out = BTreeMap::new();
        let mut misses = Vec::new();
        for id in ids {
            match cache.get(&(tenant.to_string(), id.clone())).await {
                Some(v) if !exact => {
                    out.insert(id.clone(), v);
                }
                _ => misses.push(id.clone()),
            }
        }
        if misses.is_empty() {
            return Ok(out);
        }
        for (id, v) in triplespace_projections::read::versions(client, tenant, &misses).await? {
            cache
                .insert((tenant.to_string(), id.clone()), v.clone())
                .await;
            out.insert(id, v);
        }
        Ok(out)
    }

    /// Drops what is held of the versions of `ids` on `tenant`: the process that wrote
    /// them does not wait out [`VERSION_TTL`].
    pub async fn forget_versions(&self, tenant: &str, ids: &[String]) {
        for id in ids {
            self.inner
                .versions
                .invalidate(&(tenant.to_string(), id.clone()))
                .await;
        }
    }

    /// What one version of an entity's body was drawn from beyond the version itself
    /// ([`crate::version_etag::Drawn`]), filed under the version's stamp. A version's body
    /// never changes, so the entry needs no dropping. A body built while its entity
    /// changed is filed under the versions read before it, which only requests that also
    /// read those versions consult: requests without credentials, inside
    /// [`VERSION_TTL`], whose staleness that is anyway.
    pub async fn drawn(
        &self,
        tenant: &str,
        stamp: &str,
    ) -> Option<Arc<crate::version_etag::Drawn>> {
        self.inner
            .drawn
            .get(&(tenant.to_string(), stamp.to_string()))
            .await
    }

    /// Holds what the body built for `stamp` was drawn from.
    pub async fn keep_drawn(&self, tenant: &str, stamp: &str, drawn: crate::version_etag::Drawn) {
        self.inner
            .drawn
            .insert((tenant.to_string(), stamp.to_string()), Arc::new(drawn))
            .await;
    }

    /// The formatter URL held for a version of a property; `Some(None)` where it has none. A
    /// version's statements never change, so an entry needs no dropping.
    pub async fn formatter(&self, key: &(String, String)) -> Option<Option<String>> {
        self.inner.formatters.get(key).await
    }

    /// Holds the formatter URL of a version of a property.
    pub async fn keep_formatter(&self, key: (String, String), url: Option<String>) {
        self.inner.formatters.insert(key, url).await;
    }

    /// Whether nothing on `tenant` was found hidden from `principal` under `epoch`
    /// ([`crate::pages::hidden`]).
    #[must_use]
    pub fn nothing_hidden(&self, tenant: &str, epoch: i64, principal: &str) -> bool {
        self.inner
            .nothing_hidden
            .contains_key(&(tenant.to_string(), epoch, principal.to_string()))
    }

    /// Remembers that nothing on `tenant` is hidden from `principal` under `epoch`: read,
    /// like every entry under an epoch, after the epoch was.
    pub async fn remember_nothing_hidden(&self, tenant: &str, epoch: i64, principal: &str) {
        self.inner
            .nothing_hidden
            .insert((tenant.to_string(), epoch, principal.to_string()), ())
            .await;
    }

    /// How many entries each cache holds, for tests and the admin listener.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<&'static str, u64> {
        let i = &self.inner;
        [
            ("partition_info", i.partition_info.entry_count()),
            ("partition_of", i.partition_of.entry_count()),
            ("membership", i.membership.entry_count()),
            ("canonical", i.canonical.entry_count()),
            ("matches", i.matches.entry_count()),
            ("retired", i.retired.entry_count()),
            ("registries", i.registries.entry_count()),
            ("acls", i.acls.entry_count()),
            ("sets", i.sets.entry_count()),
            ("enclosing", i.enclosing.entry_count()),
            ("members", i.members.entry_count()),
            ("hosts", i.hosts.entry_count()),
            ("nothing_hidden", i.nothing_hidden.entry_count()),
            ("versions", i.versions.entry_count()),
            ("drawn", i.drawn.entry_count()),
        ]
        .into_iter()
        .collect()
    }

    /// Settles the caches' pending work, so that [`Self::counts`] is exact.
    pub async fn settle(&self) {
        let i = &self.inner;
        i.partition_info.run_pending_tasks().await;
        i.partition_of.run_pending_tasks().await;
        i.membership.run_pending_tasks().await;
        i.canonical.run_pending_tasks().await;
        i.matches.run_pending_tasks().await;
        i.retired.run_pending_tasks().await;
        i.registries.run_pending_tasks().await;
        i.acls.run_pending_tasks().await;
        i.sets.run_pending_tasks().await;
        i.enclosing.run_pending_tasks().await;
        i.members.run_pending_tasks().await;
        i.hosts.run_pending_tasks().await;
        i.nothing_hidden.run_pending_tasks().await;
        i.versions.run_pending_tasks().await;
        i.drawn.run_pending_tasks().await;
    }
}

/// A connection whose [`Partitions`] answers come from L0 where it holds them; every other
/// query goes to the connection it wraps.
pub struct Reader<'a, C> {
    client: &'a C,
    l0: &'a L0,
    epochs: Arc<Epochs>,
}

impl<C: PgClient> PgClient for Reader<'_, C> {
    fn raw(&self) -> &tokio_postgres::Client {
        self.client.raw()
    }

    fn statement(&self, sql: &str) -> impl Future<Output = Result<Statement, Error>> + Send {
        self.client.statement(sql)
    }
}

impl<C: Partitions> Reader<'_, C> {
    /// The tenant's L0 epoch, read on the first call for it and the same for the rest of
    /// the request (0014 A39).
    ///
    /// # Errors
    ///
    /// The database's.
    pub async fn epoch(&self, tenant: &str) -> Result<i64, String> {
        if let Some(e) = self.epochs.get(tenant) {
            return Ok(e);
        }
        let e = triplespace_projections::common::l0_epoch(self.client, tenant).await?;
        self.epochs.set(tenant, e);
        Ok(self.epochs.get(tenant).unwrap_or(e))
    }

    /// The answer for each of `ids` from `cache` under the tenant's epoch, asking `ask`
    /// for those it does not hold and storing what it answers, `missing` for an ID it
    /// does not name. Always stored: what is read after the epoch is at least as new.
    async fn at_epoch<V: Clone + Send + Sync + 'static, F, Fut>(
        &self,
        cache: &Cache<EpochKey, V>,
        tenant: &str,
        ids: &[String],
        missing: V,
        ask: F,
    ) -> Result<BTreeMap<String, V>, String>
    where
        F: FnOnce(Vec<String>) -> Fut,
        Fut: Future<Output = Result<BTreeMap<String, V>, String>>,
    {
        let epoch = self.epoch(tenant).await?;
        let key = |id: &str| (tenant.to_string(), epoch, id.to_string());
        let mut out = BTreeMap::new();
        let mut misses = Vec::new();
        for id in ids {
            match cache.get(&key(id)).await {
                Some(v) => {
                    out.insert(id.clone(), v);
                }
                None => misses.push(id.clone()),
            }
        }
        if misses.is_empty() {
            return Ok(out);
        }
        let mut asked = ask(misses.clone()).await?;
        for id in misses {
            let v = asked.remove(&id).unwrap_or_else(|| missing.clone());
            cache.insert(key(&id), v.clone()).await;
            out.insert(id, v);
        }
        Ok(out)
    }

    /// The answer for each of `ids` from `cache`, asking `ask` for those it does not hold
    /// and storing what it answers, `missing` for an ID it does not name.
    async fn each<V: Clone + Send + Sync + 'static, F, Fut>(
        &self,
        cache: &Cache<Key, V>,
        tenant: &str,
        ids: &[String],
        missing: V,
        ask: F,
    ) -> Result<BTreeMap<String, V>, String>
    where
        F: FnOnce(Vec<String>) -> Fut,
        Fut: Future<Output = Result<BTreeMap<String, V>, String>>,
    {
        let mut out = BTreeMap::new();
        let mut misses = Vec::new();
        for id in ids {
            match cache.get(&(tenant.to_string(), id.clone())).await {
                Some(v) => {
                    out.insert(id.clone(), v);
                }
                None => misses.push(id.clone()),
            }
        }
        if misses.is_empty() {
            return Ok(out);
        }
        let mark = self.l0.mark();
        let mut asked = ask(misses.clone()).await?;
        let keep = self.l0.unchanged_since(mark);
        for id in misses {
            let v = asked.remove(&id).unwrap_or_else(|| missing.clone());
            if keep {
                cache
                    .insert((tenant.to_string(), id.clone()), v.clone())
                    .await;
            }
            out.insert(id, v);
        }
        Ok(out)
    }
}

impl<C: Partitions> Partitions for Reader<'_, C> {
    async fn partition_info(&self, partition: u64) -> Result<PartitionInfo, String> {
        let cache = &self.l0.inner.partition_info;
        if let Some(info) = cache.get(&partition).await {
            return Ok(info);
        }
        let info = self.client.partition_info(partition).await?;
        cache.insert(partition, info.clone()).await;
        Ok(info)
    }

    /// Only a partition that exists is held, so one created later is still found.
    async fn partition_of(&self, tenant: &str, name: &str) -> Result<Option<u64>, String> {
        if !self.l0.live() {
            return self.client.partition_of(tenant, name).await;
        }
        let cache = &self.l0.inner.partition_of;
        let key = (tenant.to_string(), name.to_string());
        if let Some(p) = cache.get(&key).await {
            return Ok(Some(p));
        }
        let mark = self.l0.mark();
        let found = self.client.partition_of(tenant, name).await?;
        if let Some(p) = found
            && self.l0.unchanged_since(mark)
        {
            cache.insert(key, p).await;
        }
        Ok(found)
    }

    async fn membership(&self, tenant: &str, id: &str) -> Result<Option<Membership>, String> {
        if !self.l0.live() {
            return self.client.membership(tenant, id).await;
        }
        let cache = &self.l0.inner.membership;
        let key = (tenant.to_string(), id.to_string());
        if let Some(m) = cache.get(&key).await {
            return Ok(m);
        }
        let mark = self.l0.mark();
        let m = self.client.membership(tenant, id).await?;
        if self.l0.unchanged_since(mark) {
            cache.insert(key, m.clone()).await;
        }
        Ok(m)
    }

    async fn canonical_map(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        if !self.l0.live() {
            return self.client.canonical_map(tenant, ids).await;
        }
        let answers = self
            .each(
                &self.l0.inner.canonical,
                tenant,
                ids,
                None,
                |misses| async move {
                    Ok(self
                        .client
                        .canonical_map(tenant, &misses)
                        .await?
                        .into_iter()
                        .map(|(k, v)| (k, Some(v)))
                        .collect())
                },
            )
            .await?;
        Ok(answers
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect())
    }

    async fn retired_properties(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        // Only a local property is ever in the answer, so nothing else is kept.
        let local: Vec<String> = ids
            .iter()
            .filter(|id| id.starts_with('P'))
            .cloned()
            .collect();
        if local.is_empty() {
            return Ok(BTreeMap::new());
        }
        if !self.l0.live() {
            return self.client.retired_properties(tenant, &local).await;
        }
        let answers = self
            .each(
                &self.l0.inner.retired,
                tenant,
                &local,
                None,
                |misses| async move {
                    let found = self.client.retired_properties(tenant, &misses).await?;
                    Ok(found.into_iter().map(|(k, v)| (k, Some(v))).collect())
                },
            )
            .await?;
        Ok(answers
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect())
    }

    async fn exact_matches(
        &self,
        tenant: &str,
        ids: &[String],
    ) -> Result<BTreeMap<String, Vec<String>>, String> {
        if !self.l0.live() {
            return self.client.exact_matches(tenant, ids).await;
        }
        let answers = self
            .each(
                &self.l0.inner.matches,
                tenant,
                ids,
                Vec::new(),
                |misses| async move { self.client.exact_matches(tenant, &misses).await },
            )
            .await?;
        Ok(answers.into_iter().filter(|(_, v)| !v.is_empty()).collect())
    }

    async fn acls(&self, tenant: &str, keys: &[String]) -> Result<BTreeMap<String, Acl>, String> {
        let answers = self
            .at_epoch(
                &self.l0.inner.acls,
                tenant,
                keys,
                None,
                |misses| async move {
                    Ok(self
                        .client
                        .acls(tenant, &misses)
                        .await?
                        .into_iter()
                        .map(|(k, v)| (k, Some(v)))
                        .collect())
                },
            )
            .await?;
        Ok(answers
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect())
    }

    async fn enclosing_acls(&self, tenant: &str) -> Result<Vec<Acl>, String> {
        // One entry a tenant and epoch: the whole list, under the empty key.
        let answers = self
            .at_epoch(
                &self.l0.inner.enclosing,
                tenant,
                &[String::new()],
                Arc::new(Vec::new()),
                |_| async move {
                    Ok(BTreeMap::from([(
                        String::new(),
                        Arc::new(self.client.enclosing_acls(tenant).await?),
                    )]))
                },
            )
            .await?;
        Ok(answers
            .into_values()
            .next()
            .map(|acls| acls.as_ref().clone())
            .unwrap_or_default())
    }

    async fn members_of(
        &self,
        tenant: &str,
        sets: &[u64],
    ) -> Result<BTreeMap<u64, Vec<SetMember>>, String> {
        let keys: Vec<String> = sets.iter().map(u64::to_string).collect();
        let answers = self
            .at_epoch(
                &self.l0.inner.members,
                tenant,
                &keys,
                Vec::new(),
                |misses| async move {
                    let asked: Vec<u64> = misses.iter().filter_map(|k| k.parse().ok()).collect();
                    Ok(self
                        .client
                        .members_of(tenant, &asked)
                        .await?
                        .into_iter()
                        .map(|(set, members)| (set.to_string(), members))
                        .collect())
                },
            )
            .await?;
        Ok(answers
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .filter_map(|(k, v)| Some((k.parse().ok()?, v)))
            .collect())
    }

    async fn link_rules(&self, tenant: &str) -> Result<Arc<LinkRules>, String> {
        // The shared view is no tenant's, and has no epoch a change of its list would move.
        if tenant.is_empty() {
            return self.client.link_rules(tenant).await;
        }
        let answers = self
            .at_epoch(
                &self.l0.inner.hosts,
                tenant,
                &[String::new()],
                Arc::default(),
                |_| async move {
                    let lists = self.client.link_rules(tenant).await?;
                    Ok(BTreeMap::from([(String::new(), lists)]))
                },
            )
            .await?;
        Ok(answers.into_values().next().unwrap_or_default())
    }

    async fn l0_epoch(&self, tenant: &str) -> Result<i64, String> {
        self.epoch(tenant).await
    }

    async fn nothing_hidden(&self, tenant: &str, principal: &str) -> Result<bool, String> {
        let epoch = self.epoch(tenant).await?;
        Ok(self.l0.nothing_hidden(tenant, epoch, principal))
    }

    async fn remember_nothing_hidden(&self, tenant: &str, principal: &str) -> Result<(), String> {
        let epoch = self.epoch(tenant).await?;
        self.l0
            .remember_nothing_hidden(tenant, epoch, principal)
            .await;
        Ok(())
    }

    async fn sets_of(
        &self,
        tenant: &str,
        kind: &'static str,
        ids: &[String],
    ) -> Result<BTreeMap<String, Vec<u64>>, String> {
        let keyed: Vec<String> = ids.iter().map(|id| format!("{kind}:{id}")).collect();
        let answers = self
            .at_epoch(
                &self.l0.inner.sets,
                tenant,
                &keyed,
                Vec::new(),
                |misses| async move {
                    let plain: Vec<String> = misses
                        .iter()
                        .map(|k| k[kind.len() + 1..].to_string())
                        .collect();
                    Ok(self
                        .client
                        .sets_of(tenant, kind, &plain)
                        .await?
                        .into_iter()
                        .map(|(id, sets)| (format!("{kind}:{id}"), sets))
                        .collect())
                },
            )
            .await?;
        Ok(answers
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k[kind.len() + 1..].to_string(), v))
            .collect())
    }
}

/// Holds a connection on [`L0_CHANNEL`] for as long as the process runs, and hands each
/// notification to `l0`. While connected, `l0` serves its entries; when the connection is
/// lost it stops, and connects again after a second.
pub async fn listen(l0: L0, database: String) {
    loop {
        if let Err(e) = listen_once(&l0, &database).await {
            eprintln!("l0: {e}");
        }
        l0.suspend();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn listen_once(l0: &L0, database: &str) -> Result<(), String> {
    let config = triplespace_db::pool::config(database).map_err(|e| format!("{e}"))?;
    let (client, mut connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|e| e.to_string())?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // The connection must be polled for the LISTEN to complete, and for notifications.
    let drive = tokio::spawn(async move {
        loop {
            match std::future::poll_fn(|cx| connection.poll_message(cx)).await {
                Some(Ok(tokio_postgres::AsyncMessage::Notification(n))) => {
                    if tx.send(n.payload().to_string()).is_err() {
                        return;
                    }
                }
                Some(Ok(_)) => {}
                None | Some(Err(_)) => return,
            }
        }
    });
    client
        .batch_execute(&format!("LISTEN {L0_CHANNEL}"))
        .await
        .map_err(|e| e.to_string())?;
    // Listening from here: what was stored before may predate a change not heard, and a
    // rebuild may have moved the cache epoch while no notice could be heard.
    if let Some(l1) = l0.inner.l1.get() {
        let epoch = triplespace_cache::epoch::read(&client)
            .await
            .map_err(|e| e.to_string())?;
        l1.set_epoch(epoch);
    }
    l0.resume();
    while let Some(payload) = rx.recv().await {
        l0.changed(&payload);
    }
    drive.abort();
    Err("the listening connection closed".to_string())
}

#[cfg(test)]
mod tests {
    use super::L0;

    #[tokio::test]
    async fn a_change_drops_its_tenant_and_the_shared_view_drops_every_tenant() {
        let l0 = L0::default();
        l0.resume();
        let m = &l0.inner.membership;
        for t in ["a", "b"] {
            m.insert((t.into(), "Q1".into()), None).await;
        }
        l0.changed("cluster:a");
        l0.settle().await;
        assert!(m.get(&("a".into(), "Q1".into())).await.is_none());
        assert!(m.get(&("b".into(), "Q1".into())).await.is_some());
        l0.changed("cluster:");
        l0.settle().await;
        assert!(m.get(&("b".into(), "Q1".into())).await.is_none());
    }

    // 0111 A6: a new tenant with an erased one's slug has partitions of its own.
    #[tokio::test]
    async fn a_slug_given_to_a_new_tenant_drops_the_partitions_held_of_the_old() {
        let l0 = L0::default();
        l0.resume();
        let p = &l0.inner.partition_of;
        let of = |t: &str| (t.to_string(), "pages".to_string());
        for t in ["a", "b"] {
            p.insert(of(t), 7).await;
        }
        l0.changed("cluster:a");
        l0.settle().await;
        assert_eq!(p.get(&of("a")).await, Some(7));
        l0.changed("registry:a");
        l0.settle().await;
        assert_eq!(p.get(&of("a")).await, None);
        assert_eq!(p.get(&of("b")).await, Some(7));
        l0.suspend();
        l0.settle().await;
        assert_eq!(p.get(&of("b")).await, None, "no notice could be heard");
    }

    #[tokio::test]
    async fn nothing_that_can_go_stale_is_kept_while_not_listening() {
        let l0 = L0::default();
        let mark = l0.mark();
        assert!(!l0.unchanged_since(mark), "not listening yet");
        l0.resume();
        let mark = l0.mark();
        assert!(l0.unchanged_since(mark));
        l0.changed("registry:a");
        assert!(!l0.unchanged_since(mark), "a change came in");
        let mark = l0.mark();
        l0.suspend();
        assert!(!l0.unchanged_since(mark), "the listener was lost");
    }
}
