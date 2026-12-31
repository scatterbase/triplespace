//! Export bundles (0006 §9.1): a directory that holds, for each exported partition, its
//! segments with headers and bodies, every checkpoint and segment manifest, and the
//! configuration records that register and rotate keys. It needs nothing else to verify.
//!
//! ```text
//! {dir}/
//!   bundle.cbor          {"format": 2, "created": µs, "partitions": [{"partition", "name", "origin",
//!                         "registry"?, "size", "root", "checkpoints", "manifests"}],
//!                         "scope": "backup" | "export" | "transfer", "finished": bool, "sealed"?,
//!                         "blobs"?: bool, "files"?: {path: SHA-256}, "extract"?: SHA-256}
//!   keys.seg             the `key:` records of the signing config partition, a CBOR sequence
//!   withheld.cbor        what the bundle left out on purpose, by partition: [[offset, [part, …] | null], …]
//!   extract.cbor         {"partitions": […]}: records of other partitions that these rest on, proved
//!   {partition as 16 hex digits}/
//!     partition.cbor, 00000000.seg, …      the `segments` layout (payloads.md §10)
//!     checkpoints.seg, manifests.seg       every checkpoint and segment manifest
//! ```
//!
//! Format 1 kept each checkpoint and manifest in a file of its own and did not count them
//! ([`crate::checkpoints`]; 0103 A21). It is still read, and no longer written.
//!
//! A bundle is itself a `SegmentStore` root, so it can be opened as a log; `export`
//! builds one from any `LogStore` by restoring every slot, and `Bundle::verify` runs
//! [`verify()`](crate::verify::verify) over every partition in it.
//!
//! **Scopes** (0103 §1; 0006 §9.2). A backup restores every slot as it is. An export withholds what
//! its reader may not read, as [`export_scoped`] is told: a part is left out as an erased
//! part is, its leaf kept so that every proof still verifies, and a whole record is
//! written as its leaf alone, as a compacted one is. Each is listed in `withheld.cbor`, so
//! that `verify` accounts for it, and what the list does not name still fails (0006 A30).
//! Only an export withholds: in a bundle of any other scope, or one that states none and so
//! is a backup, the list is itself a problem and accounts for nothing (0006 A81).
//!
//! **The policies** (01 §8.1; 0006 A83). Whether an offset that holds a leaf alone was
//! compacted or lost is told by the partition's history policy, and the signed statement of
//! that is the `graph:` record that registers the partition, in the `config` partition of
//! whoever it is: the tenant's own, which its export holds as well as a backup does, or the
//! instance's. It is found by the partition's ID, whatever name or tenant `bundle.cbor`
//! gives the partition, since nothing signs that ([`Registrations`]). Where the bundle holds
//! none, the registry row a backup carries in `bundle.cbor` stands in, and where it holds
//! both they must agree. A bundle with neither says nothing of the policy, and `verify` then
//! counts such offsets.
//!
//! **What a backup must hold** (01 §8.3; 0006 A83). A backup leaves nothing out, so a
//! partition that a `config` in it registers and it does not hold is lost, whole. An export
//! leaves out what is not public or not its reader's, and its lack of a partition says
//! nothing.
//!
//! **Its end** (01 §8.2; 0103 A24). `finished` is `false` from the first `bundle.cbor` on,
//! and `true` once whatever else belongs in the bundle is written ([`finish`]), with the
//! hash of each file that stands beside the partitions and that its writer names: an export
//! that was stopped, and a file that is lost, changed or of another bundle, are then seen.
//!
//! **The extract** (01 §8.5; 0006 §9.5) is what the bundle's records rest on that its
//! partitions do not hold: the instance records its instance attestations cite as their
//! authority, and the key records its client signatures are checked against. Each stands
//! as a `records` export has it ([`RecordsPartition`]), with an inclusion proof against a
//! signed checkpoint of its partition. [`export_scoped`] says what is needed ([`Needs`]),
//! and the caller, which knows where those records are and what of them may leave, writes
//! them with [`add_extract`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use scatter_log::body::{ATTESTATION, COMMENT, CONTENT};
use scatter_log::cbor::{self, Value};
use scatter_log::durable;
use scatter_log::hash::{Hash, hex};
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::record::Record;
use scatter_log::registry::{GraphEntry, History, Integrity, Registrations};
use scatter_log::segments::SegmentStore;
use scatter_log::store::{LogStore, Lost, Slot, StoreError};
use sha2::{Digest as _, Sha256};

use crate::attest::{Attestation, Authority, mentions};
use crate::checkpoints::{CheckpointStore, CheckpointStoreError, FileCheckpoints};
use crate::keys::{ChainError, KeyChain};
use crate::records::{PartitionReport, RecordsPartition, Shown};
use crate::verify::{Extract, KeyLookup, Level, PartNames, Problem, Report, Verify, verify};

/// The bundle format version that is written. Every version up to it is read.
pub const BUNDLE_FORMAT: u64 = 2;

const MANIFEST_FILE: &str = "bundle.cbor";
const KEYS_FILE: &str = "keys.seg";
const WITHHELD_FILE: &str = "withheld.cbor";
const EXTRACT_FILE: &str = "extract.cbor";

/// One exported partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundlePartition {
    /// The partition ID.
    pub partition: u64,
    /// The graph name, `local` or `mirror/wikidata`.
    pub name: String,
    /// The checkpoint origin line.
    pub origin: String,
    /// The partition's registry row, which a backup carries so that a restore registers
    /// the partition as it was (0103 A2); `None` in an export, and in a bundle written
    /// before backups carried it. `verify` does not need it.
    pub registry: Option<PartitionRegistry>,
    /// The partition's size and root as the bundle holds it (0103 A13), which the export
    /// writes whatever the caller gave, and [`Bundle::open`] holds the files to: a bundle
    /// that lost a segment file, or the end of one, is otherwise a shorter partition that
    /// reads whole. `None` in a bundle written before bundles stated it.
    pub head: Option<(u64, Hash)>,
    /// How many checkpoints and how many segment manifests the bundle holds of it, which
    /// the export writes and [`Bundle::open`] holds the files to as it does `head`: with
    /// a file lost or cut short, a partition is otherwise one that was signed less
    /// (0103 A22). `None` in a bundle of format 1.
    pub signed: Option<(u64, u64)>,
}

/// A partition's registry row, as a backup carries it: what a restore needs to register
/// the partition again, beside its ID, name and origin. The segment exponent is the
/// partition's own `partition.cbor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionRegistry {
    /// The tenant, `None` for an instance partition.
    pub tenant: Option<String>,
    /// The graph IRI.
    pub graph_iri: String,
    /// The history policy: `full` or `latest`. Nothing signs it, so the partition's
    /// `graph:` record counts before it (01 §8.1).
    pub history: String,
    /// The integrity: `logged` or `hashed`.
    pub integrity: String,
    /// The export policy: `public`, `internal` or `private`.
    pub export: String,
    /// The hash named in the genesis record.
    pub hash: String,
}

impl PartitionRegistry {
    fn to_value(&self) -> Value {
        let mut entries = Vec::new();
        if let Some(t) = &self.tenant {
            entries.push((Value::text("tenant"), Value::text(t)));
        }
        entries.extend([
            (Value::text("graph_iri"), Value::text(&self.graph_iri)),
            (Value::text("history"), Value::text(&self.history)),
            (Value::text("integrity"), Value::text(&self.integrity)),
            (Value::text("export"), Value::text(&self.export)),
            (Value::text("hash"), Value::text(&self.hash)),
        ]);
        Value::map(entries)
    }

    /// What the row says of the partition `name`, as [`registration`] spells a `graph:`
    /// record's.
    fn registration(&self, name: &str) -> String {
        registration(
            self.tenant.as_deref(),
            name,
            [&self.history, &self.integrity, &self.export, &self.hash],
        )
    }

    fn from_value(v: &Value) -> Result<Self, BundleError> {
        let text = |key: &'static str| {
            v.get(key)
                .and_then(Value::as_text)
                .map(str::to_string)
                .ok_or(BundleError::Manifest(key))
        };
        Ok(Self {
            tenant: v.get("tenant").and_then(Value::as_text).map(str::to_string),
            graph_iri: text("graph_iri")?,
            history: text("history")?,
            integrity: text("integrity")?,
            export: text("export")?,
            hash: text("hash")?,
        })
    }
}

/// What `bundle.cbor` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleManifest {
    /// The format it was written in: [`BUNDLE_FORMAT`], or one before it.
    pub format: u64,
    /// When the bundle was written, microseconds since the epoch.
    pub created: u64,
    /// The partitions in it.
    pub partitions: Vec<BundlePartition>,
    /// Its scope (0103 §1): `backup`, `export` or `transfer`; `backup` when the manifest
    /// predates scopes.
    pub scope: String,
    /// For a backup, whether it carries its sealed sections, `sealed/` (0103 A2, A7):
    /// `Some(false)` for one written without them on request; `None` for an export, and for
    /// a backup written before backups carried them.
    pub sealed: Option<bool>,
    /// The SHA-256 of `extract.cbor`, which [`Bundle::open`] holds the file to: with the
    /// file lost, a bundle is otherwise one whose records rest on nothing outside it.
    /// `None` where there is no extract.
    pub extract: Option<Hash>,
    /// Whether what wrote the bundle came to its end ([`finish`]): `Some(false)` where it was
    /// stopped before; `None` in a bundle written before bundles said so.
    pub finished: Option<bool>,
    /// Whether the bundle carries the bytes of the files its records name; `None` where it
    /// does not say, as one that does not list them or was written before bundles did.
    pub blobs: Option<bool>,
    /// The SHA-256 of files beside the partitions, by path in the bundle, as [`finish`] was
    /// given them ([`Bundle::file`]).
    pub files: BTreeMap<String, Hash>,
}

/// What a bundle's writer put in it beside the partitions, for [`finish`] to state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Beside {
    /// For a backup, whether it carries its sealed sections (0103 A7).
    pub sealed: Option<bool>,
    /// Whether it carries the bytes of the files its records name, where it lists those.
    pub blobs: Option<bool>,
    /// The files to state the hash of, each its path in the bundle, with `/` between names.
    pub files: Vec<String>,
}

