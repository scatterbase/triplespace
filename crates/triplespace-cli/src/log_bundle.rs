//! The log's own copies (0006 §6, §9.1, §9.2, §9.3; 01 §4.2, §8; 0103 §1): `triplespace checkpoint` signs
//! every partition's head, `triplespace export` writes a bundle, and `triplespace verify`
//! checks one.
//!
//! - **`checkpoint`** signs, at once and as the server's signing worker does
//!   ([`crate::signer`]; 01 §4.2), the current head of every `logged` partition that has
//!   grown since its latest checkpoint, and the manifest of every full segment of a
//!   `hashed` partition that has none: for the last records written before an export, when
//!   no server runs to sign them (0006 A28, A74).
//! - **`export --scope backup`** writes every partition, or one tenant's, verbatim from one
//!   `REPEATABLE READ` snapshot, with their checkpoints and manifests and the `key:`
//!   records of the instance's chain, or of the tenant's own: the operator's own copy
//!   (0103 §1, A17).
//! - **`export --scope export --tenant`** writes the visible form of one tenant's `public`
//!   partitions (0103 §1): a record about a target a confidential restriction hides is
//!   written as its leaf alone; every part of a record whose target an anonymous reader
//!   may not read (deleted, or under a moderation restriction), and of a suppression
//!   event, is withheld; and the parts a record's visibility hides, content, comment or
//!   the actor, are withheld, each listed in the bundle (0006 A30, A31). The
//!   reason class and authority of an `erase` record are always withheld, as a part of
//!   their own or with the content of a record that holds them there, and that is all that
//!   is where its target may not be read. A tenant an anonymous reader may not read has no
//!   export. The transfer scope is not built yet.
//! - **`verify`** checks a bundle at level 1 (structure: the tree, checkpoints, consistency,
//!   manifests, the key chain) or level 2 (also bodies against their commitments,
//!   erasures, signatures and the authorities that instance acts cite), and exits non-zero
//!   on any problem. A client signature is checked against the key its actor held when the
//!   record was appended, and an authority against the record itself: from the bundle's own
//!   partitions, or from the extract it carries of those it does not hold (01 §8.5). What
//!   the bundle does not include is counted and reported as not checked, and so are the
//!   erased parts that only an `erase` record whose content is withheld could account for
//!   (01 §8.3). A record lost from a partition that is never compacted is a problem, and so
//!   is a partition that a backup lacks and its own records name, and whatever a restore
//!   would refuse a backup for ([`crate::backup`]; 0006 A82).
//!   Level 3, which rebuilds the projections, needs a database and is not built.
//!
//! **Origins.** A partition's origin line is fixed when the partition is created, under
//! the tenant's host then, or the farm's for an instance partition, and recorded on its
//! registry row, from which every checkpoint, manifest and bundle reads it
//! ([`origin_of`]), as an `alias` must not change it (01 §4.2; 0006 A29). Only a
//! partition created before the row recorded it is signed under its first checkpoint's
//! origin, or, before any, under the current host.

use crate::blobs::{Carry, Depth};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use scatter_actors::{GrantRegistry, KeyHistory, Principal, SigningError, Timestamp, evaluate};
use scatter_integrity::bundle::{Beside, Bundle, BundlePartition};
use scatter_integrity::records::PartitionReport;
use scatter_integrity::verify::{KeyAnswer, KeyAsked, Level, Problem};
use scatter_log::Lost;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::store::NAMED_RUNS;
use scatter_log_postgres::PgLog;
pub use scatter_log_postgres::signer::Signed;
use tokio_postgres::IsolationLevel;
use triplespace_projections::Farm;
use triplespace_projections::actors::payload;
use triplespace_rdf::bundle::{
    PartitionRow, Plan, Reader, host_of, origin_of, partition_rows, signing_key,
};

use crate::common::{connect, connect_to_log, farm_of, instance_in, now, views_whole};
use crate::loss::Loss;
use crate::signer::{Signer, take_over};
use crate::tenant::{current_key, project};

/// `triplespace checkpoint`'s arguments.
#[derive(Debug, clap::Args)]
pub struct Checkpoint {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The instance signing key, which must be the instance's current key.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: PathBuf,
    /// Sign only this tenant's partitions; every partition by default.
    #[arg(long)]
    pub tenant: Option<String>,
    /// First make this the database the log is signed in, where the instance has moved
    /// here from another: only once nothing runs on the other, since two databases that
    /// both sign would sign two histories of one log.
    #[arg(long)]
    pub take_over: bool,
}

