//! The pipeline: projections in step order, applied inline or catching up.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use scatter_log::record::Record;
use scatter_log::store::{LogStore, Slot};

use crate::backend::{Backend, Lag, Stored, Work};
use crate::projection::{Applied, BoxFuture, Projection, ProjectionError, Step, Target};
use crate::worker::Consumer;

/// The synchronous budget (0013 §7): fan-out is applied inline until either is spent,
/// then queued. `projections.sync_budget` and `projections.sync_time` in `site`
/// configuration; the defaults are 1,000 rows and 250 ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Rows the inline fan-out may write.
    pub rows: usize,
    /// Time it may take.
    pub time: Duration,
}

/// Records one unit of work composes at most ([`Pipeline::compose`]).
const COMPOSE_BATCH: usize = 200;

impl Default for Budget {
    fn default() -> Self {
        Self {
            rows: 1_000,
            time: Duration::from_millis(250),
        }
    }
}

impl Budget {
    /// No fan-out inline at all: everything is queued.
    pub const NONE: Self = Self {
        rows: 0,
        time: Duration::ZERO,
    };
    /// No limit: everything inline, as a bulk job's batch would.
    pub const UNLIMITED: Self = Self {
        rows: usize::MAX,
        time: Duration::MAX,
    };
}

/// What an inline application did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inline {
    /// Rows written for the record's own subjects, across projections.
    pub rows: usize,
    /// Fan-out targets re-projected inline.
    pub fanned_out: usize,
    /// Fan-out targets queued for the worker.
    pub queued: usize,
}

/// What a catch-up did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Progress {
    /// Records read.
    pub records: u64,
    /// Rows written.
    pub rows: usize,
    /// Fan-out targets queued.
    pub queued: usize,
    /// The head the partition was caught up to.
    pub head: u64,
    /// What was passed over ([`Pipeline::passing_over`]), one entry for each projection
    /// that could not apply some record.
    pub passed_over: Vec<PassedOver>,
}

/// The records of a partition that one projection could not apply and passed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedOver {
    /// The projection.
    pub projection: String,
    /// How many.
    pub records: u64,
    /// The offset of the first.
    pub first: u64,
    /// Why it could not apply that one.
    pub message: String,
}

impl Progress {
    fn pass_over(&mut self, projection: &str, offset: u64, message: String) {
        let of = |p: &&mut PassedOver| p.projection == projection;
        if let Some(p) = self.passed_over.iter_mut().find(of) {
            p.records += 1;
        } else {
            self.passed_over.push(PassedOver {
                projection: projection.into(),
                records: 1,
                first: offset,
                message,
            });
        }
    }
}

/// Projections in step order.
pub struct Pipeline<B: Backend> {
    projections: Vec<Arc<dyn Projection<B>>>,
    /// Run over a block before any projection applies it ([`Self::before_block`]).
    prelude: Option<fn(&[Record])>,
    /// What the budget's time is measured by ([`Self::with_clock`]).
    clock: fn() -> Duration,
    /// Whether a replay goes on past what it cannot apply ([`Self::passing_over`]).
    passing_over: bool,
}

/// The machine's monotonic clock, as time since the process first read it.
fn monotonic() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

impl<B: Backend> Default for Pipeline<B> {
    fn default() -> Self {
        Self {
            projections: Vec::new(),
            prelude: None,
            clock: monotonic,
            passing_over: false,
        }
    }
}

impl<B: Backend> Pipeline<B> {
    /// No projections yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `prelude` over each block [`Self::apply_inline_many`] applies, before the first
    /// projection: work every projection over the block would otherwise repeat, such as
    /// decoding the records' content, done once and on as many threads as it likes.
    #[must_use]
    pub fn before_block(mut self, prelude: fn(&[Record])) -> Self {
        self.prelude = Some(prelude);
        self
    }

    /// Measures [`Budget::time`] by `clock` instead of the machine's monotonic clock, for a
    /// target that has none: on `wasm32-unknown-unknown` the default panics, so a consumer
    /// there passes its host's (0005 A145). `clock` returns the time since a fixed moment of
    /// its choosing and must not go backwards, so it is not the time of day. Where the host
    /// stops its clock while code runs, only [`Budget::rows`] bounds the fan-out.
    #[must_use]
    pub fn with_clock(mut self, clock: fn() -> Duration) -> Self {
        self.clock = clock;
        self
    }

