//! `triplespace restore` (0103 A2, A9): an instance back from a backup bundle, into an empty
//! database, with no Postgres tools. In order:
//!
//! 1. the bundle is checked: a backup of the whole instance, every partition with its
//!    registry row, and its carried sections; its sealed sections opened with `k` shares,
//!    unless it has none or `--without-private` leaves them ([`crate::backup`]); a store
//!    named for the files' bytes it carries, unless `--without-blobs` leaves them (0039
//!    A30); and no record of it lost, unless `--accept-lost` takes it without them (0103
//!    A24);
//! 2. the database is migrated, which makes the schemas, the roles and their grants. For
//!    a backup written under an older schema (0103 A11), it is migrated only as far as the
//!    migrations the backup records; the carried and sealed tables are loaded there; the
//!    later migrations then run over them, as they would have over the live database;
//!    and the rows they leave are set aside in a schema of the restore's own, the tables
//!    emptied, until step 6;
//! 3. each partition is registered as it was and every slot appended verbatim, compacted
//!    and erased ones included, a block at a time by `COPY` (0103 A10), with its
//!    checkpoints and segment manifests, each checked against the tree the slots fold to;
//! 4. the `log` sequences are made at the values the backup holds;
//! 5. every projection is rebuilt from the log, in the replay order of 03 §6.1;
//! 6. the carried `ops` tables and the sealed tables replace what the rebuild wrote there,
//!    since the backup, not the replay, is their record (an inbox's read marks, a queued
//!    job), each checked first against the columns the backup holds;
//! 7. the numbers that others remember go on from the restore's time in microseconds, since
//!    the instance the backup was taken of may have counted on from the backup's (0103 A4,
//!    A25; 0014 A39): the sequences of `ops` and `private`, every tenant's `visibility_epoch`
//!    and its L0 epoch with it, and the cache epoch; and every update stream that was on is
//!    set to record its graphs again, which begins such an epoch of it (0032 A29);
//! 8. the migrations run once more, giving every partition its grants.
//!
//! A backup that names a migration this binary lacks was written by a newer one, and is
//! refused. One that records no migrations (written before 0103 A11, without sealed
//! sections) is taken to be of this binary's schema, and refused at step 6 if a table's
//! columns differ.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use futures_util::SinkExt as _;
use scatter_integrity::backup_key::DataKey;
use scatter_integrity::backup_key::Share;
use scatter_integrity::bundle::{Bundle, BundlePartition};
use scatter_integrity::checkpoint::{SignedCheckpoint, segment_origin};
use scatter_integrity::checkpoints::CheckpointStore as _;
use scatter_log::Lost;
use scatter_log::hash::Hash;
use scatter_log::registry::{Export, History, Integrity};
use scatter_log::store::LogStore as _;
use scatter_log::tree::{Frontier, Segments};
use scatter_log_postgres::partition::PartitionInfo;
use scatter_log_postgres::{Frontiers, PgCheckpoints};
use scatter_projection::PassedOver;
use tokio_postgres::Client;
use triplespace_db::Migrator;
use triplespace_db::migrate::{self, Beside};

use crate::backup;
use crate::carried::Carried;
use crate::common::{connect_to_log, say_waiting};
use crate::loss::{Accepted, Loss, meaning, passed_over};
use crate::sealed::{Column, Sealed, columns, quote};

/// `triplespace restore`'s arguments.
#[derive(Debug, clap::Args)]
pub struct Restore {
    /// The Postgres URL of an empty database, as its owner.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The backup bundle's directory.
    #[arg(long)]
    pub bundle: PathBuf,
    /// A share file of the backup's key, from `triplespace backup-key unseal`; as many as
    /// the backup needs.
    #[arg(long = "share")]
    pub shares: Vec<PathBuf>,
    /// Restore without the sealed sections: no `private`, no sealed `ops` tables. Accounts
    /// can then not log in, and the inboxes and preferences are empty.
    #[arg(long)]
    pub without_private: bool,
    /// The blob store's directory, as the server will be given it: the files' bytes a
    /// backup carries (`export --blobs include`) are copied into it. A backup that carries
    /// them is refused without this or `--without-blobs`.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR")]
    pub blob_dir: Option<PathBuf>,
    /// Restore without the files' bytes the backup carries, whatever `--blob-dir` or its
    /// variable says: `triplespace restore-blobs` copies them later.
    #[arg(long)]
    pub without_blobs: bool,
    /// Restore a backup that lacks records the log had lost when it was made, which
    /// `triplespace verify` names, and which a restore refuses otherwise: they stay lost, and
    /// the wiki is rebuilt without what they held, or what a record that rests on one of them
    /// says, which the restore names. What a lost record deleted, hid or restricted shows
    /// again. For a damaged log's only backup.
    #[arg(long)]
    pub accept_lost: bool,
}

/// What a restore did with the files a backup's records name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Files {
    /// The backup lists none, or its list is not its own ([`Restored::files_gone`]).
    #[default]
    None,
    /// The backup lists this many references and carries no bytes.
    Listed(usize),
    /// The backup carries the bytes of this many references, and they were left there.
    Carried(usize),
    /// This many objects were copied into the store.
    Copied(u64),
}