/// Signs every partition's new head and every unsigned full segment.
///
/// # Errors
///
/// A missing key file, a key that is not the instance's current key, a database that is not
/// the one the log is signed in ([`crate::signer::Standing`]), a database failure, or, once
/// the others are signed, a partition whose log does not extend its latest checkpoint.
pub async fn checkpoint(args: &Checkpoint) -> Result<Signed> {
    let mut client = connect(&args.database).await?;
    let farm = farm_of(&client).await?;
    let key = current_key(&client, &args.key_file).await?;
    if args.take_over && take_over(&mut client, &key, &farm).await? {
        project(
            &args.database,
            &farm,
            connect_to_log(&args.database).await?,
            &[CONFIG_PARTITION],
        )
        .await
        .context("the log is signed here now; projecting the record that says so failed (`triplespace rebuild` does it again)")?;
    }
    let partitions: Vec<u64> = partition_rows(&client, args.tenant.as_deref())
        .await
        .map_err(anyhow::Error::msg)?
        .iter()
        .map(|row| row.partition)
        .collect();
    let (signed, problems) = Signer::new(key, &farm)
        .sign_all(&mut client, &partitions)
        .await?;
    if !problems.is_empty() {
        let problems: Vec<String> = problems.into_iter().map(|(_, why)| why).collect();
        bail!(
            "signed {} checkpoints and {} segment manifests, and could not sign {}",
            signed.checkpoints,
            signed.manifests,
            problems.join("; ")
        );
    }
    Ok(signed)
}

/// Runs `triplespace checkpoint`.
///
/// # Errors
///
/// As [`checkpoint`].
pub async fn run_checkpoint(args: Checkpoint) -> Result<()> {
    let s = checkpoint(&args).await?;
    println!(
        "signed {} checkpoints and {} segment manifests",
        s.checkpoints, s.manifests
    );
    Ok(())
}

/// A bundle's scope (0103 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// The operator's own copy: every partition verbatim, `private` ones included.
    Backup,
    /// What an anonymous reader may read of one tenant's `public` partitions, the rest
    /// withheld and listed (0006 A30, A31).
    Export,
    /// One tenant to another operator, sealed; not built yet.
    Transfer,
}

/// `triplespace export`'s arguments.
///
#[derive(Debug, clap::Args)]
pub struct Export {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The bundle's scope.
    #[arg(long, value_enum)]
    pub scope: Scope,
    /// Bundle only this tenant's partitions; the whole instance by default.
    #[arg(long)]
    pub tenant: Option<String>,
    /// The directory to write, which must not exist or be empty.
    #[arg(long)]
    pub out: PathBuf,
    /// For a backup: write it without its sealed sections, `private` and the sealed `ops`
    /// tables, as when no backup key set is registered; the bundle says so (0103 A7). A
    /// backup of one tenant (`--tenant`) needs it, since `private` is the instance's.
    #[arg(long)]
    pub without_private: bool,
    /// What the bundle carries of the files its records name (01 §8.2; 0039 §14): their
    /// bytes and a list of their hashes, the list only, or nothing. A backup lists them
    /// unless told otherwise, and an export carries nothing.
    #[arg(long, value_enum)]
    pub blobs: Option<Carry>,
    /// The blob store's directory, as the server is given it: needed for `--blobs include`.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR")]
    pub blob_dir: Option<PathBuf>,
}

