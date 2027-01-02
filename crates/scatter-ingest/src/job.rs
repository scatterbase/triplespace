//! A job's records (0002 §8.3; 0011 §6.3; payloads.md §5): a `job/start` log event when
//! it starts, keyed by the job ID the instance mints, and a `job/finish` or `job/fail`
//! under the same key; a `job/interrupt` under that key when a later load of the same
//! source and graph finds it still running (0011 A36). A tenant's bulk job writes them to the tenant's `log`; a mirror
//! sync, an instance action, to the instance `log`. Every record is projected inline, so
//! `view.job` is current when the unit of work commits.

use std::collections::BTreeMap;

use scatter_log::body::Body;
use scatter_log::cbor::{NULL, Value};
use scatter_log::store::Draft;
use scatter_wikibase_changeset::{JobHeader, MatchKey, Mode};
use scatter_wikibase_model::id::EntityId;
use serde::{Deserialize, Serialize};

use crate::IngestError;
use crate::store::{IngestStore, Sequence};
use crate::write::{Attestation, append_projected};
use scatter_projection::{Budget, Pipeline};

/// The log-event payload type.
pub const PAYLOAD_LOGEVENT: &str = "scatter:v0/logevent";

/// How long a dump load waits for another load of the same source and graph, such as a
/// follower's batch, before it gives up (0011 A37). A follower's batch waits as long as
/// it takes (A38).
pub const LOAD_LOCK_WAIT: std::time::Duration = std::time::Duration::from_mins(1);

/// The action of the event that carries a job's first rejected lines, apart from its
/// finish, so that an erasure can take the lines and leave the finish (0126 A32).
pub const REJECTED_LINES: &str = "rejected-lines";

/// The job line's parameter in which a submitter says why a job is run: a revert's and a
/// Nuke's `reason`, any other's `summary`. The start record holds it as its comment part
/// and not among its parameters, so that an erasure of an act's comment takes it (01
/// §5.1); `triplespace-projections` shows it with the job's parameters, under this name.
///
/// 0126 §2 (A60).
fn why(mode: Option<Mode>) -> &'static str {
    match mode {
        Some(Mode::Revert | Mode::Nuke) => "reason",
        None | Some(Mode::Upsert | Mode::Snapshot | Mode::Adopt | Mode::Import | Mode::Batch) => {
            "summary"
        }
    }
}

/// How many rejects a job records for its page (0010 §9).
pub const REJECTS_KEPT: usize = 100;

/// A rejected line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reject {
    /// The line in the batch, 1-based; the job line is 1.
    pub line: usize,
    /// The match key, where the operation had one.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "match")]
    pub match_key: Option<MatchKey>,
    /// Why.
    pub reason: String,
}

/// A job's counts by outcome (0011 §6.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Counts {
    /// Entities created.
    pub created: u64,
    /// Operations merged onto existing subjects.
    pub merged: u64,
    /// Operations that changed nothing and were skipped.
    pub unchanged: u64,
    /// Those of them that an adoption passed over because the revision, or the page or the
    /// entity it is of, was erased here (0035 A17).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub erased: u64,
    /// Operations rejected.
    pub rejected: u64,
    /// Revisions adopted (0035 A12): one per entity under `--current-only`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub adopted: u64,
    /// Entities tombstoned, by a `tombstone` or the `snapshot` sweep.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tombstoned: u64,
    /// Mirror contributions cleared with a `put` of the empty state: a keyed entity whose
    /// upstream item went away, or an entity of a `deletion = clear` provider (0009 §9).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cleared: u64,
    /// Other records written: redirects, retains, overrides, links.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other: u64,
}

