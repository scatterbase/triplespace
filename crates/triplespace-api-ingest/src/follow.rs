//! A registry provider's follower (0092 §1–§3, §5): the [`ChangeSource`] the ingester's
//! follow loop reads, over a Wikibase's `list=recentchanges` and `wbgetentities`.
//!
//! Each `next` is one poll: the head request (and, once caught up, the tail pass), the
//! changed titles turned into upstream IDs, their current states read in one request per
//! fifty (five hundred with the higher limits), and each state through the provider's
//! key-mapped adapter into the sync items the mirror writes. Its [`Saver`] stores the
//! position, and the follower's jobs (0092 A6, A8), in `ops.repo_cursor`, in the units of
//! work that commit the batch, so that they commit together (A10).
//!
//! The follower continues a load (0092 §5): with no position of its own it starts at
//! `loaded_to`, the end of the last dump sync, and it refuses to start from a time the
//! wiki no longer keeps recent changes for (a gap), since a load is the only way across one.
//!
//! The follower is also the fetch job (0070 §3, A9): each poll takes the oldest entities
//! waiting in `ops.entity_fetch` for its provider or source ([`crate::fetch`]), up to
//! [`FETCH_PER_POLL`], reads them with the entities the changes named, and its saver
//! deletes their rows in the unit of work that commits the batch. A follower with
//! entities waiting is not caught up, and one with no position and nothing loaded starts
//! from now when entities wait, as a shallow mirror does.

use std::collections::BTreeMap;

use mwrecent::{Change, Poller, Query, Windows};
use scatter_adapter_wikibase::follow::{EntityNamespaces, Fetched, entity_id_of, read_entities};
use scatter_adapter_wikibase::{Index, KeyMappedAdapter, KeyRules, Outcome};
use scatter_ingest::IngestError;
use scatter_ingest::follow::{ChangeBatch, ChangeSource, FollowJob, FollowState, SavePosition};
use scatter_ingest::sync::SyncItem;
use scatter_providers::Provider;
use scatter_wikibase_changeset::{Adapter, Graph, Upstream, WikibaseAdapter};
use scatter_wikibase_model::id::EntityId;
use scatter_wikibase_model::statement::SnakKind;
use scatter_wikibase_model::value::DataValue;
use tokio_postgres::GenericClient;
use triplespace_projections::PgCx;
use triplespace_upstream::Wiki;

use crate::PgIngest;

/// The most queued entities a poll takes (0070 A9): ten requests of fifty.
pub const FETCH_PER_POLL: usize = 500;

/// How many polls may fail to read a queued entity before its row is dropped (0070 A9).
pub const FETCH_ATTEMPTS: i32 = 5;

/// The position row's kind for a registry provider.
pub const KIND_PROVIDER: &str = "provider";
/// The position row's kind for a tenant's entity source.
pub const KIND_SOURCE: &str = "source";

/// Where a follower is, as `ops.repo_cursor` holds it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Position {
    /// The newest change time seen, epoch seconds.
    pub rc_time: Option<u64>,
    /// The continuation.
    pub rc_continue: Option<BTreeMap<String, String>>,
    /// The change IDs seen, with their times.
    pub rc_seen: Vec<(u64, u64)>,
    /// Entities whose state was read stale, with the revision the row named, to read
    /// again (0092 §2).
    pub rc_retry: Vec<(String, Option<u64>)>,
    /// Where the last load ended, epoch seconds.
    pub loaded_to: Option<u64>,
    /// Whether the follower has taken over from the load.
    pub handed_over: bool,
    /// Late rows, cumulative.
    pub late: u64,
    /// Stale states, cumulative.
    pub stale: u64,
    /// The follower's jobs: the day's open job (0092 A6), and a closed day's still
    /// compacting (A8).
    pub state: FollowState,
}