/// Writes a bundle, and once all of it is written, forces it to disk (01 §8.2; 0103 A24): a
/// bundle this says is written survives a power cut, and it says that it is finished only
/// after everything that vouches for.
///
/// # Errors
///
/// A scope not built yet, a database failure, or a directory that is not empty; and, once
/// the bundle is written with everything there is, records the log has lost (01 §8.2;
/// 0103 A24).
pub async fn export(args: &Export) -> Result<Vec<BundlePartition>> {
    let (scope, tenant) = scope_of(args)?;
    let carry = carry_of(args, scope)?;
    // A backup is the log and no view, so it is made whatever state they are in; an export
    // is what they say an anonymous reader may see (0013 A133).
    let mut client = connect_to_log(&args.database).await?;
    // One instant for every partition.
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let farm = farm_logged(&tx).await?;
    let farm_host = host_of(&farm.base);
    let mut rows = partition_rows(&tx, tenant.as_deref())
        .await
        .map_err(anyhow::Error::msg)?;
    // Of one tenant whose `config` is gone nothing is written: its key chain is there.
    let mut lost = Vec::new();
    if tenant.is_none() {
        let held: Vec<(Option<&str>, &str)> = rows.iter().map(PartitionRow::whose).collect();
        lost = Loss::of(&PgLog::new(&tx), lost, &held).await?.lost;
    }
    let mut withhold = BTreeMap::new();
    let mut as_read_by = None;
    if scope == "export" {
        views_whole(&tx).await?;
        let tenant = tenant.as_deref().unwrap_or_default();
        let reader = anonymous_reader(&tx, tenant).await?;
        // Only what an export may carry: `public` partitions, none of a restricted graph.
        rows.retain(|r| r.export == "public" && !reader.viewer.hidden.graphs.contains(&r.name));
        let ids: Vec<i64> = rows
            .iter()
            .map(|r| scatter_log_postgres::ids::partition_to_db(r.partition))
            .collect();
        withhold = reader
            .decide(&tx, tenant, &ids, triplespace_rdf::bundle::Offsets::All)
            .await
            .map_err(anyhow::Error::msg)?;
        as_read_by = Some(reader);
    }
    let file_scopes = file_scopes(&rows);
    let mut partitions = Vec::new();
    if rows.iter().any(|r| r.origin.is_none()) {
        // One that recorded none may take its origin from its tenant's present settings.
        views_whole(&tx).await?;
    }
    for row in rows {
        // A backup carries each partition's registry row, so that a restore registers it
        // as it was (0103 A2); an export does not need it.
        let registry = (scope == "backup").then(|| row.registry());
        partitions.push(BundlePartition {
            partition: row.partition,
            origin: origin_of(&tx, &row, &farm_host)
                .await
                .map_err(anyhow::Error::msg)?,
            name: row.name,
            registry,
            head: None,
            signed: None,
        });
    }
    if partitions.is_empty() {
        bail!("no partitions to bundle");
    }
    let created = now();
    let hidden = as_read_by.as_ref().map(|r| &r.viewer.hidden.graphs);
    let holds = |name: &str, export: &str| {
        hidden.is_none_or(|hidden| export == "public" && !hidden.contains(name))
    };
    let found = triplespace_rdf::bundle::write(
        &tx,
        &Plan {
            tenant: tenant.as_deref(),
            partitions: &partitions,
            scope,
            withhold: &withhold,
            reader: as_read_by.as_ref(),
            farm_host: &farm_host,
            created,
            holds: &holds,
            dest: &args.out,
        },
    )
    .await
    .map_err(anyhow::Error::msg)
    .with_context(|| format!("writing {}", args.out.display()))?;
    lost.extend(found);
    write_files(args, carry, &file_scopes).await?;
    let sealed = if scope == "backup" {
        write_sections(&tx, args, &farm.slug, created).await?;
        Some(!args.without_private)
    } else {
        None
    };
    finish(&args.out, carry, sealed)?;
    tx.commit().await?;
    whole(&args.out, &lost)?;
    Ok(partitions)
}

/// Refuses to call the bundle written at `out` whole where the log has `lost` something.
fn whole(out: &Path, lost: &[Lost]) -> Result<()> {
    if !lost.is_empty() {
        bail!(
            "wrote everything the log still has to {}, but it is not whole: the log has lost \
             records, of which the bundle holds the hashes at most: {}. Keep every earlier \
             backup: one may still hold them",
            out.display(),
            Lost::list(lost)
        );
    }
    Ok(())
}

/// The scope a bundle is asked for, by name, and the tenant it is of.
fn scope_of(args: &Export) -> Result<(&'static str, Option<String>)> {
    Ok(match (args.scope, &args.tenant) {
        (Scope::Backup, Some(_)) if !args.without_private => bail!(
            "`private` is the instance's, every tenant's together, so a backup of one tenant \
             cannot carry it: pass --without-private, or back the whole instance up (0103 A8)"
        ),
        (Scope::Backup, t) => ("backup", t.clone()),
        (Scope::Export, Some(t)) => ("export", Some(t.clone())),
        (Scope::Export, None) => bail!("the export scope is one tenant's: name it with --tenant"),
        // The transfer scope (0103 §3; 0006 §9.2) is not built yet.
        (Scope::Transfer, _) => bail!("the transfer scope (0103 §3) is not built yet"),
    })
}