    /// Makes a catch-up or a rebuild go on past a record that a projection cannot apply: it
    /// is undone for that projection alone, which is moved past it, and is counted
    /// ([`Progress::passed_over`]). For a log known to have lost records, since a record may
    /// rest on one that is gone, such as a job's end on its start; in a log that is whole a
    /// record that cannot be applied is a fault, and stops the replay. A failure that is not
    /// about the record stops it here too ([`Backend::undo`]). What the write path applies
    /// inline is not changed.
    #[must_use]
    pub fn passing_over(mut self) -> Self {
        self.passing_over = true;
        self
    }

    /// Adds a projection, keeping step order; within a step, the order of addition.
    pub fn with(
        mut self,
        projection: impl Projection<B> + 'static,
    ) -> Result<Self, ProjectionError> {
        if self
            .projections
            .iter()
            .any(|p| p.name() == projection.name())
        {
            return Err(ProjectionError::DuplicateName(projection.name().into()));
        }
        let step = projection.step();
        let at = self
            .projections
            .iter()
            .position(|p| p.step() > step)
            .unwrap_or(self.projections.len());
        self.projections.insert(at, Arc::new(projection));
        Ok(self)
    }

    /// The projections, in order.
    #[must_use]
    pub fn projections(&self) -> &[Arc<dyn Projection<B>>] {
        &self.projections
    }

    /// The projections of the steps the write path applies synchronously.
    fn synchronous(&self) -> impl Iterator<Item = &dyn Projection<B>> {
        self.projections
            .iter()
            .filter(|p| p.step().is_synchronous())
            .map(AsRef::as_ref)
    }

    /// The synchronous projections composed after commit where the backend defers.
    fn composed(&self) -> impl Iterator<Item = &dyn Projection<B>> {
        self.synchronous().filter(|p| !p.in_lock())
    }

    /// Before records from `offset` on are applied in full inside a unit of work: the
    /// right to compose the partition is taken, and any earlier record whose composition
    /// another unit of work deferred and has not yet done is composed here, so that the
    /// composed projections never pass over a record (0083 A9).
    async fn compose_before(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        partition: u64,
        offset: u64,
    ) -> Result<(), ProjectionError> {
        let Some(first) = self.composed().next() else {
            return Ok(());
        };
        backend.lock_composition(cx, partition).await?;
        if backend.applied(cx, first.name(), partition).await? >= offset {
            return Ok(());
        }
        // Every batch: what is left behind here is passed over for good, since the caller
        // moves the positions past its own records.
        loop {
            let read = self
                .compose_in(backend, cx, partition, Some(offset), Budget::NONE)
                .await?;
            if read < COMPOSE_BATCH {
                return Ok(());
            }
        }
    }

    /// Composes `partition`'s records from the composed projections' positions on, up to
    /// `upto` or the head, at most [`COMPOSE_BATCH`] of them, inside a unit of work that
    /// holds the right to compose the partition. Fan-out is applied within `budget`, the
    /// rest queued. Returns the records read.
    async fn compose_in(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        partition: u64,
        upto: Option<u64>,
        budget: Budget,
    ) -> Result<usize, ProjectionError> {
        let started = (self.clock)();
        let mut positions: Vec<(&dyn Projection<B>, u64)> = Vec::new();
        for p in self.composed() {
            positions.push((p, backend.applied(cx, p.name(), partition).await?));
        }
        let Some(from) = positions.iter().map(|(_, at)| *at).min() else {
            return Ok(0);
        };
        let mut pending: Vec<(&dyn Projection<B>, Target, u64)> = Vec::new();
        let mut read = 0usize;
        let mut offset = from;
        while read < COMPOSE_BATCH && upto.is_none_or(|u| offset < u) {
            let record = match backend.read_record(cx, partition, offset).await? {
                Stored::End => break,
                Stored::Compacted => None,
                Stored::Record(record) => Some(record),
            };
            for (p, at) in &mut positions {
                if *at > offset {
                    continue;
                }
                if let Some(record) = record.as_deref()
                    && p.accepts(record.header())
                {
                    let applied = p
                        .apply(cx, record)
                        .await
                        .map_err(|m| Self::failed(*p, record, m))?;
                    pending.extend(applied.fanout.into_iter().map(|t| (*p, t, offset)));
                }
                *at = offset + 1;
            }
            read += 1;
            offset += 1;
        }
        for (p, at) in &positions {
            backend.set_applied(cx, p.name(), partition, *at).await?;
        }
        let mut spent = 0usize;
        let mut queue = Vec::new();
        for (p, target, offset) in pending {
            if spent < budget.rows && (self.clock)().saturating_sub(started) < budget.time {
                spent += p
                    .fanout(cx, &target.tenant, &target.key)
                    .await
                    .map_err(|message| ProjectionError::Failed {
                        projection: p.name().into(),
                        partition,
                        offset,
                        message,
                    })?;
            } else {
                queue.push(Work {
                    projection: p.name().into(),
                    tenant: target.tenant,
                    partition,
                    offset,
                    key: target.key,
                });
            }
        }
        if !queue.is_empty() {
            backend.queue(cx, &queue).await?;
        }
        Ok(read)
    }