/// Reads a follower's position.
///
/// # Errors
///
/// If the store fails.
pub async fn position<C: GenericClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    name: &str,
) -> Result<Position, IngestError> {
    let row = client
        .query_opt(
            "SELECT EXTRACT(EPOCH FROM rc_time)::bigint, rc_continue, rc_seen,
                    EXTRACT(EPOCH FROM loaded_to)::bigint, handed_over, late, stale, rc_retry,
                    job
             FROM ops.repo_cursor WHERE tenant = $1 AND kind = $2 AND name = $3",
            &[&tenant, &kind, &name],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    let Some(row) = row else {
        return Ok(Position::default());
    };
    let rc_time: Option<i64> = row.get(0);
    let rc_continue: Option<serde_json::Value> = row.get(1);
    let rc_seen: Option<serde_json::Value> = row.get(2);
    let loaded_to: Option<i64> = row.get(3);
    let late: i64 = row.get(5);
    let stale: i64 = row.get(6);
    let rc_retry: Option<serde_json::Value> = row.get(7);
    let job: Option<serde_json::Value> = row.get(8);
    Ok(Position {
        rc_time: rc_time.and_then(|t| u64::try_from(t).ok()),
        rc_continue: rc_continue.and_then(|v| serde_json::from_value(v).ok()),
        rc_seen: rc_seen
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        rc_retry: rc_retry
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        loaded_to: loaded_to.and_then(|t| u64::try_from(t).ok()),
        handed_over: row.get(4),
        late: u64::try_from(late).unwrap_or(0),
        stale: u64::try_from(stale).unwrap_or(0),
        state: job.map(state_of).unwrap_or_default(),
    })
}

/// The follower's jobs as `ops.repo_cursor.job` holds them: a [`FollowState`], or, as a
/// position saved before A8 left it, the open job alone.
fn state_of(v: serde_json::Value) -> FollowState {
    serde_json::from_value(v.clone()).unwrap_or_else(|_| FollowState {
        open: serde_json::from_value::<FollowJob>(v).ok(),
        closing: None,
    })
}

/// Records where a load ended (0092 §5), for the follower to continue from. A load
/// after a follower has run resets the follower's position to the load's end. A load
/// that ends no later than the end already recorded changes nothing (0092 A4): a sync of
/// a few entities, or of an older dump, must not move the follower back. Returns whether
/// it moved the end.
///
/// # Errors
///
/// If the store fails.
pub async fn record_load<C: GenericClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    name: &str,
    loaded_to: u64,
) -> Result<bool, IngestError> {
    let t = i64::try_from(loaded_to).unwrap_or(i64::MAX);
    let moved = client
        .execute(
            "INSERT INTO ops.repo_cursor (tenant, kind, name, loaded_to, handed_over)
             VALUES ($1, $2, $3, to_timestamp($4::bigint), false)
             ON CONFLICT (tenant, kind, name) DO UPDATE
             SET loaded_to = EXCLUDED.loaded_to, handed_over = false, rc_time = NULL,
                 rc_continue = NULL, rc_seen = NULL, rc_retry = NULL, gap = NULL,
                 updated = now()
             WHERE ops.repo_cursor.loaded_to IS NULL
                OR EXCLUDED.loaded_to > ops.repo_cursor.loaded_to",
            &[&tenant, &kind, &name, &t],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    Ok(moved > 0)
}

/// Records a gap the follower found (0092 §3, A15): the position it refused to start from
/// and the wiki's oldest recent change, with `now`, for `GET /provider/{code}/mirror` to
/// report until a position is saved or a load records a new end. Epoch seconds.
///
/// # Errors
///
/// If the store fails.
pub async fn record_gap<C: GenericClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    name: &str,
    position: u64,
    oldest: u64,
    now: u64,
) -> Result<(), IngestError> {
    let gap = serde_json::json!({
        "position": mwrecent::iso(position),
        "oldest": mwrecent::iso(oldest),
        "found": mwrecent::iso(now),
    });
    client
        .execute(
            "INSERT INTO ops.repo_cursor (tenant, kind, name, gap) VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant, kind, name) DO UPDATE SET gap = EXCLUDED.gap, updated = now()",
            &[&tenant, &kind, &name, &gap],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    Ok(())
}

/// Records what the wiki said of its own lag as a follower's pass stopped (0092 A19): a
/// pass that stops before it saves a position would otherwise leave what an earlier one
/// saved, such as that it reads on. The position stays as it was, with the time it was
/// saved (`updated`), and a follower with no row yet gets none.
///
/// # Errors
///
/// If the store fails.
pub async fn record_lag<C: GenericClient>(
    client: &C,
    tenant: &str,
    kind: &str,
    name: &str,
    said: &triplespace_upstream::Lagged,
) -> Result<(), IngestError> {
    client
        .execute(
            "UPDATE ops.repo_cursor SET upstream_lag = $4
             WHERE tenant = $1 AND kind = $2 AND name = $3",
            &[&tenant, &kind, &name, &upstream_lag(said)],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    Ok(())
}

/// How long a follower waits before polling again once caught up, and where it says so.
type Wait = (std::time::Duration, fn(&str));

/// A registry provider's follower over its wiki, or a tenant's entity source's (0078 §4):
/// the same poll, the source's position and records under the tenant.
pub struct ProviderFollower<'a> {
    wiki: &'a Wiki,
    /// Where the fetch queue is read (0070 A9).
    db: &'a tokio_postgres::Client,
    /// The queued entities the last poll took: its batch may still be being written, so the
    /// next poll leaves them.
    taken: Vec<String>,
    /// Whether more entities waited than the last poll took.
    queue_more: bool,
    /// The closure depth of each entity the last poll took from the queue.
    depths: BTreeMap<String, i16>,
    /// What the follower mirrors (0070 §2, §5).
    policy: crate::shallow::Policy,
    /// The graph it writes, `mirror/{slug}` or `source/{name}`.
    graph: String,
    registry: &'static scatter_providers::Registry,
    /// Where to say what each poll took from the queue.
    report: Option<fn(&str)>,
    provider: &'a Provider,
    /// `""` for a registry provider; the tenant for its source.
    tenant: String,
    /// `provider` or `source`.
    kind: &'static str,
    adapter: KeyMappedAdapter,
    namespaces: EntityNamespaces,
    poller: Poller,
    now: fn() -> u64,
    late: u64,
    stale: u64,
    /// The jobs, as the row held them when the follower started (0092 A6, A8).
    state: FollowState,
    /// IDs whose state lagged the row that named them, read again next time.
    retry: Vec<(EntityId, Option<u64>)>,
    /// Whether the last head request had no continuation.
    at_head: bool,
    /// How long to wait before polling again once caught up, and where to say so; `None`
    /// polls again at once, for a run that stops when caught up (0092 A9).
    wait: Option<Wait>,
    /// `ingest.hash_mismatch` is `fail`, as read with the last batch (0006 A48).
    fail_on_hash_mismatch: bool,
}

/// Why a follower could not start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    /// Neither a position nor a load to continue from.
    #[error("no position for `{0}`: sync a dump first, or start from a time with `--from`")]
    NoPosition(String),
    /// The position is older than the wiki keeps recent changes (`follow.retention`) and
    /// older than its oldest recent change (0092 §3, A13).
    #[error(
        "`{name}` is behind the wiki's recent changes (position {position}, oldest change {oldest}, older than `follow.retention`): sync a fresh dump to catch up"
    )]
    Gap {
        /// The provider.
        name: String,
        /// The position, ISO.
        position: String,
        /// The wiki's oldest recent change, ISO.
        oldest: String,
    },
    /// The provider is not a Wikibase, or its API is not registered.
    #[error("`{0}` cannot be followed: {1}")]
    NotFollowable(String, String),
    /// A request or the store failed.
    #[error("{0}")]
    Failed(String),
}

