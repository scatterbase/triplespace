//! `verify` (0006 §9.3), levels 1 and 2, over a `LogStore` and its checkpoints.
//!
//! **Level 1, structure:** gapless offsets whose headers name their partition and
//! offset; the tree head over every leaf; the root at every checkpoint, each
//! checkpoint's origin and signature against the key chain, and consistency between
//! successive checkpoints; segment manifests against their segments' own trees; for a
//! `config` partition, the key chain itself; and no record lost.
//!
//! **A lost record** (01 §8.3; 0006 A82). An offset may hold a leaf alone, since compaction
//! keeps the leaf of what it removes, and every root and checkpoint still verifies over it.
//! Only a partition whose history is `latest` is ever compacted, so in one whose history is
//! `full` such an offset is a record that was lost, unless the bundle lists it as withheld.
//! In a `latest` partition the two look alike, and a lost record there does not show; where
//! the policy is not known ([`Verify::history`]) neither can be told, and the offsets are
//! counted ([`Report::unjudged`]).
//!
//! **Level 2, bodies:** every present part against the commitment; every erased part
//! against an `erase` record after it in the same partition (0015 §1); every client
//! signature against the key its actor held when the record was appended, as the caller's
//! reading of the key records gives it (01 §2.4); every instance attestation against the
//! key current then, and the authority it cites against that record's leaf, where the
//! store holds the record or an extract proves it (0040 §8; 01 §8.5).
//!
//! **An `erase` record without its targets.** An export never holds why an `erase` record
//! erased: where that is a part of its own, only that part is withheld, and the record
//! still names what it erased; where it stands in the content, the content is withheld, the
//! targets with it. Such a record is *opaque*. That it is an `erase` record, where it
//! stands and the page it is about are in its header, which the tree covers, so it may
//! account for an erased part before it, of that page where its header names one, and for
//! nothing else. What only an opaque record can account for is counted
//! ([`Report::unaccounted`]), not passed over (01 §8.3; 0006 A81).
//!
//! Level 3, projections, belongs to the crate that owns them.
//!
//! Verification collects problems rather than stopping at the first, so a report says
//! everything that is wrong with a partition.

use std::collections::{BTreeMap, BTreeSet};

use scatter_log::body::CONTENT;
use scatter_log::cbor::Value;
use scatter_log::hash::{Hash, hex};
use scatter_log::record::Record;
use scatter_log::registry::{History, KeyId};
use scatter_log::store::{LogStore, Slot, StoreError};
use scatter_log::tree::{Frontier, root_of};

use crate::attest::{AttestError, Attestation, Authority};
use crate::checkpoint::segment_origin;
use crate::checkpoints::{CheckpointStore, CheckpointStoreError};
use crate::keys::{ChainError, KeyChain};

/// The payload type of erasure records.
pub const PAYLOAD_ERASE: &str = "scatter:v0/erase";

/// How deep to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Headers, the tree, checkpoints and the key chain.
    Structure,
    /// Also bodies, erasures and signatures.
    Bodies,
}

/// The key a client signature names, as [`verify`] asks for it (01 §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyAsked<'a> {
    /// The partition of the signed record, whose tenant's keys count.
    pub partition: u64,
    /// The actor the record's attestation names.
    pub actor: &'a str,
    /// The key ID the signature names, as text: the record's own, which whoever answers
    /// parses into a `KeyId` before any lookup (22 §1.2 rule 14).
    pub key: &'a str,
    /// When the record was appended, microseconds since the epoch.
    pub at: u64,
}

/// What the key records say of a [`KeyAsked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAnswer {
    /// The actor could sign with it then: its public key.
    Key([u8; 32]),
    /// The key records at hand do not include it, so the signature cannot be checked: not
    /// a problem, but counted ([`Report::unchecked`]).
    NotIncluded,
    /// The actor could not sign with it then, for this reason.
    Refused(String),
}

/// What an actor could sign with, by the tenant's key records.
pub type KeyLookup<'a> = &'a dyn Fn(KeyAsked<'_>) -> KeyAnswer;
/// The records an extract carries from partitions the store lacks (01 §8.5), by partition
/// and offset: each one's leaf, or why its proof does not hold.
pub type Extract = BTreeMap<(u64, u64), Result<Hash, String>>;
/// A lookup of a payload type's part names beyond the three core parts.
pub type PartNames<'a> = &'a dyn Fn(&str) -> Vec<String>;

/// What `verify` needs besides the stores.
pub struct Verify<'a> {
    /// The partition.
    pub partition: u64,
    /// The checkpoint origin line of the partition.
    pub origin: &'a str,
    /// The key chain the partition is signed under: the tenant's own for a tenant's
    /// partition, wherever its `config` can be read, else the instance's (01 §8.3).
    pub chain: &'a KeyChain,
    /// The instance's own chain, for a tenant's `config` partition that is checked beside
    /// it: the tenant's chain must be a copy of it ([`KeyChain::is_copy_of`]).
    pub instance_chain: Option<&'a KeyChain>,
    /// How deep to go.
    pub level: Level,
    /// What actors could sign with, for client signatures; with `None`, client signatures
    /// are not checked, and counted as such.
    pub actor_keys: Option<KeyLookup<'a>>,
    /// What stands for the partitions the store lacks, for the authorities that instance
    /// attestations cite (01 §8.5). One that neither holds is counted as not included.
    pub extract: Option<&'a Extract>,
    /// The part names of a payload type beyond the three core parts, by index from 3,
    /// so that an `erase` record naming a type's extra part can be matched. With `None`,
    /// only `content`, `comment` and `attestation` are known.
    pub part_names: Option<PartNames<'a>>,
    /// Whether this is a `config` partition, whose key chain is rebuilt and checked.
    pub is_config: bool,
    /// What the bundle withheld from this partition on purpose (0006 A30): by offset, the
    /// parts left out, or `None` for a record written as its leaf alone. A listed part is
    /// accounted for, as an erased part is by an `erase` record; anything missing that is
    /// not listed is still a problem. `None` where nothing may be withheld: a log itself,
    /// and a bundle of any scope but an export.
    pub withheld: Option<&'a std::collections::BTreeMap<u64, Option<Vec<usize>>>>,
    /// The partition's history policy (01 §1.2), `None` where it is not known. One that is
    /// `full` is never compacted, so an offset that holds a leaf alone is a lost record. One
    /// that is `latest` is compacted by key (01 §6): a record there that carries a key and a
    /// revision ID and has lost every part is one compaction kept for its ID, and needs no
    /// `erase` record.
    pub history: Option<History>,
}

