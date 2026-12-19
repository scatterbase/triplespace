//! Blobs in bundles, and their verification (12 §9; 01 §8.2, §8.3; 0039 §14).
//!
//! **What a log references** is read from the log itself, never from a view: the hash of
//! every upload record whose content part is present ([`named`]). An erased version names
//! nothing, so an erasure accounts for its bytes being gone by construction.
//!
//! **In a bundle** (`export --blobs include|list|omit`): `blobs.txt` lists what the
//! bundle's records name, one `{partition} {scope} {sha256}` per line, and with `include`
//! the directory `blobs/` is a blob store of its own, `blobs/{scope}/sha256/…`, holding
//! the bytes. The list is made from the bundle as written, so an export carries nothing
//! of a version it withheld. `restore --blob-dir` copies the bytes into the instance's
//! store, hashing each as it goes.
//!
//! **Verification** ([`check`]) at two depths: `presence`, that every named hash has an
//! object in its scope, and `full`, that each object's bytes hash to its key. A missing or
//! corrupt object is a failure; an object nothing names is reported as an orphan, and a
//! path the layout does not describe as a stray, neither being a failure. `verify` runs
//! it over a bundle's own `blobs/`; `verify-blobs` over a running instance's store
//! against its log.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use futures_util::TryStreamExt as _;
use scatter_blob::{BlobStore, Key, Kind, Prefix, Scope, Sha256, Verified};
use scatter_log::store::LogStore;
use scatter_log_postgres::PgLog;
use triplespace_projections::files::{names, scope_of};

use crate::common::connect;

/// The list of what a bundle's records name.
pub const LIST: &str = "blobs.txt";

/// A bundle's own blob store.
pub const DIR: &str = "blobs";

/// How many records one read of a partition takes.
const PAGE: usize = 1000;

/// What a bundle carries of the files its records name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Carry {
    /// The bytes of every named hash, and the list.
    Include,
    /// The list of named hashes only.
    List,
    /// Nothing.
    Omit,
}

/// How deep the blob check goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Depth {
    /// Every named hash has an object in its scope.
    Presence,
    /// Also every object's bytes hash to its key: reads every byte.
    Full,
}

/// One reference: a partition, the scope its tenant's bytes are stored in, and a hash.
pub type Named = BTreeSet<(u64, String, String)>;

/// The hashes the present upload records of a partition name.
///
/// # Errors
///
/// The store's, or an upload record that does not decode.
pub async fn named<S: LogStore>(store: &S, partition: u64) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let mut from = 0;
    loop {
        let records = store.scan(partition, from, PAGE).await?;
        let Some((last, _)) = records.last() else {
            return Ok(out);
        };
        from = last + 1;
        for (offset, record) in &records {
            if let Some(hash) = names(record)
                .map_err(|e| anyhow::anyhow!("record {offset} of {partition:016x}: {e}"))?
            {
                out.insert(hash);
            }
        }
    }
}

/// Writes a bundle's list.
///
/// # Errors
///
/// The file system's.
pub fn write_list(bundle: &Path, named: &Named) -> Result<()> {
    use std::fmt::Write as _;
    let mut text = String::new();
    for (partition, scope, hash) in named {
        let _ = writeln!(text, "{partition:016x} {scope} {hash}");
    }
    std::fs::write(bundle.join(LIST), text).with_context(|| format!("writing {LIST}"))
}

/// A bundle's list; `None` where the bundle carries none (`--blobs omit`).
///
/// # Errors
///
/// A list that cannot be read or is malformed.
pub fn read_list(bundle: &Path) -> Result<Option<Named>> {
    let path = bundle.join(LIST);
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {LIST}"))?;
    let mut out = Named::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let entry = match fields.as_slice() {
            [partition, scope, hash] => u64::from_str_radix(partition, 16)
                .ok()
                .filter(|_| Scope::parse(scope).is_ok() && Sha256::parse_hex(hash).is_ok())
                .map(|p| (p, (*scope).to_owned(), (*hash).to_owned())),
            _ => None,
        };
        let Some(entry) = entry else {
            bail!("{LIST}: malformed line `{line}`");
        };
        out.insert(entry);
    }
    Ok(Some(out))
}

fn key(scope: &str, hash: &str) -> Result<(Scope, Sha256)> {
    Ok((
        Scope::parse(scope).map_err(|e| anyhow::anyhow!("scope `{scope}`: {e}"))?,
        Sha256::parse_hex(hash).map_err(|e| anyhow::anyhow!("hash `{hash}`: {e}"))?,
    ))
}

