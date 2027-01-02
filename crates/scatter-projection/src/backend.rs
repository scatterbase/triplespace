//! What a pipeline needs from storage: a unit of work, positions, and the work queue.
//!
//! The queue is shared by every consumer ([`crate::worker::Consumer`]): a projection's
//! fan-out past the synchronous budget, and the tier-3 consumers that follow the tables
//! other projections write (0083 §3). A row is queued in the transaction that found the
//! work, **leased** by a worker ([`Backend::claim`]) and removed when the work that
//! applied it commits ([`Backend::finish`]), so a worker that dies mid-batch loses
//! nothing; one that fails records the attempt ([`Backend::fail`]) and the row is
//! skipped once it has failed [`crate::worker::Worker::max_attempts`] times, unless it is
//! one the backend may not give up ([`Backend::claim_stalled`]). One tenant's
//! work for one consumer is applied by one worker at a time ([`Backend::lock_tenant`]).

use std::future::Future;

use scatter_log::record::Record;

use crate::projection::ProjectionError;

/// Queued work (0013 §7; 0083 §3): a key to re-project, for a consumer, in a tenant,
/// because of a record. Applied in queueing order by the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    /// The consumer: a projection's name, or a tier-3 consumer's.
    pub projection: String,
    /// The tenant, `""` for the instance.
    pub tenant: String,
    /// The partition of the record.
    pub partition: u64,
    /// The record.
    pub offset: u64,
    /// The key to re-project.
    pub key: String,
}

/// A queued item as a worker leases it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    /// The queue's own ID, by which the item is finished or failed.
    pub id: u64,
    /// The work.
    pub work: Work,
    /// How many times a worker has failed to apply it.
    pub attempts: u32,
}

/// What waits in one consumer's queue for one tenant: the lag `ops.projection_work`
/// is the unit of truth for (03 §6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueLag {
    /// The consumer.
    pub consumer: String,
    /// The tenant, `""` for the instance.
    pub tenant: String,
    /// Items waiting to be applied, the stalled ones among them.
    pub waiting: u64,
    /// Of those, the items that have failed too often to be leased with the others and
    /// are not given up: each is tried again by itself, at growing intervals
    /// ([`Backend::claim_stalled`]).
    pub stalled: u64,
    /// Items that have failed too often to be retried, and wait for an operator.
    pub failed: u64,
    /// How long the oldest waiting item has waited, in seconds.
    pub oldest_seconds: u64,
}

/// How far a projection is behind a partition's head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lag {
    /// The projection.
    pub projection: String,
    /// The partition.
    pub partition: u64,
    /// Offsets below this are applied.
    pub applied: u64,
    /// The partition's size.
    pub head: u64,
}

impl Lag {
    /// Records not yet applied.
    #[must_use]
    pub fn behind(&self) -> u64 {
        self.head.saturating_sub(self.applied)
    }
}

/// What a partition holds at an offset, as composition reads it back
/// ([`Backend::read_record`]).
#[derive(Debug, Clone)]
pub enum Stored {
    /// A record.
    Record(Box<Record>),
    /// The offset was compacted away: nothing to apply.
    Compacted,
    /// The offset is at or past the partition's head, as this unit of work sees it.
    End,
}

/// The storage a pipeline runs over.
pub trait Backend: Send + Sync {
    /// A unit of work: a transaction, committed as one.
    type Cx: Send;

    /// Opens a unit of work.
    fn begin(&self) -> impl Future<Output = Result<Self::Cx, ProjectionError>> + Send;

    /// Opens the unit of work a rebuild empties the views in, before it replays the log in
    /// others ([`crate::Pipeline::rebuild_grouped`]). A backend whose views are read
    /// meanwhile notes here that they are not to be read, and waits for what reads them, so
    /// that the note is there before they are emptied; a [`Self::rollback`] of this unit of
    /// work takes it away, since they were not, and its caller does once the rebuild has
    /// ended, which this backend's own units of work do not wait for. The default opens a
    /// unit of work like any other.
    fn begin_rebuild(&self) -> impl Future<Output = Result<Self::Cx, ProjectionError>> + Send {
        self.begin()
    }

    /// Commits it.
    fn commit(&self, cx: Self::Cx) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// Abandons it.
    fn rollback(&self, cx: Self::Cx) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// Marks where the unit of work stands, for [`Self::undo`] to go back to, in place of
    /// the mark before it.
    fn save(&self, cx: &mut Self::Cx) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// Takes back what the unit of work did since [`Self::save`], after a projection failed
    /// with `message`, so that it can go on. `false`, with nothing taken back, where the
    /// failure is the storage's and not about the record being applied, such as a full disk:
    /// the next record would meet it too.
    fn undo(
        &self,
        cx: &mut Self::Cx,
        message: &str,
    ) -> impl Future<Output = Result<bool, ProjectionError>> + Send;