/// One thing wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Problem {
    /// The store could not read an offset below its head.
    Unreadable {
        /// The offset.
        offset: u64,
        /// What the store said.
        error: String,
    },
    /// A header names another partition or offset.
    Header {
        /// The offset read.
        offset: u64,
        /// What the header said.
        found: (u64, u64),
    },
    /// The store's head root is not the fold of its leaves.
    HeadRoot {
        /// The store's root.
        stored: String,
        /// The fold.
        computed: String,
    },
    /// A checkpoint's size is past the head.
    CheckpointSize {
        /// The size.
        size: u64,
    },
    /// A checkpoint's origin or signature is wrong.
    Checkpoint {
        /// The size.
        size: u64,
        /// Why.
        error: String,
    },
    /// A checkpoint's root is not the tree head at its size.
    CheckpointRoot {
        /// The size.
        size: u64,
    },
    /// Two successive checkpoints are not consistent.
    Consistency {
        /// The smaller size.
        from: u64,
        /// The larger.
        to: u64,
    },
    /// A segment manifest's origin, size, root or signature is wrong.
    Manifest {
        /// The segment.
        segment: u64,
        /// Why.
        error: String,
    },
    /// The key chain does not verify.
    Chain(ChainError),
    /// A body does not match its header's commitment.
    Commitment {
        /// The offset.
        offset: u64,
    },
    /// An erased part has no `erase` record accounting for it, nor an opaque one after it
    /// that may ([`Report::opaque`]).
    Erasure {
        /// The offset.
        offset: u64,
        /// The part index.
        part: usize,
    },
    /// An `erase` record's content is not readable, and the bundle does not list it as
    /// withheld.
    EraseRecord {
        /// Its offset.
        offset: u64,
    },
    /// The bundle lists records of this partition as withheld, and its scope withholds
    /// nothing: only an export does (0103 §1; 0006 A81). The list accounts for nothing.
    WithheldList {
        /// How many records it lists.
        records: usize,
    },
    /// Records are lost: these offsets hold a leaf alone, in a partition whose history is
    /// `full`, and the bundle does not list them as withheld (01 §8.3; 0006 A82).
    Lost {
        /// The first offset of the run.
        first: u64,
        /// The last.
        last: u64,
    },
    /// What the signed `graph:` record that made the partition says of it, and what another
    /// such record or `bundle.cbor`, which nothing signs, says, differ: its name, whose it
    /// is or its policies, which are fixed when it is created (01 §8.1; 0006 A83).
    Registration {
        /// What the first `graph:` record says.
        signed: String,
        /// What the other statement says.
        stated: String,
    },
    /// The bundle, a backup, lacks a partition that this one, a `config`, registers
    /// (01 §8.3; 0006 A83).
    Missing {
        /// The partition.
        partition: u64,
        /// The graph name.
        name: String,
    },
    /// A signature is wrong, or by an unknown key.
    Signature {
        /// The offset.
        offset: u64,
        /// Why.
        error: AttestError,
    },
    /// A client signature is by a key its actor could not sign with when the record was
    /// appended: another actor's, not registered, expired or revoked (01 §2.4).
    SigningKey {
        /// The offset.
        offset: u64,
        /// The key ID used.
        key: String,
        /// Why.
        reason: String,
    },
    /// The authority an instance attestation cites is not the record at the place it names,
    /// or no record at all (0040 §8).
    Authority {
        /// The offset of the record that cites it.
        offset: u64,
        /// Why.
        reason: String,
    },
    /// An instance attestation is signed by a key that was not current at the time.
    StaleInstanceKey {
        /// The offset.
        offset: u64,
        /// The key ID used.
        key: String,
    },
    /// A founding attestation (0015 A52) on a record other than offset 0.
    MisplacedFounding {
        /// The offset.
        offset: u64,
    },
    /// Offset 0 of a `config` partition is not its founding record (0015 A52; REVIEW
    /// G22): a `key:` record under a founding attestation, with no authority on the
    /// instance's, and on a tenant's the instance's founding record, `(instance config, 0)`.
    NotFounded {
        /// What is wrong.
        reason: String,
    },
    /// The checkpoint store failed.
    Checkpoints(String),
}

/// What `verify` found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    /// The partition.
    pub partition: u64,
    /// The head size.
    pub size: u64,
    /// Records present.
    pub records: u64,
    /// Offsets that hold a leaf alone and are not listed as withheld: compacted, or lost.
    pub compacted: u64,
    /// Those of `compacted` that are lost records, each in a [`Problem::Lost`].
    pub lost: u64,
    /// Those of `compacted` of which it is not known whether they were compacted or lost,
    /// since the partition's history policy is not ([`Verify::history`]). Not a problem;
    /// reported so that a skipped check is never silent.
    pub unjudged: u64,
    /// Records with at least one erased part, but for those counted in `claims`.
    pub erased: u64,
    /// Records of a compacted partition kept with every part erased and no `erase` record,
    /// for the revision ID in their header (01 §6, §8.3). Not a problem: compaction may
    /// drop such a record whole, and says no more when it keeps its ID.
    pub claims: u64,
    /// Records the bundle withheld in whole or in part, as its withheld list says.
    pub withheld: u64,
    /// `erase` records whose content the bundle withheld, so that what they erased cannot
    /// be read (01 §8.3). Not a problem; counted among `withheld` too.
    pub opaque: u64,
    /// Erased parts that no `erase` record accounts for but one of those counted in
    /// `opaque`, which may have erased them. Not a problem, but not matched either; zero
    /// where `opaque` is.
    pub unaccounted: u64,
    /// Checkpoints checked.
    pub checkpoints: usize,
    /// Manifests checked.
    pub manifests: usize,
    /// Signatures that verified.
    pub signatures: u64,
    /// Client signatures present but not checked, for want of the actor's key: every one
    /// when no actor keys are given (01 §2.4, §8.3). Not a problem; reported so that a
    /// skipped check is never silent.
    pub unchecked: u64,
    /// Attestations whose cited authority is the record at the place they name.
    pub authorities: u64,
    /// Attestations that cite an authority neither the store nor the extract includes, so
    /// that the citation is not checked: a warning, not a problem (0040 §8).
    pub not_included: u64,
    /// Everything wrong.
    pub problems: Vec<Problem>,
}

impl Report {
    /// Whether nothing was wrong.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.problems.is_empty()
    }
}

/// A record with erased parts, for [`check_erasures`].
struct ErasedRecord {
    offset: u64,
    payload_type: String,
    key: Option<String>,
    page_id: Option<u64>,
    /// The parts that are erased and not withheld.
    parts: Vec<usize>,
    /// Whether it can be one compaction kept for its revision ID ([`Verify::history`]).
    claim: bool,
}

/// Which parts an `erase` record covers, by offset or by key.
struct Erasure {
    at: u64,
    offsets: Vec<u64>,
    key: Option<String>,
    parts: Option<Vec<String>>,
}

/// An `erase` record whose content the bundle withheld: what its header still says of what
/// it erased.
struct Opaque {
    at: u64,
    /// The page all its targets are of, where it was one of a page or a thread by subject
    /// (0006 A39); `None` for one that names records by offset or an entity by its key.
    page_id: Option<u64>,
}