    /// Composes what `partition` holds past the composed projections' positions (03 §6.2:
    /// tier 2, after commit): each batch in a unit of work of its own that holds the right
    /// to compose the partition, so that two writers' compositions never interleave and a
    /// record another writer left uncomposed is composed first. A backend that defers
    /// calls this when a unit of work that appended commits; a server calls it for a
    /// partition a dead request left behind. Returns the records composed.
    ///
    /// # Errors
    ///
    /// The backend's or a projection's; the failing batch is rolled back, and what it
    /// held is composed by the next call.
    pub async fn compose(
        &self,
        backend: &B,
        partition: u64,
        budget: Budget,
    ) -> Result<usize, ProjectionError> {
        let mut total = 0;
        loop {
            let mut cx = backend.begin().await?;
            let outcome = async {
                backend.lock_composition(&mut cx, partition).await?;
                self.compose_in(backend, &mut cx, partition, None, budget)
                    .await
            }
            .await;
            match outcome {
                Ok(read) => {
                    backend.commit(cx).await?;
                    total += read;
                    if read < COMPOSE_BATCH {
                        return Ok(total);
                    }
                }
                Err(e) => {
                    backend.rollback(cx).await?;
                    return Err(e);
                }
            }
        }
    }

    fn failed(p: &dyn Projection<B>, record: &Record, message: String) -> ProjectionError {
        ProjectionError::Failed {
            projection: p.name().into(),
            partition: record.header().partition,
            offset: record.header().offset,
            message,
        }
    }

    /// Applies one just-appended record inside the appending transaction (0013 §7):
    /// every synchronous projection, then the fan-out within `budget`, the rest queued.
    /// Advances each synchronous projection's position past the record.
    pub async fn apply_inline(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        record: &Record,
        budget: Budget,
    ) -> Result<Inline, ProjectionError> {
        let started = (self.clock)();
        let mut out = Inline::default();
        let mut pending: Vec<(&dyn Projection<B>, Target)> = Vec::new();
        let h = record.header();
        // Where the backend composes after commit, only the in-lock projections run here
        // and the rest are left behind for it; otherwise everything runs here, after
        // whatever another unit of work left behind.
        let defer = backend.defers(cx);
        if defer {
            backend.defer(cx, h.partition);
        } else {
            self.compose_before(backend, cx, h.partition, h.offset)
                .await?;
        }
        for p in self.synchronous() {
            if defer && !p.in_lock() {
                continue;
            }
            if p.accepts(h) {
                let applied = p
                    .apply(cx, record)
                    .await
                    .map_err(|m| Self::failed(p, record, m))?;
                out.rows += applied.rows;
                pending.extend(applied.fanout.into_iter().map(|t| (p, t)));
            }
            backend
                .set_applied(cx, p.name(), h.partition, h.offset + 1)
                .await?;
        }
        let mut spent = 0usize;
        let mut queue = Vec::new();
        for (p, target) in pending {
            if spent < budget.rows && (self.clock)().saturating_sub(started) < budget.time {
                let rows = p
                    .fanout(cx, &target.tenant, &target.key)
                    .await
                    .map_err(|m| Self::failed(p, record, m))?;
                spent += rows;
                out.fanned_out += 1;
            } else {
                queue.push(Work {
                    projection: p.name().into(),
                    tenant: target.tenant,
                    partition: h.partition,
                    offset: h.offset,
                    key: target.key,
                });
            }
        }
        if !queue.is_empty() {
            out.queued = queue.len();
            backend.queue(cx, &queue).await?;
        }
        Ok(out)
    }

