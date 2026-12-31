//! `follow`: a registry provider's follower, run once or until stopped (0092 §1–§3, §5),
//! and `upstream-login`: the optional bot password it logs in with (0092 §10).
//!
//! `follow --provider {slug}` continues from the follower's stored position, else from
//! the end of the provider's last dump sync (`sync` records it), else, when the position
//! has been lost, from the newest revision the mirror holds (0092 A11), else from `--from`.
//! `--once` reads until the wiki has nothing newer and stops; without it the follower
//! runs until interrupted, waiting `follow.interval` seconds between polls once caught up
//! and saying so on stderr. A closed day's compaction runs beside those waits (0092 A9).
//!
//! The windows come from the instance settings `follow.settle` and `follow.tail` (0092
//! §6), read from the primary tenant's settings as the server would.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use mwrecent::Windows;
use mwrecent::parse_iso;
use scatter_ingest::follow::{FollowOutcome, run_follow};
use scatter_ingest::write::Attestation;
use scatter_projection::Pipeline;
use scatter_providers::{Provider, Registry};
use tokio_postgres::Client;
use triplespace_accounts::Secret;
use triplespace_accounts::settings::load;
use triplespace_accounts::settings::value::duration_seconds;
use triplespace_accounts::upstream_login::{self, Follower};
use triplespace_api_ingest::PgIngest;
use triplespace_api_ingest::follow::{ProviderFollower, position, record_lag};
use triplespace_upstream::Wiki;

use crate::accounts::secret_from;
use crate::common::{connect, farm_of, load_actor, now, past_rebuilds, signing_key, store_to_fill};

/// `follow`.
#[derive(Debug, Clone, Args, serde::Serialize, serde::Deserialize)]
pub struct Follow {
    /// The Postgres URL.
    #[serde(skip)]
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The provider slug (`wikidata`, `librarybase`, …).
    #[arg(long, conflicts_with_all = ["tenant", "source"])]
    pub provider: Option<String>,
    /// The tenant whose entity source to follow (0078 §4), with `--source`.
    #[arg(long, requires = "source")]
    pub tenant: Option<String>,
    /// The entity source's name, with `--tenant`.
    #[arg(long, requires = "tenant")]
    pub source: Option<String>,
    /// Read until the wiki has nothing newer, then stop.
    #[arg(long)]
    pub once: bool,
    /// Where to start when there is no position, no load and nothing in the graph: an ISO
    /// time (`2026-10-01T00:00:00Z`).
    #[arg(long)]
    pub from: Option<String>,
    /// Seconds between polls when not `--once`; else the `follow.interval` setting.
    #[arg(long)]
    pub interval: Option<u64>,
    /// Entities per unit of work.
    #[arg(long, default_value_t = 200)]
    pub batch: usize,
    /// The instance key file, from which the sealing key derives (for the login).
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: PathBuf,
    /// Follow anonymously even when a login is stored.
    #[arg(long)]
    pub anonymous: bool,
    /// The wiki's `api.php`, when not the registry's (a test wiki, a copy).
    #[arg(long)]
    pub api: Option<String>,
    /// The account the follower runs as, which attests its records and its jobs (01 §1.4): one
    /// of the tenant's for an entity source, where it is required; one of the primary
    /// tenant's for an instance mirror, which the operator follows by default.
    #[arg(long)]
    #[serde(default)]
    pub subsidiary: Option<String>,
}

/// The `upstream-login` commands.
#[derive(Debug, Subcommand)]
pub enum UpstreamLogin {
    /// Store (or replace) the bot password a provider's follower logs in with.
    Set(SetLogin),
    /// Remove it; the follower goes back to anonymous requests.
    Unset(WhichLogin),
    /// Show whether a login is stored, and its name.
    Show(WhichLogin),
}

/// A provider's follower, or a tenant's source's.
#[derive(Debug, Args)]
pub struct WhichLogin {
    /// The Postgres URL.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    pub database: String,
    /// The provider slug.
    #[arg(long, conflicts_with_all = ["tenant", "source"])]
    pub provider: Option<String>,
    /// The tenant whose entity source, with `--source`.
    #[arg(long, requires = "source")]
    pub tenant: Option<String>,
    /// The entity source's name, with `--tenant`.
    #[arg(long, requires = "tenant")]
    pub source: Option<String>,
}

