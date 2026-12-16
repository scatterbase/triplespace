//! `triplespace key rotate` (01 §4.3; 08 §2.2, §8.6; 0006 A54): rotates the instance key.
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

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use scatter_integrity::attest::{Authority, instance_attestation};
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::{KeyEntry, PAYLOAD_CONFIG};
use scatter_log::store::Draft;
use scatter_log_postgres::log;
use tokio_postgres::Client;
use triplespace_projections::Farm;
use triplespace_rdf::bundle::partition_rows;

use crate::common::{connect, farm_of, now, signing_key};
use crate::tenant::{authority_of, current_key, instance_founding, project};

/// `key` subcommands.
#[derive(Debug, Subcommand)]
pub enum Key {
    /// Rotate the instance key: a new `key:` record in the instance `config` and every
    /// tenant's, signed by the current key.
    Rotate(Rotate),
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
/// As [`rotate`].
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
    }
}

/// Rotates the instance key to a new one, written to `new_key_file`.
///
/// # Errors
///
/// A new key file that exists already, an old key that is not the chain's current one, or
/// a database failure, in which case nothing is written but the new key's file.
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
    let new = signing_key(&args.new_key_file).context("the new key")?;
    let entry = KeyEntry::ed25519(new.verifying_key().to_bytes());
    if entry.key_id == scatter_log::registry::key_id(&old.verifying_key().to_bytes()) {
        bail!("the new key is the current one");
    }
    let founding = instance_founding(&client).await?;
    let t = now();
    let tx = client.transaction().await?;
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
    for row in partition_rows(&tx, None)
        .await
        .map_err(anyhow::Error::msg)?
        .into_iter()
        .filter(|r| r.name == "config" && !r.tenant.is_empty())
    {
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
    project(database, farm, client, first)
        .await
        .context("projecting the rotation")
}
