//! `triplespace instance create` (0015 §3; 0016 §3; 0018 §1–3; 0028 §1; 0035 §5; 0046;
//! 0079): the schema; the instance key and the instance `config`, opened by its founding
//! record, from whose leaf the farm code is derived; the `farm` record; the instance log
//! and the mirrors; the settings registry and the tenancy policy; the primary tenant
//! ([`crate::tenant::create`]) and the `primary` record naming it; then the projections
//! caught up.
//!
//! Every record of the instance `config` after the founding record is attested by the
//! operator, `instance:{farm code}`, citing the founding record as authority (0079 §4),
//! since no account of the primary tenant exists yet to attest them.

use anyhow::{Context, Result, bail};
use clap::Args;
use scatter_actors::issuer::derived_code;
use scatter_actors::tenancy::TenancyRegistry;
use scatter_log::cbor::Value;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::{GraphRegistry, PAYLOAD_CONFIG, Scope};
use scatter_log_postgres::{log, sequences};
use std::path::PathBuf;
use triplespace_db::migrate::{self, Beside};
use triplespace_projections::Farm;

use crate::common::{
    connect, connect_to_log, draft_attested, new_signing_key, now, say_waiting, signing_key,
    views_whole,
};
use crate::tenant::{
    self, Attester, Spec, authority_of, check_base, check_name, found, graph_config,
    open_partition, provision,
};

/// `instance create`.
#[derive(Debug, Args)]
pub struct Create {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// Where the instance signing key lives (created if missing).
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: PathBuf,
    /// The farm slug, the instance's own name: required, never changed, and different
    /// from every tenant slug (0046 §6).
    #[arg(long)]
    pub farm_slug: String,
    /// The farm base; the primary tenant's by default (0018 §1).
    #[arg(long)]
    pub farm_base: Option<String>,
    /// The tenancy preset (0028 §1): `isolated`, the only one this version can honour.
    #[arg(long, default_value = "isolated")]
    pub tenancy: String,
    /// The primary tenant's slug.
    #[arg(long)]
    pub tenant: String,
    /// The primary tenant's base URI, `https://librarybase.org`.
    #[arg(long)]
    pub base: String,
    /// The wiki's name, the `site.name` setting (0085 §7); the slug by default.
    #[arg(long)]
    pub name: Option<String>,
    /// Providers to open mirror partitions for, by slug (`internetdomains`).
    #[arg(long = "provider")]
    pub providers: Vec<String>,
    /// The tenant adopts this source wiki (0035): its base URL.
    #[arg(long)]
    pub adopt: Option<String>,
    /// The owner's user ID: the source wiki's with `--adopt`, else 1.
    #[arg(long)]
    pub owner: Option<u64>,
    /// The owner's name.
    #[arg(long, default_value = "Owner")]
    pub owner_name: String,
    /// A file holding the owner's password (else `TRIPLESPACE_OWNER_PASSWORD`); without
    /// either, the owner has no password until `triplespace password set`.
    #[arg(long)]
    pub owner_password_file: Option<PathBuf>,
}

/// The tenancy records a preset writes, `tenancy:{switch}` (0028 §1). Presets that give
/// the farm identity are refused: farm accounts and their partitions (0028 §2) are not
/// built yet, and a policy the instance cannot honour is not written.
fn tenancy_records(preset: &str) -> Result<Vec<(String, String)>> {
    let registry = TenancyRegistry::default_registry();
    let policy = registry
        .policy_from_preset(preset)
        .map_err(|e| anyhow::anyhow!("--tenancy: {e}"))?;
    if policy.has_farm_identity() {
        bail!(
            "--tenancy {preset}: the preset gives the farm identity (0028 §2), which this \
             version does not implement yet; use `isolated`"
        );
    }
    Ok(policy.switches.into_iter().collect())
}

/// Creates the instance.
pub async fn run(args: Create) -> Result<()> {
    let password = tenant::owner_password_text(args.owner_password_file.as_deref())?;
    create_with(args, password.as_deref()).await
}