impl<'a> ProviderFollower<'a> {
    /// Starts a follower for `provider`: from its stored position, else from the end of
    /// its last load, else from the newest revision its graph holds (a lost position,
    /// 0092 A11), else from `from` (epoch seconds). `retention` is how long the wiki keeps
    /// recent changes, in seconds (`follow.retention`), for the gap check ([`is_gap`]).
    ///
    /// # Errors
    ///
    /// [`StartError`].
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn start(
        client: &'a tokio_postgres::Client,
        wiki: &'a Wiki,
        provider: &'a Provider,
        registry: &'static scatter_providers::Registry,
        tenant: &str,
        windows: Windows,
        retention: u64,
        from: Option<u64>,
        now: fn() -> u64,
    ) -> Result<Self, StartError> {
        let fail = |e: &dyn std::fmt::Display| StartError::Failed(e.to_string());
        let kind = if provider.source {
            KIND_SOURCE
        } else {
            KIND_PROVIDER
        };
        if provider.source == tenant.is_empty() {
            return Err(StartError::NotFollowable(
                provider.slug.clone(),
                "a source is followed under its tenant, a provider under the instance".into(),
            ));
        }
        let inner = WikibaseAdapter::with_registry(&provider.slug, registry).ok_or_else(|| {
            StartError::NotFollowable(provider.slug.clone(), "not registered".into())
        })?;
        let rules = KeyRules::from_provider(provider)
            .map_err(|e| StartError::NotFollowable(provider.slug.clone(), e.to_string()))?;
        let index = restore_index(client, tenant, &provider.slug, &rules)
            .await
            .map_err(|e| fail(&e))?;
        let adapter = KeyMappedAdapter::new(inner, rules, index);

        let body = wiki
            .get(&[
                ("action", "query".into()),
                ("meta", "siteinfo".into()),
                ("siprop", "namespaces".into()),
            ])
            .await
            .map_err(|e| fail(&e))?;
        let namespaces = EntityNamespaces::from_siteinfo(&body).map_err(|e| fail(&e))?;
        if namespaces.by_ns.is_empty() {
            return Err(StartError::NotFollowable(
                provider.slug.clone(),
                "the wiki reports no entity namespaces".into(),
            ));
        }

        let stored = position(client, tenant, kind, &provider.slug)
            .await
            .map_err(|e| fail(&e))?;
        // A position and a load's end both lost, with the graph written: the position is
        // rebuilt from the newest revision the graph holds (0092 A11).
        let recovered = if stored.rc_time.is_none() && stored.loaded_to.is_none() {
            recovered(client, wiki, tenant, provider).await?
        } else {
            None
        };
        let (time, cont, seen) = match (stored.rc_time, stored.loaded_to.or(recovered), from) {
            (Some(t), _, _) => (t, stored.rc_continue.clone(), stored.rc_seen.clone()),
            // From a load's end, or the newest revision the graph holds, less the tail
            // window (0092 §5, A11): the version cursor skips what was written.
            (None, Some(t), _) => (t.saturating_sub(windows.tail), None, Vec::new()),
            (None, None, Some(t)) => (t, None, Vec::new()),
            // Nothing loaded, but entities wait to be fetched: a shallow mirror, followed
            // from now (0070 A9).
            (None, None, None)
                if crate::fetch::queued(client, tenant, &provider.slug, 1)
                    .await
                    .map_err(|e| fail(&e))?
                    > 0 =>
            {
                (now(), None, Vec::new())
            }
            (None, None, None) => return Err(StartError::NoPosition(provider.slug.clone())),
        };
        let policy = crate::shallow::policy(client, tenant, provider, stored.loaded_to.is_some())
            .await
            .map_err(|e| fail(&e))?;
        let poller = Poller::restore(
            time,
            cont,
            seen,
            namespaces.numbers(),
            wiki.list_limit(),
            windows,
        );

        // The gap check (0092 §3, A13).
        let oldest = oldest_change(wiki, &namespaces)
            .await
            .map_err(|e| fail(&e))?;
        if let Some(oldest) = oldest
            && is_gap(time, oldest, now(), retention)
        {
            record_gap(client, tenant, kind, &provider.slug, time, oldest, now())
                .await
                .map_err(|e| fail(&e))?;
            return Err(StartError::Gap {
                name: provider.slug.clone(),
                position: mwrecent::iso(time),
                oldest: mwrecent::iso(oldest),
            });
        }

        Ok(Self {
            wiki,
            db: client,
            taken: Vec::new(),
            queue_more: false,
            depths: BTreeMap::new(),
            policy,
            graph: if provider.source {
                format!("source/{}", provider.slug)
            } else {
                format!("mirror/{}", provider.slug)
            },
            registry,
            report: None,
            provider,
            tenant: tenant.to_string(),
            kind,
            adapter,
            namespaces,
            poller,
            now,
            late: stored.late,
            stale: stored.stale,
            fail_on_hash_mismatch: false,
            state: stored.state.clone(),
            retry: stored
                .rc_retry
                .iter()
                .filter_map(|(id, revid)| EntityId::parse(id).ok().map(|id| (id, *revid)))
                .collect(),
            at_head: false,
            wait: None,
        })
    }

    /// The position the poller holds.
    #[must_use]
    pub fn poller(&self) -> &Poller {
        &self.poller
    }

    /// The entity IDs a batch of changes names, with the revision and page ID each row
    /// carried: of a type followed whole, every one; of any other, those the mirror holds
    /// (0070 §5; 05 §5.7).
    async fn ids_of(&self, changes: &[Change]) -> Result<Vec<Named>, IngestError> {
        let mut out = Vec::new();
        let mut check: Vec<(Named, String)> = Vec::new();
        for c in changes {
            let Some(id) = entity_id_of(&c.title, c.ns, &self.namespaces) else {
                continue;
            };
            let whole = self
                .namespaces
                .by_ns
                .get(&c.ns)
                .is_some_and(|t| self.policy.whole(t));
            if whole {
                out.push((id, c.revid, c.pageid));
            } else if let Ok(stored) = self.adapter.rewrite_id(id.as_str()) {
                check.push(((id, c.revid, c.pageid), stored.as_str().to_string()));
            }
        }
        if check.is_empty() {
            return Ok(out);
        }
        let stored: Vec<&str> = check.iter().map(|(_, s)| s.as_str()).collect();
        let held: std::collections::BTreeSet<String> = self
            .db
            .query(
                "SELECT entity_id FROM view.entity_source
                 WHERE tenant = $1 AND graph = $2 AND entity_id = ANY($3)",
                &[&self.tenant, &self.graph, &stored],
            )
            .await
            .map_err(|e| IngestError::Store(e.to_string()))?
            .iter()
            .map(|r| r.get(0))
            .collect();
        out.extend(
            check
                .into_iter()
                .filter(|(_, s)| held.contains(s))
                .map(|(named, _)| named),
        );
        Ok(out)
    }