    /// The applied offset of a projection on a partition; 0 when none.
    fn applied(
        &self,
        cx: &mut Self::Cx,
        projection: &str,
        partition: u64,
    ) -> impl Future<Output = Result<u64, ProjectionError>> + Send;

    /// Records that offsets below `applied` are applied.
    fn set_applied(
        &self,
        cx: &mut Self::Cx,
        projection: &str,
        partition: u64,
        applied: u64,
    ) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// Whether a record applied inline in this unit of work has only its in-lock
    /// projections ([`crate::Projection::in_lock`]) applied there, the rest composed
    /// after the unit commits (03 §6.2). A backend that says so composes every partition
    /// named to [`Self::defer`] when it commits. The default composes everything inline.
    fn defers(&self, _cx: &Self::Cx) -> bool {
        false
    }

    /// Notes that `partition` has records whose composition waits for this unit of work
    /// to commit.
    fn defer(&self, _cx: &mut Self::Cx, _partition: u64) {}

    /// Takes the right to compose `partition`'s records for the rest of this unit of
    /// work, waiting for whoever holds it: the projections composed after commit are
    /// applied to a partition's records by one unit of work at a time, in offset order.
    /// The default, for a backend with one unit of work at a time, takes nothing.
    fn lock_composition(
        &self,
        _cx: &mut Self::Cx,
        _partition: u64,
    ) -> impl Future<Output = Result<(), ProjectionError>> + Send {
        async { Ok(()) }
    }

    /// Reads a committed record back, for the composition of records another unit of
    /// work appended. The default, for a backend that never defers, has none to read.
    fn read_record(
        &self,
        _cx: &mut Self::Cx,
        _partition: u64,
        _offset: u64,
    ) -> impl Future<Output = Result<Stored, ProjectionError>> + Send {
        async { Ok(Stored::End) }
    }

    /// Queues work for the worker.
    fn queue(
        &self,
        cx: &mut Self::Cx,
        work: &[Work],
    ) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// The tenants with work waiting for a consumer that has failed fewer than
    /// `max_attempts` times, or that is stalled and due, the tenant with the oldest item
    /// first.
    fn tenants_waiting(
        &self,
        cx: &mut Self::Cx,
        consumer: &str,
        max_attempts: u32,
    ) -> impl Future<Output = Result<Vec<String>, ProjectionError>> + Send;

    /// Takes the right to apply a tenant's work for a consumer, for the rest of this
    /// unit of work; `false` when another worker holds it, in which case the caller
    /// moves on rather than waits.
    fn lock_tenant(
        &self,
        cx: &mut Self::Cx,
        consumer: &str,
        tenant: &str,
    ) -> impl Future<Output = Result<bool, ProjectionError>> + Send;

    /// Leases up to `limit` of a tenant's items for a consumer, oldest first, leaving
    /// out those that have failed `max_attempts` times. The items stay queued, and
    /// invisible to other workers, until [`Backend::finish`] or the unit of work ends.
    fn claim(
        &self,
        cx: &mut Self::Cx,
        consumer: &str,
        tenant: &str,
        limit: usize,
        max_attempts: u32,
    ) -> impl Future<Output = Result<Vec<Queued>, ProjectionError>> + Send;

    /// Leases the stalled items of one key of a tenant's for a consumer: items that have
    /// failed `max_attempts` times and that the backend may not give up, since readers
    /// depend on what they are to change. The key is one that is due, by an interval that
    /// grows with its attempts to a bound; none where none is. A backend whose items may
    /// all be given up leases nothing here. It has no default, so that a backend over
    /// another says which it is.
    fn claim_stalled(
        &self,
        cx: &mut Self::Cx,
        consumer: &str,
        tenant: &str,
        max_attempts: u32,
    ) -> impl Future<Output = Result<Vec<Queued>, ProjectionError>> + Send;

    /// Removes applied items, in the unit of work that applied them.
    fn finish(
        &self,
        cx: &mut Self::Cx,
        ids: &[u64],
    ) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// Records a failed attempt on items, with the error, after the unit of work that
    /// failed has been rolled back.
    fn fail(
        &self,
        cx: &mut Self::Cx,
        ids: &[u64],
        error: &str,
    ) -> impl Future<Output = Result<(), ProjectionError>> + Send;

    /// What waits in every queue, by consumer and tenant.
    fn queue_lag(
        &self,
        cx: &mut Self::Cx,
        max_attempts: u32,
    ) -> impl Future<Output = Result<Vec<QueueLag>, ProjectionError>> + Send;
}