    /// [`Self::apply_inline`] for consecutive records of one partition, a block at a time:
    /// each synchronous projection takes the records it accepts with
    /// [`Projection::apply_many`] and its position moves once, past the last. Projections
    /// run in dependency order, each over the whole block, which is safe because a
    /// projection reads only the tables of earlier steps. Fan-out the budget leaves is
    /// queued at the block's last offset.
    ///
    /// # Panics
    ///
    /// When the records are not consecutive offsets of one partition.
    pub async fn apply_inline_many(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        records: &[Record],
        budget: Budget,
    ) -> Result<Inline, ProjectionError> {
        if let Some(first) = records.first() {
            let h = first.header();
            self.compose_before(backend, cx, h.partition, h.offset)
                .await?;
        }
        self.apply_loaded_many(backend, cx, records, budget).await
    }

    /// [`Self::apply_inline_many`] for records that follow a load's own in a partition the
    /// load holds, as several units of work at once write a bootstrap load's blocks (0013
    /// A82, A132): no record's composition can have been left behind before them, so the
    /// right to compose the partition is neither needed nor taken, and the units do not wait
    /// on each other for it. Records that follow another writer's are
    /// [`Self::apply_inline_many`]'s.
    ///
    /// # Panics
    ///
    /// When the records are not consecutive offsets of one partition.
    pub async fn apply_loaded_many(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        records: &[Record],
        budget: Budget,
    ) -> Result<Inline, ProjectionError> {
        let (Some(first), Some(last)) = (records.first(), records.last()) else {
            return Ok(Inline::default());
        };
        let partition = first.header().partition;
        assert!(
            records
                .iter()
                .zip(first.header().offset..)
                .all(|(r, o)| r.header().partition == partition && r.header().offset == o),
            "apply_inline_many takes consecutive records of one partition"
        );
        let started = (self.clock)();
        if let Some(prelude) = self.prelude {
            prelude(records);
        }
        let mut out = Inline::default();
        let mut pending: Vec<(&dyn Projection<B>, Target)> = Vec::new();
        for p in self.synchronous() {
            // Most projections accept every record of a block; only a subset is copied.
            let subset: Vec<Record>;
            let accepted: &[Record] = if records.iter().all(|r| p.accepts(r.header())) {
                records
            } else {
                subset = records
                    .iter()
                    .filter(|r| p.accepts(r.header()))
                    .cloned()
                    .collect();
                &subset
            };
            if !accepted.is_empty() {
                let applied = p
                    .apply_many(cx, accepted)
                    .await
                    .map_err(|m| Self::failed(p, last, m))?;
                out.rows += applied.rows;
                pending.extend(applied.fanout.into_iter().map(|t| (p, t)));
            }
            backend
                .set_applied(cx, p.name(), partition, last.header().offset + 1)
                .await?;
        }
        let mut spent = 0usize;
        let mut queue = Vec::new();
        for (p, target) in pending {
            if spent < budget.rows && (self.clock)().saturating_sub(started) < budget.time {
                let rows = p
                    .fanout(cx, &target.tenant, &target.key)
                    .await
                    .map_err(|m| Self::failed(p, last, m))?;
                spent += rows;
                out.fanned_out += 1;
            } else {
                queue.push(Work {
                    projection: p.name().into(),
                    tenant: target.tenant,
                    partition,
                    offset: last.header().offset,
                    key: target.key,
                });
            }
        }
        if !queue.is_empty() {
            out.queued = queue.len();
            backend.queue(cx, &queue).await?;
        }
        Ok(out)
    }