/// What the records of a bundle rest on that its partitions do not hold (01 §8.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    /// The authorities its attestations cite, by partition, but for those in it.
    pub authorities: BTreeMap<u64, BTreeSet<u64>>,
    /// The IDs of the keys its client signatures name, wherever their records are.
    pub keys: BTreeSet<String>,
}

impl Needs {
    /// Notes what `record` rests on, with the parts `withheld` left out of it: its
    /// attestation alone names an authority, and a signature can be checked only where the
    /// parts it covers are there. An attestation that does not read is `verify`'s to report.
    fn note(&mut self, record: &Record, withheld: &[usize], bundled: &BTreeSet<u64>) {
        if withheld.contains(&ATTESTATION) {
            return;
        }
        if let Ok(Some(a)) = Authority::cited(record)
            && !bundled.contains(&a.partition)
        {
            self.authorities
                .entry(a.partition)
                .or_default()
                .insert(a.offset);
        }
        let signed = record
            .body()
            .attestation()
            .bytes()
            .is_some_and(|b| mentions(b, "signature"));
        if signed
            && !withheld.contains(&CONTENT)
            && !withheld.contains(&COMMENT)
            && let Ok(Attestation::Client { signature, .. }) = Attestation::of(record)
            && !self.keys.contains(&signature.key)
        {
            self.keys.insert(signature.key);
        }
    }
}

/// What an export leaves out of one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Withhold {
    /// These parts, by index; an index past the record's parts is ignored.
    Parts(Vec<usize>),
    /// Every part the record has.
    AllParts,
    /// The whole record, header included: written as its leaf alone.
    Record,
}

/// What a bundle left out of one partition: by offset, the parts, or `None` for a record
/// written as its leaf alone.
pub type WithheldList = BTreeMap<u64, Option<Vec<usize>>>;

impl BundleManifest {
    fn to_value(&self) -> Value {
        let mut entries = vec![
            (Value::text("format"), Value::Int(i128::from(self.format))),
            (Value::text("created"), Value::Int(i128::from(self.created))),
            (Value::text("scope"), Value::text(&self.scope)),
            (
                Value::text("partitions"),
                Value::Array(
                    self.partitions
                        .iter()
                        .map(|p| {
                            let mut entries = vec![
                                (
                                    Value::text("partition"),
                                    Value::Int(i128::from(p.partition)),
                                ),
                                (Value::text("name"), Value::text(&p.name)),
                                (Value::text("origin"), Value::text(&p.origin)),
                            ];
                            if let Some(r) = &p.registry {
                                entries.push((Value::text("registry"), r.to_value()));
                            }
                            if let Some((size, root)) = &p.head {
                                entries.push((Value::text("size"), Value::Int(i128::from(*size))));
                                entries.push((Value::text("root"), Value::Bytes(root.to_vec())));
                            }
                            if let Some((checkpoints, manifests)) = p.signed {
                                entries.extend([
                                    (
                                        Value::text("checkpoints"),
                                        Value::Int(i128::from(checkpoints)),
                                    ),
                                    (Value::text("manifests"), Value::Int(i128::from(manifests))),
                                ]);
                            }
                            Value::map(entries)
                        })
                        .collect(),
                ),
            ),
        ];
        if let Some(sealed) = self.sealed {
            entries.push((Value::text("sealed"), Value::Bool(sealed)));
        }
        if let Some(extract) = &self.extract {
            entries.push((Value::text("extract"), Value::Bytes(extract.to_vec())));
        }
        if let Some(finished) = self.finished {
            entries.push((Value::text("finished"), Value::Bool(finished)));
        }
        if let Some(blobs) = self.blobs {
            entries.push((Value::text("blobs"), Value::Bool(blobs)));
        }
        if !self.files.is_empty() {
            let files = self.files.iter();
            let files = files.map(|(path, h)| (Value::text(path), Value::Bytes(h.to_vec())));
            entries.push((Value::text("files"), Value::map(files.collect())));
        }
        Value::map(entries)
    }

    fn from_value(v: &Value) -> Result<Self, BundleError> {
        let bad = |what: &'static str| BundleError::Manifest(what);
        let format = v
            .get("format")
            .and_then(Value::as_u64)
            .filter(|f| (1..=BUNDLE_FORMAT).contains(f))
            .ok_or(bad("unsupported format"))?;
        let created = v
            .get("created")
            .and_then(Value::as_u64)
            .ok_or(bad("created"))?;
        let Some(Value::Array(parts)) = v.get("partitions") else {
            return Err(bad("partitions"));
        };
        let partitions = parts
            .iter()
            .map(|p| {
                Ok(BundlePartition {
                    partition: p
                        .get("partition")
                        .and_then(Value::as_u64)
                        .ok_or(bad("partition"))?,
                    name: p
                        .get("name")
                        .and_then(Value::as_text)
                        .ok_or(bad("name"))?
                        .to_string(),
                    origin: p
                        .get("origin")
                        .and_then(Value::as_text)
                        .ok_or(bad("origin"))?
                        .to_string(),
                    registry: p
                        .get("registry")
                        .map(PartitionRegistry::from_value)
                        .transpose()?,
                    head: match (p.get("size"), p.get("root")) {
                        (None, None) => None,
                        (Some(size), Some(Value::Bytes(root))) => Some((
                            size.as_u64().ok_or(bad("size"))?,
                            root.as_slice().try_into().map_err(|_| bad("root"))?,
                        )),
                        _ => return Err(bad("size and root")),
                    },
                    signed: if format == 1 {
                        None
                    } else {
                        let count =
                            |key: &'static str| p.get(key).and_then(Value::as_u64).ok_or(bad(key));
                        Some((count("checkpoints")?, count("manifests")?))
                    },
                })
            })
            .collect::<Result<_, BundleError>>()?;
        let scope = v
            .get("scope")
            .and_then(Value::as_text)
            .unwrap_or("backup")
            .to_string();
        let flag = |key: &'static str| match v.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(bad(key)),
        };
        let hash = |h: &Value| h.as_bytes().and_then(|b| Hash::try_from(b).ok());
        let extract = v
            .get("extract")
            .map(|h| hash(h).ok_or(bad("extract")))
            .transpose()?;
        let files = match v.get("files") {
            None => BTreeMap::new(),
            Some(Value::Map(files)) => files
                .iter()
                .map(|(path, h)| Some((path.as_text()?.to_string(), hash(h)?)))
                .collect::<Option<_>>()
                .ok_or(bad("files"))?,
            Some(_) => return Err(bad("files")),
        };
        Ok(Self {
            format,
            created,
            partitions,
            scope,
            sealed: flag("sealed")?,
            extract,
            finished: flag("finished")?,
            blobs: flag("blobs")?,
            files,
        })
    }
}

/// Changes what `dest`'s `bundle.cbor` states, on the disk once it returns.
fn restate(dest: &Path, change: impl FnOnce(&mut BundleManifest)) -> Result<(), BundleError> {
    let path = dest.join(MANIFEST_FILE);
    let v = cbor::decode(&fs::read(&path)?).map_err(|_| BundleError::Manifest("decode"))?;
    let mut manifest = BundleManifest::from_value(&v)?;
    change(&mut manifest);
    durable::replace(
        &path,
        &cbor::encode(&manifest.to_value()).expect("the manifest encodes"),
    )?;
    Ok(())
}

/// States in `dest`'s `bundle.cbor` that the bundle is finished, and what the caller wrote
/// in it beside the partitions: the last step of whatever writes a bundle, and not before
/// the rest is on the disk ([`durable::sync_tree`]).
///
/// # Errors
///
/// The file system's, a file of `beside` that is not there, or a manifest that does not
/// read.
pub fn finish(dest: &Path, beside: &Beside) -> Result<(), BundleError> {
    let mut files = BTreeMap::new();
    for path in &beside.files {
        files.insert(
            path.clone(),
            Sha256::digest(fs::read(dest.join(path))?).into(),
        );
    }
    restate(dest, |manifest| {
        manifest.sealed = beside.sealed;
        manifest.blobs = beside.blobs;
        manifest.files = files;
        manifest.finished = Some(true);
    })
}

/// Writes the extract of the bundle at `dest` (01 §8.5): the records its own rest on that
/// its partitions do not hold ([`Needs`]), each with its proof, and states its hash in
/// `bundle.cbor`. A bundle that needs none has none.
///
/// # Errors
///
/// The file system's, or a manifest that does not read.
pub fn add_extract(dest: &Path, extract: &[RecordsPartition]) -> Result<(), BundleError> {
    let partitions = extract.iter().map(RecordsPartition::to_value).collect();
    let bytes = cbor::encode(&Value::map(vec![(
        Value::text("partitions"),
        Value::Array(partitions),
    )]))
    .expect("the extract encodes");
    fs::write(dest.join(EXTRACT_FILE), &bytes)?;
    restate(dest, |manifest| {
        manifest.extract = Some(Sha256::digest(&bytes).into());
    })
}

/// Reads the extract `bundle.cbor` states by its hash.
fn read_extract(dir: &Path, stated: &Hash) -> Result<Vec<RecordsPartition>, BundleError> {
    let bytes = match fs::read(dir.join(EXTRACT_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(BundleError::Extract("it is missing".into()));
        }
        Err(e) => return Err(e.into()),
    };
    if Hash::from(Sha256::digest(&bytes)) != *stated {
        return Err(BundleError::Extract(
            "it is not the file the bundle was written with".into(),
        ));
    }
    let v = cbor::decode(&bytes).map_err(|e| BundleError::Extract(e.to_string()))?;
    let Some(Value::Array(partitions)) = v.get("partitions") else {
        return Err(BundleError::Extract("it has no `partitions`".into()));
    };
    partitions
        .iter()
        .map(|p| RecordsPartition::from_value(p).map_err(|e| BundleError::Extract(e.to_string())))
        .collect()
}

