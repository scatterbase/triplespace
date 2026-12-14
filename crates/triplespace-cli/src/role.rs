//! `role`: a tenant's role bindings (06 §1.3; 23 §2.2). A role names what a property is
//! for, so that code finds the property on any wiki: `key-scheme` is the property whose
//! values say which keys another property takes (04 §3.9). `role show` prints a
//! tenant's bindings, `role set` binds a role to properties as an instance act, and
//! `role unset` retires the binding.

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use scatter_projection::Backend as _;
use scatter_wikibase_model::id::EntityId;
use triplespace_api_ingest::roles::write;

use crate::common::{connect, farm_of, now, open_instance_act, store};
use crate::rights::operator;

/// The `role` commands.
#[derive(Debug, Subcommand)]
pub enum RoleCommand {
    /// Print the tenant's role bindings, or one role's.
    Show(Show),
    /// Bind a role to properties, in place of any it had.
    Set(Set),
    /// Retire a role's binding.
    Unset(Unset),
}

/// The database and the tenant.
#[derive(Debug, Args)]
pub struct At {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The tenant slug.
    #[arg(long)]
    pub tenant: String,
    /// The instance signing key, which signs the operator's act on the tenant (08 §8.3):
    /// the instance's current key.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: std::path::PathBuf,
}

/// `role show`.
#[derive(Debug, Args)]
pub struct Show {
    /// The database and the tenant.
    #[command(flatten)]
    pub at: At,
    /// One role; every role without it.
    #[arg(long)]
    pub role: Option<String>,
}

/// `role set`.
#[derive(Debug, Args)]
pub struct Set {
    /// The database and the tenant.
    #[command(flatten)]
    pub at: At,
    /// The role's name, such as `key-scheme`.
    #[arg(long)]
    pub role: String,
    /// A property that plays the role; repeat for several.
    #[arg(long = "property", required = true)]
    pub properties: Vec<String>,
    /// The reason, kept with the record.
    #[arg(long, default_value = "")]
    pub reason: String,
}

/// `role unset`.
#[derive(Debug, Args)]
pub struct Unset {
    /// The database and the tenant.
    #[command(flatten)]
    pub at: At,
    /// The role's name.
    #[arg(long)]
    pub role: String,
    /// The reason, kept with the record.
    #[arg(long, default_value = "")]
    pub reason: String,
}

/// Runs a `role` command.
pub async fn run(command: RoleCommand) -> Result<()> {
    match command {
        RoleCommand::Show(show) => {
            let client = connect(&show.at.database).await?;
            let rows = client
                .query(
                    "SELECT code, config FROM view.registry
                      WHERE tenant = $1 AND kind = 'role' AND ($2::text IS NULL OR code = $2)
                      ORDER BY code",
                    &[&show.at.tenant, &show.role],
                )
                .await?;
            if rows.is_empty() {
                println!("no role is bound on `{}`", show.at.tenant);
            }
            for r in rows {
                let role: String = r.get(0);
                let properties: Vec<String> =
                    triplespace_projections::roles::properties_of(&r.get(1))
                        .iter()
                        .map(|p| p.as_str().to_string())
                        .collect();
                println!("{role}: {}", properties.join(", "));
            }
        }
        RoleCommand::Set(set) => {
            let properties = set
                .properties
                .iter()
                .map(|p| EntityId::parse(p).with_context(|| format!("`{p}` is not an entity ID")))
                .collect::<Result<Vec<_>>>()?;
            write_record(&set.at, &set.role, Some(&properties), &set.reason).await?;
            println!(
                "`{}` bound to {} on `{}`",
                set.role,
                properties
                    .iter()
                    .map(EntityId::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                set.at.tenant
            );
        }
        RoleCommand::Unset(unset) => {
            write_record(&unset.at, &unset.role, None, &unset.reason).await?;
            println!("`{}` unbound on `{}`", unset.role, unset.at.tenant);
        }
    }
    Ok(())
}

/// Writes or retires the binding as an instance act, in one unit of work.
async fn write_record(
    at: &At,
    role: &str,
    properties: Option<&[EntityId]>,
    reason: &str,
) -> Result<()> {
    let client = connect(&at.database).await?;
    let farm = farm_of(&client).await?;
    let (store, pipeline) = store(&at.database, &farm)?;
    let mut cx = store.begin().await?;
    open_instance_act(
        &client,
        &store,
        &pipeline,
        &mut cx,
        &farm,
        &at.key_file,
        &at.tenant,
        if properties.is_some() {
            "role set"
        } else {
            "role unset"
        },
        reason,
    )
    .await?;
    let out = write(
        &store,
        &pipeline,
        &mut cx,
        &at.tenant,
        &farm.operator().to_string(),
        &operator([]),
        role,
        properties,
        reason,
        now(),
    )
    .await;
    match out {
        Ok(_) => {
            store.commit(cx).await?;
            Ok(())
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            Err(e.into())
        }
    }
}
