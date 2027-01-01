//! The `LogStore` contract (0005 §4.2; 0013 §1; 01 §1.3): `create_partition`, `partitions`,
//! `head`, `append`, `append_slot`, `read`, `scan`, `erase_parts` and `compact`, over
//! partitions of gapless offsets.
//!
//! The store owns the header fields it alone can fill — the partition, the offset and
//! the body commitment — and takes the rest from a [`Draft`]: the time, the payload
//! type, the key and the global IDs, which the appending layer assigns in the same
//! transaction (0015 §2). The time is the one a store may change: it dates no record before
//! one it already holds, in whichever partition (0013 A136), so what a writer goes on to
//! say of its record's time it takes from [`Appended`] or the record.
//! Offsets are never reused: an erased record keeps its header,
//! and a compacted one leaves a hole that keeps only its Merkle leaf, which `read`
//! reports as [`Slot::Compacted`], so the tree over every offset still folds.
//!
//! The backends are the [`SegmentStore`](crate::segments::SegmentStore) file backend here
//! and `scatter-log-postgres`; [`MemoryStore`](crate::memory::MemoryStore) backs tests and is
//! never an instance's store (01 §1.2). All three pass [`conformance`](crate::conformance).

use std::fmt;
use std::future::Future;
use std::ops::Range;

use crate::body::{ATTESTATION, Body, BodyError, COMMENT, CONTENT, Part};
use crate::cbor::NULL;
use crate::hash::Hash;
use crate::header::{FORMAT_VERSION, Header, HeaderError};
use crate::record::{Record, RecordError};
use crate::tree::Segments;

/// What a store is asked to append: everything in a header but what the store fills in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The time asked for as header field 3, microseconds since the epoch: the writer's
    /// clock. The record may be dated otherwise ([`LogStore::append`]).
    pub appended_at: u64,
    /// Header field 4.
    pub payload_type: String,
    /// Header field 5.
    pub key: Option<String>,
    /// Header field 7.
    pub revid: Option<u64>,
    /// Header field 8.
    pub logid: Option<u64>,
    /// Header field 9.
    pub page_id: Option<u64>,
    /// The body, whose commitment becomes header field 6.
    pub body: Body,
}

impl Draft {
    /// The same draft, dated `at`: the time a store gave its record.
    #[must_use]
    pub fn dated(self, at: u64) -> Self {
        Self {
            appended_at: at,
            ..self
        }
    }

    /// The record this draft becomes at `offset` of `partition`.
    #[must_use]
    pub fn seal(self, partition: u64, offset: u64) -> Record {
        let header = Header {
            version: FORMAT_VERSION,
            partition,
            offset,
            appended_at: self.appended_at,
            payload_type: self.payload_type,
            key: self.key,
            commitment: [0; 32],
            revid: self.revid,
            logid: self.logid,
            page_id: self.page_id,
        };
        Record::seal(header, self.body)
    }

    /// [`Self::seal`] with the body's commitment computed beforehand: a bootstrap writer
    /// hashes bodies on worker threads and assigns offsets in order afterwards, so the
    /// coordinator does not hash each body a second time (0013 §9). `commitment` must be
    /// `self.body.commitment()`, which debug builds check.
    #[must_use]
    pub fn seal_committed(self, partition: u64, offset: u64, commitment: Hash) -> Record {
        debug_assert_eq!(commitment, self.body.commitment(), "a stale commitment");
        let header = Header {
            version: FORMAT_VERSION,
            partition,
            offset,
            appended_at: self.appended_at,
            payload_type: self.payload_type,
            key: self.key,
            commitment,
            revid: self.revid,
            logid: self.logid,
            page_id: self.page_id,
        };
        Record::committed(header, self.body)
    }
}

/// What `append` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    /// The offset the record took.
    pub offset: u64,
    /// The time the record took, header field 3; `None` for a restored slot whose record
    /// was compacted away.
    pub appended_at: Option<u64>,
    /// The record's Merkle leaf.
    pub leaf: Hash,
    /// The tree head after the append.
    pub root: Hash,
}