/// Whether the database at `database` already holds an instance, asked without changing
/// it: no migration is applied, and a database without the schema holds none.
pub async fn exists(database: &str) -> Result<bool> {
    let client = connect_to_log(database).await?;
    if !scatter_log_postgres::registry::present(&client).await? {
        return Ok(false);
    }
    Ok(
        scatter_log_postgres::registry::describe(&client, CONFIG_PARTITION)
            .await?
            .is_some(),
    )
}

/// `instance create` with the owner's password already in hand: what `instance setup`
/// runs once its questions are answered.
#[allow(clippy::too_many_lines)]
pub async fn create_with(args: Create, password: Option<&str>) -> Result<()> {
    tenant::check_owner_password(password)?;
    check_name(&args.farm_slug, None).context("--farm-slug")?;
    check_name(&args.tenant, args.adopt.as_deref()).context("--tenant")?;
    if args.farm_slug == args.tenant {
        bail!(
            "the farm slug must differ from every tenant slug, the primary tenant's included (0046 §6)"
        );
    }
    check_base(&args.base).context("--base")?;
    let farm_base = args.farm_base.clone().unwrap_or_else(|| args.base.clone());
    check_base(&farm_base).context("--farm-base")?;
    if let Some(name) = &args.name {
        triplespace_accounts::settings::plan::check_site_name(name)
            .map_err(|e| anyhow::anyhow!("--name: {e}"))?;
    }
    let tenancy = tenancy_records(&args.tenancy)?;
    let mut mirrors = Vec::new();
    for slug in &args.providers {
        mirrors.push(
            scatter_providers::Registry::default_registry()
                .by_slug(slug)
                .with_context(|| format!("`{slug}` is not a registered provider"))?
                .mirror_graph(),
        );
    }
    let t = now();

    let mut client = connect(&args.database).await?;
    // From before it looks for an instance until it has made one: a restore into the same
    // database, or another of these, ends first or waits (0013 A142).
    let watch = connect_to_log(&args.database).await?;
    let mut say = say_waiting;
    let mut beside = Beside::new(&watch, &mut say);
    migrate::alone(&client, &mut beside).await?;
    views_whole(&client).await?;
    triplespace_db::migrator()
        .apply_beside(&mut client, &mut beside)
        .await
        .context("migrate")?;
    let exists = scatter_log_postgres::registry::describe(&client, CONFIG_PARTITION).await?;
    if exists.is_some() {
        bail!("this database already holds an instance (partition 0 exists)");
    }
    let key = if args.key_file.exists() {
        signing_key(&args.key_file)?
    } else {
        new_signing_key(&args.key_file)?
    };

    // One transaction: an instance is created whole or not at all.
    let (farm, spec, created) = tenant::transaction(
        &client,
        write(&client, &key, &args, &farm_base, &tenancy, mirrors, t),
    )
    .await?;
    migrate::release(&client).await?;

    tenant::project(
        &args.database,
        &farm,
        client,
        &[CONFIG_PARTITION, created.config],
    )
    .await?;
    let password = tenant::owner_password(&args.database, &farm, &created, password, t).await?;
    println!("instance created");
    println!("  key file      {}", args.key_file.display());
    println!("  farm          {} ({})", farm.slug, farm.base);
    println!("  farm code     {}", farm.code);
    println!("  tenancy       {}", args.tenancy);
    if !args.providers.is_empty() {
        println!("  mirrors       {}", args.providers.join(", "));
    }
    tenant::print_created(&created, &spec, password);
    Ok(())
}

/// Opens an instance partition for the registry graph `name` and records it in the
/// instance `config` as its `graph:` record, attested by `attest`: what `instance create`
/// does for the instance log and the mirrors, and `instance provider add` for a mirror on
/// a running instance. Returns the partition. Runs inside the caller's transaction.
pub async fn open_graph(
    client: &tokio_postgres::Client,
    registry: &GraphRegistry,
    name: &str,
    farm_base: &str,
    t: u64,
    attest: &impl Fn(&Value, &Value) -> Result<Value>,
) -> Result<u64> {
    let (partition, entry) = open_partition(client, registry, name, None, farm_base).await?;
    log::append(
        client,
        CONFIG_PARTITION,
        draft_attested(
            PAYLOAD_CONFIG,
            &entry.key(),
            &serde_json::to_value(&entry)?,
            None,
            t,
            attest,
        )?,
        &*crate::common::rules(),
    )
    .await?;
    Ok(partition)
}