    /// Queues the closure values of the states in `items` (0070 §2.3; 05 §5.3): the values
    /// of each closure property, of this provider or source, one step deeper than the
    /// entity, up to the depth, unless the mirror holds them already.
    ///
    /// implements 0070 §2.3 (A11)
    /// Returns whether it queued any, so that the follower is not caught up.
    async fn queue_closure(&self, items: &[SyncItem]) -> Result<bool, IngestError> {
        if self.policy.closure.is_empty() || self.policy.depth <= 0 {
            return Ok(false);
        }
        let properties: Vec<EntityId> = self
            .policy
            .closure
            .iter()
            .filter_map(|p| self.adapter.rewrite_id(p).ok())
            .collect();
        let mut by_depth: BTreeMap<i16, Vec<(String, String)>> = BTreeMap::new();
        for item in items {
            let SyncItem::State { entity, .. } = item else {
                continue;
            };
            let Ok(own) = self.registry.parse_foreign_id(entity.id.as_str()) else {
                continue;
            };
            let depth = self.depths.get(&own.upstream_id()).copied().unwrap_or(0) + 1;
            if depth > self.policy.depth {
                continue;
            }
            for p in &properties {
                for st in entity.statements.get(p).into_iter().flatten() {
                    let SnakKind::Value(DataValue::EntityId(v)) = &st.mainsnak.kind else {
                        continue;
                    };
                    let Ok(f) = self.registry.parse_foreign_id(v.id.as_str()) else {
                        continue;
                    };
                    if f.provider().slug == self.provider.slug {
                        by_depth
                            .entry(depth)
                            .or_default()
                            .push((f.upstream_id(), v.id.as_str().to_string()));
                    }
                }
            }
        }
        let mut queued = 0;
        for (depth, ids) in by_depth {
            queued += crate::fetch::enqueue_closure(
                self.db,
                &self.tenant,
                &self.provider.slug,
                &self.graph,
                &ids,
                depth,
            )
            .await
            .map_err(|e| IngestError::Store(e.to_string()))?;
        }
        Ok(queued > 0)
    }

    /// Says, through `report`, what each poll takes from the fetch queue.
    #[must_use]
    pub fn reporting(mut self, report: fn(&str)) -> Self {
        self.report = Some(report);
        self
    }

    /// One `wbgetentities` request for `ids`.
    async fn get_entities(
        &self,
        ids: &[&EntityId],
    ) -> Result<BTreeMap<String, Fetched>, IngestError> {
        let body = self
            .wiki
            .get(&[
                ("action", "wbgetentities".into()),
                (
                    "ids",
                    ids.iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>()
                        .join("|"),
                ),
            ])
            .await
            .map_err(|e| IngestError::Store(format!("upstream: {e}")))?;
        read_entities(&body).map_err(|e| IngestError::Store(e.to_string()))
    }