/// The state of a partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The number of offsets assigned: the next offset.
    pub size: u64,
    /// The RFC 6962 tree head over the headers.
    pub root: Hash,
    /// The segment layout.
    pub segments: Segments,
}

/// Checks that a new record may be appended: that no text of it holds U+0000, in its
/// payload type, its key or any part of its body (01 §3.5). Every store asks before it
/// writes, whoever the writer is. A restored slot is not asked about: what a log holds
/// already is read past it ([`crate::body::Part::value`]).
pub fn check_appendable(
    payload_type: &str,
    key: Option<&str>,
    body: &Body,
) -> Result<(), StoreError> {
    let found = if payload_type.contains(NULL) {
        Some("payload type")
    } else if key.is_some_and(|k| k.contains(NULL)) {
        Some("key")
    } else {
        let held = |p: &Part| p.bytes().is_some_and(crate::cbor::holds_null);
        body.parts().iter().position(held).map(|i| match i {
            CONTENT => "content",
            COMMENT => "comment",
            ATTESTATION => "attestation",
            _ => "text",
        })
    };
    found.map_or(Ok(()), |place| Err(StoreError::NullCharacter(place)))
}

/// Checks that a slot may be restored at `offset` of `partition`.
pub fn check_restorable(slot: &Slot, partition: u64, offset: u64) -> Result<(), StoreError> {
    if let Slot::Record(r) = slot {
        let h = r.header();
        if h.partition != partition || h.offset != offset {
            return Err(StoreError::NotNext {
                partition,
                offset,
                found_partition: h.partition,
                found_offset: h.offset,
            });
        }
        r.body().verify(&h.commitment)?;
    }
    Ok(())
}

/// What is at an offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    /// A record, possibly with erased parts.
    Record(Record),
    /// An offset with no record, whose leaf remains; it is never reused. Compaction leaves
    /// one, in a partition whose history is `latest`. Where the history is `full` nothing
    /// is compacted, and the record was lost ([`Lost`]); the store itself does not say
    /// which it was.
    Compacted {
        /// The Merkle leaf the record had.
        leaf: Hash,
    },
}

impl Slot {
    /// The record, if the slot holds one.
    #[must_use]
    pub fn record(&self) -> Option<&Record> {
        match self {
            Self::Record(r) => Some(r),
            Self::Compacted { .. } => None,
        }
    }

    /// The time the record was appended, if the slot holds one.
    #[must_use]
    pub fn appended_at(&self) -> Option<u64> {
        self.record().map(|r| r.header().appended_at)
    }

    /// The Merkle leaf, whether or not the record is still there.
    #[must_use]
    pub fn leaf(&self) -> Hash {
        match self {
            Self::Record(r) => r.leaf(),
            Self::Compacted { leaf } => *leaf,
        }
    }
}

/// The records lost from a partition: the offsets below its head that hold a leaf alone,
/// though its history is `full` and so nothing in it is ever compacted (01 §1.2, §8.3).
/// The leaves still fold to the head and to every checkpoint, so the tree does not show
/// the loss. A record lost from a partition whose history is `latest` cannot be told from
/// one compaction removed. Or the partition itself, gone whole with its leaves, which only
/// a record of another partition names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lost {
    /// The partition; `None` where it is gone whole and what names it does not give its ID.
    pub partition: Option<u64>,
    /// Whose it is, where that is known: `None` also for the instance's own.
    pub tenant: Option<String>,
    /// The graph name.
    pub name: String,
    /// The offsets, ascending, each run of them once: an emptied partition is one run. None
    /// where the partition is gone whole, so that how many records it held is not known.
    pub runs: Vec<Range<u64>>,
}

impl Lost {
    /// How many records are lost; 0 for a partition gone whole, which says nothing of them.
    #[must_use]
    pub fn records(&self) -> u64 {
        self.runs.iter().map(|r| r.end - r.start).sum()
    }

    /// Adds `offset`, which is past every offset in `runs`, to the runs.
    pub fn extend(runs: &mut Vec<Range<u64>>, offset: u64) {
        match runs.last_mut() {
            Some(run) if run.end == offset => run.end += 1,
            _ => runs.push(offset..offset + 1),
        }
    }