/// Copies every named object from one store to another, each hashed as it is written;
/// how many. An object already there is left as it is.
///
/// # Errors
///
/// A named object the source does not hold, bytes that do not hash to their key, or
/// either store's failure.
pub async fn copy(from: &BlobStore, to: &BlobStore, named: &Named) -> Result<u64> {
    let wanted: BTreeSet<(&str, &str)> = named
        .iter()
        .map(|(_, scope, hash)| (scope.as_str(), hash.as_str()))
        .collect();
    let mut copied = 0;
    for (scope, hash) in wanted {
        let (at, sha256) = key(scope, hash)?;
        let object = Key::sha256(at.clone(), sha256);
        if to.exists(&object).await? {
            continue;
        }
        let reader = match from.read(&object, None).await {
            Ok(r) => r,
            Err(e) if e.is_not_found() => bail!(
                "the blob store holds no object for {hash} in scope {scope}, which a record names"
            ),
            Err(e) => return Err(e.into()),
        };
        let stored = to.put_stream(&at, reader.stream, None).await?;
        if stored.digest.sha256 != sha256 {
            // What was written is at the address of the bytes it holds, not this one.
            to.delete(&Key::sha256(at, stored.digest.sha256)).await?;
            bail!("the object for {hash} in scope {scope} does not hash to its key");
        }
        copied += 1;
    }
    Ok(copied)
}

/// What a blob check found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Distinct objects named.
    pub named: usize,
    /// Named objects the store does not hold: failures.
    pub missing: Vec<String>,
    /// Objects whose bytes do not hash to their key: failures.
    pub corrupt: Vec<String>,
    /// Objects at a content address that nothing names.
    pub orphans: Vec<String>,
    /// Paths the layout does not describe.
    pub strays: Vec<String>,
    /// For a bundle: references its records make that its list lacks, or that its list
    /// holds and no record makes: failures.
    pub unlisted: Vec<String>,
}

impl Report {
    /// Whether nothing failed.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.corrupt.is_empty() && self.unlisted.is_empty()
    }

    /// Prints the report, one line and then each finding.
    pub fn print(&self, depth: Depth) {
        println!(
            "blobs ({depth:?}): {} named, {} missing, {} corrupt, {} orphaned, {} stray  {}",
            self.named,
            self.missing.len(),
            self.corrupt.len(),
            self.orphans.len(),
            self.strays.len(),
            if self.is_clean() { "ok" } else { "PROBLEMS" }
        );
        for (what, list) in [
            ("missing", &self.missing),
            ("corrupt", &self.corrupt),
            ("orphan", &self.orphans),
            ("stray", &self.strays),
            ("not as listed", &self.unlisted),
        ] {
            for entry in list {
                println!("    {what}: {entry}");
            }
        }
    }
}

/// Checks a store against what is named in the given scopes (0039 §14).
///
/// # Errors
///
/// The store's failure; what the check finds is in the report.
pub async fn check(
    store: &BlobStore,
    named: &Named,
    scopes: &BTreeSet<String>,
    depth: Depth,
) -> Result<Report> {
    let wanted: BTreeSet<(&str, &str)> = named
        .iter()
        .map(|(_, scope, hash)| (scope.as_str(), hash.as_str()))
        .collect();
    let mut report = Report {
        named: wanted.len(),
        ..Report::default()
    };
    for (scope, hash) in &wanted {
        let (at, sha256) = key(scope, hash)?;
        let name = format!("{scope}/{hash}");
        match depth {
            Depth::Presence => {
                if !store.exists(&Key::sha256(at, sha256)).await? {
                    report.missing.push(name);
                }
            }
            Depth::Full => match store.verify(&at, sha256).await? {
                Verified::Intact(_) => {}
                Verified::Missing => report.missing.push(name),
                Verified::Corrupt { .. } => report.corrupt.push(name),
            },
        }
    }
    for scope in scopes {
        let at = Scope::parse(scope).map_err(|e| anyhow::anyhow!("scope `{scope}`: {e}"))?;
        let entries: Vec<_> = store
            .list(&Prefix::kind(&at, Kind::Sha256))
            .try_collect()
            .await?;
        for entry in entries {
            match entry.key {
                Some(Key::Sha256 { hash, .. }) => {
                    if !wanted.contains(&(scope.as_str(), hash.hex().as_str())) {
                        report.orphans.push(format!("{scope}/{}", hash.hex()));
                    }
                }
                _ => report.strays.push(entry.location),
            }
        }
    }
    Ok(report)
}

/// What a bundle's own records name: the present upload records of each `pages`
/// partition given, with the scope its files are stored in.
///
/// # Errors
///
/// A bundle that cannot be opened or read.
pub async fn of_bundle(bundle: &Path, file_scopes: &[(u64, String)]) -> Result<Named> {
    let opened = scatter_integrity::bundle::Bundle::open(bundle)
        .with_context(|| format!("opening {}", bundle.display()))?;
    let mut out = Named::new();
    for (partition, scope) in file_scopes {
        for hash in named(opened.store(), *partition).await? {
            out.insert((*partition, scope.clone(), hash));
        }
    }
    Ok(out)
}