/// Why a bundle could not be written or opened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BundleError {
    /// The file system failed.
    #[error("bundle: {0}")]
    Io(String),
    /// `bundle.cbor` is wrong.
    #[error("bundle: manifest: {0}")]
    Manifest(&'static str),
    /// `keys.seg` is not a sequence of key records, or the chain does not verify.
    #[error("bundle: keys: {0}")]
    Keys(String),
    /// `extract.cbor`, which `bundle.cbor` states, is missing, changed or does not read.
    #[error("bundle: the extract: {0}")]
    Extract(String),
    /// The log refused.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The checkpoint store refused.
    #[error(transparent)]
    Checkpoints(#[from] CheckpointStoreError),
    /// The key chain is broken.
    #[error(transparent)]
    Chain(#[from] ChainError),
    /// A partition's files are not what `bundle.cbor` says the bundle holds: the bundle
    /// lost part of itself after it was written.
    #[error(
        "bundle: partition {partition:#018x} holds {found} records where the bundle was \
         written with {stated}, or other records: part of the bundle is missing or changed"
    )]
    Head {
        /// The partition.
        partition: u64,
        /// The size `bundle.cbor` states.
        stated: u64,
        /// The size the files give; the stated one where only the root differs.
        found: u64,
    },
    /// A partition's checkpoints or segment manifests are fewer, or more, than
    /// `bundle.cbor` says the bundle was written with (0103 A22).
    #[error(
        "bundle: partition {partition:#018x} has {} checkpoints and {} segment manifests where \
         the bundle was written with {} and {}: part of the bundle is missing or changed",
        found.0, found.1, stated.0, stated.1
    )]
    Signed {
        /// The partition.
        partition: u64,
        /// The checkpoints and manifests `bundle.cbor` states.
        stated: (u64, u64),
        /// Those the files hold.
        found: (u64, u64),
    },
    /// What was read from the log does not fold to the root the log keeps: a header, a leaf
    /// or a tree node is damaged there (01 §8.2; 0103 A19). The bundle is not finished.
    #[error(
        "bundle: partition {partition:#018x} is damaged in the log: its {size} records fold \
         to {read}, and its tree's root is {kept}; the bundle was not finished"
    )]
    Damaged {
        /// The partition.
        partition: u64,
        /// Its size.
        size: u64,
        /// The root of the records read, in hex.
        read: String,
        /// The root the log keeps, in hex.
        kept: String,
    },
    /// The destination exists and is not empty.
    #[error("bundle: {0} is not empty")]
    NotEmpty(PathBuf),
}

impl From<std::io::Error> for BundleError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Writes a backup bundle of `partitions` from `store` and `checkpoints` to `dest`, which
/// must not exist or be empty: every slot as it is. `key_records` are the `key:` records
/// of the config partition that signs these partitions, in order. Returns what
/// [`add_extract`] has still to add, after which [`finish`] says that the bundle is whole.
pub async fn export<S: LogStore, C: CheckpointStore>(
    store: &S,
    checkpoints: &C,
    partitions: &[BundlePartition],
    key_records: &[Record],
    created: u64,
    dest: &Path,
) -> Result<Needs, BundleError> {
    export_scoped(
        store,
        checkpoints,
        partitions,
        key_records,
        created,
        dest,
        "backup",
        &BTreeMap::new(),
    )
    .await
}

/// Writes a bundle of `scope` (0103 §1), leaving out of each `(partition, offset)` what
/// `withhold` says and listing it in `withheld.cbor`; everything else as it is. Returns
/// what the records written rest on that the partitions do not hold, for the caller to
/// add with [`add_extract`]. The bundle says that it is not finished until [`finish`].
#[allow(clippy::too_many_arguments)]
pub async fn export_scoped<S: LogStore, C: CheckpointStore>(
    store: &S,
    checkpoints: &C,
    partitions: &[BundlePartition],
    key_records: &[Record],
    created: u64,
    dest: &Path,
    scope: &str,
    withhold: &BTreeMap<(u64, u64), Withhold>,
) -> Result<Needs, BundleError> {
    if dest.exists() && fs::read_dir(dest)?.next().is_some() {
        return Err(BundleError::NotEmpty(dest.to_path_buf()));
    }
    durable::create_dir_all(dest)?;
    let mut out = SegmentStore::open(dest)?;
    let mut cps = FileCheckpoints::new(dest);
    let mut left_out: BTreeMap<u64, WithheldList> = BTreeMap::new();
    let mut written = partitions.to_vec();
    let bundled: BTreeSet<u64> = partitions.iter().map(|p| p.partition).collect();
    let mut needs = Needs::default();
    for (p, w) in partitions.iter().zip(&mut written) {
        let head = store.head(p.partition).await?;
        out.create_partition(p.partition, head.segments).await?;
        for offset in 0..head.size {
            let slot = store.read(p.partition, offset).await?;
            match (withhold.get(&(p.partition, offset)), &slot) {
                (Some(Withhold::Record), _) => {
                    let leaf = slot.leaf();
                    out.append_slot(p.partition, Slot::Compacted { leaf })
                        .await?;
                    left_out
                        .entry(p.partition)
                        .or_default()
                        .insert(offset, None);
                }
                (Some(w @ (Withhold::Parts(_) | Withhold::AllParts)), Slot::Record(r)) => {
                    let present: Vec<usize> = r
                        .body()
                        .parts()
                        .iter()
                        .enumerate()
                        .filter(|(_, part)| !part.is_erased())
                        .map(|(i, _)| i)
                        .collect();
                    let parts: Vec<usize> = match w {
                        Withhold::Parts(want) => {
                            present.into_iter().filter(|i| want.contains(i)).collect()
                        }
                        _ => present,
                    };
                    needs.note(r, &parts, &bundled);
                    out.append_slot(p.partition, slot.clone()).await?;
                    if !parts.is_empty() {
                        out.erase_parts(p.partition, offset, &parts).await?;
                        left_out
                            .entry(p.partition)
                            .or_default()
                            .insert(offset, Some(parts));
                    }
                }
                _ => {
                    if let Slot::Record(r) = &slot {
                        needs.note(r, &[], &bundled);
                    }
                    out.append_slot(p.partition, slot).await?;
                }
            }
        }
        let signed = checkpoints.list(p.partition).await?;
        let manifests = checkpoints.manifests(p.partition).await?;
        cps.write_all(p.partition, &signed, &manifests)?;
        w.signed = Some((signed.len() as u64, manifests.len() as u64));
        let wrote = out.head(p.partition).await?;
        // The files fold the headers read; the log's root comes from the tree it kept as
        // each was appended. The bundle's own checks compare it with itself, so this is
        // where damage that no checkpoint covers yet shows.
        if (wrote.size, wrote.root) != (head.size, head.root) {
            return Err(BundleError::Damaged {
                partition: p.partition,
                size: head.size,
                read: hex(&wrote.root),
                kept: hex(&head.root),
            });
        }
        w.head = Some((wrote.size, wrote.root));
    }
    let mut keys = Vec::new();
    for r in key_records {
        keys.extend_from_slice(&r.encode());
    }
    fs::write(dest.join(KEYS_FILE), keys)?;
    if !left_out.is_empty() {
        write_value(&dest.join(WITHHELD_FILE), &withheld_to_value(&left_out))?;
    }
    let manifest = BundleManifest {
        format: BUNDLE_FORMAT,
        created,
        partitions: written,
        scope: scope.to_string(),
        sealed: None,
        extract: None,
        finished: Some(false),
        blobs: None,
        files: BTreeMap::new(),
    };
    write_value(&dest.join(MANIFEST_FILE), &manifest.to_value())?;
    Ok(needs)
}

/// Writes `value`, one of a bundle's own, as the file at `path`.
fn write_value(path: &Path, value: &Value) -> Result<(), BundleError> {
    let bytes = cbor::encode(value).expect("a bundle's own values encode");
    Ok(fs::write(path, bytes)?)
}

fn withheld_to_value(w: &BTreeMap<u64, WithheldList>) -> Value {
    Value::map(
        w.iter()
            .map(|(partition, list)| {
                (
                    Value::Int(i128::from(*partition)),
                    Value::Array(
                        list.iter()
                            .map(|(offset, parts)| {
                                Value::Array(vec![
                                    Value::Int(i128::from(*offset)),
                                    parts.as_ref().map_or(Value::Null, |ps| {
                                        Value::Array(
                                            ps.iter().map(|i| Value::Int(*i as i128)).collect(),
                                        )
                                    }),
                                ])
                            })
                            .collect(),
                    ),
                )
            })
            .collect(),
    )
}