    /// What is lost from several partitions, in one text.
    #[must_use]
    pub fn list(lost: &[Self]) -> String {
        let named: Vec<String> = lost.iter().map(ToString::to_string).collect();
        named.join("; ")
    }
}

/// How many runs of lost offsets are named before the rest are counted.
pub const NAMED_RUNS: usize = 10;

impl fmt::Display for Lost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`", self.name)?;
        if let Some(tenant) = &self.tenant {
            write!(f, " of `{tenant}`")?;
        }
        if let Some(partition) = self.partition {
            write!(f, " ({partition:#018x})")?;
        }
        if self.runs.is_empty() {
            return f.write_str(" is gone, the whole partition");
        }
        let n = self.records();
        write!(
            f,
            " lacks {n} record{}, at offset{}",
            if n == 1 { "" } else { "s" },
            if n == 1 { " " } else { "s " }
        )?;
        for (i, run) in self.runs.iter().take(NAMED_RUNS).enumerate() {
            let comma = if i == 0 { "" } else { ", " };
            if run.end - run.start == 1 {
                write!(f, "{comma}{}", run.start)?;
            } else {
                write!(f, "{comma}{} to {}", run.start, run.end - 1)?;
            }
        }
        if self.runs.len() > NAMED_RUNS {
            write!(f, " and in {} more places", self.runs.len() - NAMED_RUNS)?;
        }
        Ok(())
    }
}

/// Why a store call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The partition does not exist in this store.
    #[error("partition {0} does not exist")]
    NoPartition(u64),
    /// The partition already exists.
    #[error("partition {0} already exists")]
    PartitionExists(u64),
    /// The offset is past the head.
    #[error("partition {partition} has no offset {offset}")]
    NoOffset {
        /// The partition.
        partition: u64,
        /// The offset asked for.
        offset: u64,
    },
    /// A restored record's header names another partition or offset.
    #[error(
        "partition {partition}: a restored record is for partition {found_partition} offset {found_offset}, not offset {offset}"
    )]
    NotNext {
        /// The partition.
        partition: u64,
        /// The next offset.
        offset: u64,
        /// What the header said.
        found_partition: u64,
        /// What the header said.
        found_offset: u64,
    },
    /// The offset was compacted, so there is nothing to erase.
    #[error("partition {partition} offset {offset} was compacted")]
    Compacted {
        /// The partition.
        partition: u64,
        /// The offset asked for.
        offset: u64,
    },
    /// A body operation failed.
    #[error(transparent)]
    Body(#[from] BodyError),
    /// Stored bytes are not a record.
    #[error(transparent)]
    Record(#[from] RecordError),
    /// Stored bytes are not a header.
    #[error(transparent)]
    Header(#[from] HeaderError),
    /// The backend's storage failed.
    #[error("storage: {0}")]
    Storage(String),
    /// Stored data is inconsistent: a gap, a wrong partition or offset in a header, a
    /// commitment that does not match.
    #[error("corrupt: {0}")]
    Corrupt(String),
    /// The caller's append policy refused the record: the backend wrote nothing.
    #[error("refused: {0}")]
    Refused(String),
    /// A new record's text holds U+0000, which no record may (01 §3.5): the backend wrote
    /// nothing. Names where: the record's key, its content, its comment.
    #[error("refused: the record's {0} holds the null character (U+0000), which no record may")]
    NullCharacter(&'static str),
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

/// An append-only log of partitions.
///
/// The methods are asynchronous so that a backend can run them inside a transaction the
/// caller holds on an async driver (0013 §7: an interactive write appends and applies
/// projections in one transaction). The trait needs no runtime: a synchronous caller
/// drives a call to completion with any executor, and the file backend does plain
/// synchronous I/O inside its futures (0005 rule 2). Every future is `Send` and a store
/// is `Sync`, so one can be shared by the handlers of a multi-threaded server.
pub trait LogStore: Send + Sync {
    /// Creates an empty partition with the given segment layout.
    fn create_partition(
        &mut self,
        partition: u64,
        segments: Segments,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// The partitions this store holds, ascending.
    fn partitions(&self) -> impl Future<Output = Result<Vec<u64>, StoreError>> + Send;

    /// The partition's size, root and layout.
    fn head(&self, partition: u64) -> impl Future<Output = Result<Head, StoreError>> + Send;

    /// Appends a record at the next offset, at the time the draft asks for or a later one:
    /// a record is never dated before one the store already holds, in this partition or
    /// another, so that the order of the times is an order the records could have been
    /// written in (01 §1.3; 0013 A136). A store with a clock of its own also dates no record
    /// after it, but for what the records it holds demand.
    fn append(
        &mut self,
        partition: u64,
        draft: Draft,
    ) -> impl Future<Output = Result<Appended, StoreError>> + Send;

    /// Restores an existing slot at the next offset, as when loading an export bundle
    /// or replicating: a record keeps its own header, which must name this partition
    /// and the next offset; a compacted slot keeps its leaf. It keeps its time too, whatever
    /// the store holds, and what is appended after it is not dated before it.
    fn append_slot(
        &mut self,
        partition: u64,
        slot: Slot,
    ) -> impl Future<Output = Result<Appended, StoreError>> + Send;

    /// The slot at an offset.
    fn read(
        &self,
        partition: u64,
        offset: u64,
    ) -> impl Future<Output = Result<Slot, StoreError>> + Send;

    /// Up to `limit` records from `from`, with their offsets, in order. Compacted
    /// offsets are skipped; the scan ends at the head.
    fn scan(
        &self,
        partition: u64,
        from: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<(u64, Record)>, StoreError>> + Send;

    /// Erases the named parts of the record at `offset`, keeping its leaves (0015 §1).
    /// Erasing an erased part is a no-op; an index past the body is an error.
    fn erase_parts(
        &mut self,
        partition: u64,
        offset: u64,
        parts: &[usize],
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Removes whole records, leaving holes that keep their leaves (0002 §2; 0013 §1;
    /// 0006 A14). Compacting a compacted offset is a no-op.
    fn compact(
        &mut self,
        partition: u64,
        offsets: &[u64],
    ) -> impl Future<Output = Result<(), StoreError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 01 §8.3 (0006 A82): what is lost is named by partition and by run, an emptied
    /// partition in one, and a long list is cut short and counted.
    #[test]
    fn the_lost_are_named_by_run() {
        let mut runs = Vec::new();
        for offset in (0..2_000_000).chain([3_000_000, 3_000_002, 3_000_003]) {
            Lost::extend(&mut runs, offset);
        }
        let mut lost = Lost {
            partition: Some(7),
            tenant: Some("wiki".into()),
            name: "actors".into(),
            runs,
        };
        assert_eq!(lost.records(), 2_000_003);
        assert_eq!(
            lost.to_string(),
            "`actors` of `wiki` (0x0000000000000007) lacks 2000003 records, at offsets \
             0 to 1999999, 3000000, 3000002 to 3000003"
        );
        for n in 0..9 {
            Lost::extend(&mut lost.runs, 4_000_000 + 2 * n);
        }
        assert!(lost.to_string().ends_with(", 4000012 and in 2 more places"));
        let mut runs = Vec::new();
        Lost::extend(&mut runs, 4);
        let one = Lost {
            tenant: None,
            runs,
            ..lost
        };
        assert_eq!(
            Lost::list(&[one.clone(), one]),
            "`actors` (0x0000000000000007) lacks 1 record, at offset 4; \
             `actors` (0x0000000000000007) lacks 1 record, at offset 4"
        );
        let gone = |partition| Lost {
            partition,
            tenant: Some("wiki".into()),
            name: "config".into(),
            runs: Vec::new(),
        };
        assert_eq!(gone(Some(7)).records(), 0);
        assert_eq!(
            Lost::list(&[gone(Some(7)), gone(None)]),
            "`config` of `wiki` (0x0000000000000007) is gone, the whole partition; \
             `config` of `wiki` is gone, the whole partition"
        );
    }
}
