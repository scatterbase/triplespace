//! L0, the in-process cache (0014 §2; 03 §9.2, §12.2): in each server process, what a read
//! asks of Postgres over and over and what changes rarely. The read path reaches it through
//! [`Reader`], a connection that answers [`Partitions`] from the cache; the write path's
//! unit of work never does, since it must read the rows it has just written.
//!
//! **What it holds**, so far: the rows of `log.partition`, which are fixed at creation and
//! so never go stale; the clusters entities are members of, as [`Partitions::membership`],
//! [`Partitions::canonical_map`] and [`Partitions::exact_matches`] answer them; and each
//! tenant's table of names ([`crate::App::registry_for`]).
//!
//! **How it learns of a change** (0014 A38). The projections say on
//! [`triplespace_projections::common::L0_CHANNEL`] what changed, `cluster:{tenant}` or
//! `registry:{tenant}`, and Postgres delivers it when their transaction commits.
//! [`listen`] holds a connection on the channel and drops the tenant's entries; the shared
//! view's (`cluster:` with no tenant) drops every tenant's, since every tenant reads it.
//! Entries that can go stale are served only while the listener is connected: before it
//! first connects, and from the moment it loses its connection until it has connected
//! again and dropped everything, a read asks Postgres. A notification reaches a process a
//! few milliseconds after the commit, which is the bound on staleness here; an ACL, whose
//! staleness would show what was just hidden, is not held on these terms.
//!
//! **A read that races a change.** A read that asked Postgres before a change committed
//! and stores its answer after the change's notification was handled would keep the old
//! answer. Each change moves a counter, and an answer is stored only if the counter has
//! not moved since its read began.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use moka::future::Cache;
use scatter_log_postgres::PgClient;
use tokio_postgres::{Error, Statement};
use triplespace_projections::common::{L0_CHANNEL, PartitionInfo, Partitions};
use triplespace_projections::identity::Membership;

/// Entries each of L0's caches holds at most, before the least recently used go.
pub const ENTRIES: u64 = 100_000;

/// A key of an entry about one entity on one tenant.
type Key = (String, String);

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
    registries: Cache<String, &'static scatter_providers::Registry>,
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
                registries: cache(capacity),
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
        self.inner.membership.invalidate_all();
        self.inner.canonical.invalidate_all();
        self.inner.matches.invalidate_all();
        self.inner.registries.invalidate_all();
    }

    /// Handles a notification: `cluster:{tenant}` drops the tenant's cluster entries, the
    /// shared view's (`cluster:`) every tenant's; `registry:{tenant}` drops the tenant's
    /// table of names and, since its reconcile policy decides them, its cluster entries.
    /// Anything else drops everything.
    pub fn changed(&self, payload: &str) {
        self.inner.changes.fetch_add(1, Ordering::AcqRel);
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
                }
            }
            "cluster" | "registry" => {
                self.inner.membership.invalidate_all();
                self.inner.canonical.invalidate_all();
                self.inner.matches.invalidate_all();
                if kind == "registry" {
                    self.inner.registries.invalidate_all();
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
    }

    /// The tenant's table of names, if held and the listener is connected.
    pub async fn registry(&self, tenant: &str) -> Option<&'static scatter_providers::Registry> {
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
    pub async fn keep_registry(
        &self,
        mark: u64,
        tenant: &str,
        registry: &'static scatter_providers::Registry,
    ) {
        if self.unchanged_since(mark) {
            self.inner
                .registries
                .insert(tenant.to_string(), registry)
                .await;
        }
    }

    /// A connection that answers [`Partitions`] from this cache.
    #[must_use]
    pub fn reader<'a, C: Partitions>(&'a self, client: &'a C) -> Reader<'a, C> {
        Reader { client, l0: self }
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
            ("registries", i.registries.entry_count()),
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
        i.registries.run_pending_tasks().await;
    }
}

/// A connection whose [`Partitions`] answers come from L0 where it holds them; every other
/// query goes to the connection it wraps.
pub struct Reader<'a, C> {
    client: &'a C,
    l0: &'a L0,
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
        let cache = &self.l0.inner.partition_of;
        let key = (tenant.to_string(), name.to_string());
        if let Some(p) = cache.get(&key).await {
            return Ok(Some(p));
        }
        let found = self.client.partition_of(tenant, name).await?;
        if let Some(p) = found {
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
    let config: tokio_postgres::Config = database.parse().map_err(|e| format!("{e}"))?;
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
    // Listening from here: what was stored before may predate a change not heard.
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