fn withheld_from_value(v: &Value) -> Result<BTreeMap<u64, WithheldList>, BundleError> {
    let bad = || BundleError::Manifest("withheld list");
    let Value::Map(entries) = v else {
        return Err(bad());
    };
    let mut out = BTreeMap::new();
    for (k, list) in entries {
        let partition = k.as_u64().ok_or_else(bad)?;
        let Value::Array(items) = list else {
            return Err(bad());
        };
        let mut l = WithheldList::new();
        for item in items {
            let Value::Array(pair) = item else {
                return Err(bad());
            };
            let [offset, parts] = pair.as_slice() else {
                return Err(bad());
            };
            let offset = offset.as_u64().ok_or_else(bad)?;
            let parts = match parts {
                Value::Null => None,
                Value::Array(ps) => Some(
                    ps.iter()
                        .map(|p| {
                            p.as_u64()
                                .and_then(|n| usize::try_from(n).ok())
                                .ok_or_else(bad)
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                _ => return Err(bad()),
            };
            l.insert(offset, parts);
        }
        out.insert(partition, l);
    }
    Ok(out)
}

/// What a statement says of a partition, in one text: its name, whose it is where that is
/// known to be a tenant's, and its policies, being history, integrity, export and hash.
fn registration(tenant: Option<&str>, name: &str, policies: [&str; 4]) -> String {
    let whose = tenant.map_or(String::new(), |t| format!(" of `{t}`"));
    let [history, integrity, export, hash] = policies;
    format!(
        "`{name}`{whose}, history {history}, integrity {integrity}, export {export}, hash {hash}"
    )
}

/// [`registration`] of a `graph:` record in the `config` of `tenant`.
fn registered((tenant, graph): &(Option<String>, GraphEntry)) -> String {
    let policies = [
        graph.history.map_or("none", History::as_str),
        graph.integrity.map_or("none", Integrity::as_str),
        graph.export.as_str(),
        graph.hash.as_deref().unwrap_or("none"),
    ];
    registration(tenant.as_deref(), &graph.name, policies)
}

/// What the `config` partitions of a bundle say.
#[derive(Debug, Default)]
struct Configs<'a> {
    /// The key chain of each tenant, by its slug, where it verifies: a bundle of a whole
    /// instance holds them all, and `keys.seg` is then the instance's own.
    chains: BTreeMap<&'a str, KeyChain>,
    /// The `graph:` records, of the bundle's partitions and of any other.
    graphs: Registrations,
}

impl Configs<'_> {
    /// The history policy of `p`: its `graph:` record's, or its registry row's where the
    /// bundle holds no such record.
    fn history(&self, p: &BundlePartition) -> Option<History> {
        let row = p.registry.as_ref().and_then(|r| History::parse(&r.history));
        self.graphs.history(p.partition, &p.name, row)
    }

    /// What of the bundle says other things of `p` than the record that registered it: a
    /// later record, its registry row, or, where it has none, as in an export, its name.
    fn disagreement(&self, p: &BundlePartition) -> Option<Problem> {
        let (first, later) = self.graphs.of(p.partition).split_first()?;
        let signed = registered(first);
        let row = p.registry.as_ref().map(|r| r.registration(&p.name));
        let differs = |stated: &String| *stated != signed;
        if let Some(stated) = later.iter().map(registered).chain(row).find(differs) {
            return Some(Problem::Registration { signed, stated });
        }
        (p.name != first.1.name).then(|| Problem::Registration {
            signed,
            stated: format!("`{}`", p.name),
        })
    }
}

/// How much of a partition one read takes, where it is read through: slots, and bytes past
/// the first of them.
const BLOCK: (usize, u64) = (8192, 32 << 20);

/// Why an extract's partition proves nothing, by the first thing wrong with it.
fn unproved(report: &PartitionReport) -> Option<String> {
    let why = report.problems.first()?;
    Some(format!("the extract does not prove it: {why}"))
}

/// An opened bundle.
#[derive(Debug)]
pub struct Bundle {
    dir: PathBuf,
    manifest: BundleManifest,
    store: SegmentStore,
    checkpoints: FileCheckpoints,
    chain: KeyChain,
    withheld: BTreeMap<u64, WithheldList>,
    extract: Vec<RecordsPartition>,
}

/// The records of one kind that a bundle holds of one tenant ([`Bundle::records_of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held<'a> {
    /// The tenant, where the bundle says whose its partitions are.
    pub tenant: Option<&'a str>,
    /// Whether these are every such record of the tenant's, from the partition itself, and
    /// not those an extract carries.
    pub whole: bool,
    /// Whether an extract left out some it names, past its checkpoint or shown as a leaf.
    pub partial: bool,
    /// Why the extract does not prove them, where it does not; `records` is then empty.
    pub wrong: Option<String>,
    /// The records, ascending by offset.
    pub records: Vec<Record>,
}

impl Bundle {
    /// Opens a bundle, indexing its partitions and checking its key chain.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, BundleError> {
        let dir = dir.into();
        let manifest = cbor::decode(&fs::read(dir.join(MANIFEST_FILE))?)
            .map_err(|_| BundleError::Manifest("not canonical CBOR"))?;
        let manifest = BundleManifest::from_value(&manifest)?;
        let keys = fs::read(dir.join(KEYS_FILE))?;
        let mut records = Vec::new();
        let mut pos = 0;
        while pos < keys.len() {
            let (v, len) =
                cbor::decode_prefix(&keys[pos..]).map_err(|e| BundleError::Keys(e.to_string()))?;
            records.push(Record::from_value(&v).map_err(|e| BundleError::Keys(e.to_string()))?);
            pos += len;
        }
        let chain = KeyChain::from_records(&records)?;
        let store = SegmentStore::open(&dir)?;
        for p in &manifest.partitions {
            let Some((stated, root)) = p.head else {
                continue;
            };
            // A partition whose directory is gone holds nothing.
            let found = store
                .head_of(p.partition)
                .map_or((0, scatter_log::tree::empty_root()), |h| (h.size, h.root));
            if found != (stated, root) {
                return Err(BundleError::Head {
                    partition: p.partition,
                    stated,
                    found: found.0,
                });
            }
        }
        let checkpoints = FileCheckpoints::new(&dir);
        for p in &manifest.partitions {
            let Some(stated) = p.signed else { continue };
            let found = checkpoints.count(p.partition)?;
            if found != stated {
                return Err(BundleError::Signed {
                    partition: p.partition,
                    stated,
                    found,
                });
            }
        }
        let withheld = match fs::read(dir.join(WITHHELD_FILE)) {
            Ok(bytes) => withheld_from_value(
                &cbor::decode(&bytes).map_err(|_| BundleError::Manifest("withheld list"))?,
            )?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        let extract = match &manifest.extract {
            Some(stated) => read_extract(&dir, stated)?,
            None => Vec::new(),
        };
        Ok(Self {
            dir,
            manifest,
            store,
            checkpoints,
            chain,
            withheld,
            extract,
        })
    }

    /// The directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What `bundle.cbor` says.
    #[must_use]
    pub fn manifest(&self) -> &BundleManifest {
        &self.manifest
    }

    /// The partitions as a log.
    #[must_use]
    pub fn store(&self) -> &SegmentStore {
        &self.store
    }

    /// The checkpoints and manifests.
    #[must_use]
    pub fn checkpoints(&self) -> &FileCheckpoints {
        &self.checkpoints
    }

    /// The key chain from `keys.seg`.
    #[must_use]
    pub fn chain(&self) -> &KeyChain {
        &self.chain
    }

    /// What the bundle says it withheld on purpose, by partition (0006 A30).
    #[must_use]
    pub fn withheld(&self) -> &BTreeMap<u64, WithheldList> {
        &self.withheld
    }

    /// The extract: records of other partitions that the bundle's own rest on (01 §8.5).
    #[must_use]
    pub fn extract(&self) -> &[RecordsPartition] {
        &self.extract
    }

    /// Checks the extract, one report per partition: each checkpoint against the bundle's
    /// key chain, and each record against its checkpoint.
    #[must_use]
    pub fn verify_extract(&self) -> Vec<PartitionReport> {
        self.extract.iter().map(|p| p.verify(&self.chain)).collect()
    }

    /// The leaf of every record the extract carries, or why its proof does not hold.
    fn proved(&self) -> Extract {
        let mut out = Extract::new();
        for (p, report) in self.extract.iter().zip(self.verify_extract()) {
            let wrong = unproved(&report);
            for e in &p.entries {
                let leaf = wrong.clone().map_or(Ok(e.shown.leaf()), Err);
                out.insert((p.partition, e.offset), leaf);
            }
        }
        out
    }

    /// The tenant of a partition of the bundle, where the bundle says.
    #[must_use]
    pub fn tenant_of(&self, partition: u64) -> Option<&str> {
        self.manifest
            .partitions
            .iter()
            .find(|p| p.partition == partition)?
            .registry
            .as_ref()?
            .tenant
            .as_deref()
    }

    /// The one tenant whose partitions the bundle holds, and so the one its extract is of:
    /// `None` where it holds several's, or does not say.
    fn sole_tenant(&self) -> Option<&str> {
        let mut tenants = self
            .manifest
            .partitions
            .iter()
            .filter_map(|p| p.registry.as_ref()?.tenant.as_deref());
        let first = tenants.next()?;
        tenants.all(|t| t == first).then_some(first)
    }