/// The instance whose log this is. Its `farm` record may be among what the log has lost,
/// and what is left is still to be written: the views may yet say what it said.
async fn farm_logged(tx: &tokio_postgres::Transaction<'_>) -> Result<Farm> {
    match instance_in(&PgLog::new(tx)).await {
        Ok(farm) => Ok(farm),
        Err(e) => triplespace_projections::tenants::farm(tx)
            .await
            .ok()
            .flatten()
            .ok_or(e),
    }
}

/// Forces every file of a written bundle to disk, whichever wrote it, and only then writes
/// the word that it is whole, with what stands in it beside the log: whether its files'
/// bytes are there, and of a backup whether the sealed sections are.
fn finish(out: &Path, carry: Carry, sealed: Option<bool>) -> Result<()> {
    scatter_log::durable::sync_tree(out)
        .with_context(|| format!("forcing {} to disk", out.display()))?;
    let stated = [
        crate::blobs::LIST.to_string(),
        crate::backup::manifest_of(crate::carried::DIR),
        crate::backup::manifest_of(crate::sealed::DIR),
    ];
    let beside = Beside {
        sealed,
        blobs: (carry != Carry::Omit).then_some(carry == Carry::Include),
        files: stated
            .into_iter()
            .filter(|path| out.join(path).exists())
            .collect(),
    };
    Ok(scatter_integrity::bundle::finish(out, &beside)?)
}

/// The sections a backup holds beside the log, from the same snapshot as the log.
async fn write_sections(
    tx: &tokio_postgres::Transaction<'_>,
    args: &Export,
    farm: &str,
    created: u64,
) -> Result<()> {
    // The carried sections of a whole instance's backup: the carried `ops` tables and the
    // `log` sequences (0103 A4, A9).
    if args.tenant.is_none() {
        crate::carried::write(tx, &args.out)
            .await
            .context("the carried sections")?;
    }
    // The sealed sections (0103 A2, A7, A8).
    if !args.without_private {
        crate::sealed::write(tx, &args.out, farm, created)
            .await
            .context("the sealed sections")?;
    }
    Ok(())
}

/// The scope each `pages` partition's files are stored in.
fn file_scopes(rows: &[PartitionRow]) -> Vec<(u64, String)> {
    rows.iter()
        .filter(|r| r.name == "pages")
        .map(|r| {
            (
                r.partition,
                triplespace_projections::files::scope_of(&r.tenant).to_owned(),
            )
        })
        .collect()
}

/// What a bundle of `scope` carries of its files: what was asked, else the list for a
/// backup and nothing for an export. An export never carries bytes (12 §9).
fn carry_of(args: &Export, scope: &str) -> Result<Carry> {
    let carry = args.blobs.unwrap_or(if scope == "backup" {
        Carry::List
    } else {
        Carry::Omit
    });
    // A public dump carries no bytes (12 §9): what an export may carry of its files is
    // their list, made from the records it shows.
    if carry == Carry::Include && scope == "export" {
        bail!(
            "an export is public and carries no files' bytes (12 §9): use --blobs list or omit, \
             or a backup to carry them"
        );
    }
    if carry == Carry::Include && args.blob_dir.is_none() {
        bail!(
            "--blobs include reads the files' bytes from the blob store: name it with --blob-dir"
        );
    }
    Ok(carry)
}

/// The files a written bundle's records name (12 §9): their list, and with `include`
/// their bytes, read from the store as it is now.
async fn write_files(args: &Export, carry: Carry, file_scopes: &[(u64, String)]) -> Result<()> {
    if carry == Carry::Omit {
        return Ok(());
    }
    // What the bundle's own records name, so that nothing of a withheld version is
    // carried; then the bytes, from the store as it is now.
    let named = crate::blobs::of_bundle(&args.out, file_scopes)
        .await
        .context("the files the bundle's records name")?;
    crate::blobs::write_list(&args.out, &named)?;
    if let (Carry::Include, Some(dir)) = (carry, &args.blob_dir) {
        let from = scatter_blob::BlobStore::filesystem(dir)
            .with_context(|| format!("the blob store at {}", dir.display()))?;
        let own = args.out.join(crate::blobs::DIR);
        std::fs::create_dir_all(&own).with_context(|| format!("making {}", own.display()))?;
        let to = scatter_blob::BlobStore::filesystem(own).context("the bundle's blobs")?;
        crate::blobs::copy(&from, &to, &named)
            .await
            .context("copying the files' bytes")?;
    }
    Ok(())
}