impl Counts {
    /// Adds `other`'s counts to these.
    pub fn add(&mut self, other: &Counts) {
        self.created += other.created;
        self.merged += other.merged;
        self.unchanged += other.unchanged;
        self.erased += other.erased;
        self.rejected += other.rejected;
        self.adopted += other.adopted;
        self.tombstoned += other.tombstoned;
        self.cleared += other.cleared;
        self.other += other.other;
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A running job.
#[derive(Debug, Clone)]
pub struct Job {
    /// The job ID.
    pub id: u64,
    /// The tenant whose `log` holds the records; `""` for an instance job.
    pub tenant: String,
    /// The partition of that log.
    pub log_partition: u64,
    /// The job line.
    pub header: JobHeader,
    /// Who runs it: the subsidiary, and the tags.
    pub attestation: Attestation,
    /// The offset of the start record.
    pub start_offset: u64,
    /// Upstream snak and reference hashes kept because the recomputation differed, by
    /// value type (0006 §2).
    pub hash_mismatches: BTreeMap<String, u64>,
    /// The first [`REJECTS_KEPT`] rejects.
    pub rejects: Vec<Reject>,
    /// How many were rejected in all.
    pub rejected_total: u64,
    /// What upstream calls the item each of them that an adapter refused is about, by its
    /// line ([`Self::refuse`]).
    refused: BTreeMap<usize, String>,
    /// The partitions the job wrote, with their graph names, whose heads its finish
    /// record names (0006 A24, A36): its graph's, and any a caller adds with [`Self::wrote`].
    pub written: BTreeMap<u64, String>,
}

impl Job {
    /// Mints a job ID and appends the start record to `tenant`'s `log` (the instance's
    /// when `tenant` is `""`), with the job line's fields as parameters.
    pub async fn start<S: IngestStore>(
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        tenant: &str,
        header: JobHeader,
        attestation: Attestation,
        now: u64,
    ) -> Result<Self, IngestError> {
        // Under the ID a queue minted at submission, where the header carries one.
        let id = match header.job_id {
            Some(id) => id,
            None => store.next_id(cx, "", &Sequence::Job).await?,
        };
        Self::start_as(store, pipeline, cx, tenant, id, header, attestation, now).await
    }

    /// Appends the start record under a job ID minted earlier: the runner's, minted at
    /// submission so that the job has an ID while it waits (0104 §4). Why the job is run,
    /// where its submitter said (`why`), is the record's comment part.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_as<S: IngestStore>(
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        tenant: &str,
        id: u64,
        header: JobHeader,
        attestation: Attestation,
        now: u64,
    ) -> Result<Self, IngestError> {
        let log_partition =
            store
                .partition(cx, tenant, "log")
                .await?
                .ok_or_else(|| IngestError::NoPartition {
                    tenant: tenant.to_string(),
                    graph: "log".to_string(),
                })?;
        let mut params = serde_json::Map::new();
        params.insert("source".into(), header.source.clone().into());
        if let Some(v) = header.source_version() {
            params.insert("version".into(), v.into());
        }
        if let Some(m) = header.mode {
            params.insert(
                "mode".into(),
                serde_json::to_value(m).map_err(|e| e.to_string())?,
            );
        }
        params.insert("graph".into(), header.graph.clone().into());
        if let Some(a) = &header.adapter_version {
            params.insert("adapter".into(), a.clone().into());
        }
        let mut args = header.params.clone();
        let field = why(header.mode);
        let comment = match args.get(field) {
            Some(serde_json::Value::String(_)) => args.remove(field),
            _ => None,
        };
        if !args.is_empty() {
            params.insert(
                "args".into(),
                serde_json::Value::Object(args.into_iter().collect()),
            );
        }
        let mut job = Self {
            id,
            tenant: tenant.to_string(),
            log_partition,
            header,
            attestation,
            start_offset: 0,
            hash_mismatches: BTreeMap::new(),
            rejects: Vec::new(),
            rejected_total: 0,
            refused: BTreeMap::new(),
            written: BTreeMap::new(),
        };
        if let Some(p) = store.partition(cx, tenant, &job.header.graph).await? {
            job.written.insert(p, job.header.graph.clone());
        }
        let draft = job
            .event_for(
                store,
                cx,
                id,
                "start",
                serde_json::Value::Object(params),
                comment.as_ref().and_then(serde_json::Value::as_str),
                now,
            )
            .await?;
        let (record, _) =
            append_projected(store, pipeline, cx, log_partition, draft, Budget::NONE).await?;
        job.start_offset = record.header().offset;
        Ok(job)
    }

    /// A `job/{action}` event draft keyed by the job ID, with a fresh log ID.
    async fn event<S: IngestStore>(
        &self,
        store: &S,
        cx: &mut S::Cx,
        action: &str,
        params: serde_json::Value,
        now: u64,
    ) -> Result<Draft, IngestError> {
        self.event_for(store, cx, self.id, action, params, None, now)
            .await
    }

    /// A `job/{action}` event draft about job `target`, keyed by its ID, under this
    /// job's attestation, with `comment` as its comment part.
    #[allow(clippy::too_many_arguments)]
    async fn event_for<S: IngestStore>(
        &self,
        store: &S,
        cx: &mut S::Cx,
        target: u64,
        action: &str,
        params: serde_json::Value,
        comment: Option<&str>,
        now: u64,
    ) -> Result<Draft, IngestError> {
        let logid = store.next_id(cx, &self.tenant, &Sequence::Log).await?;
        let content = serde_json::json!({
            "type": "job", "action": action, "time": now,
            "target": {"kind": "job", "id": target},
            "params": params,
        });
        Ok(Draft {
            appended_at: now,
            payload_type: PAYLOAD_LOGEVENT.into(),
            key: Some(target.to_string()),
            revid: None,
            logid: Some(logid),
            page_id: None,
            // What a job was told and what it says of a line can quote a null character,
            // which its own records write as they are read (01 §3.5).
            body: Body::core(
                &Value::from_json_owned(content).without_null(),
                &comment.map_or(Value::Null, Value::text).without_null(),
                &self.attestation.with_job(None).to_value(),
            )
            .map_err(|e| e.to_string())?,
        })
    }

    /// Records a reject, keeping the first [`REJECTS_KEPT`] for the finish record. The
    /// reason can quote what was rejected for a null character, which a follower's row, kept
    /// between its batches, cannot hold either.
    pub fn reject(&mut self, mut reject: Reject) {
        self.rejected_total += 1;
        if self.rejects.len() < REJECTS_KEPT {
            reject.reason = reject.reason.replace(NULL, "\u{fffd}");
            self.rejects.push(reject);
        }
    }

    /// Records that the adapter refused, for `reason`, the item upstream calls
    /// `upstream_id`, which the job remembers for [`Self::forget_held`].
    pub fn refuse(&mut self, line: usize, upstream_id: &str, reason: &str) {
        if self.rejects.len() < REJECTS_KEPT {
            self.refused.insert(line, upstream_id.to_owned());
        }
        self.reject(Reject {
            line,
            match_key: None,
            reason: format!("{upstream_id}: {reason}"),
        });
    }

    /// Takes back the refusals about keys that are held in `partition` by now, `key_of`
    /// being the key of what upstream calls an item, and moves them in `counts` to the
    /// unchanged, as a held key's items are counted. A refusal is about a key as well: why
    /// it was refused can quote what upstream says of it, and a takedown made while the job
    /// ran is not to be followed by a record that does (0126 §2, A71, A76). Asked in the
    /// unit of work that finishes the job, which holds the partition from here on: a
    /// takedown has then either ended, and is seen, or comes after the job.
    pub async fn forget_held<S: IngestStore>(
        &mut self,
        store: &S,
        cx: &mut S::Cx,
        partition: u64,
        key_of: impl Fn(&str) -> Option<EntityId>,
        counts: &mut Counts,
    ) -> Result<(), IngestError> {
        let about: BTreeMap<usize, String> = self
            .refused
            .iter()
            .filter_map(|(line, id)| Some((*line, key_of(id)?.as_str().to_owned())))
            .collect();
        if about.is_empty() {
            return Ok(());
        }
        // A load whose last block was full, or that refused all it had left, has no write in
        // this unit of work that took the partition.
        store.lock_partition(cx, partition).await?;
        let keys: Vec<String> = about.values().cloned().collect();
        let held = store.held(cx, partition, &keys).await?;
        let before = self.rejects.len();
        self.rejects
            .retain(|r| about.get(&r.line).is_none_or(|key| !held.contains(key)));
        let gone = (before - self.rejects.len()) as u64;
        self.rejected_total -= gone;
        counts.rejected -= gone;
        counts.unchanged += gone;
        Ok(())
    }

    /// Counts a hash mismatch by value type.
    pub fn mismatch(&mut self, value_type: &str, n: u64) {
        if n > 0 {
            *self
                .hash_mismatches
                .entry(value_type.to_string())
                .or_default() += n;
        }
    }

    /// Counts a reconciled entity's hash mismatches by value type; when the job fails on a
    /// mismatch ([`JobHeader::fail_on_hash_mismatch`]), any mismatch is an error naming the
    /// entity, which the caller ends the job with ([`Self::abort`]) before writing it
    /// (0006 §2, A48).
    pub fn reconciled(
        &mut self,
        entity: &str,
        mismatches: &scatter_wikibase_model::hash::HashMismatches,
    ) -> Result<(), IngestError> {
        for (kind, n) in mismatches.by_kind() {
            self.mismatch(kind, *n);
        }
        if self.header.fail_on_hash_mismatch && !mismatches.is_empty() {
            return Err(IngestError::HashMismatch {
                entity: entity.to_string(),
                kinds: mismatches.by_kind().clone(),
            });
        }
        Ok(())
    }

    /// Ends the job as failed with `error`, discarding the unit of work `cx` it was writing:
    /// the fail record is written in a unit of its own. Returns `error`, or the store's
    /// error if the fail record could not be written.
    pub async fn abort<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: S::Cx,
        error: IngestError,
        now: u64,
    ) -> IngestError {
        let failed = async {
            store.rollback(cx).await?;
            let mut cx = store.begin().await?;
            self.fail(store, pipeline, &mut cx, &error.to_string(), now)
                .await?;
            store.commit(cx).await?;
            Ok::<(), IngestError>(())
        }
        .await;
        match failed {
            Ok(()) => error,
            Err(e) => e,
        }
    }