    /// Where a block's stretches end (0013 A89): the stretches of consecutive records the
    /// synchronous projections apply as one block each ([`Self::apply_inline_many`]),
    /// given that a key may come more than once. A record whose key the stretch already
    /// holds stays in it when every synchronous projection that accepts the record says
    /// the key may repeat ([`Projection::repeats_in_block`]); otherwise the stretch ends
    /// before it. A record with no key repeats nothing. Returns each stretch's end, the
    /// last being `records.len()`; nothing for no records.
    #[must_use]
    pub fn stretches(&self, records: &[Record]) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut held: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
        for (i, record) in records.iter().enumerate() {
            let Some(key) = record.header().key.as_deref() else {
                continue;
            };
            if let Some(earlier) = held.get(key) {
                let together = self
                    .synchronous()
                    .filter(|p| p.accepts(record.header()))
                    .all(|p| p.repeats_in_block(earlier, record));
                if !together {
                    ends.push(i);
                    held.clear();
                }
            }
            held.entry(key).or_default().push(record);
        }
        if !records.is_empty() {
            ends.push(records.len());
        }
        ends
    }

    /// [`Self::apply_inline_many`] for consecutive records of one partition in which a
    /// key may come more than once (0013 A89): over each of the block's stretches
    /// ([`Self::stretches`]), one after another.
    ///
    /// # Panics
    ///
    /// When the records are not consecutive offsets of one partition.
    pub async fn apply_inline_stretches(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        records: &[Record],
        budget: Budget,
    ) -> Result<Inline, ProjectionError> {
        let mut out = Inline::default();
        let mut from = 0;
        for to in self.stretches(records) {
            let inline = self
                .apply_inline_many(backend, cx, &records[from..to], budget)
                .await?;
            out.rows += inline.rows;
            out.fanned_out += inline.fanned_out;
            out.queued += inline.queued;
            from = to;
        }
        Ok(out)
    }

    /// Applies one record for every projection whose position is at or below it.
    /// Fan-out is queued, never applied inline: a catch-up is bulk work.
    async fn apply_behind(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        record: &Record,
        positions: &mut BTreeMap<&'static str, u64>,
        progress: &mut Progress,
    ) -> Result<(), ProjectionError> {
        let h = record.header();
        let mut queue = Vec::new();
        for p in &self.projections {
            let pos = positions.entry(p.name()).or_insert(0);
            if *pos > h.offset {
                continue;
            }
            if p.accepts(h) {
                if self.passing_over {
                    backend.save(cx).await?;
                }
                let Applied { rows, fanout } = match p.apply(cx, record).await {
                    Ok(applied) => applied,
                    Err(message) => {
                        if !self.passing_over || !backend.undo(cx, &message).await? {
                            return Err(Self::failed(p.as_ref(), record, message));
                        }
                        progress.pass_over(p.name(), h.offset, message);
                        Applied::default()
                    }
                };
                progress.rows += rows;
                queue.extend(fanout.into_iter().map(|t| Work {
                    projection: p.name().into(),
                    tenant: t.tenant,
                    partition: h.partition,
                    offset: h.offset,
                    key: t.key,
                }));
            }
            *pos = h.offset + 1;
        }
        if !queue.is_empty() {
            progress.queued += queue.len();
            backend.queue(cx, &queue).await?;
        }
        Ok(())
    }

    /// Catches every projection up to the partition's head, `batch` records per unit of
    /// work. A failing record rolls its batch back and leaves positions where they were.
    pub async fn catch_up<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        partition: u64,
        batch: usize,
    ) -> Result<Progress, ProjectionError> {
        let mut progress = Progress::default();
        let head = store.head(partition).await?.size;
        progress.head = head;
        let batch = batch.max(1);
        loop {
            let mut cx = backend.begin().await?;
            // A catch-up composes too: one unit of work at a time for the partition.
            backend.lock_composition(&mut cx, partition).await?;
            let mut positions: BTreeMap<&'static str, u64> = BTreeMap::new();
            for p in &self.projections {
                positions.insert(
                    p.name(),
                    backend.applied(&mut cx, p.name(), partition).await?,
                );
            }
            let from = positions.values().copied().min().unwrap_or(head);
            if from >= head {
                backend.rollback(cx).await?;
                break;
            }
            let to = from.saturating_add(batch as u64).min(head);
            let outcome: Result<(), ProjectionError> = async {
                for offset in from..to {
                    match store.read(partition, offset).await? {
                        Slot::Record(record) => {
                            self.apply_behind(
                                backend,
                                &mut cx,
                                &record,
                                &mut positions,
                                &mut progress,
                            )
                            .await?;
                        }
                        Slot::Compacted { .. } => {
                            for pos in positions.values_mut() {
                                if *pos <= offset {
                                    *pos = offset + 1;
                                }
                            }
                        }
                    }
                    progress.records += 1;
                }
                for (name, pos) in &positions {
                    backend.set_applied(&mut cx, name, partition, *pos).await?;
                }
                Ok(())
            }
            .await;
            match outcome {
                Ok(()) => backend.commit(cx).await?,
                Err(e) => {
                    backend.rollback(cx).await?;
                    return Err(e);
                }
            }
        }
        Ok(progress)
    }

    /// Resets every projection on `partitions` and replays each from offset 0, one
    /// partition after another.
    pub async fn rebuild<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        partitions: &[u64],
        batch: usize,
    ) -> Result<Vec<Progress>, ProjectionError> {
        let groups: Vec<Vec<u64>> = partitions.iter().map(|p| vec![*p]).collect();
        Ok(self
            .rebuild_grouped(backend, store, &groups, batch)
            .await?
            .into_iter()
            .map(|(_, p)| p)
            .collect())
    }

    /// Resets every projection on every partition of `groups` and replays them from
    /// offset 0: the groups one after another, and the partitions of one group
    /// interleaved in `(appended_at, position in the group, offset)` order, the order the
    /// write path applied them in (03 §6.1, replay order; 0013 §7, A53, A116). A projection
    /// that changes a row another partition's records create (a deletion ACL in a tenant's
    /// `log` on its `pages` row) then sees the same state on a rebuild as it did when the
    /// record was written. Records one transaction appended to several partitions share
    /// an `appended_at`, and replay in the order the group lists their partitions: the
    /// caller lists a partition before those whose records depend on it.
    /// The views are emptied in one unit of work ([`Backend::begin_rebuild`]) and filled in
    /// many, so a rebuild that stops leaves them short of the log. One that cannot empty them
    /// takes that unit of work back.
    /// Returns each partition's progress, in the order replayed.
    pub async fn rebuild_grouped<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        groups: &[Vec<u64>],
        batch: usize,
    ) -> Result<Vec<(u64, Progress)>, ProjectionError> {
        let mut cx = backend.begin_rebuild().await?;
        if let Err(e) = self.empty(backend, &mut cx, groups).await {
            // The first failure is the one to tell of.
            let _ = backend.rollback(cx).await;
            return Err(e);
        }
        backend.commit(cx).await?;
        self.catch_up_grouped(backend, store, groups, batch).await
    }

    /// Resets every projection on every partition of `groups`.
    async fn empty(
        &self,
        backend: &B,
        cx: &mut B::Cx,
        groups: &[Vec<u64>],
    ) -> Result<(), ProjectionError> {
        for &partition in groups.iter().flatten() {
            for p in &self.projections {
                p.reset(cx, partition)
                    .await
                    .map_err(|message| ProjectionError::Failed {
                        projection: p.name().into(),
                        partition,
                        offset: 0,
                        message,
                    })?;
                backend.set_applied(cx, p.name(), partition, 0).await?;
            }
        }
        Ok(())
    }

    /// Catches every projection up to the heads of `groups`, from where each stands and in
    /// the order [`Self::rebuild_grouped`] replays them in: its replay, and what a caller
    /// runs again for the partitions that were written to while it ran.
    pub async fn catch_up_grouped<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        groups: &[Vec<u64>],
        batch: usize,
    ) -> Result<Vec<(u64, Progress)>, ProjectionError> {
        let mut out = Vec::new();
        for group in groups {
            if let [partition] = group.as_slice() {
                out.push((
                    *partition,
                    self.catch_up(backend, store, *partition, batch).await?,
                ));
            } else {
                out.extend(self.replay_merged(backend, store, group, batch).await?);
            }
        }
        Ok(out)
    }

    /// Replays partitions together, each from where its projections stand, always applying
    /// next the pending record with the lowest `(appended_at, position in the group,
    /// offset)`, `batch` records per unit of work.
    async fn replay_merged<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        group: &[u64],
        batch: usize,
    ) -> Result<Vec<(u64, Progress)>, ProjectionError> {
        struct Cursor {
            partition: u64,
            next: u64,
            pending: Option<Record>,
            positions: BTreeMap<&'static str, u64>,
            progress: Progress,
        }
        let mut cursors = Vec::with_capacity(group.len());
        let mut cx = backend.begin().await?;
        for &partition in group {
            let head = store.head(partition).await?.size;
            let mut positions = BTreeMap::new();
            for p in &self.projections {
                let applied = backend.applied(&mut cx, p.name(), partition).await?;
                positions.insert(p.name(), applied);
            }
            cursors.push(Cursor {
                partition,
                next: positions.values().copied().min().unwrap_or(head),
                pending: None,
                positions,
                progress: Progress {
                    head,
                    ..Progress::default()
                },
            });
        }
        backend.rollback(cx).await?;
        let batch = batch.max(1);
        loop {
            let mut cx = backend.begin().await?;
            let mut applied = 0usize;
            let outcome: Result<(), ProjectionError> = async {
                while applied < batch {
                    // Each cursor's next record, past any compacted slots.
                    for c in &mut cursors {
                        while c.pending.is_none() && c.next < c.progress.head {
                            match store.read(c.partition, c.next).await? {
                                Slot::Record(record) => c.pending = Some(record),
                                Slot::Compacted { .. } => {
                                    for pos in c.positions.values_mut() {
                                        if *pos <= c.next {
                                            *pos = c.next + 1;
                                        }
                                    }
                                    c.progress.records += 1;
                                    c.next += 1;
                                }
                            }
                        }
                    }
                    let Some(i) = cursors
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            c.pending.as_ref().map(|r| {
                                let h = r.header();
                                ((h.appended_at, i, h.offset), i)
                            })
                        })
                        .min()
                        .map(|(_, i)| i)
                    else {
                        break;
                    };
                    let c = &mut cursors[i];
                    let record = c.pending.take().expect("pending");
                    self.apply_behind(backend, &mut cx, &record, &mut c.positions, &mut c.progress)
                        .await?;
                    c.progress.records += 1;
                    c.next += 1;
                    applied += 1;
                }
                for c in &cursors {
                    for (name, pos) in &c.positions {
                        backend
                            .set_applied(&mut cx, name, c.partition, *pos)
                            .await?;
                    }
                }
                Ok(())
            }
            .await;
            match outcome {
                Ok(()) => backend.commit(cx).await?,
                Err(e) => {
                    backend.rollback(cx).await?;
                    return Err(e);
                }
            }
            if applied == 0 {
                break;
            }
        }
        Ok(cursors
            .into_iter()
            .map(|c| (c.partition, c.progress))
            .collect())
    }

    /// Each projection's lag on a partition.
    pub async fn lags<S: LogStore>(
        &self,
        backend: &B,
        store: &S,
        partition: u64,
    ) -> Result<Vec<Lag>, ProjectionError> {
        let head = store.head(partition).await?.size;
        let mut cx = backend.begin().await?;
        let mut out = Vec::new();
        for p in &self.projections {
            out.push(Lag {
                projection: p.name().into(),
                partition,
                applied: backend.applied(&mut cx, p.name(), partition).await?,
                head,
            });
        }
        backend.rollback(cx).await?;
        Ok(out)
    }

    /// The projections' names.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        self.projections.iter().map(|p| p.name()).collect()
    }

    /// The steps present, in order.
    #[must_use]
    pub fn steps(&self) -> Vec<Step> {
        let mut steps: Vec<Step> = self.projections.iter().map(|p| p.step()).collect();
        steps.dedup();
        steps
    }
}

impl<B: Backend + 'static> Pipeline<B> {
    /// Each projection as a [`Consumer`] of its own queued fan-out, for the worker.
    #[must_use]
    pub fn consumers(&self) -> Vec<Arc<dyn Consumer<B>>> {
        self.projections
            .iter()
            .map(|p| Arc::new(Fanout(Arc::clone(p))) as Arc<dyn Consumer<B>>)
            .collect()
    }
}

/// A projection's queued fan-out, applied key by key.
struct Fanout<B: Backend>(Arc<dyn Projection<B>>);

impl<B: Backend> Consumer<B> for Fanout<B> {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn apply<'a>(
        &'a self,
        cx: &'a mut B::Cx,
        tenant: &'a str,
        keys: &'a [String],
    ) -> BoxFuture<'a, Result<usize, String>> {
        Box::pin(async move {
            let mut rows = 0;
            for key in keys {
                rows += self.0.fanout(cx, tenant, key).await?;
            }
            Ok(rows)
        })
    }
}