/// The anonymous reader of `tenant`, for the export scope.
async fn anonymous_reader(tx: &tokio_postgres::Transaction<'_>, tenant: &str) -> Result<Reader> {
    let groups = triplespace_accounts::groups::registry(tx, tenant)
        .await
        .context("the tenant's groups")?;
    let effective = evaluate(
        &Principal::anonymous(),
        &groups,
        GrantRegistry::default_registry(),
    );
    Reader::new(tx, tenant, effective)
        .await
        .map_err(anyhow::Error::msg)
}

/// Runs `triplespace export`.
///
/// # Errors
///
/// As [`export`].
pub async fn run_export(args: Export) -> Result<()> {
    let partitions = export(&args).await?;
    println!(
        "wrote a {:?} bundle of {} partitions to {}",
        args.scope,
        partitions.len(),
        args.out.display()
    );
    match crate::blobs::read_list(&args.out)? {
        None => println!("files: not carried (--blobs omit)"),
        Some(named) if args.out.join(crate::blobs::DIR).is_dir() => {
            println!("files: the bytes of {} references carried", named.len());
        }
        Some(named) => println!(
            "files: {} references listed, their bytes not carried (--blobs include carries them)",
            named.len()
        ),
    }
    Ok(())
}

/// How deep `verify` goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum VerifyLevel {
    /// Level 1: headers, the tree, lost records, checkpoints, consistency, manifests and the
    /// key chain; and that a backup's carried and sealed files are there, as long as stated.
    Structure,
    /// Level 2: also bodies, erasures, signatures and the authorities instance acts cite; and
    /// a backup's carried and sealed files, each read through.
    Bodies,
}

/// `triplespace verify`'s arguments.
#[derive(Debug, clap::Args)]
pub struct Verify {
    /// The bundle's directory, or with `--records` the export's file.
    pub bundle: PathBuf,
    /// How deep to go, for a bundle.
    #[arg(long, value_enum, default_value = "bodies")]
    pub level: VerifyLevel,
    /// The path is a `records` export (21 §4.4), not a bundle.
    #[arg(long)]
    pub records: bool,
    /// With `--records`: check the export against this key chain rather than the one it
    /// carries: a CBOR sequence of `key:` records, as `/.well-known/tlog/keys` serves it
    /// or a bundle's `keys.seg` holds it.
    #[arg(long, requires = "records")]
    pub keys: Option<PathBuf>,
    /// How deep the check of the files a bundle's records name goes (0039 §14), where the
    /// bundle lists them: `full` reads every byte.
    #[arg(long, value_enum, default_value = "presence")]
    pub blobs: Depth,
    /// Check the files against this blob store rather than the bundle's own `blobs/`: a
    /// bundle that only lists its files is checked this way.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR")]
    pub blob_dir: Option<PathBuf>,
}

/// Verifies a `records` export (21 §4.4; 0047 §8.2; 0006 §9.4): its checkpoints against
/// the key chain it carries, or against the one in `keys`, a CBOR sequence of `key:`
/// records fetched apart from it, and each record against its checkpoint, one report per
/// partition.
///
/// # Errors
///
/// A file that cannot be read or is not a `records` export, or a key chain that does not
/// verify, or one in `keys` that does not hold the file's keys.
pub fn verify_records(
    path: &std::path::Path,
    keys: Option<&std::path::Path>,
) -> Result<(
    scatter_integrity::records::RecordsExport,
    Vec<scatter_integrity::records::PartitionReport>,
)> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let export = scatter_integrity::records::RecordsExport::decode(&bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    let reports = match keys {
        None => scatter_integrity::records::verify(&export),
        Some(keys) => {
            let chain = scatter_integrity::keys::KeyChain::from_records(&key_sequence(keys)?)
                .map_err(|e| anyhow::anyhow!("{}: {e}", keys.display()))?;
            scatter_integrity::records::verify_with(&export, &chain)
        }
    }
    .map_err(|e| anyhow::anyhow!("the key chain: {e}"))?;
    Ok((export, reports))
}