/// Copies the files' bytes a backup carries into a blob store, each hashed as it is
/// written; what there was to do, and what was done.
///
/// # Errors
///
/// A list that cannot be read, bytes that do not hash to their key, a listed object the
/// bundle lacks, or the store's failure.
pub async fn restore_files(bundle: &Path, blob_dir: Option<&Path>) -> Result<Files> {
    let Some(named) = crate::blobs::read_list(bundle)? else {
        return Ok(Files::None);
    };
    let own = bundle.join(crate::blobs::DIR);
    if !own.is_dir() {
        return Ok(Files::Listed(named.len()));
    }
    let Some(dir) = blob_dir else {
        return Ok(Files::Carried(named.len()));
    };
    let from = scatter_blob::BlobStore::filesystem(&own).context("the bundle's blobs")?;
    let to = scatter_blob::BlobStore::filesystem(dir)
        .with_context(|| format!("the blob store at {}", dir.display()))?;
    Ok(Files::Copied(crate::blobs::copy(&from, &to, &named).await?))
}

/// `triplespace restore-blobs`' arguments.
#[derive(Debug, clap::Args)]
pub struct RestoreBlobs {
    /// The backup bundle's directory.
    #[arg(long)]
    pub bundle: PathBuf,
    /// The blob store's directory, as the server is given it.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR")]
    pub blob_dir: PathBuf,
}

/// Runs `triplespace restore-blobs`: the file step of a restore, alone.
///
/// # Errors
///
/// As [`restore_files`]; or a bundle that lacks what it was written with of them.
pub async fn run_blobs(args: RestoreBlobs) -> Result<()> {
    let bundle =
        Bundle::open(&args.bundle).with_context(|| format!("open {}", args.bundle.display()))?;
    if let Some(gone) = backup::files(&bundle, &args.bundle)? {
        bail!("the backup is not whole: {gone}");
    }
    match restore_files(&args.bundle, Some(&args.blob_dir)).await? {
        Files::Copied(n) => println!("files: {n} objects copied into {}", args.blob_dir.display()),
        Files::None | Files::Listed(_) | Files::Carried(_) => {
            println!("files: the bundle carries no bytes");
        }
    }
    Ok(())
}

/// What a restore did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restored {
    /// What became of the files the backup's records name.
    pub files: Files,
    /// Partitions registered.
    pub partitions: usize,
    /// Slots appended.
    pub slots: u64,
    /// Tables loaded, carried and sealed.
    pub tables: usize,
    /// Rows of `private` that erased tenants had left in the backup, which were deleted.
    pub forgotten: u64,
    /// The records the backup lacks, which `--accept-lost` took it without.
    pub lost: Vec<Lost>,
    /// The tenants among them whose registration is lost.
    pub unregistered: Vec<String>,
    /// What the views could not take of the rest, by partition (03 §6.1).
    pub passed_over: Vec<(u64, PassedOver)>,
    /// What the backup lacks of the files its records name, though it was written with it.
    pub files_gone: Option<String>,
}

fn policy<T: serde::de::DeserializeOwned>(what: &str, value: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(value.to_string()))
        .with_context(|| format!("the backup's {what} `{value}`"))
}