/// What `verify` made of a bundle's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// The bundle lists none (`--blobs omit`).
    NotListed,
    /// The bundle lists this many references and carries no bytes, and no store was named.
    ListOnly(usize),
    /// The check's findings.
    Report(Report),
}

/// Checks the files a bundle's records name (01 §8.3 level 2): its list against its
/// records, and each listed hash against the bundle's own `blobs/`, or against `store`
/// where one is named.
///
/// # Errors
///
/// A bundle or a store that cannot be read.
pub async fn verify_bundle(bundle: &Path, store: Option<&Path>, depth: Depth) -> Result<Checked> {
    let Some(listed) = read_list(bundle)? else {
        return Ok(Checked::NotListed);
    };
    // The scope of each partition is the list's to say; what each names is the records'.
    let opened = scatter_integrity::bundle::Bundle::open(bundle)
        .with_context(|| format!("opening {}", bundle.display()))?;
    let mut unlisted = Vec::new();
    for p in opened
        .manifest()
        .partitions
        .iter()
        .filter(|p| p.name == "pages")
    {
        let in_records = named(opened.store(), p.partition).await?;
        let in_list: BTreeSet<String> = listed
            .iter()
            .filter(|(partition, _, _)| *partition == p.partition)
            .map(|(_, _, hash)| hash.clone())
            .collect();
        for hash in in_records.symmetric_difference(&in_list) {
            unlisted.push(format!("{:016x} {hash}", p.partition));
        }
    }
    let own = bundle.join(DIR);
    let dir = match store {
        Some(dir) => dir,
        None if own.is_dir() => &own,
        None if unlisted.is_empty() => return Ok(Checked::ListOnly(listed.len())),
        None => {
            return Ok(Checked::Report(Report {
                named: listed.len(),
                unlisted,
                ..Report::default()
            }));
        }
    };
    let blobs = BlobStore::filesystem(dir)
        .with_context(|| format!("the blob store at {}", dir.display()))?;
    // A store named apart from the bundle may hold what was uploaded since: only the
    // bundle's own is searched for what nothing names.
    let scopes = if store.is_some() {
        BTreeSet::new()
    } else {
        scopes_of(&listed)
    };
    let mut report = check(&blobs, &listed, &scopes, depth).await?;
    report.unlisted = unlisted;
    Ok(Checked::Report(report))
}

/// The scopes a set of references is in.
#[must_use]
pub fn scopes_of(named: &Named) -> BTreeSet<String> {
    named.iter().map(|(_, scope, _)| scope.clone()).collect()
}

/// `triplespace verify-blobs`' arguments.
#[derive(Debug, clap::Args)]
pub struct VerifyBlobs {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The blob store's directory, as the server is given it.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR", default_value = "data/blobs")]
    pub blob_dir: PathBuf,
    /// Check only this tenant's files; every tenant's by default.
    #[arg(long)]
    pub tenant: Option<String>,
    /// How deep to go: `full` reads every byte.
    #[arg(long, value_enum, default_value = "presence")]
    pub depth: Depth,
}

/// Checks an instance's blob store against its log: what its upload records name, read
/// from the `pages` partitions, against the objects in each tenant's scope.
///
/// # Errors
///
/// The database's or the store's failure.
pub async fn verify_blobs(args: &VerifyBlobs) -> Result<Report> {
    let mut client = connect(&args.database).await?;
    let store = BlobStore::filesystem(&args.blob_dir)
        .with_context(|| format!("the blob store at {}", args.blob_dir.display()))?;
    // One instant for every partition.
    let tx = client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let log = PgLog::new(&tx);
    let mut refs = Named::new();
    let mut scopes = BTreeSet::new();
    for row in scatter_log_postgres::registry::all(&tx).await? {
        let tenant = row.tenant.clone().unwrap_or_default();
        if row.name != "pages" || args.tenant.as_ref().is_some_and(|t| *t != tenant) {
            continue;
        }
        let scope = scope_of(&tenant).to_owned();
        for hash in named(&log, row.partition).await? {
            refs.insert((row.partition, scope.clone(), hash));
        }
        scopes.insert(scope);
    }
    check(&store, &refs, &scopes, args.depth).await
}

/// Runs `triplespace verify-blobs`, failing on a missing or corrupt object.
///
/// # Errors
///
/// As [`verify_blobs`], or any failure found.
pub async fn run_verify_blobs(args: VerifyBlobs) -> Result<()> {
    let report = verify_blobs(&args).await?;
    report.print(args.depth);
    if !report.is_clean() {
        bail!(
            "{} named objects are missing or corrupt",
            report.missing.len() + report.corrupt.len()
        );
    }
    Ok(())
}