/// Reads a CBOR sequence (RFC 8742) of canonical records, as `/.well-known/tlog/keys`
/// serves the key chain and a bundle's `keys.seg` holds it.
fn key_sequence(path: &std::path::Path) -> Result<Vec<scatter_log::record::Record>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    let mut left = bytes.as_slice();
    while !left.is_empty() {
        let (value, used) = scatter_log::cbor::decode_prefix(left)
            .with_context(|| format!("reading {}", path.display()))?;
        out.push(
            scatter_log::record::Record::from_value(&value)
                .with_context(|| format!("reading {}", path.display()))?,
        );
        left = &left[used..];
    }
    Ok(out)
}

fn run_verify_records(path: &std::path::Path, keys: Option<&std::path::Path>) -> Result<()> {
    let (export, reports) = verify_records(path, keys)?;
    let mut problems = 0;
    for r in &reports {
        println!(
            "{:<28} checkpoint {:>9}  records {:>7}  withheld {:>5}  erased {:>5}  leaf only {:>5}  pending {:>5}  {}",
            r.origin,
            r.checkpoint
                .map_or_else(|| "none".to_string(), |s| s.to_string()),
            r.records,
            r.withheld,
            r.erased,
            r.leaf_only,
            r.pending,
            if r.is_clean() { "ok" } else { "PROBLEMS" }
        );
        for problem in &r.problems {
            println!("    {problem}");
        }
        problems += r.problems.len();
    }
    for m in &export.missing {
        println!("missing: {m}");
    }
    if problems > 0 {
        bail!("{problems} problems in {} partitions", reports.len());
    }
    println!(
        "verified {} records in {} partitions",
        reports.iter().map(|r| r.records).sum::<u64>(),
        reports.len()
    );
    Ok(())
}

/// What the actors of a bundle's tenants could sign with, by its key records (01 §2.4):
/// those of the `actors` partitions it holds, and those its extract carries (01 §8.5).
#[derive(Debug, Default)]
struct ActorKeys<'a> {
    by_tenant: BTreeMap<Option<&'a str>, TenantKeys>,
}

/// The keys of one tenant's actors.
#[derive(Debug, Default)]
struct TenantKeys {
    history: KeyHistory,
    /// Whether it was read from the tenant's `actors` itself, so that a key it does not
    /// name was never registered, rather than not included.
    whole: bool,
    /// Whether a record is missing from it, one erased or not yet under a checkpoint, so
    /// that what it says of a key may have changed since.
    partial: bool,
    /// Why none of them can be relied on, where the extract does not prove them.
    wrong: Option<String>,
}

impl<'a> ActorKeys<'a> {
    async fn of(bundle: &'a Bundle) -> Result<Self> {
        let mut keys = Self::default();
        for held in bundle.records_of("actors", payload::KEY).await? {
            let mut tenant = TenantKeys {
                whole: held.whole,
                partial: held.partial,
                wrong: held.wrong,
                ..TenantKeys::default()
            };
            for record in &held.records {
                let known = signing_key(record).and_then(|(actor, key)| {
                    let at = Timestamp(record.header().appended_at);
                    tenant.history.push(actor, at, key).ok()
                });
                tenant.partial |= known.is_none();
            }
            // Two tenants' in a bundle that does not say whose is whose: neither's can be
            // told apart, so neither is used.
            let clash = keys.by_tenant.insert(held.tenant, tenant).is_some();
            if clash {
                keys.by_tenant.insert(held.tenant, TenantKeys::default());
            }
        }
        Ok(keys)
    }

    fn answer(&self, tenant: Option<&str>, asked: &KeyAsked<'_>) -> KeyAnswer {
        let Some(keys) = self.by_tenant.get(&tenant) else {
            return KeyAnswer::NotIncluded;
        };
        if let Some(why) = &keys.wrong {
            return KeyAnswer::Refused(why.clone());
        }
        // A signature names its key as text; text that is no key ID is a key no record
        // names (22 §1.2 rule 14; 0129 §2).
        let found = scatter_actors::KeyId::parse(asked.key)
            .map_err(|_| SigningError::NoKey(asked.key.to_string()))
            .and_then(|key| keys.history.key_at(asked.actor, &key, Timestamp(asked.at)));
        match found {
            Ok(key) => KeyAnswer::Key(key.0),
            Err(SigningError::NoKey(_)) if !keys.whole || keys.partial => KeyAnswer::NotIncluded,
            Err(SigningError::NotValid(..)) if keys.partial => KeyAnswer::NotIncluded,
            Err(e) => KeyAnswer::Refused(e.to_string()),
        }
    }
}