    /// Reads the queued entities `ids` (0070 A9) into `fetched`. A request that fails does
    /// not fail the poll: its IDs are asked one at a time, and one that still fails counts
    /// an attempt on its row and is left for a later poll, or, at [`FETCH_ATTEMPTS`],
    /// dropped from the queue as a reject of the follower's job. Returns the IDs left
    /// queued, which the batch must not delete, and the rejects.
    async fn queued_states(
        &self,
        ids: &[EntityId],
        fetched: &mut BTreeMap<String, Fetched>,
    ) -> Result<(Vec<String>, Vec<SyncItem>), IngestError> {
        let mut failed: Vec<(String, String)> = Vec::new();
        for chunk in ids.chunks(self.wiki.ids_limit()) {
            let refs: Vec<&EntityId> = chunk.iter().collect();
            match self.get_entities(&refs).await {
                Ok(got) => fetched.extend(got),
                Err(_) if chunk.len() > 1 => {
                    for id in chunk {
                        match self.get_entities(&[id]).await {
                            Ok(got) => fetched.extend(got),
                            Err(e) => failed.push((id.as_str().to_string(), e.to_string())),
                        }
                    }
                }
                Err(e) => failed.push((chunk[0].as_str().to_string(), e.to_string())),
            }
        }
        if failed.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let ids: Vec<String> = failed.iter().map(|(id, _)| id.clone()).collect();
        let dropped = crate::fetch::failed(
            self.db,
            &self.tenant,
            &self.provider.slug,
            &ids,
            FETCH_ATTEMPTS,
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
        let mut kept = Vec::new();
        let mut rejects = Vec::new();
        for (id, reason) in failed {
            if dropped.contains(&id) {
                rejects.push(SyncItem::Rejected {
                    upstream_id: id,
                    reason: format!("not fetched after {FETCH_ATTEMPTS} attempts: {reason}"),
                });
            } else {
                kept.push(id);
            }
        }
        Ok((kept, rejects))
    }

    /// Reads the current states of `ids`, the entities the changes named, and of `queued`,
    /// the entities taken from the fetch queue, and turns them into sync items. Returns the
    /// items, the stale count, and the queued IDs left queued ([`Self::queued_states`]).
    async fn states(
        &mut self,
        mut ids: Vec<Named>,
        queued: Vec<EntityId>,
    ) -> Result<(Vec<SyncItem>, u64, Vec<String>), IngestError> {
        let mut items = Vec::new();
        let mut stale = 0;
        let mut fetched = BTreeMap::new();
        for chunk in ids.chunks(self.wiki.ids_limit()) {
            let refs: Vec<&EntityId> = chunk.iter().map(|(id, _, _)| id).collect();
            fetched.extend(self.get_entities(&refs).await?);
        }
        let (kept, rejects) = self.queued_states(&queued, &mut fetched).await?;
        items.extend(rejects);
        ids.extend(queued.into_iter().map(|id| (id, None, None)));
        // Observe every state first, so that a key moved between two items in one batch
        // settles before either is written.
        for f in fetched.values() {
            match f {
                Fetched::State(p) => {
                    let rules = self.adapter.rules().clone();
                    let _ = self.adapter.index_mut().observe(&p.entity, &rules);
                }
                Fetched::Redirect { from, to } => self
                    .adapter
                    .index_mut()
                    .observe_redirect(from.as_str(), to.as_str()),
                Fetched::Missing(_) | Fetched::Unreadable { .. } => {}
            }
        }
        self.adapter.index_mut().finish();
        for (id, revid, pageid) in ids {
            let Some(f) = fetched.remove(id.as_str()) else {
                continue;
            };
            if let Fetched::State(p) = &f
                && let (Some(want), Some(got)) =
                    (revid, p.page.as_ref().and_then(|pg| pg.lastrevid))
                && got < want
            {
                // A lagging replica: the row named a newer revision than the state read
                // (0092 §2). Read it again next time.
                stale += 1;
                self.retry.push((id, revid));
                continue;
            }
            self.items_of(f, revid, pageid, &mut items);
        }
        Ok((items, stale, kept))
    }

    /// The sync items one fetched entity becomes.
    /// A deletion or a redirect carries the page ID its change row named, so that its
    /// record's page ID comes from its content, as a state's does (0015 A65).
    fn items_of(
        &self,
        fetched: Fetched,
        revid: Option<u64>,
        pageid: Option<u64>,
        items: &mut Vec<SyncItem>,
    ) {
        let version = || {
            revid
                .map_or_else(Upstream::default, |r| Upstream::revision(r, None))
                .with_pageid(pageid)
        };
        match fetched {
            Fetched::State(p) => {
                let upstream_id = p.entity.id.as_str().to_string();
                match self.adapter.sync_item(*p) {
                    Ok(Outcome::State {
                        entity,
                        upstream,
                        upstream_id,
                        upstream_aliases,
                    }) => items.push(SyncItem::State {
                        entity,
                        upstream,
                        upstream_id,
                        upstream_aliases,
                    }),
                    Ok(Outcome::Rejected {
                        entity,
                        upstream,
                        upstream_id,
                        reason,
                    }) => {
                        items.push(SyncItem::Rejected {
                            upstream_id,
                            reason,
                        });
                        items.push(SyncItem::State {
                            entity,
                            upstream,
                            upstream_id: None,
                            upstream_aliases: Vec::new(),
                        });
                    }
                    Err(e) => items.push(SyncItem::Rejected {
                        upstream_id,
                        reason: e.to_string(),
                    }),
                }
            }
            Fetched::Redirect { from, to } => {
                match self
                    .adapter
                    .sync_redirect(from.as_str(), to.as_str(), version())
                {
                    Ok(Some((from, to, upstream))) => {
                        items.push(SyncItem::Redirected { from, to, upstream });
                    }
                    Ok(None) => {}
                    Err(e) => items.push(SyncItem::Rejected {
                        upstream_id: from.as_str().to_string(),
                        reason: e.to_string(),
                    }),
                }
            }
            Fetched::Unreadable { id, reason } => items.push(SyncItem::Rejected {
                upstream_id: id.as_str().to_string(),
                reason,
            }),
            Fetched::Missing(id) => match self.adapter.rewrite_id(id.as_str()) {
                Ok(local) => items.push(SyncItem::Deleted {
                    id: local,
                    upstream: version(),
                }),
                Err(e) => items.push(SyncItem::Rejected {
                    upstream_id: id.as_str().to_string(),
                    reason: e.to_string(),
                }),
            },
        }
    }
}

/// An entity a change row named, the revision it named, and its page ID.
type Named = (EntityId, Option<u64>, Option<u64>);

/// Where a follower stands after a batch, as its [`Saver`] stores it.
#[derive(Debug, Clone)]
pub struct Saved {
    time: u64,
    /// The queued entities the batch fetched, deleted as it commits (0070 A9).
    fetched: Vec<crate::fetch::Taken>,
    cont: Option<serde_json::Value>,
    seen: serde_json::Value,
    retry: serde_json::Value,
    late: u64,
    stale: u64,
}

impl ProviderFollower<'_> {
    /// Waits `interval` before each poll that follows one that caught up, telling `report`
    /// where the follower stands as it starts to wait: for a follower that runs until
    /// stopped, so that a closed day's compaction runs beside the wait (0092 A9).
    #[must_use]
    pub fn waiting(mut self, interval: std::time::Duration, report: fn(&str)) -> Self {
        self.wait = Some((interval, report));
        self
    }

    /// The position as it stands now.
    fn saved(&self) -> Saved {
        Saved {
            time: self.poller.time,
            fetched: Vec::new(),
            cont: self.poller.cont.as_ref().map(|c| serde_json::json!(c)),
            seen: serde_json::json!(self.poller.seen()),
            retry: serde_json::json!(
                self.retry
                    .iter()
                    .map(|(id, revid)| (id.as_str(), *revid))
                    .collect::<Vec<_>>()
            ),
            late: self.late,
            stale: self.stale,
        }
    }
}