fn erasure_of(record: &Record) -> Option<Erasure> {
    let content = record.body().content().value().ok()??;
    let targets = content.get("targets")?;
    let offsets = targets
        .get("offsets")
        .and_then(|o| match o {
            Value::Array(a) => Some(a.iter().filter_map(Value::as_u64).collect()),
            _ => None,
        })
        .unwrap_or_default();
    let key = targets
        .get("key")
        .and_then(Value::as_text)
        .map(str::to_owned);
    let parts = content.get("parts").and_then(|p| match p {
        Value::Array(a) => Some(
            a.iter()
                .filter_map(Value::as_text)
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    });
    Some(Erasure {
        at: record.header().offset,
        offsets,
        key,
        parts,
    })
}

/// Verifies one partition.
#[allow(clippy::too_many_lines)]
pub async fn verify<S: LogStore, C: CheckpointStore>(
    store: &S,
    checkpoints: &C,
    what: &Verify<'_>,
) -> Report {
    let partition = what.partition;
    let mut report = Report {
        partition,
        ..Report::default()
    };
    let head = match store.head(partition).await {
        Ok(h) => h,
        Err(e) => {
            report.problems.push(Problem::Unreadable {
                offset: 0,
                error: e.to_string(),
            });
            return report;
        }
    };
    report.size = head.size;

    // Pass over every offset: headers, leaves, and what level 2 needs.
    let mut leaves: Vec<Hash> = Vec::with_capacity(usize::try_from(head.size).unwrap_or(0));
    let mut frontier = Frontier::new();
    let mut key_records: Vec<Record> = Vec::new();
    let mut erasures: Vec<Erasure> = Vec::new();
    let mut opaque: Vec<Opaque> = Vec::new();
    let mut erased_parts: Vec<ErasedRecord> = Vec::new();
    let mut authorities = Authorities::default();
    for offset in 0..head.size {
        let slot = match store.read(partition, offset).await {
            Ok(s) => s,
            Err(e) => {
                report.problems.push(Problem::Unreadable {
                    offset,
                    error: e.to_string(),
                });
                continue;
            }
        };
        let leaf = slot.leaf();
        leaves.push(leaf);
        frontier.push_leaf(leaf);
        let listed = what.withheld.and_then(|w| w.get(&offset));
        let Slot::Record(record) = slot else {
            if matches!(listed, Some(None)) {
                report.withheld += 1;
                continue;
            }
            report.compacted += 1;
            match what.history {
                Some(History::Latest) => {}
                None => report.unjudged += 1,
                Some(History::Full) => {
                    report.lost += 1;
                    match report.problems.last_mut() {
                        Some(Problem::Lost { last, .. }) if *last + 1 == offset => *last = offset,
                        _ => report.problems.push(Problem::Lost {
                            first: offset,
                            last: offset,
                        }),
                    }
                }
            }
            continue;
        };
        report.records += 1;
        let h = record.header();
        if h.partition != partition || h.offset != offset {
            report.problems.push(Problem::Header {
                offset,
                found: (h.partition, h.offset),
            });
        }
        if what.is_config && KeyChain::is_key_record(&record) {
            key_records.push(record.clone());
        }
        if what.level < Level::Bodies {
            continue;
        }
        if record.body().verify(&h.commitment).is_err() {
            report.problems.push(Problem::Commitment { offset });
        }
        let withheld_parts: &[usize] = listed.and_then(Option::as_deref).unwrap_or(&[]);
        if !withheld_parts.is_empty() {
            report.withheld += 1;
        }
        let erased: Vec<usize> = record
            .body()
            .parts()
            .iter()
            .enumerate()
            .filter(|(i, p)| p.is_erased() && !withheld_parts.contains(i))
            .map(|(i, _)| i)
            .collect();
        if !erased.is_empty() {
            erased_parts.push(ErasedRecord {
                offset,
                payload_type: h.payload_type.clone(),
                key: h.key.clone(),
                page_id: h.page_id,
                claim: what.history == Some(History::Latest)
                    && h.key.is_some()
                    && h.revid.is_some()
                    && erased.len() == record.body().parts().len(),
                parts: erased,
            });
        }
        if h.payload_type == PAYLOAD_ERASE {
            match erasure_of(&record) {
                Some(e) => erasures.push(e),
                None if withheld_parts.contains(&CONTENT)
                    && record.body().content().is_erased() =>
                {
                    report.opaque += 1;
                    opaque.push(Opaque {
                        at: offset,
                        page_id: h.page_id,
                    });
                }
                None => report.problems.push(Problem::EraseRecord { offset }),
            }
        }
        check_signature(&record, what, &mut report);
        match Authority::cited(&record) {
            Ok(None) => {}
            Ok(Some(cited)) => match authorities.find(store, what.extract, &cited).await {
                Found::Leaf(leaf) if leaf == cited.leaf => report.authorities += 1,
                Found::Leaf(_) => report.problems.push(Problem::Authority {
                    offset,
                    reason: format!(
                        "the record at {:#018x}/{} is not the one it cites",
                        cited.partition, cited.offset
                    ),
                }),
                Found::NotIncluded => report.not_included += 1,
                Found::Wrong(reason) => {
                    report.problems.push(Problem::Authority { offset, reason });
                }
            },
            Err(e) => report.problems.push(Problem::Authority {
                offset,
                reason: e.to_string(),
            }),
        }
    }

    if frontier.root() != head.root {
        report.problems.push(Problem::HeadRoot {
            stored: hex(&head.root),
            computed: hex(&frontier.root()),
        });
    }

    check_checkpoints(checkpoints, what, &leaves, &mut report).await;
    check_manifests(store, checkpoints, what, &leaves, &mut report).await;

    if what.is_config {
        let own = KeyChain::from_records(&key_records);
        let copied = own.and_then(|own| match what.instance_chain {
            Some(instance) => own.is_copy_of(instance),
            None => Ok(()),
        });
        if let Err(e) = copied {
            report.problems.push(Problem::Chain(e));
        }
    }

    if what.level >= Level::Bodies {
        check_erasures(what, &erased_parts, &erasures, &opaque, &mut report);
    }
    report
}

async fn check_checkpoints<C: CheckpointStore>(
    checkpoints: &C,
    what: &Verify<'_>,
    leaves: &[Hash],
    report: &mut Report,
) {
    let list = match checkpoints.list(what.partition).await {
        Ok(l) => l,
        Err(e) => {
            report.problems.push(Problem::Checkpoints(e.to_string()));
            return;
        }
    };
    let verifiers = what.chain.verifiers(what.origin);
    // The tree is folded once, past every checkpoint in turn: a partition that is written
    // for years holds hundreds of thousands (0006 A34), too many to fold it afresh for each.
    let mut tree = Frontier::new();
    // The size of the checkpoint before, and whether its root is this log's.
    let mut previous: Option<(u64, bool)> = None;
    for cp in &list {
        report.checkpoints += 1;
        let size = cp.checkpoint.size;
        if let Err(e) = cp.verify(what.origin, &verifiers) {
            report.problems.push(Problem::Checkpoint {
                size,
                error: e.to_string(),
            });
        }
        let Ok(n) = usize::try_from(size) else {
            report.problems.push(Problem::CheckpointSize { size });
            continue;
        };
        if n > leaves.len() {
            report.problems.push(Problem::CheckpointSize { size });
            continue;
        }
        // The store lists them by ascending size.
        if tree.size() > size {
            tree = Frontier::new();
        }
        let folded = usize::try_from(tree.size()).unwrap_or(n);
        for leaf in &leaves[folded..n] {
            tree.push_leaf(*leaf);
        }
        let ours = tree.root() == cp.checkpoint.root;
        if !ours {
            report.problems.push(Problem::CheckpointRoot { size });
        }
        // Two checkpoints that are both this log's are consistent, since the first tree's
        // leaves are the second's first ones; where either is not, no proof from these
        // leaves joins them.
        if let Some((from, was_ours)) = previous
            && from > 0
            && from < size
            && !(was_ours && ours)
        {
            report
                .problems
                .push(Problem::Consistency { from, to: size });
        }
        previous = Some((size, ours));
    }
}

async fn check_manifests<S: LogStore, C: CheckpointStore>(
    store: &S,
    checkpoints: &C,
    what: &Verify<'_>,
    leaves: &[Hash],
    report: &mut Report,
) {
    let Ok(head) = store.head(what.partition).await else {
        return;
    };
    let manifests = match checkpoints.manifests(what.partition).await {
        Ok(m) => m,
        Err(e) => {
            report.problems.push(Problem::Checkpoints(e.to_string()));
            return;
        }
    };
    for (n, m) in &manifests {
        report.manifests += 1;
        let origin = segment_origin(what.origin, *n);
        let problem = |error: String| Problem::Manifest { segment: *n, error };
        if let Err(e) = m.verify(&origin, &what.chain.verifiers(&origin)) {
            report.problems.push(problem(e.to_string()));
            continue;
        }
        if !head.segments.is_full(*n, head.size) {
            report
                .problems
                .push(problem("the segment is not sealed".into()));
            continue;
        }
        let range = head.segments.range(*n);
        let (Ok(start), Ok(end)) = (usize::try_from(range.start), usize::try_from(range.end))
        else {
            report.problems.push(problem("segment out of range".into()));
            continue;
        };
        if end > leaves.len() {
            report
                .problems
                .push(problem("segment past the leaves read".into()));
            continue;
        }
        if m.checkpoint.size != head.segments.len()
            || root_of(&leaves[start..end]) != m.checkpoint.root
        {
            report
                .problems
                .push(problem("size or root does not match the segment".into()));
        }
    }
}

/// What stands where an attestation says its authority does.
#[derive(Debug, Clone)]
enum Found {
    Leaf(Hash),
    NotIncluded,
    Wrong(String),
}

/// The authorities looked up so far: a job's writes all cite the one record.
#[derive(Debug, Default)]
struct Authorities(BTreeMap<(u64, u64), Found>);

impl Authorities {
    /// The record at the place `cited` names, in the store where it holds the partition,
    /// else in the extract (0040 §8; 01 §8.5).
    async fn find<S: LogStore>(
        &mut self,
        store: &S,
        extract: Option<&Extract>,
        cited: &Authority,
    ) -> Found {
        let at = (cited.partition, cited.offset);
        if let Some(found) = self.0.get(&at) {
            return found.clone();
        }
        let place = format!("{:#018x}/{}", at.0, at.1);
        let found = match store.head(at.0).await {
            Ok(head) if at.1 >= head.size => {
                Found::Wrong(format!("no record stands at {place}, which it cites"))
            }
            Ok(_) => match store.read(at.0, at.1).await {
                Ok(slot) => Found::Leaf(slot.leaf()),
                Err(e) => Found::Wrong(format!("reading {place}, which it cites: {e}")),
            },
            Err(StoreError::NoPartition(_)) => match extract.and_then(|x| x.get(&at)) {
                Some(Ok(leaf)) => Found::Leaf(*leaf),
                Some(Err(why)) => Found::Wrong(format!("{place}, which it cites: {why}")),
                None => Found::NotIncluded,
            },
            Err(e) => Found::Wrong(format!("reading {place}, which it cites: {e}")),
        };
        self.0.insert(at, found.clone());
        found
    }
}

/// Checks a client signature (01 §2.4): by a key its actor could sign with when the record
/// was appended, and over the content and comment beside it.
fn check_client(
    record: &Record,
    attestation: &Attestation,
    (actor, key): (&str, &str),
    what: &Verify<'_>,
    report: &mut Report,
) {
    let h = record.header();
    let answer = what.actor_keys.map_or(KeyAnswer::NotIncluded, |lookup| {
        lookup(KeyAsked {
            partition: what.partition,
            actor,
            key,
            at: h.appended_at,
        })
    });
    match answer {
        KeyAnswer::Key(public) => match attestation.verify(record, |_| Some(public)) {
            Ok(true) => report.signatures += 1,
            Ok(false) => {}
            Err(error) => report.problems.push(Problem::Signature {
                offset: h.offset,
                error,
            }),
        },
        KeyAnswer::NotIncluded => report.unchecked += 1,
        KeyAnswer::Refused(reason) => report.problems.push(Problem::SigningKey {
            offset: h.offset,
            key: key.to_string(),
            reason,
        }),
    }
}

fn check_signature(record: &Record, what: &Verify<'_>, report: &mut Report) {
    let offset = record.header().offset;
    let attestation = match Attestation::of(record) {
        Ok(a) => a,
        Err(error) => {
            report.problems.push(Problem::Signature { offset, error });
            return;
        }
    };
    if what.is_config && offset == 0 {
        check_founding(record, &attestation, what, report);
    }
    match &attestation {
        Attestation::Unsigned | Attestation::Unverifiable => {}
        Attestation::Client { actor, signature } => {
            check_client(record, &attestation, (actor, &signature.key), what, report);
        }
        Attestation::Founding { .. } => {
            if offset != 0 {
                report.problems.push(Problem::MisplacedFounding { offset });
            }
            match attestation.verify(record, |id| what.chain.lookup(id)) {
                Ok(true) => report.signatures += 1,
                Ok(false) => {}
                Err(error) => report.problems.push(Problem::Signature { offset, error }),
            }
        }
        Attestation::Instance { signature, .. } => {
            // A rotation is signed by the key it replaces, and a tenant's copy of it by the
            // same, however late it was made: the chain itself is what is checked of those
            // (0006 A54, A73).
            let rotation = what.is_config && KeyChain::is_key_record(record);
            if !rotation
                && !KeyId::parse(&signature.key)
                    .is_ok_and(|id| what.chain.signs_at(&id, record.header().appended_at))
            {
                report.problems.push(Problem::StaleInstanceKey {
                    offset,
                    key: signature.key.clone(),
                });
            }
            match attestation.verify(record, |id| what.chain.lookup(id)) {
                Ok(true) => report.signatures += 1,
                Ok(false) => {}
                Err(error) => report.problems.push(Problem::Signature { offset, error }),
            }
        }
    }
}

/// Offset 0 of a `config` partition is its founding record (0015 A52; 0006 A37): a `key:`
/// record under a founding attestation, which the key chain then checks is signed by the
/// key it registers; the instance's cites no authority, and a tenant's cites the instance's
/// founding record. The leaf it cites is checked as every authority's is.
fn check_founding(
    record: &Record,
    attestation: &Attestation,
    what: &Verify<'_>,
    report: &mut Report,
) {
    let mut bad = |reason: &str| {
        report.problems.push(Problem::NotFounded {
            reason: reason.into(),
        });
    };
    if !KeyChain::is_key_record(record) {
        return bad("it is not a `key:` record");
    }
    let Attestation::Founding { authority, .. } = attestation else {
        return bad("it is not under a founding attestation");
    };
    let instance = what.partition == scatter_log::header::CONFIG_PARTITION;
    match (instance, authority) {
        (true, None) => {}
        (true, Some(_)) => bad("the instance's founding record cites an authority"),
        (false, None) => bad("a tenant's founding record cites no authority"),
        (false, Some(bytes)) => {
            let cited = scatter_log::cbor::decode(bytes)
                .ok()
                .and_then(|v| Authority::from_value(&v).ok())
                .map(|a| (a.partition, a.offset));
            if cited != Some((scatter_log::header::CONFIG_PARTITION, 0)) {
                bad("a tenant's founding record must cite the instance's, `(instance config, 0)`");
            }
        }
    }
}

fn part_index(name: &str, payload_type: &str, what: &Verify<'_>) -> Option<usize> {
    match name {
        "content" => Some(0),
        "comment" => Some(1),
        "attestation" => Some(2),
        other => what.part_names.and_then(|f| {
            f(payload_type)
                .iter()
                .position(|n| n == other)
                .map(|i| i + 3)
        }),
    }
}

fn check_erasures(
    what: &Verify<'_>,
    erased_parts: &[ErasedRecord],
    erasures: &[Erasure],
    opaque: &[Opaque],
    report: &mut Report,
) {
    for ErasedRecord {
        offset,
        payload_type,
        key,
        page_id,
        parts,
        claim,
    } in erased_parts
    {
        // What the erase records covering this record account for; `None` is all parts.
        let mut covered: Option<BTreeSet<usize>> = Some(BTreeSet::new());
        for e in erasures {
            // Whatever it names was there to erase before it was written.
            let before = e.at > *offset;
            let by_offset = e.offsets.contains(offset);
            let by_key = key.as_deref().is_some_and(|k| e.key.as_deref() == Some(k));
            if !(before && (by_offset || by_key)) {
                continue;
            }
            match (&e.parts, &mut covered) {
                (None, _) => covered = None,
                (Some(names), Some(set)) => {
                    set.extend(
                        names
                            .iter()
                            .filter_map(|n| part_index(n, payload_type, what)),
                    );
                }
                (Some(_), None) => {}
            }
        }
        let missing: Vec<usize> = match covered {
            None => Vec::new(),
            Some(set) => parts.iter().copied().filter(|p| !set.contains(p)).collect(),
        };
        if *claim && !missing.is_empty() {
            report.claims += 1;
            continue;
        }
        report.erased += 1;
        let excused = opaque
            .iter()
            .any(|e| e.at > *offset && e.page_id.is_none_or(|page| *page_id == Some(page)));
        if excused {
            report.unaccounted += missing.len() as u64;
            continue;
        }
        for part in missing {
            report.problems.push(Problem::Erasure {
                offset: *offset,
                part,
            });
        }
    }
}

impl From<CheckpointStoreError> for Problem {
    fn from(e: CheckpointStoreError) -> Self {
        Self::Checkpoints(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use scatter_log::body::{ATTESTATION, Body, COMMENT, Part};
    use scatter_log::cbor;
    use scatter_log::conformance::draft;
    use scatter_log::genesis::Genesis;
    use scatter_log::header::CONFIG_PARTITION;
    use scatter_log::memory::MemoryStore;
    use scatter_log::registry::{GraphRegistry, KeyEntry, Scope, key_id};
    use scatter_log::store::Draft;
    use scatter_log::tree::Segments;

    use crate::attest::{client_signature, instance_signature};
    use crate::checkpoint::Checkpoint;
    use crate::checkpoints::{MemoryCheckpoints, checkpoint, segment_manifest};

    fn erase_draft(n: u64, content: &Value) -> Draft {
        Draft {
            appended_at: 1_790_000_000_000_000 + n,
            payload_type: PAYLOAD_ERASE.into(),
            key: None,
            revid: None,
            logid: None,
            page_id: None,
            body: Body::core(
                content,
                &Value::text("privacy"),
                &Value::map(vec![(Value::text("actor"), Value::text("local:1"))]),
            )
            .unwrap(),
        }
    }

    /// A `config` partition founded as an instance founds one (0015 A52): its `key:`
    /// record under the founding attestation of `key`, citing `authority`.
    async fn founded(
        store: &mut MemoryStore,
        partition: u64,
        key: &SigningKey,
        authority: Option<&crate::attest::Authority>,
    ) {
        let mut genesis = Genesis {
            partition,
            scope: if partition == CONFIG_PARTITION {
                Scope::Instance
            } else {
                Scope::Tenant
            },
            key: KeyEntry::ed25519(key.verifying_key().to_bytes()),
            segment_exponent: 16,
            appended_at: 1,
            founding: Value::Null,
            attestation: Value::map(vec![(
                Value::text("actor"),
                Value::text("instance:scatter"),
            )]),
            comment: None,
        };
        let (content, comment) = genesis.founding_parts();
        genesis.founding =
            crate::attest::founding_attestation(key, &content, &comment, authority).unwrap();
        genesis
            .append(store, &GraphRegistry::embedded())
            .await
            .unwrap();
    }

    struct Fixture {
        store: MemoryStore,
        cps: MemoryCheckpoints,
        chain: KeyChain,
        key: SigningKey,
    }

    async fn fixture() -> Fixture {
        let key = SigningKey::from_bytes(&[11; 32]);
        let mut store = MemoryStore::new();
        founded(&mut store, CONFIG_PARTITION, &key, None).await;
        let chain =
            KeyChain::from_records([store.read(0, 0).await.unwrap().record().unwrap()]).unwrap();
        store
            .create_partition(7, Segments::new(2).unwrap())
            .await
            .unwrap();
        let mut cps = MemoryCheckpoints::new();
        for n in 0..9 {
            store.append(7, draft(n)).await.unwrap();
            if n % 4 == 3 {
                cps.put(
                    7,
                    &checkpoint(&store, 7, "h/log/local", &key).await.unwrap(),
                )
                .await
                .unwrap();
            }
        }
        cps.put(
            7,
            &checkpoint(&store, 7, "h/log/local", &key).await.unwrap(),
        )
        .await
        .unwrap();
        cps.put_manifest(
            7,
            0,
            &segment_manifest(&store, 7, 0, "h/log/local", &key)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        cps.put_manifest(
            7,
            1,
            &segment_manifest(&store, 7, 1, "h/log/local", &key)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        Fixture {
            store,
            cps,
            chain,
            key,
        }
    }

    fn what(chain: &KeyChain, level: Level) -> Verify<'_> {
        Verify {
            partition: 7,
            origin: "h/log/local",
            chain,
            instance_chain: None,
            level,
            actor_keys: None,
            extract: None,
            part_names: None,
            is_config: false,
            withheld: None,
            history: Some(History::Full),
        }
    }

    #[test]
    fn a_clean_partition_verifies() {
        pollster::block_on(async {
            let f = fixture().await;
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!(report.size, 9);
            assert_eq!(report.records, 9);
            assert_eq!(report.checkpoints, 3);
            assert_eq!(report.manifests, 2);
            // The config partition verifies with its chain.
            let config = Verify {
                partition: 0,
                origin: "farm/instance/log/config",
                is_config: true,
                ..what(&f.chain, Level::Bodies)
            };
            let report = verify(&f.store, &f.cps, &config).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!(report.records, 2);
        });
    }

    // REVIEW G22 (0015 A52; 0006 A37): offset 0 of a `config` partition is its founding
    // record; the instance's cites no authority, a tenant's cites `(instance config, 0)`.
    #[test]
    fn a_config_partition_begins_with_its_founding_record() {
        pollster::block_on(async {
            let key = SigningKey::from_bytes(&[11; 32]);
            let founded_by = |authority: Option<(u64, u64)>| {
                authority.map(|(partition, offset)| crate::attest::Authority {
                    partition,
                    offset,
                    leaf: [0; 32],
                })
            };
            let not_founded = |report: &Report| -> Vec<String> {
                report
                    .problems
                    .iter()
                    .filter_map(|p| match p {
                        Problem::NotFounded { reason } => Some(reason.clone()),
                        _ => None,
                    })
                    .collect()
            };
            for (partition, authority, expected) in [
                (CONFIG_PARTITION, None, None),
                (5, Some((CONFIG_PARTITION, 0)), None),
                (
                    CONFIG_PARTITION,
                    Some((CONFIG_PARTITION, 0)),
                    Some("cites an authority"),
                ),
                (5, None, Some("cites no authority")),
                (
                    5,
                    Some((CONFIG_PARTITION, 1)),
                    Some("must cite the instance's"),
                ),
            ] {
                let mut store = MemoryStore::new();
                founded(&mut store, partition, &key, founded_by(authority).as_ref()).await;
                let chain = KeyChain::from_records([store
                    .read(partition, 0)
                    .await
                    .unwrap()
                    .record()
                    .unwrap()])
                .unwrap();
                let config = Verify {
                    partition,
                    origin: "farm/log/config",
                    is_config: true,
                    ..what(&chain, Level::Bodies)
                };
                let report = verify(&store, &MemoryCheckpoints::new(), &config).await;
                let found = not_founded(&report);
                match expected {
                    None => assert!(found.is_empty(), "{partition}: {found:?}"),
                    Some(text) => assert!(
                        found.iter().any(|r| r.contains(text)),
                        "{partition} {authority:?}: {found:?}"
                    ),
                }
            }
            // A `key:` record without a founding attestation is not one.
            let mut store = MemoryStore::new();
            Genesis {
                partition: CONFIG_PARTITION,
                scope: Scope::Instance,
                key: KeyEntry::ed25519(key.verifying_key().to_bytes()),
                segment_exponent: 16,
                appended_at: 1,
                founding: Value::map(Vec::new()),
                attestation: Value::map(Vec::new()),
                comment: None,
            }
            .append(&mut store, &GraphRegistry::embedded())
            .await
            .unwrap();
            // Nor does it open a key chain (0006 A54): the chain is checked empty here.
            assert!(matches!(
                KeyChain::from_records([store.read(0, 0).await.unwrap().record().unwrap()]),
                Err(crate::keys::ChainError::Founding(0))
            ));
            let chain = KeyChain::new();
            let config = Verify {
                partition: CONFIG_PARTITION,
                origin: "farm/log/config",
                is_config: true,
                ..what(&chain, Level::Bodies)
            };
            let report = verify(&store, &MemoryCheckpoints::new(), &config).await;
            assert_eq!(
                not_founded(&report),
                ["it is not under a founding attestation"]
            );
        });
    }

    // 01 §4.2: a partition's checkpoints are many, and each is checked at its own size.
    #[test]
    fn a_checkpoint_of_every_size_verifies() {
        pollster::block_on(async {
            let mut f = fixture().await;
            f.cps = without(&f.cps, Some(9), None).await;
            let head = f.store.head(7).await.unwrap().size;
            let leaves = crate::checkpoints::leaves(&f.store, 7, 0..head)
                .await
                .unwrap();
            for size in 1..=leaves.len() {
                let signed = Checkpoint {
                    origin: "h/log/local".into(),
                    size: size as u64,
                    root: root_of(&leaves[..size]),
                }
                .sign(&f.key)
                .unwrap();
                f.cps.put(7, &signed).await.unwrap();
            }
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Structure)).await;
            assert_eq!(report.checkpoints, leaves.len());
            assert!(report.is_clean(), "{:?}", report.problems);
        });
    }

    #[test]
    fn checkpoint_problems_are_found() {
        pollster::block_on(async {
            let mut f = fixture().await;
            // A checkpoint signed by another key, one with a wrong root, one past the head.
            // A store keeps the first of each size (0006 A55), so the forged head goes into
            // a store that lacks the genuine one, as a tampered bundle would hold it.
            let other = SigningKey::from_bytes(&[12; 32]);
            let forged = checkpoint(&f.store, 7, "h/log/local", &other)
                .await
                .unwrap();
            f.cps = without(&f.cps, Some(forged.checkpoint.size), None).await;
            f.cps.put(7, &forged).await.unwrap();
            let wrong_root = Checkpoint {
                origin: "h/log/local".into(),
                size: 5,
                root: [1; 32],
            }
            .sign(&f.key)
            .unwrap();
            f.cps.put(7, &wrong_root).await.unwrap();
            let past = Checkpoint {
                origin: "h/log/local".into(),
                size: 50,
                root: [1; 32],
            }
            .sign(&f.key)
            .unwrap();
            f.cps.put(7, &past).await.unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Structure)).await;
            assert!(
                report
                    .problems
                    .contains(&Problem::CheckpointRoot { size: 5 })
            );
            assert!(
                report
                    .problems
                    .iter()
                    .any(|p| matches!(p, Problem::Checkpoint { size: 9, .. }))
            );
            assert!(
                report
                    .problems
                    .contains(&Problem::CheckpointSize { size: 50 })
            );
            // The wrong root at 5 also breaks consistency 4 → 5 and 5 → 8.
            assert!(
                report
                    .problems
                    .contains(&Problem::Consistency { from: 4, to: 5 })
            );
            assert!(
                report
                    .problems
                    .contains(&Problem::Consistency { from: 5, to: 8 })
            );
            // A manifest under the wrong origin.
            let bad = Checkpoint {
                origin: segment_origin("h/log/local", 1),
                size: 4,
                root: [2; 32],
            }
            .sign(&f.key)
            .unwrap();
            f.cps = without(&f.cps, None, Some(1)).await;
            f.cps.put_manifest(7, 1, &bad).await.unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Structure)).await;
            assert!(
                report
                    .problems
                    .iter()
                    .any(|p| matches!(p, Problem::Manifest { segment: 1, .. }))
            );
        });
    }

    /// A copy of partition 7's checkpoints and manifests without the checkpoint of `size`
    /// or the manifest of `segment`, for a test to plant a forged one where a store keeps
    /// the first (0006 A55).
    async fn without(
        cps: &MemoryCheckpoints,
        size: Option<u64>,
        segment: Option<u64>,
    ) -> MemoryCheckpoints {
        let mut out = MemoryCheckpoints::new();
        for cp in cps.list(7).await.unwrap() {
            if Some(cp.checkpoint.size) != size {
                out.put(7, &cp).await.unwrap();
            }
        }
        for (n, m) in cps.manifests(7).await.unwrap() {
            if Some(n) != segment {
                out.put_manifest(7, n, &m).await.unwrap();
            }
        }
        out
    }

    #[test]
    fn erasures_need_erase_records() {
        pollster::block_on(async {
            let mut f = fixture().await;
            f.store.erase_parts(7, 2, &[ATTESTATION]).await.unwrap();
            f.store
                .erase_parts(7, 3, &[COMMENT, ATTESTATION])
                .await
                .unwrap();
            f.store.erase_parts(7, 5, &[COMMENT]).await.unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert_eq!(
                report.problems,
                vec![
                    Problem::Erasure { offset: 2, part: 2 },
                    Problem::Erasure { offset: 3, part: 1 },
                    Problem::Erasure { offset: 3, part: 2 },
                    Problem::Erasure { offset: 5, part: 1 },
                ]
            );
            // Offset 2 by offsets and part name; offset 3 by key, all parts; offset 5 by
            // offsets, all parts.
            f.store
                .append(
                    7,
                    erase_draft(
                        20,
                        &Value::map(vec![
                            (
                                Value::text("targets"),
                                Value::map(vec![(
                                    Value::text("offsets"),
                                    Value::Array(vec![Value::Int(2)]),
                                )]),
                            ),
                            (
                                Value::text("parts"),
                                Value::Array(vec![Value::text("attestation")]),
                            ),
                        ]),
                    ),
                )
                .await
                .unwrap();
            f.store
                .append(
                    7,
                    erase_draft(
                        21,
                        &Value::map(vec![(
                            Value::text("targets"),
                            Value::map(vec![(Value::text("key"), Value::text("Q3"))]),
                        )]),
                    ),
                )
                .await
                .unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert_eq!(
                report.problems,
                vec![Problem::Erasure { offset: 5, part: 1 }]
            );
            f.store
                .append(
                    7,
                    erase_draft(
                        22,
                        &Value::map(vec![(
                            Value::text("targets"),
                            Value::map(vec![(
                                Value::text("offsets"),
                                Value::Array(vec![Value::Int(5)]),
                            )]),
                        )]),
                    ),
                )
                .await
                .unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!(report.erased, 3);
            // Level 1 does not look at bodies at all.
            f.store.erase_parts(7, 6, &[COMMENT]).await.unwrap();
            assert!(
                verify(&f.store, &f.cps, &what(&f.chain, Level::Structure))
                    .await
                    .is_clean()
            );
        });
    }

    /// The two forms of an `erase` record: with why it erased in a part of its own, index 3,
    /// or in its content, beside what it erased.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Form {
        Apart,
        Together,
    }

    /// The part of an `erase` record that says why it erased, when it is a part of its own.
    const BASIS: usize = 3;

    impl Form {
        /// The part an export withholds of every such record.
        fn basis(self) -> usize {
            match self {
                Self::Apart => BASIS,
                Self::Together => CONTENT,
            }
        }

        /// An `erase` record of `targets`, and of `parts` where they are named.
        fn record(self, targets: Value, parts: Option<&[&str]>, page_id: Option<u64>) -> Draft {
            let why = vec![
                (Value::text("reason"), Value::text("privacy")),
                (Value::text("authority"), Value::text("ticket 7")),
            ];
            let mut content = vec![(Value::text("targets"), targets)];
            if let Some(names) = parts {
                let names = names.iter().map(|n| Value::text(n)).collect();
                content.push((Value::text("parts"), Value::Array(names)));
            }
            let part = (self == Self::Apart).then(|| Part::of(&Value::map(why.clone())).unwrap());
            if part.is_none() {
                content.extend(why);
            }
            let mut draft = erase_draft(20, &Value::map(content));
            draft.page_id = page_id;
            if let Some(part) = part {
                draft.body.push(part).unwrap();
            }
            draft
        }
    }

    fn offsets(o: &[u64]) -> Value {
        let o = o.iter().map(|n| Value::Int(i128::from(*n))).collect();
        Value::map(vec![(Value::text("offsets"), Value::Array(o))])
    }

    fn key(k: &str) -> Value {
        Value::map(vec![(Value::text("key"), Value::text(k))])
    }

    fn unexplained(offset: u64, parts: &[usize]) -> Vec<Problem> {
        parts
            .iter()
            .map(|&part| Problem::Erasure { offset, part })
            .collect()
    }

    impl Fixture {
        /// Appends `draft` to partition 7, as its offset.
        async fn append(&mut self, draft: Draft) -> u64 {
            self.store.append(7, draft).await.unwrap().offset
        }

        /// Takes `parts` out of the record at `offset`: erased, or withheld where the
        /// report's list names them.
        async fn take(&mut self, offset: u64, parts: &[usize]) {
            self.store.erase_parts(7, offset, parts).await.unwrap();
        }

        /// The report of an export that lists `withheld`.
        async fn report(&self, withheld: &[(u64, Option<&[usize]>)]) -> Report {
            let list = withheld
                .iter()
                .map(|(o, parts)| (*o, parts.map(<[usize]>::to_vec)))
                .collect();
            let what = Verify {
                withheld: Some(&list),
                ..what(&self.chain, Level::Bodies)
            };
            verify(&self.store, &self.cps, &what).await
        }
    }

    /// 01 §8.3: an `erase` record that keeps why it erased in a part of its own names what
    /// it erased whether or not that part is withheld, so nothing is left to a guess: every
    /// erased part it does not name is a problem, and so is the part itself where the
    /// bundle does not list it.
    #[test]
    fn a_withheld_basis_leaves_every_erasure_accounted_for() {
        pollster::block_on(async {
            let mut f = fixture().await;
            f.take(2, &[COMMENT]).await;
            f.take(4, &[CONTENT, ATTESTATION]).await;
            f.append(Form::Apart.record(offsets(&[2]), Some(&["comment"]), None))
                .await;
            let e = f.append(Form::Apart.record(key("Q4"), None, None)).await;
            let report = f.report(&[]).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            f.take(e, &[BASIS]).await;
            assert_eq!(f.report(&[]).await.problems, unexplained(e, &[BASIS]));
            let listed: &[(u64, Option<&[usize]>)] = &[(e, Some(&[BASIS]))];
            let report = f.report(listed).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!((report.erased, report.withheld), (2, 1));
            assert_eq!((report.opaque, report.unaccounted), (0, 0));
            f.take(3, &[COMMENT]).await;
            let report = f.report(listed).await;
            assert_eq!(report.problems, unexplained(3, &[COMMENT]));
            assert_eq!((report.opaque, report.unaccounted), (0, 0));
        });
    }

    /// 01 §8.3; 0006 A30: an `erase` record whose content is withheld is no problem, and
    /// what it may have erased is counted, for a record that holds why it erased in its
    /// content and for one whose content was hidden. Content missing with nothing to say
    /// the bundle withheld it is a problem as it was, and accounts for nothing.
    #[test]
    fn an_opaque_erase_record_may_account_for_what_is_before_it() {
        pollster::block_on(async {
            for form in [Form::Together, Form::Apart] {
                let mut f = fixture().await;
                f.take(2, &[COMMENT, ATTESTATION]).await;
                f.take(5, &[CONTENT]).await;
                let e = f
                    .append(form.record(offsets(&[2]), Some(&["comment", "attestation"]), None))
                    .await;
                let other = f
                    .append(form.record(offsets(&[5]), Some(&["content"]), None))
                    .await;
                // A list that names the content of a record that has it takes nothing away.
                let report = f.report(&[(e, Some(&[CONTENT]))]).await;
                assert!(report.is_clean(), "{form:?}: {:?}", report.problems);
                assert_eq!((report.opaque, report.unaccounted), (0, 0));

                let mut parts = vec![CONTENT, form.basis()];
                parts.dedup();
                f.take(e, &parts).await;
                let report = f.report(&[(e, Some(&parts))]).await;
                assert!(report.is_clean(), "{form:?}: {:?}", report.problems);
                assert_eq!((report.erased, report.withheld), (2, 1));
                // Offset 5 is the other record's, which can be read.
                assert_eq!((report.opaque, report.unaccounted), (1, 2), "{form:?}");

                // Not listed, or listed for other parts, or under no list at all.
                let gone = |rest: &[usize]| {
                    [
                        vec![Problem::EraseRecord { offset: e }],
                        unexplained(2, &[COMMENT, ATTESTATION]),
                        unexplained(e, rest),
                    ]
                    .concat()
                };
                assert_eq!(f.report(&[]).await.problems, gone(&parts), "{form:?}");
                assert_eq!(
                    f.report(&[(e, Some(&[COMMENT])), (other, None)])
                        .await
                        .problems,
                    gone(&parts),
                    "{form:?}"
                );
                let whole = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
                assert_eq!(whole.problems, gone(&parts), "{form:?}");
                assert_eq!((whole.opaque, whole.unaccounted), (0, 0));

                // Nor is one that is not listed excused by an opaque one after it.
                f.take(other, &[CONTENT]).await;
                let report = f.report(&[(other, Some(&[CONTENT]))]).await;
                assert_eq!(report.problems, [Problem::EraseRecord { offset: e }]);
                assert_eq!(report.opaque, 1);
            }
            // Nor is one opaque whose content is there and does not say what it erased.
            let mut f = fixture().await;
            f.take(2, &[COMMENT]).await;
            let e = f.append(erase_draft(20, &Value::map(Vec::new()))).await;
            let report = f.report(&[(e, Some(&[CONTENT]))]).await;
            assert_eq!(
                report.problems,
                [
                    vec![Problem::EraseRecord { offset: e }],
                    unexplained(2, &[COMMENT])
                ]
                .concat()
            );
        });
    }

    /// 01 §8.3: what an opaque record may account for ends where its header says: at the
    /// record itself, and at the page it names.
    #[test]
    fn an_opaque_erase_record_accounts_for_nothing_after_it_or_on_another_page() {
        pollster::block_on(async {
            for form in [Form::Together, Form::Apart] {
                // Offsets 2 and 3 are of pages 102 and 103; the next one of no page.
                let mut f = fixture().await;
                let mut unpaged = draft(9);
                unpaged.page_id = None;
                let unpaged = f.append(unpaged).await;
                for offset in [2, 3, unpaged] {
                    f.take(offset, &[COMMENT]).await;
                }
                let paged = f
                    .append(form.record(offsets(&[2]), Some(&["comment"]), Some(102)))
                    .await;
                f.take(paged, &[CONTENT]).await;
                let one: &[(u64, Option<&[usize]>)] = &[(paged, Some(&[CONTENT]))];
                let report = f.report(one).await;
                assert_eq!(
                    report.problems,
                    [unexplained(3, &[COMMENT]), unexplained(unpaged, &[COMMENT])].concat(),
                    "{form:?}"
                );
                assert_eq!((report.opaque, report.unaccounted), (1, 1));

                // One that names no page may have been of any, by offset or by key; and a
                // part erased after the last one is still a problem, on that page too.
                let any = f.append(form.record(key("Q3"), None, None)).await;
                f.take(any, &[CONTENT]).await;
                let mut later = draft(2);
                later.key = Some("Q200".into());
                let later = f.append(later).await;
                f.take(later, &[COMMENT]).await;
                let report = f
                    .report(&[(paged, Some(&[CONTENT])), (any, Some(&[CONTENT]))])
                    .await;
                assert_eq!(report.problems, unexplained(later, &[COMMENT]), "{form:?}");
                assert_eq!((report.opaque, report.unaccounted), (2, 3));
            }
        });
    }

    /// 01 §8.3: a record written as its leaf alone cannot be shown to be an `erase` record,
    /// and one of another type that withholds its content is not: neither accounts for an
    /// erased part.
    #[test]
    fn only_an_erase_record_may_account_for_an_erased_part() {
        pollster::block_on(async {
            for form in [Form::Together, Form::Apart] {
                let mut f = fixture().await;
                f.take(2, &[COMMENT]).await;
                f.take(6, &[CONTENT]).await;
                let e = f
                    .append(form.record(offsets(&[2]), Some(&["comment"]), None))
                    .await;
                f.store.compact(7, &[e]).await.unwrap();
                let report = f.report(&[(6, Some(&[CONTENT])), (e, None)]).await;
                assert_eq!(report.problems, unexplained(2, &[COMMENT]), "{form:?}");
                assert_eq!((report.opaque, report.unaccounted), (0, 0));
                assert_eq!((report.withheld, report.compacted), (2, 0));
            }
        });
    }

    /// 01 §5.1, §8.3: an `erase` record erases what is there when it is written, so it
    /// accounts for no record after it, whether it names it by offset or by key.
    #[test]
    fn an_erase_record_accounts_for_nothing_after_it() {
        pollster::block_on(async {
            for form in [Form::Together, Form::Apart] {
                for targets in [offsets(&[8, 10]), key("Q8")] {
                    let mut f = fixture().await;
                    f.append(form.record(targets, None, None)).await;
                    let after = f.append(draft(8)).await;
                    assert_eq!(after, 10);
                    f.take(8, &[COMMENT]).await;
                    f.take(after, &[COMMENT]).await;
                    assert_eq!(
                        f.report(&[]).await.problems,
                        unexplained(after, &[COMMENT]),
                        "{form:?}"
                    );
                }
            }
        });
    }

    /// 01 §6, §8.3; 0006 A72: in a compacted partition a record that has lost every part
    /// and kept its key and revision ID is counted, with no `erase` record; one that has
    /// lost only some, or carries no revision ID, is still a problem, and so is either in
    /// any other partition.
    #[test]
    fn compacted_claims_need_no_erase_record() {
        pollster::block_on(async {
            let mut f = fixture().await;
            f.store.append(7, draft(30)).await.unwrap();
            f.store.append(7, draft(31)).await.unwrap();
            let mut unnumbered = draft(32);
            unnumbered.revid = None;
            f.store.append(7, unnumbered).await.unwrap();
            let head = f.store.head(7).await.unwrap().size;
            let all = [CONTENT, COMMENT, ATTESTATION];
            f.store.erase_parts(7, head - 3, &all).await.unwrap();
            f.store.erase_parts(7, head - 2, &[COMMENT]).await.unwrap();
            f.store.erase_parts(7, head - 1, &all).await.unwrap();
            let problems = |offset, parts: &[usize]| -> Vec<Problem> {
                parts
                    .iter()
                    .map(|&part| Problem::Erasure { offset, part })
                    .collect()
            };
            let mut w = what(&f.chain, Level::Bodies);
            w.history = Some(History::Latest);
            let report = verify(&f.store, &f.cps, &w).await;
            assert_eq!(
                report.problems,
                [problems(head - 2, &[COMMENT]), problems(head - 1, &all)].concat()
            );
            assert_eq!((report.claims, report.erased), (1, 2));
            for other in [Some(History::Full), None] {
                w.history = other;
                let report = verify(&f.store, &f.cps, &w).await;
                assert_eq!(report.problems.len(), 7);
                assert_eq!((report.claims, report.erased), (0, 3));
            }
        });
    }

    /// 01 §8.3 (0006 A82): an offset that holds a leaf alone is a lost record in a
    /// partition whose history is `full`, at either level, a run of them one problem; one
    /// the bundle lists as withheld is not; in a `latest` partition it is a compacted one,
    /// and where the policy is not known it is counted.
    #[test]
    fn a_leaf_alone_is_a_lost_record_where_nothing_is_compacted() {
        pollster::block_on(async {
            let mut f = fixture().await;
            f.store.compact(7, &[0, 1, 2, 5, 8]).await.unwrap();
            let withheld = BTreeMap::from([(1, None)]);
            for level in [Level::Structure, Level::Bodies] {
                let mut w = what(&f.chain, level);
                let report = verify(&f.store, &f.cps, &w).await;
                let lost = |first, last| Problem::Lost { first, last };
                assert_eq!(report.problems, [lost(0, 2), lost(5, 5), lost(8, 8)]);
                assert_eq!((report.compacted, report.lost), (5, 5));
                assert_eq!((report.records, report.unjudged), (4, 0));

                w.withheld = Some(&withheld);
                let report = verify(&f.store, &f.cps, &w).await;
                let apart = [lost(0, 0), lost(2, 2), lost(5, 5), lost(8, 8)];
                assert_eq!(report.problems, apart);
                assert_eq!((report.withheld, report.lost), (1, 4));

                w.history = Some(History::Latest);
                let report = verify(&f.store, &f.cps, &w).await;
                assert!(report.is_clean(), "{:?}", report.problems);
                assert_eq!((report.compacted, report.lost), (4, 0));
                assert_eq!(report.unjudged, 0);

                w.history = None;
                let report = verify(&f.store, &f.cps, &w).await;
                assert!(report.is_clean(), "{:?}", report.problems);
                assert_eq!((report.compacted, report.unjudged), (4, 4));
            }
        });
    }

    #[test]
    fn signatures_are_checked() {
        pollster::block_on(async {
            let mut f = fixture().await;
            let actor = SigningKey::from_bytes(&[13; 32]);
            let actor_pk = actor.verifying_key().to_bytes();
            let actor_id = key_id(&actor_pk);
            let content = Value::map(vec![(Value::text("op"), Value::text("put"))]);
            let comment = Value::text("signed");
            let content_bytes = cbor::encode(&content).unwrap();
            let comment_bytes = cbor::encode(&comment).unwrap();
            // A good client signature, a bad one, and an instance attestation.
            let good = client_signature(&actor, &actor_id, &content_bytes, &comment_bytes);
            let bad = client_signature(
                &SigningKey::from_bytes(&[14; 32]),
                &actor_id,
                &content_bytes,
                &comment_bytes,
            );
            let authority = Authority {
                partition: 0,
                offset: 1,
                leaf: f.store.read(0, 1).await.unwrap().leaf(),
            }
            .to_value();
            let instance = instance_signature(
                &f.key,
                &f.chain.current().unwrap().id(),
                &content_bytes,
                &comment_bytes,
                &cbor::encode(&authority).unwrap(),
            );
            for (n, attestation) in [
                Value::map(vec![
                    (Value::text("actor"), Value::text("local:1")),
                    (Value::text("signature"), good),
                ]),
                Value::map(vec![
                    (Value::text("actor"), Value::text("local:1")),
                    (Value::text("signature"), bad),
                ]),
                Value::map(vec![
                    (Value::text("actor"), Value::text("instance:scatter")),
                    (Value::text("authority"), authority),
                    (Value::text("signature"), instance),
                ]),
            ]
            .into_iter()
            .enumerate()
            {
                let mut d = draft(30 + n as u64);
                d.body = Body::core(&content, &comment, &attestation).unwrap();
                f.store.append(7, d).await.unwrap();
            }
            let lookup = |asked: KeyAsked<'_>| {
                assert_eq!((asked.partition, asked.actor), (7, "local:1"));
                if asked.key == actor_id.as_str() {
                    KeyAnswer::Key(actor_pk)
                } else {
                    KeyAnswer::NotIncluded
                }
            };
            let w = Verify {
                actor_keys: Some(&lookup),
                ..what(&f.chain, Level::Bodies)
            };
            let report = verify(&f.store, &f.cps, &w).await;
            assert_eq!(report.signatures, 2);
            assert_eq!(report.problems.len(), 1);
            assert!(matches!(
                report.problems[0],
                Problem::Signature {
                    offset: 10,
                    error: AttestError::BadSignature(_)
                }
            ));
            assert_eq!((report.authorities, report.not_included), (1, 0));
            // A key its actor could not sign with then is a problem, whatever the
            // signature: revoked, expired, or another actor's (01 §2.4).
            let revoked = |_: KeyAsked<'_>| KeyAnswer::Refused("revoked".into());
            let w = Verify {
                actor_keys: Some(&revoked),
                ..what(&f.chain, Level::Bodies)
            };
            let report = verify(&f.store, &f.cps, &w).await;
            let refused = |offset| Problem::SigningKey {
                offset,
                key: actor_id.to_string(),
                reason: "revoked".into(),
            };
            assert_eq!(report.problems, [refused(9), refused(10)]);
            // Without actor keys, client signatures are not checked, but counted as
            // unchecked (01 §2.4, §8.3); the instance one is checked.
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert_eq!(report.signatures, 1);
            assert_eq!(report.unchecked, 2);
            assert!(report.is_clean());
        });
    }

    /// 0040 §8; 0006 §9.5; 01 §8.5: the authority an attestation cites is the record at the
    /// place it names, whether or not what the attestation signs is still there; one that
    /// neither the store nor the extract has is counted, not a problem.
    #[test]
    fn authorities_are_checked() {
        pollster::block_on(async {
            let mut f = fixture().await;
            let there = f.store.read(0, 1).await.unwrap().leaf();
            let mut cite = async |partition, offset, leaf| {
                let authority = Authority {
                    partition,
                    offset,
                    leaf,
                };
                let (content, comment) = (Value::map(Vec::new()), Value::Null);
                let mut d = draft(40);
                d.body = Body::core(
                    &content,
                    &comment,
                    &crate::attest::instance_attestation(
                        &f.key,
                        "instance:scatter",
                        &authority,
                        None,
                        false,
                        &content,
                        &comment,
                    )
                    .unwrap(),
                )
                .unwrap();
                f.store.append(7, d).await.unwrap().offset
            };
            let good = cite(0, 1, there).await;
            let other = cite(0, 1, [1; 32]).await;
            let none = cite(0, 99, there).await;
            let elsewhere = cite(6, 3, [6; 32]).await;
            let wrong = |report: &Report| -> Vec<(u64, String)> {
                let mut out = Vec::new();
                for p in &report.problems {
                    if let Problem::Authority { offset, reason } = p {
                        out.push((*offset, reason.clone()));
                    }
                }
                out
            };
            // The content of the first is gone, and with it the signature, not the citation.
            f.store.erase_parts(7, good, &[CONTENT]).await.unwrap();
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Bodies)).await;
            assert_eq!((report.authorities, report.not_included), (1, 1));
            let found = wrong(&report);
            assert_eq!(found.len(), 2, "{found:?}");
            assert_eq!(found[0].0, other);
            assert!(found[0].1.contains("not the one it cites"), "{found:?}");
            assert_eq!(found[1].0, none);
            assert!(found[1].1.contains("no record stands"), "{found:?}");
            // An extract stands for the partition the store lacks, and only for that one.
            for (carried, count, problems) in [
                (Ok([6; 32]), 2, 2),
                (Ok([9; 32]), 1, 3),
                (Err("a proof that fails".to_string()), 1, 3),
            ] {
                let extract = Extract::from([((6, 3), carried), ((0, 99), Ok(there))]);
                let w = Verify {
                    extract: Some(&extract),
                    ..what(&f.chain, Level::Bodies)
                };
                let report = verify(&f.store, &f.cps, &w).await;
                assert_eq!((report.authorities, report.not_included), (count, 0));
                let found = wrong(&report);
                assert_eq!(found.len(), problems, "{found:?}");
                assert!(problems == 2 || found[2].0 == elsewhere, "{found:?}");
            }
            // Level 1 reads no attestation.
            let report = verify(&f.store, &f.cps, &what(&f.chain, Level::Structure)).await;
            assert_eq!((report.authorities, report.not_included), (0, 0));
        });
    }
}
