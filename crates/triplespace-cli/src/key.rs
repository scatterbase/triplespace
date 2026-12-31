//! `triplespace key` (01 §4.3; 08 §2.2, §8.6; 0006 A54, A73): `rotate` replaces the
//! instance key, and `repair` gives a tenant's key chain the rotations it missed.
//!
//! A rotation is a `key:` record naming the new key, appended to the instance `config`
//! and signed by the key before it, so that the chain extends (`scatter_integrity::keys`).
//! The instance key signs in every tenant too, whose `config` carries its own copy of the
//! chain (0018 §2), so the same `key:` record is appended to each tenant's `config` as a
//! binding instance act, with the instance record as its authority (08 §8.6). All of it is
//! one transaction: a tenant's chain never stops at a key the instance has left.
//!
//! The new key's file is written first, and the command refuses unless the old key is the
//! chain's current one. Once it has run, the operator points `TRIPLESPACE_KEY_FILE` at the
//! new file: `triplespace checkpoint` and every instance act sign with the current key
//! only. Checkpoints signed before the rotation still verify, under the old key, which
//! stays in the chain. Rotating a tenant's key to another instance's, as a move does, is
//! part of moving a tenant, which is not built.
//!
//! A tenant's chain can still be found short of a rotation: one created before this
//! release's locks, with a key the instance had left by then. [`rotate`] refuses to go on
//! from it, and [`repair`] appends what it lacks. It signs nothing, so it needs no key: the
//! instance's own `key:` record is signed over its content, comment and authority and not
//! its place, so its body says the same, and verifies, in the tenant's `config`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use scatter_integrity::attest::{Authority, instance_attestation};
use scatter_integrity::keys::{ChainKey, KeyChain, SINCE};
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::record::Record;
use scatter_log::registry::{KeyEntry, PAYLOAD_CONFIG};
use scatter_log::store::Draft;
use scatter_log_postgres::{log, reads};
use tokio_postgres::Client;
use triplespace_api_ingest::instance_act::{hold_key, key_chain};
use triplespace_projections::Farm;
use triplespace_rdf::bundle::partition_rows;

use crate::common::{connect, farm_of, new_signing_key, now};
use crate::tenant::{authority_of, current_key, instance_founding, project};

/// `key` subcommands.
#[derive(Debug, Subcommand)]
pub enum Key {
    /// Rotate the instance key: a new `key:` record in the instance `config` and every
    /// tenant's, signed by the current key.
    Rotate(Rotate),
    /// Append to a tenant's key chain the rotations of the instance key it lacks, so that
    /// its log verifies and the key can be rotated again. Needs no key file.
    Repair(Repair),
}

/// `key rotate`.
#[derive(Debug, Args)]
pub struct Rotate {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The current instance key, which signs the rotation.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE")]
    pub key_file: PathBuf,
    /// Where to write the new key; it must not exist.
    #[arg(long)]
    pub new_key_file: PathBuf,
}

/// `key repair`.
#[derive(Debug, Args)]
pub struct Repair {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The tenant to repair, by slug; every tenant when omitted.
    #[arg(long)]
    pub tenant: Option<String>,
    /// Say what would be appended, and write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// What a repair appended to one tenant's `config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repaired {
    /// The tenant's slug.
    pub tenant: String,
    /// The IDs of the keys its chain lacked, in the chain's order.
    pub keys: Vec<String>,
}

/// What a rotation wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rotated {
    /// The new key's ID.
    pub key_id: String,
    /// The offset of its record in the instance `config`.
    pub offset: u64,
    /// The tenants whose `config` took a copy, by slug.
    pub tenants: Vec<String>,
}

/// Runs a `key` subcommand.
///
/// # Errors
///
/// As [`rotate`] and [`repair`].
pub async fn run(command: Key) -> Result<()> {
    match command {
        Key::Rotate(args) => {
            let r = rotate(&args).await?;
            println!("rotated to {} at offset {}", r.key_id, r.offset);
            println!("copied into {} tenants", r.tenants.len());
            println!(
                "now point TRIPLESPACE_KEY_FILE at {}",
                args.new_key_file.display()
            );
            Ok(())
        }
        Key::Repair(args) => {
            let repaired = repair(&args).await?;
            let did = if args.dry_run {
                "would append"
            } else {
                "appended"
            };
            for r in &repaired {
                println!("{}: {did} {}", r.tenant, r.keys.join(", "));
            }
            if repaired.is_empty() {
                println!("every key chain is whole: nothing to repair");
            }
            Ok(())
        }
    }
}