impl ChangeSource<PgIngest> for ProviderFollower<'_> {
    type Position = Saved;
    type Saver = Saver;

    async fn next(&mut self) -> Result<(ChangeBatch, Saved), IngestError> {
        if self.at_head
            && !self.queue_more
            && let Some((interval, report)) = self.wait
        {
            report(&format!(
                "caught up at {}; polling again in {}s",
                mwrecent::iso(self.poller.time),
                interval.as_secs()
            ));
            tokio::time::sleep(interval).await;
        }
        // The policy the batch is written under, read as it is (0006 A48): the instance's
        // for a registry provider, the tenant's for its source.
        self.fail_on_hash_mismatch = crate::settings::fails_on_hash_mismatch(self.db, &self.tenant)
            .await
            .map_err(|e| IngestError::Store(e.to_string()))?;
        let now = (self.now)();
        let upstream = |e: &dyn std::fmt::Display| IngestError::Store(format!("upstream: {e}"));
        let query = self.poller.query(now, true);
        let body = self
            .wiki
            .get(&params_of(&query))
            .await
            .map_err(|e| upstream(&e))?;
        let head = self
            .poller
            .read(&body, false)
            .map_err(|e| IngestError::Store(e.to_string()))?;
        let mut rows = u64::try_from(head.rows).unwrap_or(u64::MAX);
        // A retried ID is read again without the page ID its row named: a deletion found
        // then takes the key's page ID, as before 0015 A65.
        let mut ids: Vec<Named> = std::mem::take(&mut self.retry)
            .into_iter()
            .map(|(id, revid)| (id, revid, None))
            .collect();
        ids.extend(self.ids_of(&head.changes).await?);
        let mut late = 0;
        self.at_head = !head.more;
        if self.at_head
            && let Some(tail) = self.poller.tail_query(now, true)
        {
            let body = self
                .wiki
                .get(&params_of(&tail))
                .await
                .map_err(|e| upstream(&e))?;
            let tail = self
                .poller
                .read(&body, true)
                .map_err(|e| IngestError::Store(e.to_string()))?;
            rows += u64::try_from(tail.rows).unwrap_or(u64::MAX);
            late = u64::try_from(tail.changes.len()).unwrap_or(u64::MAX);
            ids.extend(self.ids_of(&tail.changes).await?);
        }
        // The fetch queue (0070 A9): the oldest entities waiting, less those the batch still
        // being written took.
        let (taken, more) = crate::fetch::take(
            self.db,
            &self.tenant,
            &self.provider.slug,
            FETCH_PER_POLL,
            &self.taken,
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
        self.queue_more = more;
        self.depths = taken.iter().map(|((id, _), d)| (id.clone(), *d)).collect();
        let taken: Vec<crate::fetch::Taken> = taken.into_iter().map(|(t, _)| t).collect();
        self.taken = taken.iter().map(|(id, _)| id.clone()).collect();
        if let Some(report) = self.report
            && !taken.is_empty()
        {
            report(&format!(
                "fetching {} queued entities{}",
                taken.len(),
                if more { "; more wait" } else { "" }
            ));
        }
        // An ID that does not parse is dropped from the queue with the rest.
        let queued: Vec<EntityId> = taken
            .iter()
            .filter_map(|(id, _)| EntityId::parse(id).ok())
            .collect();
        let (items, stale, kept) = self.states(ids, queued).await?;
        if self.queue_closure(&items).await? {
            self.queue_more = true;
        }
        // What failed and has attempts left stays queued.
        let taken: Vec<crate::fetch::Taken> = taken
            .into_iter()
            .filter(|(id, _)| !kept.contains(id))
            .collect();
        self.late += late;
        self.stale += stale;
        let batch = ChangeBatch {
            items,
            rows,
            late,
            stale,
            caught_up: self.at_head && !self.queue_more,
        };
        let mut saved = self.saved();
        saved.fetched = taken;
        Ok((batch, saved))
    }

    async fn state(&mut self) -> Result<FollowState, IngestError> {
        Ok(self.state.clone())
    }

    fn fails_on_hash_mismatch(&self) -> bool {
        self.fail_on_hash_mismatch
    }

    fn saver(&self) -> Saver {
        Saver {
            tenant: self.tenant.clone(),
            kind: self.kind,
            name: self.provider.slug.clone(),
            now: self.now,
            wiki: Some(self.wiki.clone()),
        }
    }
}

/// Saves a follower's row in `ops.repo_cursor` in the ingest's units of work, so that it
/// commits with the records and job records it describes (0092 A10).
#[derive(Debug, Clone)]
pub struct Saver {
    tenant: String,
    kind: &'static str,
    name: String,
    now: fn() -> u64,
    /// The followed wiki's client, for what it was last told of the wiki's lag (0092 A17).
    wiki: Option<Wiki>,
}

impl Saver {
    /// The saver of the follower `kind` (`provider` or `source`) of `name` for `tenant`
    /// (`""` for a registry provider), with `now` for the lag it records.
    #[must_use]
    pub fn new(tenant: &str, kind: &'static str, name: &str, now: fn() -> u64) -> Self {
        Self {
            tenant: tenant.to_string(),
            kind,
            name: name.to_string(),
            now,
            wiki: None,
        }
    }

    /// The saver, recording with each position what `wiki` was last told of its lag
    /// (0092 A17).
    #[must_use]
    pub fn watching(mut self, wiki: &Wiki) -> Self {
        self.wiki = Some(wiki.clone());
        self
    }
}

/// What a wiki said when it refused for lag, as `ops.repo_cursor.upstream_lag` keeps it
/// and `GET /provider/{code}/mirror` reports it (0092 A17).
#[must_use]
pub fn upstream_lag(said: &triplespace_upstream::Lagged) -> serde_json::Value {
    serde_json::json!({
        "type": said.kind,
        "host": said.host,
        "lag": said.lag,
        "seconds": said.seconds,
        "retry_after": said.wait,
        "at": said.at,
        "reading": said.reading,
    })
}

impl Saved {
    /// A position at `time` (epoch seconds), with nothing seen, nothing to retry and no
    /// continuation.
    #[must_use]
    pub fn at(time: u64) -> Self {
        Self {
            time,
            fetched: Vec::new(),
            cont: None,
            seen: serde_json::json!([]),
            retry: serde_json::json!([]),
            late: 0,
            stale: 0,
        }
    }
}

impl SavePosition<PgIngest> for Saver {
    type Position = Saved;