impl WhichLogin {
    /// The follower the login is for.
    fn follower(&self) -> Result<Follower> {
        match (&self.provider, &self.tenant, &self.source) {
            (Some(p), None, None) => Ok(Follower::provider(p)),
            (None, Some(t), Some(s)) => Ok(Follower::source(t, s)),
            _ => bail!("name a provider with --provider, or a source with --tenant and --source"),
        }
    }

    /// What to call it.
    fn name(&self) -> String {
        match (&self.provider, &self.tenant, &self.source) {
            (Some(p), _, _) => p.clone(),
            (_, Some(t), Some(s)) => format!("{t}/{s}"),
            _ => String::new(),
        }
    }
}

/// `upstream-login set`.
#[derive(Debug, Args)]
pub struct SetLogin {
    /// The follower.
    #[command(flatten)]
    pub which: WhichLogin,
    /// The bot password's login name, `User@label`.
    #[arg(long)]
    pub username: String,
    /// A file holding the bot password; else `TRIPLESPACE_UPSTREAM_PASSWORD`.
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// The instance key file, from which the sealing key derives.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    pub key_file: PathBuf,
}

/// Runs an `upstream-login` command.
pub async fn run_login(cmd: UpstreamLogin) -> Result<()> {
    match cmd {
        UpstreamLogin::Set(args) => {
            let who = args.which.follower()?;
            let password = secret_from(
                args.password_file.as_deref(),
                "TRIPLESPACE_UPSTREAM_PASSWORD",
            )?;
            let secret = Secret::derive(&signing_key(&args.key_file)?.to_bytes());
            let client = connect(&args.which.database).await?;
            upstream_login::set(&client, &secret, &who, &args.username, &password).await?;
            println!(
                "login `{}` stored for `{}`",
                args.username.trim(),
                args.which.name()
            );
        }
        UpstreamLogin::Unset(args) => {
            let who = args.follower()?;
            let client = connect(&args.database).await?;
            if upstream_login::unset(&client, &who).await? {
                println!("login removed for `{}`", args.name());
            } else {
                println!("no login was stored for `{}`", args.name());
            }
        }
        UpstreamLogin::Show(args) => {
            let who = args.follower()?;
            let client = connect(&args.database).await?;
            let row = triplespace_accounts::upstream_login::shown(&client, &who).await?;
            match row {
                Some((username, updated)) => {
                    println!("`{}` logs in as `{username}` (set {updated})", args.name());
                }
                None => println!("`{}` follows anonymously", args.name()),
            }
        }
    }
    Ok(())
}

/// The provider or source to follow, in the table of names it is looked up in: the
/// registry for a provider, the tenant's table ([`tenant_registry`]) for a source.
pub(crate) async fn followed(
    client: &Client,
    provider: Option<&str>,
    tenant: Option<&str>,
    source: Option<&str>,
) -> Result<(
    &'static Registry,
    &'static scatter_providers::Provider,
    String,
)> {
    let (registry, slug, tenant) = match (provider, tenant, source) {
        (Some(p), None, None) => (Registry::default_registry(), p, String::new()),
        (None, Some(t), Some(s)) => (tenant_registry(client, t).await?, s, t.to_string()),
        _ => bail!("name a provider with --provider, or a source with --tenant and --source"),
    };
    let provider = registry.by_slug(slug).with_context(|| {
        if tenant.is_empty() {
            format!("provider `{slug}` is not registered")
        } else {
            format!("`{tenant}` declares no source `{slug}`")
        }
    })?;
    // A retired source mints nothing new (05 §6.4).
    if provider.source && provider.retired {
        bail!("source `{slug}` is retired on `{tenant}`: declare it again with `source add` first");
    }
    if provider.adapter.as_deref() != Some(scatter_adapter_wikibase::NAME) {
        bail!("`{slug}` is not a Wikibase; only Wikibase providers are followed yet");
    }
    if provider.api.is_none() {
        bail!("`{slug}` names no API endpoint");
    }
    Ok((registry, provider, tenant))
}

/// A tenant's table of names (0078 §3), leaked: the adapters borrow a registry for the
/// program's life, and a command builds one.
pub async fn tenant_registry(client: &Client, tenant: &str) -> Result<&'static Registry> {
    let registry = triplespace_projections::entity_sources::registry_for(client, tenant)
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(Box::leak(Box::new(registry)))
}