    /// Names another partition the job writes, of graph `graph`, for its finish record.
    pub fn wrote(&mut self, partition: u64, graph: &str) {
        self.written.insert(partition, graph.to_string());
    }

    /// Appends the finish record with the counts, the hash mismatches, the head of each
    /// partition the job wrote (`heads`, unsigned: a job never signs; 0006 A24, A36), and
    /// whatever else the job has to say (`sweep`, `floors`). The rejects go before it in a
    /// `job/rejected-lines` record of their own (0126 A32). The signer is told, so that it
    /// signs those heads now (01 §4.2).
    pub async fn finish<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        counts: &Counts,
        extra: serde_json::Map<String, serde_json::Value>,
        now: u64,
    ) -> Result<u64, IngestError> {
        let mut params = extra;
        params.insert(
            "counts".into(),
            serde_json::to_value(counts).map_err(|e| e.to_string())?,
        );
        if !self.hash_mismatches.is_empty() {
            params.insert(
                "hash_mismatches".into(),
                serde_json::to_value(&self.hash_mismatches).map_err(|e| e.to_string())?,
            );
        }
        if !self.rejects.is_empty() {
            let rejects = serde_json::to_value(&self.rejects).map_err(|e| e.to_string())?;
            let draft = self
                .event(
                    store,
                    cx,
                    REJECTED_LINES,
                    serde_json::json!({"rejects": rejects}),
                    now,
                )
                .await?;
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        }
        let mut heads = Vec::new();
        for (p, graph) in &self.written {
            heads.push(store.written_head(cx, *p).await?.to_json(graph));
        }
        if !heads.is_empty() {
            params.insert("heads".into(), serde_json::Value::Array(heads));
        }
        let draft = self
            .event(store, cx, "finish", serde_json::Value::Object(params), now)
            .await?;
        self.end(store, pipeline, cx, draft).await
    }

    /// Appends the record that ends the job, and has the signer told what it wrote.
    async fn end<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        draft: Draft,
    ) -> Result<u64, IngestError> {
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        let mut wrote: Vec<u64> = self.written.keys().copied().collect();
        wrote.push(self.log_partition);
        store.job_ended(cx, &wrote).await?;
        Ok(record.header().offset)
    }

    /// Appends the failure record.
    pub async fn fail<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        error: &str,
        now: u64,
    ) -> Result<u64, IngestError> {
        let draft = self
            .event(store, cx, "fail", serde_json::json!({"error": error}), now)
            .await?;
        self.end(store, pipeline, cx, draft).await
    }

    /// Marks interrupted every earlier job of the same tenant, source and graph that is
    /// still `running`: a load whose process died without a finish or fail record. Each
    /// gets a `job/interrupt` record under its own key, naming this job as `by` (0011 A36).
    /// A follower's job is open between its batches, so only a follower's new job marks
    /// an earlier follower's (0092 A6). Returns the IDs marked.
    pub async fn interrupt_earlier<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        now: u64,
    ) -> Result<Vec<u64>, IngestError> {
        let earlier: Vec<u64> = store
            .running_jobs(
                cx,
                &self.tenant,
                &self.header.source,
                &self.header.graph,
                self.is_follow(),
            )
            .await?
            .into_iter()
            .filter(|&id| id != self.id)
            .collect();
        for &id in &earlier {
            let draft = self
                .event_for(
                    store,
                    cx,
                    id,
                    "interrupt",
                    serde_json::json!({"by": self.id}),
                    None,
                    now,
                )
                .await?;
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        }
        Ok(earlier)
    }

    /// Whether this is a follower's job (`follow` among its arguments).
    #[must_use]
    pub fn is_follow(&self) -> bool {
        self.header
            .params
            .get("follow")
            .is_some_and(|f| f.as_bool() == Some(true))
    }

    /// A follower's job started earlier, possibly by another process, to write more
    /// batches under and finish (0092 A6): its start record is already in the log, and
    /// the rejects and hash mismatches so far are the follower's to restore.
    pub async fn reopen<S: IngestStore>(
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        id: u64,
        header: JobHeader,
        attestation: Attestation,
    ) -> Result<Self, IngestError> {
        let mut job = Self::handle(store, cx, tenant, id, attestation).await?;
        job.header = header;
        Ok(job)
    }

    /// The attestation a record this job writes carries: the actor, the job ID and tags.
    #[must_use]
    pub fn record_attestation(&self) -> Attestation {
        self.attestation.with_job(Some(self.id))
    }

    /// A handle on a job that is not this process's, for writing an event under its key:
    /// the runner's `job/interrupt` and `job/fail` about a job another runner started
    /// (0104 §4). Nothing is appended by this alone.
    pub async fn handle<S: IngestStore>(
        store: &S,
        cx: &mut S::Cx,
        tenant: &str,
        id: u64,
        attestation: Attestation,
    ) -> Result<Self, IngestError> {
        let log_partition =
            store
                .partition(cx, tenant, "log")
                .await?
                .ok_or_else(|| IngestError::NoPartition {
                    tenant: tenant.to_string(),
                    graph: "log".to_string(),
                })?;
        Ok(Self {
            id,
            tenant: tenant.to_string(),
            log_partition,
            header: JobHeader::local(""),
            attestation,
            start_offset: 0,
            hash_mismatches: BTreeMap::new(),
            rejects: Vec::new(),
            rejected_total: 0,
            refused: BTreeMap::new(),
            written: BTreeMap::new(),
        })
    }

    /// Appends a `job/reject` record under this job's key (0104 §2): a holder of
    /// `ts-revertjob` rejected the batch, or the running job, for `reason`, and started
    /// the revert `revert` where they asked for one. Writes naming a rejected batch are
    /// refused from then on.
    pub async fn reject_job<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        reason: &str,
        revert: Option<u64>,
        now: u64,
    ) -> Result<u64, IngestError> {
        let mut params = serde_json::json!({"reason": reason});
        if let Some(r) = revert {
            params["revert"] = serde_json::json!(r);
        }
        let draft = self.event(store, cx, "reject", params, now).await?;
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        Ok(record.header().offset)
    }

    /// Appends a `job/close` record under this job's key (0104 §1): the batch's submitter
    /// ended it; a later write naming its value opens a new one.
    pub async fn close<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        now: u64,
    ) -> Result<u64, IngestError> {
        let draft = self
            .event(store, cx, "close", serde_json::json!({}), now)
            .await?;
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        Ok(record.header().offset)
    }

    /// Appends a `job/close` record marked `idle` under this job's key (0104 §1, A14):
    /// the batch took no write for the tenant's idle period and is closed as its
    /// submitter would close it.
    pub async fn close_idle<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        now: u64,
    ) -> Result<u64, IngestError> {
        let draft = self
            .event(store, cx, "close", serde_json::json!({"idle": true}), now)
            .await?;
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        Ok(record.header().offset)
    }

    /// Appends a `job/revert` record under this job's key (0104 §3): the revert job
    /// `reverted_by` wrote the inverse of its records, `skipped` of them left as they
    /// were because something changed them since.
    pub async fn reverted<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        reverted_by: u64,
        skipped: u64,
        now: u64,
    ) -> Result<u64, IngestError> {
        let draft = self
            .event(
                store,
                cx,
                "revert",
                serde_json::json!({"reverted_by": reverted_by, "skipped": skipped}),
                now,
            )
            .await?;
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        Ok(record.header().offset)
    }

    /// Appends a `job/interrupt` record under this job's key, naming `by`, the job that
    /// noticed it had died (0011 A36; 0104 §4).
    pub async fn interrupt<S: IngestStore>(
        &self,
        store: &S,
        pipeline: &Pipeline<S>,
        cx: &mut S::Cx,
        by: u64,
        now: u64,
    ) -> Result<u64, IngestError> {
        let draft = self
            .event(store, cx, "interrupt", serde_json::json!({"by": by}), now)
            .await?;
        let (record, _) =
            append_projected(store, pipeline, cx, self.log_partition, draft, Budget::NONE).await?;
        Ok(record.header().offset)
    }
}