/// Writes the instance's records and its primary tenant's (see the module docs).
#[allow(clippy::too_many_lines)]
async fn write(
    client: &tokio_postgres::Client,
    key: &ed25519_dalek::SigningKey,
    args: &Create,
    farm_base: &str,
    tenancy: &[(String, String)],
    mirrors: Vec<String>,
    t: u64,
) -> Result<(Farm, Spec, tenant::Created)> {
    let registry = GraphRegistry::embedded();
    // The founding record, and the farm code from its leaf (0079 §4).
    let (genesis, founded) = found(
        client,
        CONFIG_PARTITION,
        Scope::Instance,
        key,
        None,
        farm_base,
        None,
        "instance create",
        t,
    )
    .await?;
    let founding = authority_of(CONFIG_PARTITION, &founded);
    let farm = Farm {
        slug: args.farm_slug.clone(),
        code: derived_code(&founded.leaf),
        base: farm_base.to_string(),
    };
    let attest = provision(key, &farm, &founding);
    graph_config(client, genesis, &attest).await?;
    let instance_record = |key: &str, content: &serde_json::Value| {
        draft_attested(PAYLOAD_CONFIG, key, content, None, t, &attest)
    };

    // The farm: its slug, code and base (0046 §6; 0079 §4).
    log::append(
        client,
        CONFIG_PARTITION,
        instance_record(
            "farm",
            &serde_json::json!({"kind": "farm", "slug": farm.slug, "code": farm.code, "base": farm.base}),
        )?, &*crate::common::rules()
    )
    .await?;

    // The database the log is signed in: this one, and no copy of it (01 §4.2; 0006 A75).
    let here = scatter_log_postgres::signer::place(client)
        .await?
        .context("an instance is not created on a standby")?;
    log::append(
        client,
        CONFIG_PARTITION,
        instance_record(crate::signer::RECORD, &crate::signer::record(&here))?,
        &*crate::common::rules(),
    )
    .await?;

    // The instance log, the logins partition (0089 §2) and the mirrors.
    let mut names = vec!["log".to_string(), "logins".to_string()];
    names.extend(mirrors);
    for name in &names {
        open_graph(client, &registry, name, farm_base, t, &attest).await?;
    }
    // The settings registry, copied into the instance `config` as `setting:` records
    // (0085 §1), so an instance's own registrations sit beside the shipped ones.
    for def in triplespace_accounts::settings::SettingsRegistry::embedded().iter() {
        log::append(
            client,
            CONFIG_PARTITION,
            instance_record(&format!("setting:{}", def.key), &def.to_json())?,
            &*crate::common::rules(),
        )
        .await?;
    }
    // The tenancy policy (0028 §1).
    for (switch, value) in tenancy {
        log::append(
            client,
            CONFIG_PARTITION,
            instance_record(
                &format!("tenancy:{switch}"),
                &serde_json::json!({"kind": "tenancy", "value": value}),
            )?,
            &*crate::common::rules(),
        )
        .await?;
    }
    // One surrogate counter per registered keyed type (0009 §7; 0110 A8).
    sequences::create_instance(
        client,
        &triplespace_api_ingest::PgIngest::keyed_type_names(),
    )
    .await?;

    // The primary tenant, and the `primary` record naming it (0046 §2).
    let spec = Spec {
        slug: args.tenant.clone(),
        base: args.base.clone(),
        name: args.name.clone(),
        adopt: args.adopt.clone(),
        owner: args.owner,
        owner_name: args.owner_name.clone(),
    };
    let created = tenant::create(
        client,
        key,
        &farm,
        &spec,
        &Attester::Instance(founding),
        &triplespace_api_ingest::address::Earlier::default(),
        t,
    )
    .await?;
    log::append(
        client,
        CONFIG_PARTITION,
        instance_record(
            "primary",
            &serde_json::json!({"kind": "primary", "slug": args.tenant}),
        )?,
        &*crate::common::rules(),
    )
    .await?;

    Ok((farm.clone(), spec, created))
}