/// The follower's windows and interval from the instance settings (0092 §6).
/// The follower's settings, in seconds: its windows, `follow.interval` and
/// `follow.retention` (0092 §6, A13).
pub(crate) async fn windows_of(client: &Client) -> Result<(Windows, u64, u64)> {
    let (snapshot, _) = load(client, None).await.context("settings")?;
    let number = |key: &str, default: u64| {
        snapshot
            .value(key)
            .as_ref()
            .and_then(seconds_of)
            .unwrap_or(default)
    };
    let defaults = Windows::default();
    let windows = Windows {
        settle: number("follow.settle", defaults.settle),
        tail: number("follow.tail", defaults.tail),
    };
    Ok((
        windows,
        number("follow.interval", 60),
        number("follow.retention", 30 * 86_400),
    ))
}

/// A duration setting's value in whole seconds: an ISO 8601 duration as the registry
/// writes them (`PT15M`), or a bare number of seconds.
// The duration is checked finite and non-negative before the cast, and saturates at
// `u64::MAX`, far beyond any window.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn seconds_of(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        let s = v.as_str()?;
        s.parse().ok().or_else(|| {
            duration_seconds(s)
                .filter(|d| d.is_finite() && *d >= 0.0)
                .map(|d| d.round() as u64)
        })
    })
}

fn seconds() -> u64 {
    now() / 1_000_000
}

/// How long a follower waits between passes, in seconds: `--interval`, else the instance's
/// `follow.interval` (0092 §6). What a queued follower's row waits between its passes.
///
/// # Errors
///
/// The database's.
pub async fn interval(args: &Follow) -> Result<u64> {
    let client = connect(&args.database).await?;
    let (_, setting, _) = windows_of(&client).await?;
    Ok(args.interval.unwrap_or(setting).max(1))
}

/// `follow.max_failures` (0104 A12): how many passes in a row a queued follower may fail
/// before its job fails.
///
/// # Errors
///
/// The database's.
pub async fn max_failures(args: &Follow) -> Result<u32> {
    let client = connect(&args.database).await?;
    let (snapshot, _) = load(&client, None).await.context("settings")?;
    Ok(snapshot
        .value("follow.max_failures")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(10)
        .max(1))
}

/// The longest a queued follower waits after a failed pass (0104 A12).
pub const MAX_BACKOFF: u64 = 3600;

/// How long a queued follower waits after its `failures`-th failed pass in a row (from
/// 1): `interval`, then twice that, and so on, up to [`MAX_BACKOFF`] (or `interval`, where
/// that is longer).
#[must_use]
pub fn backoff(interval: u64, failures: u32) -> u64 {
    let doubled = interval.saturating_mul(1u64 << failures.saturating_sub(1).min(32));
    doubled.min(MAX_BACKOFF.max(interval))
}

/// What the followed wiki said of its own lag, and what the follower did (0092 A17).
fn lag_line(slug: &str, said: &triplespace_upstream::Lagged) -> String {
    let behind = said
        .seconds
        .map(|s| format!(", {}.{} h behind", s / 3600, s % 3600 / 360))
        .unwrap_or_default();
    let host = said
        .host
        .as_ref()
        .map(|h| format!(", {h}"))
        .unwrap_or_default();
    let did = if said.reading {
        format!("read on without `maxlag`, one request each {}s", said.wait)
    } else {
        "waited for it".to_string()
    };
    format!("{slug} reports lag (`{}`{host}{behind}): {did}", said.kind)
}

/// One run of the follower over `wiki`, from its start until it is caught up or, without
/// `--once`, until it fails.
#[allow(clippy::too_many_arguments)]
async fn pass(
    args: &Follow,
    client: &Client,
    wiki: &Wiki,
    provider: &Provider,
    registry: &'static Registry,
    tenant: &str,
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    actor: &str,
) -> Result<FollowOutcome> {
    let (windows, setting_interval, retention) = windows_of(client).await?;
    let interval = args.interval.unwrap_or(setting_interval).max(1);
    let from = args
        .from
        .as_deref()
        .map(|t| parse_iso(t).with_context(|| format!("`{t}` is not an ISO time")))
        .transpose()?;
    let mut source = ProviderFollower::start(
        client, wiki, provider, registry, tenant, windows, retention, from, seconds,
    )
    .await?
    .reporting(|line| eprintln!("{line}"));
    eprintln!(
        "following {} from {}",
        provider.slug,
        mwrecent::iso(source.poller().time)
    );

    if !args.once {
        // Until stopped: one run that waits between polls itself, so that a closed day's
        // compaction runs beside the waits as well as the batches (0092 A9).
        source = source.waiting(Duration::from_secs(interval), |line| eprintln!("{line}"));
    }
    // Boxed: the follower's future is too large to keep in this one's.
    Box::pin(run_follow(
        store,
        pipeline,
        tenant,
        &provider.slug,
        Attestation::by(actor),
        &mut source,
        registry,
        now,
        args.batch.max(1),
        args.once,
    ))
    .await
    .context("follow")
}