/// Verifies a bundle, one report per partition.
///
/// # Errors
///
/// A bundle that cannot be opened: a missing manifest, a part of it lost or changed, or a
/// key chain that does not verify.
pub async fn verify(args: &Verify) -> Result<Vec<Verified>> {
    Ok(check(args).await?.0)
}

/// What a check of a bundle found: of its partitions, of its extract (01 §8.5), and of what
/// it holds beside the log ([`crate::backup::check`]).
type Found = (Vec<Verified>, Vec<PartitionReport>, crate::backup::Checked);

/// A partition of a bundle, and what `verify` found in it.
pub type Verified = (BundlePartition, scatter_integrity::verify::Report);

/// [`verify`], with the checks of the rest of the bundle beside it.
async fn check(args: &Verify) -> Result<Found> {
    let bundle =
        Bundle::open(&args.bundle).with_context(|| format!("opening {}", args.bundle.display()))?;
    let level = match args.level {
        VerifyLevel::Structure => Level::Structure,
        VerifyLevel::Bodies => Level::Bodies,
    };
    let keys = match level {
        Level::Structure => ActorKeys::default(),
        Level::Bodies => ActorKeys::of(&bundle).await?,
    };
    let reports = bundle
        .verify(
            level,
            Some(&|asked| keys.answer(bundle.tenant_of(asked.partition), &asked)),
            Some(&triplespace_projections::erasure::added_parts),
        )
        .await;
    let partitions = bundle.manifest().partitions.iter().cloned();
    let read = args.level == VerifyLevel::Bodies;
    Ok((
        partitions.zip(reports).collect(),
        bundle.verify_extract(),
        crate::backup::check(&bundle, &args.bundle, read, args.blob_dir.is_some()).await,
    ))
}

/// What `verify` says of a partition's problems, a line each: of its runs of lost records,
/// the first few and then how many more there are (01 §8.3).
fn problem_lines(problems: &[Problem]) -> Vec<String> {
    let mut out = Vec::new();
    let (mut runs, mut more) = (0, 0);
    for problem in problems {
        out.push(match problem {
            Problem::Lost { first, last } => {
                runs += 1;
                if runs > NAMED_RUNS {
                    more += last - first + 1;
                    continue;
                }
                if first == last {
                    format!("lost: the record at offset {first}, of which only the hash is left")
                } else {
                    format!(
                        "lost: {} records, at offsets {first} to {last}, of which only the \
                         hashes are left",
                        last - first + 1
                    )
                }
            }
            Problem::Missing { partition, name } => format!(
                "lost: the whole partition `{name}` ({partition:#018x}), which a record here \
                 registers and the backup lacks"
            ),
            Problem::Registration { signed, stated } => format!(
                "registration: the signed record of the partition says {signed}; the bundle, \
                 or a later record, says {stated}"
            ),
            other => format!("{other:?}"),
        });
    }
    if more > 0 {
        out.push(format!(
            "lost: {more} more records, in {} more places",
            runs - NAMED_RUNS
        ));
    }
    out
}

/// What `verify` says of the `erase` records whose content the bundle withheld, and of the
/// erased parts that none but those may account for (01 §8.3).
fn unaccounted_line(opaque: u64, unaccounted: u64) -> String {
    let of = |n: u64, one: &str, more: &str| format!("{n} {}", if n == 1 { one } else { more });
    format!(
        "{} whose content is withheld; {} that no other erase record accounts for",
        of(opaque, "erase record", "erase records"),
        of(unaccounted, "erased part", "erased parts"),
    )
}