/// Rotates the instance key to a new one, written to `new_key_file`.
///
/// The instance `config` is locked first and every chain is then read from the log, so
/// that a rotation follows the one before it: each `key:` record is signed by the key it
/// replaces, and nothing in the log is ever rewritten (01 §4.3; 0006 A70). What the instance key signs elsewhere takes the
/// same lock (`instance_act::hold_key`).
///
/// # Errors
///
/// A new key file that exists already, an old key that is not the chain's current one, a
/// tenant whose chain does not end at that key, or a database failure. Nothing is written
/// then but, for a failure after the checks, the new key's file; a failure to project
/// comes after the rotation is committed, and says so.
pub async fn rotate(args: &Rotate) -> Result<Rotated> {
    if args.new_key_file.exists() {
        bail!(
            "{} exists; the new key is written there",
            args.new_key_file.display()
        );
    }
    let mut client = connect(&args.database).await?;
    let farm = farm_of(&client).await?;
    let old = current_key(&client, &args.key_file).await?;
    let founding = instance_founding(&client).await?;
    let tx = client.transaction().await?;
    crate::common::hold_views(&tx).await?;
    hold_key(&tx, &old).await?;
    let configs = tenant_configs(&tx).await?;
    let public = old.verifying_key().to_bytes();
    for row in &configs {
        let chain = key_chain(&tx, row.partition).await.with_context(|| {
            format!(
                "the key chain of `{}` does not verify; run `triplespace key repair` first",
                row.tenant
            )
        })?;
        let current = chain.current();
        if current.and_then(ChainKey::public_key) != Some(public) {
            bail!(
                "the key chain of `{}` ends at `{}`, not at the instance's current key: a \
                 rotation signed by the current key would leave a gap in it (01 §4.3). \
                 Nothing was written; run `triplespace key repair` first",
                row.tenant,
                current.map_or("none", |k| k.entry.key_id.as_str())
            );
        }
    }
    let new = new_signing_key(&args.new_key_file).context("the new key")?;
    let entry = KeyEntry::ed25519(new.verifying_key().to_bytes());
    if entry.id() == Some(scatter_log::registry::key_id(&public)) {
        bail!("the new key is the current one");
    }
    // Whatever the old key signed is in the log by now, under the lock, and the log dates
    // these records after it, and what follows them after these, whatever this machine's
    // clock says (0013 A136): `verify` dates a signature against the key current then.
    let t = now();
    // The instance's own record, an instance act on the instance's founding authority.
    let sign = |authority: &Authority, content: &Value, comment: &Value| {
        instance_attestation(
            &old,
            &farm.operator().to_string(),
            authority,
            None,
            true,
            content,
            comment,
        )
        .map_err(|e| anyhow::anyhow!("attestation: {e}"))
    };
    let own = log::append(
        &tx,
        CONFIG_PARTITION,
        key_draft(&entry, t, |c, m| sign(&founding, c, m))?,
        &*crate::common::rules(),
    )
    .await
    .context("the instance `key:` record")?;
    // A copy in every tenant's `config`, citing it.
    let authority = authority_of(CONFIG_PARTITION, &own);
    let mut tenants = Vec::new();
    let mut partitions = vec![CONFIG_PARTITION];
    for row in configs {
        log::append(
            &tx,
            row.partition,
            key_draft(&entry, t, |c, m| sign(&authority, c, m))?,
            &*crate::common::rules(),
        )
        .await
        .with_context(|| format!("the copy in `{}`", row.tenant))?;
        tenants.push(row.tenant);
        partitions.push(row.partition);
    }
    tx.commit().await?;
    project_after(&args.database, &farm, client, &partitions).await?;
    Ok(Rotated {
        key_id: entry.key_id,
        offset: own.offset,
        tenants,
    })
}

/// Appends to each tenant's `config` the rotations of the instance's key chain that it
/// lacks: those after the key the tenant was founded with that no record of it names, in
/// the chain's order, each with the body of the instance's own record and, in its
/// attestation, since when the key has been the instance's ([`SINCE`]). All of it is one
/// transaction, under the lock a rotation takes. A frozen tenant is repaired as it is
/// rotated. Nothing already in a chain is touched, so a repair can be run again.
///
/// # Errors
///
/// A tenant that is not this instance's; an instance chain that does not verify, which
/// nothing here can repair; a tenant's chain that a repair would not make a copy of the
/// instance's, as where it holds a key the instance never rotated to; or a database
/// failure. Nothing is written then; a failure to project comes after the repair is
/// committed, and says so.
pub async fn repair(args: &Repair) -> Result<Vec<Repaired>> {
    let mut client = connect(&args.database).await?;
    let farm = farm_of(&client).await?;
    let tx = client.transaction().await?;
    crate::common::hold_views(&tx).await?;
    log::lock_partition(&tx, CONFIG_PARTITION).await?;
    let links = key_records(&tx, CONFIG_PARTITION).await?;
    let instance = KeyChain::from_records(&links)
        .context("the instance's own key chain does not verify, so no copy can be made of it")?;
    let mut configs = tenant_configs(&tx).await?;
    if let Some(slug) = &args.tenant {
        configs.retain(|r| r.tenant == *slug);
        if configs.is_empty() {
            bail!("no tenant `{slug}` on this instance");
        }
    }
    let t = now();
    let mut done = Vec::new();
    let mut partitions = Vec::new();
    for row in configs {
        // Before the read, so that nothing is appended between it and the copies.
        log::lock_partition(&tx, row.partition).await?;
        let mut held = key_records(&tx, row.partition).await?;
        let founding = held.first().and_then(|r| r.header().key.clone());
        let missing: Vec<&ChainKey> = instance
            .keys()
            .iter()
            .skip_while(|k| Some(k.entry.key()) != founding)
            .filter(|k| {
                !held
                    .iter()
                    .any(|r| r.header().key.as_deref() == Some(&*k.entry.key()))
            })
            .collect();
        let mut keys = Vec::new();
        for link in missing {
            let record = links
                .iter()
                .find(|r| r.header().offset == link.offset)
                .context("a link of the instance's key chain has no record")?;
            let appended = log::append(
                &tx,
                row.partition,
                late_copy(record, link.since, t)?,
                &*crate::common::rules(),
            )
            .await
            .with_context(|| format!("the copy in `{}`", row.tenant))?;
            held.push(appended_record(&tx, row.partition, appended.offset).await?);
            keys.push(link.entry.key_id.clone());
        }
        KeyChain::from_records(&held)
            .and_then(|chain| chain.is_copy_of(&instance))
            .with_context(|| {
                format!(
                    "the key chain of `{}` is not the instance's, and appending to it would \
                     not make it so. Nothing was written",
                    row.tenant
                )
            })?;
        if !keys.is_empty() {
            partitions.push(row.partition);
            done.push(Repaired {
                tenant: row.tenant,
                keys,
            });
        }
    }
    if args.dry_run || done.is_empty() {
        tx.rollback().await?;
        return Ok(done);
    }
    tx.commit().await?;
    project(&args.database, &farm, client, &partitions)
        .await
        .context(
            "the repair is written; projecting it failed (`triplespace rebuild` does it again)",
        )?;
    Ok(done)
}