    async fn save(
        &self,
        cx: &mut PgCx,
        at: Option<&Saved>,
        jobs: &FollowState,
    ) -> Result<(), IngestError> {
        let job_value = Some(jobs)
            .filter(|s| !s.is_empty())
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| IngestError::Store(e.to_string()))?;
        let store = |e: tokio_postgres::Error| IngestError::Store(e.to_string());
        let Some(at) = at else {
            // The jobs alone: the row is there, since a follower starts from one.
            cx.conn()
                .execute(
                    "UPDATE ops.repo_cursor SET job = $4, updated = now()
                     WHERE tenant = $1 AND kind = $2 AND name = $3",
                    &[&self.tenant, &self.kind, &self.name, &job_value],
                )
                .await
                .map_err(store)?;
            return Ok(());
        };
        crate::fetch::done(cx.conn(), &self.tenant, &self.name, &at.fetched)
            .await
            .map_err(store)?;
        let now = (self.now)();
        let time = i64::try_from(at.time).unwrap_or(i64::MAX);
        let (cont, seen, retry) = (&at.cont, &at.seen, &at.retry);
        let lag = i32::try_from(now.saturating_sub(at.time)).unwrap_or(i32::MAX);
        let late = i64::try_from(at.late).unwrap_or(i64::MAX);
        let stale = i64::try_from(at.stale).unwrap_or(i64::MAX);
        // What the wiki last said of its own lag, or NULL once it answers (0092 A17).
        let said = self
            .wiki
            .as_ref()
            .and_then(Wiki::lagged)
            .map(|s| upstream_lag(&s));
        cx.conn()
            .execute(
                "INSERT INTO ops.repo_cursor (tenant, kind, name, rc_time, rc_continue, rc_seen,
                                              rc_retry, handed_over, late, stale, lag_seconds,
                                              job, upstream_lag)
                 VALUES ($10, $1, $2, to_timestamp($3::bigint), $4, $5, $6, true, $7, $8, $9,
                         $11, $12)
                 ON CONFLICT (tenant, kind, name) DO UPDATE
                 SET rc_time = EXCLUDED.rc_time, rc_continue = EXCLUDED.rc_continue,
                     rc_seen = EXCLUDED.rc_seen, rc_retry = EXCLUDED.rc_retry, handed_over = true,
                     late = EXCLUDED.late, stale = EXCLUDED.stale,
                     lag_seconds = EXCLUDED.lag_seconds, job = EXCLUDED.job, gap = NULL,
                     upstream_lag = EXCLUDED.upstream_lag, updated = now()",
                &[
                    &self.kind,
                    &self.name,
                    &time,
                    cont,
                    seen,
                    retry,
                    &late,
                    &stale,
                    &lag,
                    &self.tenant,
                    &job_value,
                    &said,
                ],
            )
            .await
            .map_err(store)?;
        Ok(())
    }
}

/// The key index as the mirror projected it (`view.keyed_map`), for the follower to
/// continue (0092 §2).
async fn restore_index<C: GenericClient>(
    client: &C,
    tenant: &str,
    slug: &str,
    rules: &KeyRules,
) -> Result<Index, IngestError> {
    let rows = client
        .query(
            "SELECT upstream_id, keyed_type, key, alias FROM view.keyed_map
             WHERE tenant = $1 AND provider = $2",
            &[&tenant, &slug],
        )
        .await
        .map_err(|e| IngestError::Store(e.to_string()))?;
    let mut mapped = Vec::new();
    let mut aliases = Vec::new();
    let mut key_holder: BTreeMap<String, String> = BTreeMap::new();
    for r in &rows {
        let upstream: String = r.get(0);
        let keyed_type: String = r.get(1);
        let key: String = r.get(2);
        let alias: bool = r.get(3);
        let keyed = format!("{keyed_type}:{key}");
        if alias {
            aliases.push((upstream, keyed));
        } else if let Some(rule) = rules.rule_for_type(&keyed_type) {
            key_holder.insert(keyed.clone(), upstream.clone());
            mapped.push((upstream, keyed, rule));
        }
    }
    // An alias row names the key; the index wants the item that holds it.
    let aliases = aliases
        .into_iter()
        .filter_map(|(from, keyed)| key_holder.get(&keyed).map(|to| (from, to.clone())))
        .collect::<Vec<_>>();
    Ok(Index::restore(mapped, aliases))
}

/// The wiki's oldest recent change in the entity namespaces, epoch seconds; `None` when
/// it has none.
/// Where a follower whose position and load's end are both lost starts, before the tail
/// window: when the wiki saved the newest revision its graph holds (0092 A11); `None`
/// when the graph holds none.
async fn recovered<C: GenericClient>(
    client: &C,
    wiki: &Wiki,
    tenant: &str,
    provider: &Provider,
) -> Result<Option<u64>, StartError> {
    let graph = if tenant.is_empty() {
        Graph::Mirror(provider.slug.clone())
    } else {
        Graph::Source(provider.slug.clone())
    };
    let Some(revid) = newest_revision(client, tenant, &graph.name())
        .await
        .map_err(|e| StartError::Failed(e.to_string()))?
    else {
        return Ok(None);
    };
    revision_time(wiki, revid).await?.map(Some).ok_or_else(|| {
        StartError::Failed(format!(
            "the position of `{}` is lost, and the wiki has no time for revision {revid}, the newest it holds: start from a time with `--from`",
            provider.slug
        ))
    })
}

/// The newest upstream revision `graph` holds for `tenant`, by `view.entity_source`'s
/// version cursor (0092 A11); `None` when it holds none. It reads every row of the graph:
/// it runs only when a follower's position is lost.
///
/// # Errors
///
/// The database's.
pub async fn newest_revision<C: GenericClient>(
    client: &C,
    tenant: &str,
    graph: &str,
) -> Result<Option<u64>, tokio_postgres::Error> {
    let row = client
        .query_one(
            "SELECT max(upstream_version::bigint) FROM view.entity_source
             WHERE tenant = $1 AND graph = $2 AND upstream_version ~ '^[0-9]{1,18}$'",
            &[&tenant, &graph],
        )
        .await?;
    Ok(row
        .get::<_, Option<i64>>(0)
        .and_then(|r| u64::try_from(r).ok()))
}