/// Runs the follower.
pub async fn run(args: Follow) -> Result<()> {
    if args.once {
        return follow(&args).await;
    }
    // From where it stood, which it keeps in the database (0013 A134).
    past_rebuilds("follow", &args.database, async || follow(&args).await).await
}

async fn follow(args: &Follow) -> Result<()> {
    let client = connect(&args.database).await?;
    let (registry, provider, tenant) = followed(
        &client,
        args.provider.as_deref(),
        args.tenant.as_deref(),
        args.source.as_deref(),
    )
    .await?;
    let who = if tenant.is_empty() {
        Follower::provider(&provider.slug)
    } else {
        Follower::source(&tenant, &provider.slug)
    };
    let api = args
        .api
        .as_deref()
        .or(provider.api.as_deref())
        .unwrap_or_default();
    let farm = farm_of(&client).await?;
    let actor = load_actor(&client, &farm, &tenant, args.subsidiary.as_deref()).await?;
    let (store, pipeline) = store_to_fill(&args.database, &farm, args.tenant.as_deref()).await?;

    let agent = format!(
        "Triplespace/{} ({}; follow {})",
        env!("CARGO_PKG_VERSION"),
        farm.base,
        provider.slug
    );
    let mut wiki = Wiki::new(api, &agent).context("upstream client")?;
    if !args.anonymous {
        let secret = Secret::derive(&signing_key(&args.key_file)?.to_bytes());
        match upstream_login::get(&client, &secret, &who).await {
            Ok(Some(login)) => match wiki.login(&login.username, &login.password).await {
                Ok(l) => eprintln!(
                    "logged in as {}{}",
                    l.user,
                    if l.high_limits { " (high limits)" } else { "" }
                ),
                Err(e) => eprintln!(
                    "login as `{}` failed, following anonymously: {e}",
                    login.username
                ),
            },
            Ok(None) => {}
            Err(e) => eprintln!("stored login could not be opened, following anonymously: {e}"),
        }
    }

    // Boxed: the follower's future is too large to keep in this one's.
    let followed = Box::pin(pass(
        args, &client, &wiki, provider, registry, &tenant, &store, &pipeline, &actor,
    ))
    .await;
    // What the wiki said of its own lag, if it refused for it (0092 A17). A pass that
    // stopped may have saved no position to keep it with, so it is recorded here (A19).
    if let Some(said) = wiki.lagged() {
        eprintln!("{}", lag_line(&provider.slug, &said));
        if followed.is_err()
            && let Err(e) = record_lag(&client, &who.tenant, &who.kind, &provider.slug, &said).await
        {
            eprintln!("the lag could not be recorded: {e}");
        }
    }
    let outcome = followed?;
    let pos = position(&client, &who.tenant, &who.kind, &provider.slug).await?;
    println!(
        "{} rows in {} batch(es): {} created, {} updated, {} unchanged, {} rejected, {} tombstoned, {} redirected; {} late, {} stale; at {}",
        outcome.rows,
        outcome.batches,
        outcome.counts.created,
        outcome.counts.merged,
        outcome.counts.unchanged,
        outcome.counts.rejected,
        outcome.counts.tombstoned,
        outcome.counts.other,
        outcome.late,
        outcome.stale,
        pos.rc_time.map(mwrecent::iso).unwrap_or_default()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::seconds_of;
    use serde_json::json;

    // 0092 §6: duration settings are ISO 8601, as the registry writes them.
    #[test]
    fn duration_settings_are_read_as_the_registry_writes_them() {
        assert_eq!(seconds_of(&json!("PT15M")), Some(900));
        assert_eq!(seconds_of(&json!("P30D")), Some(30 * 86_400));
        assert_eq!(seconds_of(&json!("PT0S")), Some(0));
        assert_eq!(seconds_of(&json!(120)), Some(120));
        assert_eq!(seconds_of(&json!("120")), Some(120));
        assert_eq!(seconds_of(&json!("soon")), None);
    }
}