/// Every tenant's `config` partition, the only partitions but the instance's own that hold
/// a key chain.
async fn tenant_configs(
    tx: &tokio_postgres::Transaction<'_>,
) -> Result<Vec<triplespace_rdf::bundle::PartitionRow>> {
    Ok(partition_rows(tx, None)
        .await
        .map_err(anyhow::Error::msg)?
        .into_iter()
        .filter(|r| r.name == "config" && !r.tenant.is_empty())
        .collect())
}

/// The `key:` records of a `config` partition, in offset order.
async fn key_records(tx: &tokio_postgres::Transaction<'_>, partition: u64) -> Result<Vec<Record>> {
    Ok(reads::by_key_prefix(tx, partition, "key:")
        .await?
        .into_iter()
        .map(|(_, r, _)| r)
        .filter(KeyChain::is_key_record)
        .collect())
}

/// The record a repair has just appended, as the log holds it.
async fn appended_record(
    tx: &tokio_postgres::Transaction<'_>,
    partition: u64,
    offset: u64,
) -> Result<Record> {
    let page = log::scan(tx, partition, offset, 1).await?;
    page.into_iter()
        .map(|(_, r)| r)
        .find(|r| r.header().offset == offset)
        .with_context(|| format!("the record appended at offset {offset} is not there"))
}

/// The copy of the instance's rotation `record` that a chain without it takes at `t`: the
/// same content, comment, authority and signature, and since when the key has been the
/// instance's.
fn late_copy(record: &Record, since: u64, t: u64) -> Result<Draft> {
    let part = |value: Result<Option<Value>, scatter_log::cbor::CborError>, name: &str| {
        value
            .context("the instance's `key:` record")?
            .with_context(|| {
                format!(
                    "the instance's `key:` record at offset {} has no {name}",
                    record.header().offset
                )
            })
    };
    let body = record.body();
    let content = part(body.content().value(), "content")?;
    let comment = part(body.comment().value(), "comment")?;
    let Value::Map(mut attestation) = part(body.attestation().value(), "attestation")? else {
        bail!("the attestation of the instance's `key:` record is not a map");
    };
    attestation.push((Value::text(SINCE), Value::Int(since.into())));
    Ok(Draft {
        appended_at: t,
        payload_type: PAYLOAD_CONFIG.into(),
        key: record.header().key.clone(),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(&content, &comment, &Value::map(attestation))
            .map_err(|e| anyhow::anyhow!("body: {e}"))?,
    })
}

/// The `key:` record naming `entry`, attested by `attest`.
fn key_draft(
    entry: &KeyEntry,
    t: u64,
    attest: impl FnOnce(&Value, &Value) -> Result<Value>,
) -> Result<Draft> {
    let content = entry.to_value();
    let comment = Value::text("rotation");
    let attestation = attest(&content, &comment)?;
    Ok(Draft {
        appended_at: t,
        payload_type: PAYLOAD_CONFIG.into(),
        key: Some(entry.key()),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(&content, &comment, &attestation)
            .map_err(|e| anyhow::anyhow!("body: {e}"))?,
    })
}

async fn project_after(database: &str, farm: &Farm, client: Client, first: &[u64]) -> Result<()> {
    project(database, farm, client, first).await.context(
        "the rotation is written and the new key is the instance's now; projecting it failed \
         (`triplespace rebuild` does it again)",
    )
}