    /// The records of `payload_type` in the partitions named `name`: all of them, where
    /// the bundle holds the partition, and those its extract carries, where it does not.
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn records_of(
        &self,
        name: &str,
        payload_type: &str,
    ) -> Result<Vec<Held<'_>>, BundleError> {
        let mut out = Vec::new();
        for p in self.manifest.partitions.iter().filter(|p| p.name == name) {
            let mut records = Vec::new();
            for offset in 0..self.store.head(p.partition).await?.size {
                if let Slot::Record(r) = self.store.read(p.partition, offset).await?
                    && r.header().payload_type == payload_type
                {
                    records.push(r);
                }
            }
            out.push(Held {
                tenant: p.registry.as_ref().and_then(|r| r.tenant.as_deref()),
                whole: true,
                partial: false,
                wrong: None,
                records,
            });
        }
        for p in self.extract.iter().filter(|p| p.name == name) {
            let wrong = unproved(&p.verify(&self.chain));
            let records = p
                .entries
                .iter()
                .filter(|_| wrong.is_none())
                .filter_map(|e| match &e.shown {
                    Shown::Record { record, .. } => Some(record.clone()),
                    Shown::Leaf(_) => None,
                })
                .filter(|r| r.header().payload_type == payload_type)
                .collect();
            out.push(Held {
                tenant: self.sole_tenant(),
                whole: false,
                partial: !p.pending.is_empty()
                    || p.entries.iter().any(|e| matches!(e.shown, Shown::Leaf(_))),
                wrong,
                records,
            });
        }
        Ok(out)
    }

    /// Reads a partition's slots in order, each handed to `each` with its offset, a block at
    /// a time.
    fn walk(&self, partition: u64, mut each: impl FnMut(u64, Slot)) -> Result<(), BundleError> {
        let mut offset = 0;
        loop {
            let slots = self.store.read_range(partition, offset, BLOCK.0, BLOCK.1)?;
            if slots.is_empty() {
                return Ok(());
            }
            for slot in slots {
                each(offset, slot);
                offset += 1;
            }
        }
    }

    /// Reads the `config` partitions for their key chains and `graph:` records. What does
    /// not read is left out: the partition's own report says so.
    fn configs(&self) -> Configs<'_> {
        let mut out = Configs::default();
        let mut configs: Vec<&BundlePartition> = self.manifest.partitions.iter().collect();
        configs.retain(|p| p.name == "config");
        configs.sort_by_key(|p| p.partition);
        for config in configs {
            let tenant = self.tenant_of(config.partition);
            let mut keys = Vec::new();
            let _ = self.walk(config.partition, |_, slot| {
                let Slot::Record(r) = slot else { return };
                if KeyChain::is_key_record(&r) {
                    keys.push(r);
                } else {
                    out.graphs.note(tenant, &r);
                }
            });
            if let Some(tenant) = tenant
                && let Ok(chain) = KeyChain::from_records(&keys)
            {
                out.chains.insert(tenant, chain);
            }
        }
        out
    }

    /// The partitions that `configs` registers and the bundle, if it is a backup, does not
    /// hold.
    fn missing(&self, configs: &Configs<'_>) -> Vec<Lost> {
        if self.manifest.scope != "backup" {
            return Vec::new();
        }
        let partitions = self.manifest.partitions.iter();
        let held: BTreeSet<u64> = partitions.map(|p| p.partition).collect();
        configs
            .graphs
            .missing(|partition| held.contains(&partition))
    }

    /// What is wrong with the file at `path`, whose hash `bundle.cbor` states: that it is
    /// not there, or not the file the bundle was finished with. `None` where it is, and
    /// where the bundle states no such file.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<String> {
        let stated = self.manifest.files.get(path)?;
        let found = match fs::read(self.dir.join(path)) {
            Ok(bytes) => Hash::from(Sha256::digest(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Some(format!("`{path}` is missing"));
            }
            Err(e) => return Some(format!("`{path}`: {e}")),
        };
        (found != *stated).then(|| {
            format!("`{path}` is changed, or is another bundle's: it is not the file this one was written with")
        })
    }

    /// The records the bundle's partitions have lost, and the partitions a backup lacks
    /// (01 §8.3; 0006 A82, A83), as [`Bundle::verify`] finds them, without the rest of what
    /// it checks: what a restore asks before it makes anything.
    ///
    /// # Errors
    ///
    /// The store's.
    pub fn lost(&self) -> Result<Vec<Lost>, BundleError> {
        let configs = self.configs();
        let mut out = self.missing(&configs);
        for p in &self.manifest.partitions {
            if configs.history(p) != Some(History::Full) {
                continue;
            }
            let listed = self.withheld_from(p.partition);
            let mut runs = Vec::new();
            self.walk(p.partition, |offset, slot| {
                let whole = listed.is_some_and(|w| matches!(w.get(&offset), Some(None)));
                if matches!(slot, Slot::Compacted { .. }) && !whole {
                    Lost::extend(&mut runs, offset);
                }
            })?;
            if !runs.is_empty() {
                out.push(Lost {
                    partition: Some(p.partition),
                    tenant: self.tenant_of(p.partition).map(str::to_string),
                    name: p.name.clone(),
                    runs,
                });
            }
        }
        Ok(out)
    }

    /// What the bundle accounts for as withheld from a partition: nothing where its scope
    /// withholds nothing (0103 §1; 0006 A81).
    fn withheld_from(&self, partition: u64) -> Option<&WithheldList> {
        let list = self.withheld.get(&partition)?;
        (self.manifest.scope == "export").then_some(list)
    }

    /// Verifies every partition in the bundle, one report each, in manifest order. A
    /// tenant's partitions are checked under the tenant's own key chain, as a bundle of
    /// that tenant alone would check them, and its chain against the instance's where the
    /// bundle holds both (01 §8.3; 0006 A73). One whose chain does not verify is checked
    /// under the instance's, and its `config` partition's report says so. The authorities
    /// that attestations cite are looked up in the bundle's partitions and then in its
    /// extract, whose own checks are [`Bundle::verify_extract`]'s. What the bundle lists as
    /// withheld is accounted for where the manifest says it is an export, and is a problem
    /// where it does not (0103 §1; 0006 A81). Each partition is held to the history policy
    /// its `graph:` record states, or its registry row where the bundle has no such record
    /// (01 §8.1; 0006 A83); and one that a backup lacks is a problem of the `config` that
    /// registers it.
    pub async fn verify(
        &self,
        level: Level,
        actor_keys: Option<KeyLookup<'_>>,
        part_names: Option<PartNames<'_>>,
    ) -> Vec<Report> {
        let mut reports = Vec::new();
        let configs = self.configs();
        let missing = self.missing(&configs);
        let extract = self.proved();
        let whole = self
            .manifest
            .partitions
            .iter()
            .any(|p| p.partition == CONFIG_PARTITION);
        for p in &self.manifest.partitions {
            let withheld = self.withheld_from(p.partition);
            let tenant = self.tenant_of(p.partition);
            let what = Verify {
                partition: p.partition,
                origin: &p.origin,
                chain: tenant
                    .and_then(|t| configs.chains.get(t))
                    .unwrap_or(&self.chain),
                instance_chain: (whole && tenant.is_some()).then_some(&self.chain),
                level,
                actor_keys,
                extract: Some(&extract),
                part_names,
                is_config: p.name == "config",
                withheld,
                history: configs.history(p),
            };
            let mut report = verify(&self.store, &self.checkpoints, &what).await;
            report.problems.extend(configs.disagreement(p));
            for lost in &missing {
                if let Some(partition) = lost.partition
                    && p.name == "config"
                    && lost.tenant.as_deref() == tenant
                {
                    let name = lost.name.clone();
                    report.problems.push(Problem::Missing { partition, name });
                }
            }
            if let Some(list) = self.withheld.get(&p.partition)
                && withheld.is_none()
            {
                report.problems.push(Problem::WithheldList {
                    records: list.len(),
                });
            }
            reports.push(report);
        }
        reports
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use scatter_log::conformance::draft;
    use scatter_log::genesis::Genesis;
    use scatter_log::memory::MemoryStore;
    use scatter_log::registry::{GraphRegistry, KeyEntry, Scope};
    use scatter_log::tree::Segments;

    use crate::checkpoint::{instance_origin, tenant_origin};
    use crate::checkpoints::{MemoryCheckpoints, checkpoint, segment_manifest};

    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let dest = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &dest);
            } else {
                fs::copy(entry.path(), dest).unwrap();
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn export_open_verify() {
        pollster::block_on(async {
            let dest = std::env::temp_dir().join(format!("scatter-bundle-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dest);
            let key = SigningKey::from_bytes(&[21; 32]);
            let mut store = MemoryStore::new();
            // Founded as an instance founds its config (0015 A52).
            let mut genesis = Genesis {
                partition: CONFIG_PARTITION,
                scope: Scope::Instance,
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
                crate::attest::founding_attestation(&key, &content, &comment, None).unwrap();
            genesis
                .append(&mut store, &GraphRegistry::embedded())
                .await
                .unwrap();
            let config_origin = instance_origin("farm.example", "config");
            let local_origin = tenant_origin("librarybase.org", "local");
            store
                .create_partition(7, Segments::new(1).unwrap())
                .await
                .unwrap();
            let mut cps = MemoryCheckpoints::new();
            for n in 0..5 {
                store.append(7, draft(n)).await.unwrap();
            }
            store.erase_parts(7, 1, &[ATTESTATION]).await.unwrap();
            store.compact(7, &[2]).await.unwrap();
            cps.put(
                7,
                &checkpoint(&store, 7, &local_origin, &key).await.unwrap(),
            )
            .await
            .unwrap();
            cps.put_manifest(
                7,
                0,
                &segment_manifest(&store, 7, 0, &local_origin, &key)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
            cps.put(
                0,
                &checkpoint(&store, 0, &config_origin, &key).await.unwrap(),
            )
            .await
            .unwrap();
            let key_records = vec![store.read(0, 0).await.unwrap().record().unwrap().clone()];

            let partitions = vec![
                BundlePartition {
                    partition: 0,
                    name: "config".into(),
                    origin: config_origin.clone(),
                    registry: None,
                    head: None,
                    signed: None,
                },
                BundlePartition {
                    partition: 7,
                    name: "local".into(),
                    origin: local_origin.clone(),
                    registry: Some(PartitionRegistry {
                        tenant: Some("wiki".into()),
                        graph_iri: "https://wiki.example/graph/local".into(),
                        history: "latest".into(),
                        integrity: "hashed".into(),
                        export: "public".into(),
                        hash: "sha-256".into(),
                    }),
                    head: None,
                    signed: None,
                },
            ];
            export(&store, &cps, &partitions, &key_records, 123, &dest)
                .await
                .unwrap();
            assert!(dest.join("bundle.cbor").exists());
            assert!(dest.join("keys.seg").exists());
            assert!(dest.join("0000000000000007/00000002.seg").exists());
            assert!(dest.join("0000000000000007/checkpoints.seg").exists());
            assert!(dest.join("0000000000000007/manifests.seg").exists());
            assert!(matches!(
                export(&store, &cps, &partitions, &key_records, 123, &dest).await,
                Err(BundleError::NotEmpty(_))
            ));

            let bundle = Bundle::open(&dest).unwrap();
            assert_eq!(bundle.manifest().created, 123);
            assert_eq!(bundle.manifest().format, 2);
            // The bundle states each partition's head and how often it was signed, whatever
            // the caller gave (0103 A13, A22).
            let stated: Vec<BundlePartition> = {
                let mut out = partitions.clone();
                for p in &mut out {
                    let h = store.head(p.partition).await.unwrap();
                    p.head = Some((h.size, h.root));
                    p.signed = Some((1, u64::from(p.partition == 7)));
                }
                out
            };
            assert_eq!(bundle.manifest().partitions, stated);
            assert_eq!(bundle.chain().keys().len(), 1);
            assert_eq!(bundle.store().partitions().await.unwrap(), vec![0, 7]);
            assert_eq!(
                bundle.store().head(7).await.unwrap(),
                store.head(7).await.unwrap()
            );
            for offset in 0..5 {
                assert_eq!(
                    bundle.store().read(7, offset).await.unwrap(),
                    store.read(7, offset).await.unwrap()
                );
            }
            // The erased attestation at offset 1 has no erase record: the one problem.
            let reports = bundle.verify(Level::Bodies, None, None).await;
            assert_eq!(reports.len(), 2);
            assert!(reports[0].is_clean(), "{:?}", reports[0].problems);
            assert_eq!(
                reports[1].problems,
                vec![Problem::Erasure { offset: 1, part: 2 }]
            );
            assert_eq!(reports[1].compacted, 1);
            assert_eq!(reports[1].checkpoints, 1);
            assert_eq!(reports[1].manifests, 1);
            let reports = bundle.verify(Level::Structure, None, None).await;
            assert!(reports.iter().all(Report::is_clean));

            // 0103 §1 (A13): a bundle that lost its last segment file, or a whole
            // partition, no longer opens: each is otherwise a shorter log that reads whole.
            let cut = dest.with_extension("cut");
            for lost in ["0000000000000007/00000002.seg", "0000000000000007"] {
                let _ = fs::remove_dir_all(&cut);
                copy_dir(&dest, &cut);
                let path = cut.join(lost);
                if path.is_dir() {
                    fs::remove_dir_all(&path).unwrap();
                } else {
                    fs::remove_file(&path).unwrap();
                }
                assert!(
                    matches!(
                        Bundle::open(&cut),
                        Err(BundleError::Head {
                            partition: 7,
                            stated: 5,
                            ..
                        })
                    ),
                    "{lost}"
                );
            }

            // 0103 A22: nor does one that lost its checkpoints or its manifests, which is
            // otherwise a log that was never signed.
            for (lost, left) in [("checkpoints.seg", (0, 1)), ("manifests.seg", (1, 0))] {
                let _ = fs::remove_dir_all(&cut);
                copy_dir(&dest, &cut);
                fs::remove_file(cut.join("0000000000000007").join(lost)).unwrap();
                match Bundle::open(&cut) {
                    Err(BundleError::Signed {
                        partition: 7,
                        stated: (1, 1),
                        found,
                    }) => assert_eq!(found, left),
                    other => panic!("{lost}: {other:?}"),
                }
            }

            // 0103 A21: a bundle of format 1, with a file for each and no counts, reads and
            // verifies as it did; one of a format to come is refused.
            let _ = fs::remove_dir_all(&cut);
            copy_dir(&dest, &cut);
            for (partition, kind, name) in [
                (
                    "0000000000000000",
                    "checkpoints",
                    "00000000000000000001.txt",
                ),
                (
                    "0000000000000007",
                    "checkpoints",
                    "00000000000000000005.txt",
                ),
                ("0000000000000007", "manifests", "00000000.txt"),
            ] {
                let dir = cut.join(partition);
                let held = fs::read(dir.join(kind).with_extension("seg")).unwrap();
                let Value::Array(pair) = cbor::decode(&held).unwrap() else {
                    panic!("one pair");
                };
                fs::remove_file(dir.join(kind).with_extension("seg")).unwrap();
                fs::create_dir_all(dir.join(kind)).unwrap();
                fs::write(dir.join(kind).join(name), pair[1].as_text().unwrap()).unwrap();
            }
            let mut old = bundle.manifest().clone();
            old.format = 1;
            for p in &mut old.partitions {
                p.signed = None;
            }
            let write = |m: &BundleManifest| {
                let bytes = cbor::encode(&m.to_value()).unwrap();
                fs::write(cut.join("bundle.cbor"), bytes).unwrap();
            };
            write(&old);
            let sealed = Beside {
                sealed: Some(false),
                ..Beside::default()
            };
            finish(&cut, &sealed).unwrap();
            let opened = Bundle::open(&cut).unwrap();
            assert_eq!(opened.manifest().format, 1, "what it is, it stays");
            assert_eq!(opened.manifest().sealed, Some(false));
            assert_eq!(
                opened.verify(Level::Bodies, None, None).await,
                bundle.verify(Level::Bodies, None, None).await
            );
            old.format = 3;
            write(&old);
            assert!(matches!(
                Bundle::open(&cut),
                Err(BundleError::Manifest("unsupported format"))
            ));
            let _ = fs::remove_dir_all(&cut);

            // An export-scope bundle (0103 §1; 0006 A30): what it withholds is listed and
            // accounted for, and verify still reports the unlisted erasure at offset 1.
            let scoped = dest.with_extension("scoped");
            let _ = fs::remove_dir_all(&scoped);
            let withhold: BTreeMap<(u64, u64), Withhold> = [
                ((7, 0), Withhold::AllParts),
                ((7, 4), Withhold::Parts(vec![scatter_log::body::COMMENT])),
                ((7, 3), Withhold::Record),
            ]
            .into_iter()
            .collect();
            export_scoped(
                &store,
                &cps,
                &partitions,
                &key_records,
                124,
                &scoped,
                "export",
                &withhold,
            )
            .await
            .unwrap();
            let bundle = Bundle::open(&scoped).unwrap();
            assert_eq!(bundle.manifest().scope, "export");
            let withheld_list = &bundle.withheld()[&7];
            assert_eq!(withheld_list.get(&3), Some(&None));
            assert_eq!(withheld_list.get(&4), Some(&Some(vec![1])));
            assert!(matches!(
                bundle.store().read(7, 3).await.unwrap(),
                Slot::Compacted { .. }
            ));
            let reports = bundle.verify(Level::Bodies, None, None).await;
            assert!(reports[0].is_clean(), "{:?}", reports[0].problems);
            assert_eq!(
                reports[1].problems,
                vec![Problem::Erasure { offset: 1, part: 2 }],
                "only the unlisted erasure"
            );
            assert_eq!(reports[1].withheld, 3);
            // Without its list, the withheld parts are unaccounted erasures.
            fs::remove_file(scoped.join("withheld.cbor")).unwrap();
            let reports = Bundle::open(&scoped)
                .unwrap()
                .verify(Level::Bodies, None, None)
                .await;
            assert!(reports[1].problems.len() > 1, "{:?}", reports[1].problems);
            fs::remove_dir_all(&scoped).unwrap();

            // Tampering with a body is caught on open (strict decoding) or by verify.
            let seg = dest.join("0000000000000007/00000000.seg");
            let mut bytes = fs::read(&seg).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            fs::write(&seg, bytes).unwrap();
            assert!(Bundle::open(&dest).is_err());
            fs::remove_dir_all(&dest).unwrap();
        });
    }

    /// An `erase` record of the comment at `offset`, with why it erased in a part of its
    /// own, or in its content beside what it erased.
    fn erase_record(offset: u64, apart: bool) -> scatter_log::store::Draft {
        use scatter_log::body::{Body, Part};
        let text = Value::text;
        let why = vec![
            (text("reason"), text("legal")),
            (text("authority"), text("7")),
        ];
        let offsets = Value::Array(vec![Value::Int(i128::from(offset))]);
        let mut content = vec![
            (
                text("targets"),
                Value::map(vec![(text("offsets"), offsets)]),
            ),
            (text("parts"), Value::Array(vec![text("comment")])),
        ];
        let mut own = None;
        if apart {
            own = Some(Part::of(&Value::map(why)).unwrap());
        } else {
            content.extend(why);
        }
        let actor = Value::map(vec![(text("actor"), text("local:1"))]);
        let mut body = Body::core(&Value::map(content), &Value::Null, &actor).unwrap();
        if let Some(part) = own {
            body.push(part).unwrap();
        }
        scatter_log::store::Draft {
            payload_type: crate::verify::PAYLOAD_ERASE.into(),
            key: None,
            revid: None,
            page_id: None,
            body,
            ..draft(20)
        }
    }

    /// 0103 §1; 01 §8.3 (0006 A81): what an export withholds of an `erase` record is listed and
    /// accounted for, its targets where it still names them and a count where it does not;
    /// a backup withholds nothing, so the same list in one is a problem and accounts for
    /// nothing. A bundle that states no scope is a backup.
    #[test]
    fn only_an_export_withholds() {
        pollster::block_on(async {
            let dest = std::env::temp_dir().join(format!("scatter-scope-{}", std::process::id()));
            let mut store = MemoryStore::new();
            store
                .create_partition(7, Segments::new(2).unwrap())
                .await
                .unwrap();
            for n in 0..4 {
                store.append(7, draft(n)).await.unwrap();
            }
            store.erase_parts(7, 1, &[COMMENT]).await.unwrap();
            store.erase_parts(7, 2, &[COMMENT]).await.unwrap();
            // Offset 4 says why in its content, and offset 5 in a part of its own.
            store.append(7, erase_record(1, false)).await.unwrap();
            store.append(7, erase_record(2, true)).await.unwrap();
            let partitions = [BundlePartition {
                partition: 7,
                name: "local".into(),
                origin: tenant_origin("librarybase.org", "local"),
                registry: None,
                head: None,
                signed: None,
            }];
            let withhold = BTreeMap::from([
                ((7, 4), Withhold::Parts(vec![CONTENT])),
                ((7, 5), Withhold::Parts(vec![3])),
            ]);
            let write = async |scope: &str| {
                let _ = fs::remove_dir_all(&dest);
                export_scoped(
                    &store,
                    &MemoryCheckpoints::new(),
                    &partitions,
                    &[],
                    9,
                    &dest,
                    scope,
                    &withhold,
                )
                .await
                .unwrap();
            };
            let verified = async |level| {
                let bundle = Bundle::open(&dest).unwrap();
                bundle.verify(level, None, None).await.remove(0)
            };
            write("export").await;
            let report = verified(Level::Bodies).await;
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!((report.erased, report.withheld), (2, 2));
            assert_eq!((report.opaque, report.unaccounted), (1, 1));

            let listed = Problem::WithheldList { records: 2 };
            let missing = [
                Problem::EraseRecord { offset: 4 },
                Problem::Erasure { offset: 1, part: 1 },
                Problem::Erasure { offset: 4, part: 0 },
                Problem::Erasure { offset: 5, part: 3 },
                listed.clone(),
            ];
            write("backup").await;
            for stated in [true, false] {
                if !stated {
                    let path = dest.join(MANIFEST_FILE);
                    let Value::Map(mut pairs) = cbor::decode(&fs::read(&path).unwrap()).unwrap()
                    else {
                        panic!("bundle.cbor is a map");
                    };
                    pairs.retain(|(k, _)| k.as_text() != Some("scope"));
                    fs::write(&path, cbor::encode(&Value::Map(pairs)).unwrap()).unwrap();
                }
                let report = verified(Level::Bodies).await;
                assert_eq!(report.problems, missing, "stated: {stated}");
                assert_eq!((report.withheld, report.opaque), (0, 0));
                let report = verified(Level::Structure).await;
                assert_eq!(report.problems, std::slice::from_ref(&listed));
            }
            let _ = fs::remove_dir_all(&dest);
        });
    }

    /// 01 §8.2 (0103 A24): a bundle says that it is not finished until it is, and then holds
    /// the files its writer named to their hashes, without which it reads as it did before
    /// it said either.
    #[test]
    fn a_bundle_says_that_it_is_finished_and_what_stands_beside_it() {
        pollster::block_on(async {
            let above = std::env::temp_dir().join(format!("scatter-ended-{}", std::process::id()));
            let _ = fs::remove_dir_all(&above);
            let dest = above.join("a/b");
            let (store, cps) = (MemoryStore::new(), MemoryCheckpoints::new());
            export(&store, &cps, &[], &[], 9, &dest).await.unwrap();
            let opened = || Bundle::open(&dest).unwrap();
            assert_eq!(opened().manifest().finished, Some(false));
            assert_eq!(opened().file("blobs.txt"), None, "it states none");

            let mut beside = Beside {
                sealed: Some(true),
                blobs: Some(false),
                files: vec!["blobs.txt".into(), "carried/manifest.cbor".into()],
            };
            fs::write(dest.join("blobs.txt"), "one").unwrap();
            finish(&dest, &beside).unwrap_err();
            assert_eq!(opened().manifest().finished, Some(false));
            fs::create_dir(dest.join("carried")).unwrap();
            fs::write(dest.join("carried/manifest.cbor"), "two").unwrap();
            finish(&dest, &beside).unwrap();
            let whole = opened();
            let said = whole.manifest();
            assert_eq!((said.sealed, said.blobs), (Some(true), Some(false)));
            assert_eq!(said.finished, Some(true));
            for path in &beside.files {
                assert_eq!(whole.file(path), None);
                fs::write(dest.join(path), "three").unwrap();
                assert!(whole.file(path).unwrap().contains("is changed"));
                fs::remove_file(dest.join(path)).unwrap();
                assert_eq!(whole.file(path).unwrap(), format!("`{path}` is missing"));
            }
            assert_eq!(whole.file("sealed/manifest.cbor"), None);

            beside.files.clear();
            finish(&dest, &beside).unwrap();
            let path = dest.join(MANIFEST_FILE);
            let Value::Map(mut pairs) = cbor::decode(&fs::read(&path).unwrap()).unwrap() else {
                panic!("bundle.cbor is a map");
            };
            pairs.retain(|(k, _)| !k.text_eq("finished") && !k.text_eq("blobs"));
            fs::write(&path, cbor::encode(&Value::Map(pairs)).unwrap()).unwrap();
            let before = opened().manifest().clone();
            assert_eq!((before.finished, before.blobs), (None, None));
            assert_eq!(before.sealed, Some(true));
            let _ = fs::remove_dir_all(&above);
        });
    }

    /// 01 §8.1, §8.3 (0006 A82, A83): whether an offset that holds a leaf alone is a lost
    /// record is told by the partition's `graph:` record, whatever `bundle.cbor` calls the
    /// partition, then by its registry row, and by neither where the bundle has neither; the
    /// two must agree, and so must every such record; what an export withholds whole is not
    /// lost; and a partition registered in a backup that lacks it is.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_graph_record_says_whether_a_leaf_alone_is_a_lost_record() {
        pollster::block_on(async {
            let dest = std::env::temp_dir().join(format!("scatter-lost-{}", std::process::id()));
            let registry = GraphRegistry::embedded();
            let part = |partition, name: &str, history: Option<&str>| BundlePartition {
                partition,
                name: name.into(),
                origin: tenant_origin("librarybase.org", name),
                registry: history.map(|h| PartitionRegistry {
                    tenant: Some("wiki".into()),
                    graph_iri: format!("https://librarybase.org/graph/{name}"),
                    history: h.into(),
                    integrity: "logged".into(),
                    export: "public".into(),
                    hash: "sha-256".into(),
                }),
                head: None,
                signed: None,
            };
            // The tenant's `config` registers its `local`, which keeps its full history, and
            // a source, which keeps the latest state; `other` stands in no record.
            let mut store = MemoryStore::new();
            for p in [5, 7, 8, 9] {
                let k = Segments::new(4).unwrap();
                store.create_partition(p, k).await.unwrap();
            }
            for (name, partition) in [("local", 7), ("source/mhc", 8)] {
                let (graph, _) = registry.lookup(name).unwrap();
                let entry = GraphEntry::source(graph, name.into(), partition, 4);
                let body = scatter_log::body::Body::core(
                    &entry.to_value().unwrap(),
                    &Value::Null,
                    &Value::Null,
                )
                .unwrap();
                let draft = scatter_log::Draft {
                    payload_type: scatter_log::registry::PAYLOAD_CONFIG.into(),
                    key: Some(entry.key()),
                    body,
                    ..draft(1)
                };
                store.append(5, draft).await.unwrap();
            }
            for p in [7, 8, 9] {
                for n in 0..5 {
                    store.append(p, draft(n)).await.unwrap();
                }
                store.compact(p, &[1, 2, 4]).await.unwrap();
            }
            let write = async |store: &MemoryStore,
                               partitions: &[BundlePartition],
                               scope: &str,
                               withhold| {
                let _ = fs::remove_dir_all(&dest);
                let cps = MemoryCheckpoints::new();
                export_scoped(store, &cps, partitions, &[], 9, &dest, scope, withhold)
                    .await
                    .unwrap();
                let bundle = Bundle::open(&dest).unwrap();
                let lost: Vec<(u64, u64)> = bundle
                    .lost()
                    .unwrap()
                    .iter()
                    .map(|l| (l.partition.unwrap(), l.records()))
                    .collect();
                (bundle.verify(Level::Structure, None, None).await, lost)
            };
            let lost = |first, last| Problem::Lost { first, last };
            let none = BTreeMap::new();

            // An export states no registry row: the record alone says.
            let of = |history: Option<&str>| {
                [
                    part(5, "config", history),
                    part(7, "local", history),
                    part(8, "source/mhc", None),
                    part(9, "other", None),
                ]
            };
            let (reports, found) = write(&store, &of(None), "export", &none).await;
            assert_eq!(found, [(7, 3)]);
            assert_eq!(reports[1].problems, [lost(1, 2), lost(4, 4)]);
            for (i, unjudged) in [(2, 0), (3, 3)] {
                assert!(reports[i].is_clean(), "{:?}", reports[i].problems);
                assert_eq!((reports[i].compacted, reports[i].lost), (3, 0));
                assert_eq!(reports[i].unjudged, unjudged);
            }
            // What the export withholds whole is accounted for, and nothing beside it.
            let whole = BTreeMap::from([((7, 1), Withhold::Record), ((7, 4), Withhold::Record)]);
            let (reports, found) = write(&store, &of(None), "export", &whole).await;
            assert_eq!(found, [(7, 1)]);
            assert_eq!(reports[1].problems, [lost(2, 2)]);
            // Without the `config` that says so, nothing is known of any of them.
            let (reports, found) = write(&store, &of(None)[1..], "export", &none).await;
            assert_eq!(found, []);
            assert!(reports.iter().all(|r| r.is_clean() && r.unjudged == 3));

            // A backup's registry row stands in for the record, and must agree with it.
            let (reports, found) = write(&store, &of(Some("full"))[1..2], "backup", &none).await;
            assert_eq!(found, [(7, 3)]);
            assert_eq!(reports[0].problems, [lost(1, 2), lost(4, 4)]);
            // The `config` registers a source this backup lacks, which is lost whole.
            let missing = || Problem::Missing {
                partition: 8,
                name: "source/mhc".into(),
            };
            let (reports, found) = write(&store, &of(Some("full"))[..2], "backup", &none).await;
            assert_eq!(found, [(8, 0), (7, 3)]);
            assert_eq!(reports[0].problems, [missing()]);
            assert_eq!(reports[1].problems, [lost(1, 2), lost(4, 4)]);
            let (reports, found) = write(&store, &of(None)[..2], "export", &none).await;
            assert_eq!(found, [(7, 3)], "an export may leave a partition out");
            assert!(reports[0].is_clean());

            // A row, a name or a tenant that is not what the signed record says does not
            // take the partition from under it, and is said.
            let told = |reports: &[Report], says: &str| {
                assert_eq!(reports[1].problems[..2], [lost(1, 2), lost(4, 4)], "{says}");
                let [Problem::Registration { signed, stated }] = &reports[1].problems[2..] else {
                    panic!("{says}: {:?}", reports[1].problems);
                };
                let policies = "history full, integrity logged, export public, hash sha-256";
                assert_eq!(*signed, format!("`local` of `wiki`, {policies}"));
                assert!(stated.starts_with(says), "{says}: {stated}");
            };
            let edited = |change: &dyn Fn(&mut BundlePartition, &mut PartitionRegistry)| {
                let mut partitions = of(Some("full"));
                let mut row = partitions[1].registry.take().unwrap();
                change(&mut partitions[1], &mut row);
                partitions[1].registry = Some(row);
                partitions
            };
            for (says, partitions) in [
                (
                    "`local` of `wiki`, history latest,",
                    edited(&|_, row| row.history = "latest".into()),
                ),
                (
                    "`renamed` of `wiki`, history latest,",
                    edited(&|p, row| {
                        p.name = "renamed".into();
                        row.history = "latest".into();
                    }),
                ),
                (
                    "`local` of `other`, history latest,",
                    edited(&|_, row| {
                        row.tenant = Some("other".into());
                        row.history = "latest".into();
                    }),
                ),
            ] {
                let (reports, found) = write(&store, &partitions[..3], "backup", &none).await;
                assert_eq!(found, [(7, 3)], "{says}");
                told(&reports, says);
            }
            // An export states a name alone, and that nobody's.
            let mut renamed = of(None);
            renamed[1].name = "renamed".into();
            let (reports, found) = write(&store, &renamed, "export", &none).await;
            assert_eq!(found, [(7, 3)]);
            let Problem::Registration { signed, stated } = &reports[1].problems[2] else {
                panic!("{:?}", reports[1].problems);
            };
            assert!(signed.starts_with("`local`, history full"), "{signed}");
            assert_eq!(stated, "`renamed`");

            // Two signed records that differ: the partition is held to the stricter.
            let (graph, _) = registry.lookup("local").unwrap();
            let mut entry = GraphEntry::source(graph, "local".into(), 7, 4);
            entry.history = Some(History::Latest);
            entry.integrity = Some(Integrity::Hashed);
            let content = entry.to_value().unwrap();
            let again = scatter_log::Draft {
                payload_type: scatter_log::registry::PAYLOAD_CONFIG.into(),
                key: Some(entry.key()),
                body: scatter_log::body::Body::core(&content, &Value::Null, &Value::Null).unwrap(),
                ..draft(2)
            };
            store.append(5, again).await.unwrap();
            let (reports, found) = write(&store, &of(Some("full"))[..3], "backup", &none).await;
            assert_eq!(found, [(7, 3)]);
            told(
                &reports,
                "`local` of `wiki`, history latest, integrity hashed",
            );

            // A `config` that lost its records says nothing of any partition, itself
            // included, and is not passed for that.
            store.compact(5, &[0, 1, 2]).await.unwrap();
            let (reports, _) = write(&store, &of(None), "export", &none).await;
            assert_eq!(reports[0].problems, [lost(0, 2)]);
            assert!(reports[1..].iter().all(|r| r.unjudged == 3));
            let _ = fs::remove_dir_all(&dest);
        });
    }

    /// The records of `partition` at `offsets`, proved against a checkpoint of all of it.
    async fn proved(
        store: &MemoryStore,
        partition: u64,
        name: &str,
        key: &SigningKey,
        offsets: &[u64],
    ) -> RecordsPartition {
        let origin = instance_origin("farm.example", name);
        let signed = checkpoint(store, partition, &origin, key).await.unwrap();
        let size = signed.checkpoint.size;
        let mut leaves = Vec::new();
        for o in 0..size {
            leaves.push(store.read(partition, o).await.unwrap().leaf());
        }
        let mut nodes = Vec::new();
        let mut entries = Vec::new();
        for &offset in offsets {
            let mut path = Vec::new();
            for (level, i) in crate::proof::inclusion_nodes(offset, size) {
                path.push(nodes.len() as u64);
                nodes.push(crate::proof::node_head(&leaves, level, i, size));
            }
            let slot = store.read(partition, offset).await.unwrap();
            let mut record = slot.record().unwrap().clone();
            record.body_mut().erase(ATTESTATION).unwrap();
            entries.push(crate::records::Entry {
                offset,
                shown: Shown::Record {
                    record,
                    withheld: vec![ATTESTATION],
                },
                path,
            });
        }
        RecordsPartition {
            partition,
            name: name.into(),
            origin,
            checkpoint: Some(signed),
            nodes,
            entries,
            pending: Vec::new(),
        }
    }

    /// 0006 §9.5; 01 §8.5: an export says what its records rest on that it does not hold,
    /// the extract stands for it, and one lost, changed or not proved is not taken for it.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn an_extract_stands_for_what_a_bundle_lacks() {
        use crate::attest::{client_signature, instance_attestation};
        use scatter_log::body::Body;
        pollster::block_on(async {
            let dest = std::env::temp_dir().join(format!("scatter-extract-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dest);
            let key = SigningKey::from_bytes(&[41; 32]);
            let actor = SigningKey::from_bytes(&[42; 32]);
            let actor_id = scatter_log::registry::key_id(&actor.verifying_key().to_bytes());
            let mut store = MemoryStore::new();
            let mut genesis = Genesis {
                partition: CONFIG_PARTITION,
                scope: Scope::Instance,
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
                crate::attest::founding_attestation(&key, &content, &comment, None).unwrap();
            genesis
                .append(&mut store, &GraphRegistry::embedded())
                .await
                .unwrap();
            // The instance `log` (3) and the tenant's `actors` (8), which the bundle of the
            // tenant's `local` (7) leaves out.
            for partition in [3, 7, 8] {
                store
                    .create_partition(partition, Segments::new(4).unwrap())
                    .await
                    .unwrap();
            }
            for n in 0..4 {
                store.append(3, draft(n)).await.unwrap();
                store.append(8, draft(n)).await.unwrap();
            }
            let (content, comment) = (Value::map(Vec::new()), Value::text("why"));
            let bytes = |v: &Value| cbor::encode(v).unwrap();
            let mut attestations = Vec::new();
            for offset in [1, 1, 2] {
                let authority = Authority {
                    partition: 3,
                    offset,
                    leaf: store.read(3, offset).await.unwrap().leaf(),
                };
                attestations.push(
                    instance_attestation(
                        &key,
                        "instance:scatter",
                        &authority,
                        None,
                        false,
                        &content,
                        &comment,
                    )
                    .unwrap(),
                );
            }
            let signature = client_signature(&actor, &actor_id, &bytes(&content), &bytes(&comment));
            let signed_by = |name: &str| {
                Value::map(vec![
                    (Value::text("actor"), Value::text(name)),
                    (Value::text("signature"), signature.clone()),
                ])
            };
            attestations.push(signed_by("local:1"));
            for (n, attestation) in attestations.iter().enumerate() {
                let mut d = draft(n as u64);
                d.body = Body::core(&content, &comment, attestation).unwrap();
                store.append(7, d).await.unwrap();
            }
            let origin = tenant_origin("librarybase.org", "local");
            let mut cps = MemoryCheckpoints::new();
            cps.put(7, &checkpoint(&store, 7, &origin, &key).await.unwrap())
                .await
                .unwrap();
            let keys = vec![store.read(0, 0).await.unwrap().record().unwrap().clone()];
            let partitions = [BundlePartition {
                partition: 7,
                name: "local".into(),
                origin,
                registry: None,
                head: None,
                signed: None,
            }];
            let write = async |withhold: &BTreeMap<(u64, u64), Withhold>| {
                let _ = fs::remove_dir_all(&dest);
                export_scoped(
                    &store,
                    &cps,
                    &partitions,
                    &keys,
                    9,
                    &dest,
                    "export",
                    withhold,
                )
                .await
                .unwrap()
            };
            // What is withheld is not needed: an attestation cites nothing without itself,
            // and a signature is not checked without the parts it covers.
            let withhold = BTreeMap::from([
                ((7, 0), Withhold::Record),
                ((7, 1), Withhold::Parts(vec![CONTENT])),
                ((7, 2), Withhold::Parts(vec![ATTESTATION])),
                ((7, 3), Withhold::Parts(vec![COMMENT])),
            ]);
            let needs = write(&withhold).await;
            assert_eq!(
                needs.authorities,
                BTreeMap::from([(3, BTreeSet::from([1]))])
            );
            assert!(needs.keys.is_empty());
            let needs = write(&BTreeMap::new()).await;
            assert_eq!(
                needs,
                Needs {
                    authorities: BTreeMap::from([(3, BTreeSet::from([1, 2]))]),
                    keys: BTreeSet::from([actor_id.to_string()]),
                }
            );

            // With no extract, nothing is wrong and nothing is passed over in silence.
            let bundle = Bundle::open(&dest).unwrap();
            let report = bundle.verify(Level::Bodies, None, None).await.remove(0);
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!(
                (report.authorities, report.not_included, report.unchecked),
                (0, 3, 1)
            );
            assert_eq!(bundle.manifest().extract, None);
            assert_eq!(bundle.records_of("actors", "x").await.unwrap(), []);

            let mut extract = vec![
                proved(&store, 3, "log", &key, &[1, 2]).await,
                proved(&store, 8, "actors", &key, &[2]).await,
            ];
            add_extract(&dest, &extract).unwrap();
            let bundle = Bundle::open(&dest).unwrap();
            assert_eq!(bundle.extract(), extract);
            assert!(
                bundle
                    .verify_extract()
                    .iter()
                    .all(PartitionReport::is_clean)
            );
            let report = bundle.verify(Level::Bodies, None, None).await.remove(0);
            assert!(report.is_clean(), "{:?}", report.problems);
            assert_eq!((report.authorities, report.not_included), (3, 0));
            let held = bundle
                .records_of("actors", "scatter:v0/changeset")
                .await
                .unwrap();
            assert_eq!(held.len(), 1);
            assert!(!held[0].whole && !held[0].partial && held[0].wrong.is_none());
            assert_eq!(held[0].records.len(), 1);
            assert_eq!(held[0].records[0].header().offset, 2);
            let own = bundle
                .records_of("local", "scatter:v0/changeset")
                .await
                .unwrap();
            assert!(own[0].whole && own[0].records.len() == 4);

            // The file is stated by its hash: lost or changed, the bundle does not open.
            let file = dest.join(EXTRACT_FILE);
            let written = fs::read(&file).unwrap();
            fs::remove_file(&file).unwrap();
            assert!(matches!(Bundle::open(&dest), Err(BundleError::Extract(_))));
            let mut changed = written.clone();
            *changed.last_mut().unwrap() ^= 1;
            fs::write(&file, changed).unwrap();
            assert!(matches!(Bundle::open(&dest), Err(BundleError::Extract(_))));

            // One that proves nothing is a problem for every record that rests on it.
            extract[0].checkpoint = extract[1].checkpoint.clone();
            extract[1].nodes[0] = [7; 32];
            add_extract(&dest, &extract).unwrap();
            let bundle = Bundle::open(&dest).unwrap();
            assert!(bundle.verify_extract().iter().all(|r| !r.is_clean()));
            let report = bundle.verify(Level::Bodies, None, None).await.remove(0);
            assert_eq!((report.authorities, report.not_included), (0, 0));
            assert_eq!(report.problems.len(), 3, "{:?}", report.problems);
            assert!(
                matches!(&report.problems[0], Problem::Authority { offset: 0, reason }
                    if reason.contains("does not prove it")),
                "{:?}",
                report.problems
            );
            let held = bundle
                .records_of("actors", "scatter:v0/changeset")
                .await
                .unwrap();
            assert!(held[0].wrong.is_some() && held[0].records.is_empty());
            let _ = fs::remove_dir_all(&dest);
        });
    }
}