/// Runs `triplespace verify`, failing when any partition has a problem.
///
/// # Errors
///
/// As [`verify`], or any problem found.
pub async fn run_verify(args: Verify) -> Result<()> {
    if args.records {
        return run_verify_records(&args.bundle, args.keys.as_deref());
    }
    let (results, extract, beside) = check(&args).await?;
    let mut problems = 0;
    for (p, r) in &results {
        println!(
            "{:<28} size {:>9}  records {:>9}  checkpoints {:>4}  manifests {:>4}  erased {:>5}  withheld {:>5}  leaf only {:>5}  {}",
            p.origin,
            r.size,
            r.records,
            r.checkpoints,
            r.manifests,
            r.erased,
            r.withheld,
            r.compacted,
            if r.is_clean() { "ok" } else { "PROBLEMS" }
        );
        for line in problem_lines(&r.problems) {
            println!("    {line}");
        }
        if r.claims > 0 {
            println!(
                "    {} records kept by compaction for their revision IDs, their parts erased",
                r.claims
            );
        }
        // What could not be checked is said rather than skipped silently (01 §2.4, §8.3).
        if r.unjudged > 0 {
            println!(
                "    {} leaf only, compacted or lost: the bundle does not say whether the \
                 partition is compacted",
                r.unjudged
            );
        }
        if r.opaque > 0 {
            println!("    {}", unaccounted_line(r.opaque, r.unaccounted));
        }
        if r.unchecked > 0 {
            println!(
                "    {} client signatures not checked: the bundle does not include their keys",
                r.unchecked
            );
        }
        if r.not_included > 0 {
            println!(
                "    {} records cite an authority not included in the bundle",
                r.not_included
            );
        }
        problems += r.problems.len();
    }
    for r in &extract {
        println!(
            "extract: {:<28} records {:>5}  withheld {:>5}  leaf only {:>5}  pending {:>5}  {}",
            r.origin,
            r.records,
            r.withheld,
            r.leaf_only,
            r.pending,
            if r.is_clean() { "ok" } else { "PROBLEMS" }
        );
        for problem in &r.problems {
            println!("    {problem}");
        }
        problems += r.problems.len();
    }
    // What the bundle holds beside the log (0103 A24): of an export, nothing is said but
    // what is wrong.
    if !beside.said.is_empty() {
        println!("backup: {}", beside.said.join("; "));
    } else if !beside.problems.is_empty() {
        println!("bundle: PROBLEMS");
    }
    for problem in &beside.problems {
        println!("    {problem}");
    }
    problems += beside.problems.len();
    // The files the records name (01 §8.3 level 2; 0039 §14).
    if args.level == VerifyLevel::Bodies {
        match crate::blobs::verify_bundle(&args.bundle, args.blob_dir.as_deref(), args.blobs)
            .await?
        {
            crate::blobs::Checked::NotListed => println!("blobs: not carried"),
            crate::blobs::Checked::ListOnly(n) => println!(
                "blobs: {n} references listed and not checked: the bundle carries no bytes (--blob-dir checks a store)"
            ),
            crate::blobs::Checked::Report(report) => {
                report.print(args.blobs);
                problems += report.missing.len() + report.corrupt.len() + report.unlisted.len();
            }
        }
    }
    if problems > 0 {
        bail!("{problems} problems in {} partitions", results.len());
    }
    println!("verified {} partitions", results.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 01 §8.3 (0006 A82): lost records are named by run, and not without end.
    #[test]
    fn the_first_runs_of_lost_records_are_named_and_the_rest_counted() {
        let lost = |first, last| Problem::Lost { first, last };
        assert_eq!(
            problem_lines(&[lost(1, 1), lost(3, 5)]),
            [
                "lost: the record at offset 1, of which only the hash is left",
                "lost: 3 records, at offsets 3 to 5, of which only the hashes are left",
            ]
        );
        let runs = u64::try_from(NAMED_RUNS).unwrap();
        let mut many: Vec<Problem> = (0..runs + 40).map(|n| lost(n * 3, n * 3 + 1)).collect();
        many.push(Problem::Missing {
            partition: 9,
            name: "pages".into(),
        });
        let lines = problem_lines(&many);
        assert_eq!(lines.len(), NAMED_RUNS + 2);
        assert_eq!(
            lines[NAMED_RUNS],
            "lost: the whole partition `pages` (0x0000000000000009), which a record here \
             registers and the backup lacks"
        );
        assert_eq!(
            lines[NAMED_RUNS + 1],
            "lost: 80 more records, in 40 more places"
        );
        assert_eq!(problem_lines(&many[..NAMED_RUNS]).len(), NAMED_RUNS);
    }

    /// 01 §8.3 (0006 A81): what nothing the bundle shows accounts for is counted on one
    /// line, one of each as one.
    #[test]
    fn the_unaccounted_are_counted_on_one_line() {
        assert_eq!(
            unaccounted_line(1, 8),
            "1 erase record whose content is withheld; \
             8 erased parts that no other erase record accounts for"
        );
        assert_eq!(
            unaccounted_line(2, 1),
            "2 erase records whose content is withheld; \
             1 erased part that no other erase record accounts for"
        );
        assert_eq!(
            unaccounted_line(1, 0),
            "1 erase record whose content is withheld; \
             0 erased parts that no other erase record accounts for"
        );
    }
}