/// When the wiki saved revision `revid` (epoch seconds); `None` when it has no such
/// revision, as when it was deleted.
async fn revision_time(wiki: &Wiki, revid: u64) -> Result<Option<u64>, StartError> {
    let body = wiki
        .get(&[
            ("action", "query".into()),
            ("prop", "revisions".into()),
            ("revids", revid.to_string()),
            ("rvprop", "timestamp".into()),
        ])
        .await
        .map_err(|e| StartError::Failed(e.to_string()))?;
    Ok(revision_time_of(&body))
}

/// The timestamp of the one revision a `prop=revisions` answer names, in either format.
fn revision_time_of(body: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let pages = v.pointer("/query/pages")?;
    let pages: Vec<&serde_json::Value> = match pages {
        serde_json::Value::Array(a) => a.iter().collect(),
        serde_json::Value::Object(o) => o.values().collect(),
        _ => return None,
    };
    pages.iter().find_map(|p| {
        p.pointer("/revisions/0/timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(mwrecent::parse_iso)
    })
}

/// A poller's query as the upstream client takes it.
fn params_of(query: &Query) -> Vec<(&str, String)> {
    query
        .params
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect()
}

/// Whether a follower at `position` has lost changes (0092 §3, A13): the wiki keeps
/// recent changes for `retention` seconds, so a position within that window of `now` has
/// lost nothing, however new the wiki's `oldest` change (a quiet wiki changes rarely).
/// Beyond the window, a position older than the oldest change the wiki still has is a
/// gap. All in epoch seconds.
#[must_use]
pub fn is_gap(position: u64, oldest: u64, now: u64, retention: u64) -> bool {
    oldest > position && position < now.saturating_sub(retention)
}

/// Whether a follower could take over from a load that ends at `loaded_to` (0092 §5): it
/// starts `tail` seconds before the end, and a start the wiki no longer keeps recent changes
/// for is a gap (see [`is_gap`]). Returns the wiki's oldest recent change when it is one, for
/// `sync` to warn at its end. All in epoch seconds.
///
/// # Errors
///
/// If the wiki cannot be read, or reports no entity namespaces.
pub async fn handover_gap(
    wiki: &Wiki,
    loaded_to: u64,
    tail: u64,
    retention: u64,
    now: u64,
) -> Result<Option<u64>, String> {
    let start = loaded_to.saturating_sub(tail);
    // Within the retention there is no gap, whatever the wiki says: no request is needed.
    if start >= now.saturating_sub(retention) {
        return Ok(None);
    }
    let body = wiki
        .get(&[
            ("action", "query".into()),
            ("meta", "siteinfo".into()),
            ("siprop", "namespaces".into()),
        ])
        .await
        .map_err(|e| e.to_string())?;
    let namespaces = EntityNamespaces::from_siteinfo(&body).map_err(|e| e.to_string())?;
    if namespaces.by_ns.is_empty() {
        return Err("the wiki reports no entity namespaces".into());
    }
    let oldest = oldest_change(wiki, &namespaces)
        .await
        .map_err(|e| e.to_string())?;
    Ok(oldest.filter(|&oldest| is_gap(start, oldest, now, retention)))
}

async fn oldest_change(
    wiki: &Wiki,
    namespaces: &EntityNamespaces,
) -> Result<Option<u64>, triplespace_upstream::UpstreamError> {
    let body = wiki
        .get(&[
            ("action", "query".into()),
            ("list", "recentchanges".into()),
            ("rcdir", "newer".into()),
            ("rcprop", "timestamp".into()),
            ("rclimit", "1".into()),
            (
                "rcnamespace",
                namespaces
                    .numbers()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("|"),
            ),
        ])
        .await?;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    Ok(v.pointer("/query/recentchanges/0/timestamp")
        .and_then(|t| t.as_str())
        .and_then(mwrecent::parse_iso))
}

#[cfg(test)]
mod tests {
    use super::{is_gap, revision_time_of};

    // 0092 §3, A13: a quiet wiki within its retention is no gap; beyond it, a position
    // older than the oldest change the wiki still has is.
    #[test]
    fn a_gap_needs_both_the_retention_and_the_oldest_change() {
        let day = 86_400;
        let thirty = 30 * day;
        let now = 1_000 * day;
        // Twenty quiet days: the wiki's oldest change is newer than the position, but the
        // position is within what the wiki keeps.
        assert!(!is_gap(now - 25 * day, now - 5 * day, now, thirty));
        // Beyond the window, and the wiki's changes start after the position: lost.
        assert!(is_gap(now - 40 * day, now - 29 * day, now, thirty));
        // Beyond the window, but the wiki still has a change older than the position.
        assert!(!is_gap(now - 40 * day, now - 45 * day, now, thirty));
        // At the window's edge, nothing is lost yet.
        assert!(!is_gap(now - thirty, now - day, now, thirty));
    }

    #[test]
    fn a_revisions_answer_gives_its_time_in_either_format() {
        let v2 = r#"{"batchcomplete":true,"query":{"pages":[{"pageid":7,"ns":0,"title":"Q1","revisions":[{"revid":2572371073,"parentid":1,"timestamp":"2026-11-20T00:00:14Z"}]}]}}"#;
        assert_eq!(revision_time_of(v2), Some(1_795_132_814));
        let v1 = r#"{"query":{"pages":{"7":{"pageid":7,"revisions":[{"timestamp":"2026-11-20T00:00:14Z"}]}}}}"#;
        assert_eq!(revision_time_of(v1), Some(1_795_132_814));
        let gone =
            r#"{"batchcomplete":true,"query":{"badrevids":{"9":{"revid":9,"missing":true}}}}"#;
        assert_eq!(revision_time_of(gone), None);
    }
}