/// Loads `bytes`, a binary `COPY` of `columns`, into `schema.table`, after checking that the
/// database's table has the columns the backup holds.
async fn load(
    client: &tokio_postgres::Transaction<'_>,
    schema: &str,
    table: &str,
    columns: &[Column],
    mut next: impl FnMut() -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    let here = self::columns(client, schema, table).await?;
    let names = |cs: &[Column]| {
        cs.iter()
            .map(|c| (c.name.clone(), c.type_name.clone()))
            .collect::<Vec<_>>()
    };
    if names(&here) != names(columns) {
        bail!(
            "{schema}.{table} has other columns here than in the backup: the backup's tables \
             are not of the schema its migrations make"
        );
    }
    let list = columns
        .iter()
        .map(|c| quote(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let sink = client
        .copy_in::<_, bytes::Bytes>(&format!(
            "COPY {}.{} ({list}) FROM STDIN (FORMAT binary)",
            quote(schema),
            quote(table)
        ))
        .await
        .with_context(|| format!("copy into {schema}.{table}"))?;
    let mut sink = std::pin::pin!(sink);
    // A piece at a time: no table is held whole, nor sent as one message (0103 A13).
    while let Some(piece) = next().with_context(|| format!("the backup's {schema}.{table}"))? {
        if !piece.is_empty() {
            sink.send(bytes::Bytes::from(piece)).await?;
        }
    }
    sink.as_mut().finish().await?;
    Ok(())
}

/// Reads every carried and sealed table file through before the database is touched
/// (0103 A13): a file cut short or changed, or one the shares do not open, is found now
/// and not after the log is loaded and the projections rebuilt.
fn preflight(carried: &Carried, sealed: Option<&(Sealed, DataKey)>) -> Result<()> {
    for t in &carried.manifest.tables {
        carried.stored(t)?.pieces().through()?;
    }
    if let Some((sealed, key)) = sealed {
        for t in &sealed.manifest.tables {
            let mut chunks = sealed.open_table(key, &t.schema, &t.table)?;
            while chunks
                .next_chunk()
                .with_context(|| {
                    format!(
                        "the backup's sealed {}.{} does not open: the shares are of another \
                         backup, or the file is cut short or changed",
                        t.schema, t.table
                    )
                })?
                .is_some()
            {}
        }
    }
    Ok(())
}

/// Empties the tables the backup carries and seals, and loads the backup's rows into them.
/// Returns how many tables it loaded.
async fn load_tables(
    client: &mut Client,
    carried: &Carried,
    sealed: Option<&(Sealed, DataKey)>,
) -> Result<usize> {
    let mut names: Vec<String> = carried
        .manifest
        .tables
        .iter()
        .map(|t| format!("{}.{}", quote(&t.schema), quote(&t.table)))
        .collect();
    if let Some((sealed, _)) = sealed {
        names.extend(
            sealed
                .manifest
                .tables
                .iter()
                .map(|t| format!("{}.{}", quote(&t.schema), quote(&t.table))),
        );
    }
    // One unit of work: the tables are emptied and loaded together or not at all, and a
    // file that turns out short is not left half loaded.
    let tx = client.transaction().await?;
    if !names.is_empty() {
        tx.batch_execute(&format!("TRUNCATE {}", names.join(", ")))
            .await?;
    }
    let mut tables = 0;
    for t in &carried.manifest.tables {
        let mut file = carried.stored(t)?.pieces();
        load(&tx, &t.schema, &t.table, &t.columns, || file.next()).await?;
        tables += 1;
    }
    if let Some((sealed, key)) = sealed {
        for t in &sealed.manifest.tables {
            let mut chunks = sealed.open_table(key, &t.schema, &t.table)?;
            load(&tx, &t.schema, &t.table, &t.columns, || {
                Ok(chunks.next_chunk()?)
            })
            .await?;
            tables += 1;
        }
    }
    tx.commit().await?;
    Ok(tables)
}

/// The migration that has the files of a tenant erased before it waited for.
const ERASED_SCOPES: &str = "0111_erased_scope";

/// Where the backup was written before erasures queued the tenant's files, queues those of
/// every erased tenant, as the migration does in a database that is upgraded (12 §5.3; 0039
/// A29). It ran here already, over an instance that had no tenants yet.
async fn queue_erased_scopes(
    client: &Client,
    recorded: Option<&[(String, String, String)]>,
) -> Result<()> {
    if recorded.is_some_and(|m| m.iter().any(|(_, name, _)| name == ERASED_SCOPES)) {
        return Ok(());
    }
    let migration = triplespace_db::MIGRATIONS
        .iter()
        .find(|m| m.name == ERASED_SCOPES)
        .context("the migration that queues an erased tenant's files")?;
    client.batch_execute(migration.sql).await?;
    Ok(())
}

/// The schema a restore sets migrated tables aside in, dropped when it puts them back.
const ASIDE: &str = "ts_restore";

/// A table set aside: where it belongs, where it waits, and its column list.
struct Kept {
    table: String,
    aside: String,
    columns: String,
}

/// After the later migrations have run over a backup's tables (0103 A11): copies every
/// table this schema carries, and seals where the sealed sections were loaded, into
/// [`ASIDE`], and empties the originals, so that the rebuild starts from the tables it
/// would find in a restore of this schema's own backup. The tables are this schema's, not
/// the backup's: a migration may have added, dropped or moved one.
async fn set_aside(client: &mut Client, with_sealed: bool) -> Result<Vec<Kept>> {
    let mut tables: Vec<(String, String)> = triplespace_db::ops::carried_tables()
        .into_iter()
        .map(|t| ("ops".to_string(), t.to_string()))
        .collect();
    if with_sealed {
        tables.extend(crate::sealed::tables(client).await?);
    }
    let tx = client.transaction().await?;
    tx.batch_execute(&format!("CREATE SCHEMA {ASIDE}")).await?;
    let mut kept = Vec::new();
    for (i, (schema, table)) in tables.iter().enumerate() {
        let columns = columns(&tx, schema, table)
            .await?
            .iter()
            .map(|c| quote(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let k = Kept {
            table: format!("{}.{}", quote(schema), quote(table)),
            aside: format!("{ASIDE}.t{i}"),
            columns,
        };
        tx.batch_execute(&format!(
            "CREATE TABLE {} AS SELECT {} FROM {}; TRUNCATE {}",
            k.aside, k.columns, k.table, k.table
        ))
        .await
        .with_context(|| format!("set {schema}.{table} aside"))?;
        kept.push(k);
    }
    tx.commit().await?;
    Ok(kept)
}

/// Puts the tables [`set_aside`] kept back in place of what the rebuild wrote, and drops
/// [`ASIDE`]. Returns how many tables it loaded.
async fn put_back(client: &mut Client, kept: &[Kept]) -> Result<usize> {
    let tx = client.transaction().await?;
    for k in kept {
        // `OVERRIDING SYSTEM VALUE`: an identity column keeps the value it had.
        tx.batch_execute(&format!(
            "TRUNCATE {table};
             INSERT INTO {table} ({columns}) OVERRIDING SYSTEM VALUE
             SELECT {columns} FROM {aside}",
            table = k.table,
            columns = k.columns,
            aside = k.aside
        ))
        .await
        .with_context(|| format!("put {} back", k.table))?;
    }
    tx.batch_execute(&format!("DROP SCHEMA {ASIDE} CASCADE"))
        .await?;
    tx.commit().await?;
    Ok(kept.len())
}

/// Starts every sequence in `ops` and `private` that a column owns at the clock in
/// microseconds, before anything draws on it: its numbers are remembered elsewhere, a
/// purge's by the script that asks for those since the last it saw, a notification's by the
/// account's programs, and the instance the backup was taken of has given more of them
/// since. The purges the replay queues are numbered so too, which that script then reads.
/// `private.login_id` is no column's own: a login's number is its record's key, and goes on
/// where the log does ([`login_ids_past_the_log`]).
// 0103 §1 (A25)
async fn sequences_from_the_clock(client: &Client) -> Result<()> {
    client
        .query(
            "SELECT setval(s.oid::regclass,
                           (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
             FROM pg_class s
             JOIN pg_depend d ON d.objid = s.oid AND d.classid = 'pg_class'::regclass
                             AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i')
             WHERE s.relkind = 'S' AND s.relnamespace::regnamespace::text IN ('ops', 'private')",
            &[],
        )
        .await
        .context("start the sequences at the clock")?;
    Ok(())
}

/// Moves every sequence in `ops` and `private` past the column it numbers: one it owns, or
/// one whose default draws on it (`private.login_id`). None is moved back.
async fn reset_sequences(client: &Client) -> Result<()> {
    let rows = client
        .query(
            // A sequence a column owns (identity, serial)...
            "SELECT s.oid::regclass::text, t.oid::regclass::text, quote_ident(a.attname)
             FROM pg_class s
             JOIN pg_depend d ON d.objid = s.oid AND d.classid = 'pg_class'::regclass
                             AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i')
             JOIN pg_class t ON t.oid = d.refobjid
             JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid
             WHERE s.relkind = 'S' AND s.relnamespace::regnamespace::text IN ('ops', 'private')
             UNION
             -- ...or one a column's default draws on.
             SELECT s.oid::regclass::text, t.oid::regclass::text, quote_ident(a.attname)
             FROM pg_class s
             JOIN pg_depend d ON d.refobjid = s.oid AND d.refclassid = 'pg_class'::regclass
                             AND d.classid = 'pg_attrdef'::regclass
             JOIN pg_attrdef ad ON ad.oid = d.objid
             JOIN pg_class t ON t.oid = ad.adrelid
             JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = ad.adnum
             WHERE s.relkind = 'S' AND s.relnamespace::regnamespace::text IN ('ops', 'private')",
            &[],
        )
        .await?;
    for r in rows {
        let (seq, table, column): (String, String, String) = (r.get(0), r.get(1), r.get(2));
        client
            .batch_execute(&format!(
                "SELECT setval('{seq}', greatest(s.last_value, t.n), s.is_called OR t.n IS NOT NULL)
                 FROM {seq} s, (SELECT max({column}) AS n FROM {table}) t"
            ))
            .await
            .with_context(|| format!("reset {seq}"))?;
    }
    Ok(())
}

/// The most slots a block of the load holds, and the most bytes past its first slot: one
/// read of the bundle and one `COPY` each (0103 A10).
const BLOCK_SLOTS: usize = 8192;
const BLOCK_BYTES: u64 = 32 << 20;

/// A partition's checkpoints and segment manifests, checked against its leaves as they
/// load (0103 A10): each signed under the bundle's key chain for its origin, each
/// checkpoint's root the tree's at its size, each manifest's the root of its segment's
/// leaves, and that segment full. What `verify` checks of them (0006 §9), without holding
/// every leaf.
struct ChainCheck {
    partition: u64,
    segments: Segments,
    whole: Frontier,
    segment: Frontier,
    /// Roots still to be met, by tree size and by segment.
    checkpoints: BTreeMap<u64, Hash>,
    manifests: BTreeMap<u64, Hash>,
}

impl ChainCheck {
    fn new(
        bundle: &Bundle,
        p: &BundlePartition,
        segments: Segments,
        signed: &[SignedCheckpoint],
        manifests: &[(u64, SignedCheckpoint)],
    ) -> Result<Self> {
        let id = p.partition;
        let verifiers = bundle.chain().verifiers(&p.origin);
        let mut by_size = BTreeMap::new();
        for cp in signed {
            let size = cp.checkpoint.size;
            cp.verify(&p.origin, &verifiers)
                .with_context(|| format!("partition {id:#018x}: the checkpoint at size {size}"))?;
            if by_size
                .insert(size, cp.checkpoint.root)
                .is_some_and(|other| other != cp.checkpoint.root)
            {
                bail!("partition {id:#018x}: two checkpoints at size {size} disagree");
            }
        }
        let mut by_segment = BTreeMap::new();
        for (n, m) in manifests {
            let origin = segment_origin(&p.origin, *n);
            m.verify(&origin, &bundle.chain().verifiers(&origin))
                .with_context(|| format!("partition {id:#018x}: the manifest of segment {n}"))?;
            if m.checkpoint.size != segments.len() {
                bail!(
                    "partition {id:#018x}: the manifest of segment {n} is not of a whole segment"
                );
            }
            by_segment.insert(*n, m.checkpoint.root);
        }
        if by_size
            .remove(&0)
            .is_some_and(|root| root != scatter_log::tree::empty_root())
        {
            bail!("partition {id:#018x}: the checkpoint at size 0 is not of the empty tree");
        }
        Ok(Self {
            partition: id,
            segments,
            whole: Frontier::new(),
            segment: Frontier::new(),
            checkpoints: by_size,
            manifests: by_segment,
        })
    }

    /// The next leaf.
    fn push(&mut self, leaf: Hash) -> Result<()> {
        let id = self.partition;
        let n = self.segments.segment_of(self.whole.size());
        self.whole.push_leaf(leaf);
        self.segment.push_leaf(leaf);
        let size = self.whole.size();
        if self
            .checkpoints
            .remove(&size)
            .is_some_and(|root| root != self.whole.root())
        {
            bail!(
                "partition {id:#018x}: the checkpoint at size {size} does not match the                  records: the backup does not verify"
            );
        }
        if size == self.segments.range(n).end {
            if self
                .manifests
                .remove(&n)
                .is_some_and(|root| root != self.segment.root())
            {
                bail!(
                    "partition {id:#018x}: the manifest of segment {n} does not match the                      records: the backup does not verify"
                );
            }
            self.segment = Frontier::new();
        }
        Ok(())
    }

    /// After the last leaf: nothing may be left that the leaves did not reach.
    fn finish(&self) -> Result<()> {
        let id = self.partition;
        if let Some(size) = self.checkpoints.keys().next() {
            bail!("partition {id:#018x}: a checkpoint at size {size} is past the records");
        }
        if let Some(n) = self.manifests.keys().next() {
            bail!("partition {id:#018x}: a manifest of segment {n}, which is not full");
        }
        Ok(())
    }
}

/// Moves `private.login_id` past every login the log holds (0103 A13). [`reset_sequences`]
/// sets it from `private.login`, which a restore without the sealed sections leaves
/// empty: the next login would then be minted as 1 and its record keyed `login:1`, a key
/// the restored `logins` partition already holds for someone else.
async fn login_ids_past_the_log(client: &Client) -> Result<()> {
    let Some(logins) = scatter_log_postgres::registry::find(client, None, "logins").await? else {
        return Ok(());
    };
    let Some(held) =
        scatter_log_postgres::reads::highest_numbered(client, logins.partition, "login:").await?
    else {
        return Ok(());
    };
    let held = i64::try_from(held)?;
    triplespace_accounts::logins::ids_past(client, held)
        .await
        .context("move the login sequence past the logins the log holds")?;
    Ok(())
}

/// Restores the backup at `args.bundle` into the empty database at `args.database`.
///
/// # Errors
///
/// A bundle that is not a whole instance's backup, one that lacks records the log had lost
/// ([`Bundle::lost`]) unless they are accepted, missing or wrong shares, a database that is
/// not empty, or any step's failure.
pub async fn restore(args: &Restore) -> Result<Restored> {
    restore_with(args, &triplespace_db::migrator()).await
}

/// [`restore`], with the migrations given: this binary's, but for a test of a migration
/// that does not exist yet.
///
/// # Errors
///
/// As [`restore`].
#[allow(clippy::too_many_lines)]
pub async fn restore_with(args: &Restore, migrator: &Migrator) -> Result<Restored> {
    let bundle =
        Bundle::open(&args.bundle).with_context(|| format!("open {}", args.bundle.display()))?;
    let manifest = bundle.manifest();
    if manifest.scope != "backup" {
        bail!(
            "{} is an {} bundle, not a backup",
            args.bundle.display(),
            manifest.scope
        );
    }
    backup::finished(&bundle).with_context(|| format!("restore {}", args.bundle.display()))?;
    let carried = backup::instance(&bundle)
        .and_then(|()| backup::carried(&bundle, &args.bundle))
        .context("a restore needs a backup of the whole instance, with its carried sections")?;
    let sealed = match (manifest.sealed, args.without_private) {
        (Some(true), false) => {
            let sealed = backup::sealed(&bundle, &args.bundle)?;
            let shares = args
                .shares
                .iter()
                .map(|p| {
                    Share::parse(
                        &std::fs::read_to_string(p)
                            .with_context(|| format!("read {}", p.display()))?,
                    )
                    .with_context(|| format!("{} is not a share", p.display()))
                })
                .collect::<Result<Vec<_>>>()?;
            if shares.is_empty() {
                bail!(
                    "the backup's `private` is sealed: give {} share file(s) with --share \
                     (`triplespace backup-key unseal`), or --without-private",
                    sealed.key.threshold
                );
            }
            let key = sealed.key.combine(&shares)?;
            Some((sealed, key))
        }
        _ => None,
    };
    // The bytes are copied last of all, so what there is to copy, and where to, is settled
    // now. Nothing is, by a list that is not the backup's own (0103 A24).
    let files_gone = backup::files(&bundle, &args.bundle)?;
    let files = match bundle.file(crate::blobs::LIST) {
        Some(_) => Files::None,
        None => restore_files(&args.bundle, None).await?,
    };
    let blob_dir = args.blob_dir.as_deref().filter(|_| !args.without_blobs);
    if blob_dir.is_none()
        && !args.without_blobs
        && let Files::Carried(n @ 1..) = files
    {
        bail!(
            "the backup carries the bytes of {n} file references: give the blob store's \
             directory with --blob-dir, or --without-blobs to restore without them"
        );
    }
    preflight(&carried, sealed.as_ref())?;
    // Read for now, and not found as the log loads, so that no database is left half made.
    let Accepted {
        farm,
        lost,
        unregistered,
    } = Loss::of(bundle.store(), bundle.lost()?, &backup::held(&bundle))
        .await
        .context("the backup's instance")?
        .accept(
            args.accept_lost,
            "the backup lacks records the log had lost when it was made",
            "An earlier backup may still hold them. To restore this one without them, pass \
             --accept-lost",
        )?;

    let mut client = connect_to_log(&args.database).await?;
    // Until this ends and its connection closes, nothing else migrates the database or makes
    // an instance in it (0013 A142).
    let watch = connect_to_log(&args.database).await?;
    let mut say = say_waiting;
    let mut beside = Beside::new(&watch, &mut say);
    migrate::alone(&client, &mut beside).await?;
    // Empty means never migrated: a restore that stopped part-way has made schemas, and
    // run again over them would take the backup's tables for ones already migrated.
    let made: Vec<String> = client
        .query(
            "SELECT nspname::text FROM pg_namespace
             WHERE nspname = ANY($1) ORDER BY nspname",
            &[&["log", "ops", "view", "private", ASIDE].as_slice()],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    if !made.is_empty() {
        bail!(
            "the database already has the schema(s) {}: a restore needs an empty database, \
             so drop and create it again, also after a restore that did not finish",
            made.join(", ")
        );
    }
    // The schema: the one the backup was written under where it says, its tables loaded
    // there and migrated forward with the rest (0103 A11); this binary's otherwise.
    let recorded = match &carried.manifest.migrations {
        Some(m) => Some(m.clone()),
        // A backup from before the carried manifest recorded them: its sealed manifest
        // does, in the clear, where it has one.
        None if args.bundle.join(crate::sealed::DIR).is_dir() => {
            Some(Sealed::open(&args.bundle)?.manifest.migrations)
        }
        None => None,
    };
    let older = match &recorded {
        Some(recorded) => migrator
            .apply_recorded(&mut client, recorded)
            .await
            .context("migrate to the backup's schema")?,
        None => false,
    };
    if older {
        load_tables(&mut client, &carried, sealed.as_ref())
            .await
            .context("load the backup's tables into the schema it was written under")?;
    }
    migrator
        .apply_beside(&mut client, &mut beside)
        .await
        .context("migrate")?;
    // From before there is a log to serve until the last of what a backup holds is back:
    // what stops in between is half an instance, with its log and its views and perhaps
    // without its logins or its frozen tenants, and neither a server that runs beside this
    // nor `triplespace rebuild` may take it for a whole one (0013 A135).
    let mark = triplespace_db::rebuild::set_for_restore(&client)
        .await
        .context("the mark of the restore")?;
    let kept = if older {
        Some(set_aside(&mut client, sealed.is_some()).await?)
    } else {
        None
    };
    sequences_from_the_clock(&client).await?;

    // The log, partition by partition, each in a unit of work of its own.
    let lossy = !lost.is_empty();
    let mut restored = Restored {
        lost,
        unregistered,
        files_gone,
        ..Restored::default()
    };
    for p in &manifest.partitions {
        let registry = p.registry.as_ref().expect("checked above");
        let head = bundle.store().head(p.partition).await?;
        let info = PartitionInfo {
            tenant: registry.tenant.clone(),
            name: p.name.clone(),
            graph_iri: registry.graph_iri.clone(),
            history: policy::<History>("history", &registry.history)?,
            integrity: policy::<Integrity>("integrity", &registry.integrity)?,
            export: policy::<Export>("export policy", &registry.export)?,
            hash: registry.hash.clone(),
            origin: Some(p.origin.clone()),
        };
        let tx = client.transaction().await?;
        scatter_log_postgres::log::create_partition(&tx, p.partition, head.segments, &info)
            .await
            .with_context(|| format!("register partition {:#018x}", p.partition))?;
        let signed = bundle.checkpoints().list(p.partition).await?;
        let manifests = bundle.checkpoints().manifests(p.partition).await?;
        let mut chain = ChainCheck::new(&bundle, p, head.segments, &signed, &manifests)?;
        let mut frontiers = Frontiers::new();
        let mut offset = 0;
        while offset < head.size {
            let slots = bundle
                .store()
                .read_range(p.partition, offset, BLOCK_SLOTS, BLOCK_BYTES)?;
            let leaves =
                scatter_log_postgres::log::append_slots(&tx, p.partition, &slots, &mut frontiers)
                    .await
                    .with_context(|| {
                        format!("partition {:#018x}, from offset {offset}", p.partition)
                    })?;
            for leaf in leaves {
                chain.push(leaf)?;
            }
            offset += slots.len() as u64;
        }
        chain.finish()?;
        let mut checkpoints = PgCheckpoints::new(&tx);
        for cp in &signed {
            checkpoints.put(p.partition, cp).await?;
        }
        for (n, m) in &manifests {
            checkpoints.put_manifest(p.partition, *n, m).await?;
        }
        tx.commit().await?;
        restored.partitions += 1;
        restored.slots += head.size;
    }

    // The `log` sequences, at the values the backup holds.
    for s in &carried.manifest.sequences {
        let name = format!("log.{}", quote(&s.name));
        client
            .batch_execute(&format!(
                "CREATE SEQUENCE IF NOT EXISTS {name} AS bigint START 1;
                 SELECT setval('{}', {}, {});",
                name.replace('\'', "''"),
                s.value,
                s.called
            ))
            .await
            .with_context(|| format!("sequence {}", s.name))?;
    }

    // Every projection, from the log, under this restore's mark.
    let mut views = crate::status::Replayed::from_the_log(
        &args.database,
        &farm,
        crate::status::BATCH,
        Some(&mark),
        lossy,
        std::time::Duration::ZERO,
    )
    .await
    .context(
        "rebuild the projections; the restore did not finish, and the database holds the log \
         without the backup's other rows, so once the cause is fixed restore again into an \
         empty database",
    )?;

    // The backup's own rows, in place of what the replay wrote: from the bundle, or, for
    // a backup migrated forward, from where the migrations' result was set aside.
    restored.tables = match &kept {
        Some(kept) => put_back(&mut client, kept).await?,
        None => load_tables(&mut client, &carried, sealed.as_ref()).await?,
    };
    queue_erased_scopes(&client, recorded.as_deref())
        .await
        .context("the erased tenants' files")?;
    reset_sequences(&client).await?;
    login_ids_past_the_log(&client).await?;
    // Every tenant, not only those the backup holds a row for: a row is made at a
    // tenant's first bump, which the old instance may have reached after the backup.
    let tenants: Vec<String> = scatter_log_postgres::registry::all(&client)
        .await?
        .into_iter()
        .filter_map(|r| r.tenant)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    client
        .execute(
            "INSERT INTO ops.visibility_epoch (tenant) SELECT unnest($1::text[])
             ON CONFLICT (tenant) DO NOTHING",
            &[&tenants],
        )
        .await?;
    client
        .execute(
            "UPDATE ops.visibility_epoch v
                SET epoch = greatest(v.epoch + 1, c.now), l0_epoch = greatest(v.l0_epoch + 1, c.now)
               FROM (SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint) c(now)",
            &[],
        )
        .await?;
    // No export file kept from before the restore is served after it (03 §9.9). A
    // migration that takes such files back runs here before the log is loaded, and finds
    // no record to take them back for.
    triplespace_projections::export_epoch::void(&client, "")
        .await
        .map_err(anyhow::Error::msg)
        .context("the export epoch")?;
    // The rebuild left no deltas and nothing shown (03 §4.11), as a load into every
    // partition would: every stream that was on records its graphs again, once a worker
    // runs, and is then served in an epoch of its own, whatever load or fill was under way
    // where the backup was taken.
    // 0103 §1 (A25); 0032 §6 (A29)
    triplespace_projections::rdf_work::load_begins(&client, "")
        .await
        .map_err(anyhow::Error::msg)
        .context("the update streams")?;
    triplespace_projections::rdf_work::load_ends(&client, "")
        .await
        .map_err(anyhow::Error::msg)
        .context("the update streams")?;

    // The grants of every partition the restore made.
    migrator
        .apply_beside(&mut client, &mut beside)
        .await
        .context("grants")?;
    // A tenant that was frozen, or deleted and in its grace period, is frozen here too.
    crate::lifecycle::freeze_as_recorded(&client)
        .await
        .context("freeze the tenants that were frozen")?;
    // A backup made by a version that left erased tenants' rows in `private` brings them
    // back, as does one made in the moment after an erasure (08 §6.6; 0111 A8).
    restored.forgotten = crate::lifecycle::forget_erased(&client)
        .await
        .context("the private rows of erased tenants")?;
    // The database is whole, and is served from here.
    views.end().await.context("the end of the restore")?;
    restored.passed_over = views.passed_over;
    // The files' bytes, last: the database is whole without them, and the step can be
    // run again alone.
    restored.files = match files {
        Files::Carried(_) => restore_files(&args.bundle, blob_dir)
            .await
            .context("the files' bytes")?,
        files => files,
    };
    Ok(restored)
}

/// Runs `triplespace restore`.
///
/// # Errors
///
/// As [`restore`].
pub async fn run(args: Restore) -> Result<()> {
    let r = restore(&args).await?;
    println!(
        "restored {} partitions ({} records), {} tables; projections rebuilt",
        r.partitions, r.slots, r.tables
    );
    if r.forgotten > 0 {
        println!("{}", crate::lifecycle::forgotten(r.forgotten));
    }
    if !r.lost.is_empty() {
        println!(
            "note: restored without what the log had lost: {}.{}",
            Lost::list(&r.lost),
            meaning(&r.lost, &r.unregistered)
        );
    }
    for line in passed_over(&r.passed_over) {
        println!("note: passed over, for want of what is lost: {line}");
    }
    if let Some(gone) = &r.files_gone {
        println!("note: the backup is not whole: {gone}");
    }
    match (&r.files, &args.blob_dir) {
        (Files::None | Files::Carried(0), _) | (Files::Copied(_), None) => {}
        (Files::Copied(n), Some(dir)) => {
            println!("files: {n} objects copied into {}", dir.display());
        }
        (Files::Listed(n), _) => println!(
            "note: the backup lists {n} file references and carries no bytes: the blob store \
             must hold them already (`triplespace verify-blobs` checks it)"
        ),
        (Files::Carried(n), _) => println!(
            "note: restored without the bytes of {n} file references, which the backup \
             carries: `triplespace restore-blobs --bundle … --blob-dir …` copies them"
        ),
    }
    println!(
        "note: this database signs nothing until `triplespace checkpoint --take-over` is run on \
         it: run that if the instance has moved here, and not if this is a copy (01 §4.2)"
    );
    if args.without_private {
        println!(
            "note: restored without `private`: accounts cannot log in until their \
             credentials are set again"
        );
    }
    let client = connect_to_log(&args.database).await?;
    if let Some(warning) = crate::common::ahead_of_clock(&client).await? {
        println!("{warning}");
    }
    Ok(())
}

/// The path a bundle's sealed key lives at, for the operator's `unseal`.
#[must_use]
pub fn sealed_key_path(bundle: &Path) -> PathBuf {
    bundle.join(crate::sealed::DIR).join("key.cbor")
}

#[cfg(test)]
mod tests {
    use scatter_log::tree::root_of;

    use super::*;

    fn leaves(n: u8) -> Vec<Hash> {
        (0..n).map(|i| [i; 32]).collect()
    }

    fn check(
        leaves: &[Hash],
        checkpoints: &[(u64, Hash)],
        manifests: &[(u64, Hash)],
    ) -> Result<()> {
        let mut chain = ChainCheck {
            partition: 7,
            segments: Segments::new(2).unwrap(),
            whole: Frontier::new(),
            segment: Frontier::new(),
            checkpoints: checkpoints.iter().copied().collect(),
            manifests: manifests.iter().copied().collect(),
        };
        for leaf in leaves {
            chain.push(*leaf)?;
        }
        chain.finish()
    }

    /// 0103 §4 (A10): a restore refuses a partition whose checkpoints or segment manifests
    /// are not of the records it loads.
    #[test]
    fn checkpoints_and_manifests_are_checked_against_the_leaves() {
        let l = leaves(10);
        let at = |n: usize| (n as u64, root_of(&l[..n]));
        let segment = |n: usize| (n as u64, root_of(&l[n * 4..n * 4 + 4]));
        check(
            &l,
            &[at(1), at(4), at(7), at(10)],
            &[segment(0), segment(1)],
        )
        .unwrap();
        check(&l, &[], &[]).unwrap();

        let wrong = |r: Result<()>, what: &str| {
            let e = r.unwrap_err().to_string();
            assert!(e.contains(what), "{e}");
        };
        // A checkpoint of other records, and one past the head.
        wrong(check(&l, &[(7, root_of(&l[..6]))], &[]), "size 7");
        wrong(check(&l, &[(11, [0; 32])], &[]), "past the records");
        // A manifest of other records, and one of a segment the records do not fill.
        wrong(check(&l, &[], &[(1, root_of(&l[..4]))]), "segment 1");
        wrong(check(&l, &[], &[(2, [0; 32])]), "not full");
        // A changed record changes every root after it.
        let mut changed = l.clone();
        changed[5] = [99; 32];
        check(&changed, &[at(4)], &[segment(0)]).unwrap();
        wrong(check(&changed, &[at(4), at(10)], &[]), "size 10");
        wrong(check(&changed, &[], &[segment(1)]), "segment 1");
    }
}
