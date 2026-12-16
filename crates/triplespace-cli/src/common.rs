//! What every command needs: a connection, a pool-backed store, the pipeline, the clock.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use scatter_actors::issuer::IssuerRegistry;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::store::Draft;
use scatter_projection::Pipeline;
use tokio_postgres::{Client, Config, NoTls};
use triplespace_api_ingest::PgIngest;
use triplespace_db::pool::{tls, wants_tls};
use triplespace_projections::{Farm, PgBackend, milestone_pipeline};

/// The farm a database serves (0046 §6; 0079 §4): the instance `config`'s `farm` record,
/// which `instance create` writes and nothing changes.
pub async fn farm_of(client: &Client) -> Result<Farm> {
    triplespace_projections::tenants::farm(client)
        .await?
        .context("this database holds no instance (no `farm` record); run `instance create` first")
}

/// The attestor rules the command line's appends are judged by (01 §1.4; 0046 A15, A17).
#[must_use]
pub fn rules() -> std::sync::Arc<dyn scatter_log_postgres::check::AppendPolicy> {
    triplespace_api_ingest::policy::Attestors::shared()
}

/// The farm of the database at `database`, over a connection of its own.
pub async fn farm_at(database: &str) -> Result<Farm> {
    farm_of(&connect(database).await?).await
}

/// A tenant's issuer code, by slug, over a connection of its own.
pub async fn issuer_at(database: &str, slug: &str) -> Result<String> {
    issuer_of(&connect(database).await?, slug).await
}

/// A tenant's issuer code, the code its actor keys carry (0079 §1), by slug.
pub async fn issuer_of(client: &Client, slug: &str) -> Result<String> {
    triplespace_projections::tenants::issuer_of(client, slug)
        .await?
        .with_context(|| format!("tenant `{slug}` is not registered"))
}

/// The actor a load or a follower attests its records and its job as: the job's actor,
/// since no load names upstream's editors yet (01 §1.4; 0046 A13).
///
/// - For an instance mirror (`tenant` empty): the subsidiary named, which must be an
///   active account of the primary tenant, or the operator, `instance:{farm code}`, when
///   none is or the operator itself is named, as for a job the instance queued.
/// - For a tenant's entity source: the subsidiary named, which must be an active account
///   of that tenant, since only the tenant's own actors attest in its partitions without an
///   authority record (08 §8.1). Naming none is refused.
pub async fn load_actor(
    client: &Client,
    farm: &Farm,
    tenant: &str,
    subsidiary: Option<&str>,
) -> Result<String> {
    let operator = farm.operator().to_string();
    let named = subsidiary
        .map(|s| {
            scatter_actors::key::ActorKey::parse(s)
                .map(|k| k.to_string())
                .map_err(|e| anyhow::anyhow!("--subsidiary `{s}`: {e}"))
        })
        .transpose()?;
    let (home, key) = match (tenant, named) {
        ("", None) => return Ok(operator),
        ("", Some(k)) if k == operator => return Ok(operator),
        ("", Some(k)) => (
            triplespace_projections::tenants::primary(client)
                .await?
                .context("the instance has no primary tenant, whose account could run this")?,
            k,
        ),
        (t, None) => anyhow::bail!(
            "an entity source's load writes into `{t}`'s partitions, so it runs as one of `{t}`'s accounts: pass --subsidiary"
        ),
        (t, Some(k)) if k == operator => anyhow::bail!(
            "the operator cannot attest in `{t}`'s partitions without an authority record (08 §8.1): pass one of `{t}`'s accounts as --subsidiary"
        ),
        (t, Some(k)) => (t.to_string(), k),
    };
    match triplespace_projections::queries::actors::account(client, &home, &key).await? {
        Some(a) if a.status == "active" => Ok(key),
        Some(a) => anyhow::bail!(
            "`{key}` is {} on `{home}`, so it cannot run a job",
            a.status
        ),
        None => anyhow::bail!("`{key}` is not an account of `{home}`"),
    }
}

/// Opens an operator's act on `tenant` (08 §8.1, §8.3, §8.4; 0040 A10): files its
/// authority record, an `instance/act` log event in the instance `log` naming `command`
/// with `reason` as its public reason, in `cx`, and opens the act on `cx`: what the
/// operator writes in it after this is attested by the instance, signed by the key at
/// `key_file`, citing that record. Only the tenant's own actors attest in its partitions
/// otherwise (08 §8.1). An empty `tenant` is an act on every tenant it writes to.
#[allow(clippy::too_many_arguments)]
pub async fn open_instance_act(
    client: &Client,
    store: &PgIngest,
    pipeline: &Pipeline<PgIngest>,
    cx: &mut triplespace_projections::PgCx,
    farm: &Farm,
    key_file: &std::path::Path,
    tenant: &str,
    command: &str,
    reason: &str,
) -> Result<()> {
    let key = crate::tenant::current_key(client, key_file).await?;
    let act = triplespace_api_ingest::instance_act::file(
        store,
        pipeline,
        cx,
        &key,
        &farm.operator().to_string(),
        tenant,
        command,
        reason,
        now(),
    )
    .await?;
    act.open(cx);
    Ok(())
}

/// Microseconds since the epoch, now.
pub fn now() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros()),
    )
    .unwrap_or(u64::MAX)
}

/// A random 64-bit partition ID (0018 §2), never 0.
pub fn random_partition() -> Result<u64> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).context("random partition ID")?;
    Ok(u64::from_le_bytes(bytes).max(1))
}

/// A plain connection, over TLS when the URL says `sslmode=require` (0033 A25).
pub async fn connect(database: &str) -> Result<Client> {
    let config: Config = database.parse().context("database URL")?;
    if wants_tls(&config) {
        let (client, connection) = config
            .connect(tls().context("TLS")?)
            .await
            .context("connect")?;
        drive(connection);
        Ok(client)
    } else {
        let (client, connection) = config.connect(NoTls).await.context("connect")?;
        drive(connection);
        Ok(client)
    }
}

/// Runs a connection's I/O on its own task, reporting how it ended.
fn drive<F>(connection: F)
where
    F: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
{
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            eprintln!("connection: {e}");
        }
    });
}

/// The store and its pipeline.
pub fn store(database: &str, farm: &Farm) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    store_sized(database, farm, 8)
}

/// [`store`] with a pool of `size` connections, for a command that holds several units of
/// work at once (a bootstrap load's writers, 0013 A82).
pub fn store_sized(
    database: &str,
    farm: &Farm,
    size: usize,
) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let pool = triplespace_db::pool::pool(database, size).context("pool")?;
    let store = PgIngest::new(PgBackend::new(pool));
    let pipeline = milestone_pipeline(IssuerRegistry::default_registry().clone(), farm.clone())
        .and_then(triplespace_notify::with_addressing)
        .context("pipeline")?;
    Ok((store, pipeline))
}

/// A draft with a JSON content, an optional comment and the attestation `attest` makes
/// from the content and comment values, for attestations that sign them (0040 §3).
pub fn draft_attested(
    payload_type: &str,
    key: &str,
    content: &serde_json::Value,
    comment: Option<&str>,
    now: u64,
    attest: impl FnOnce(&Value, &Value) -> Result<Value>,
) -> Result<Draft> {
    let content = Value::from_json(content);
    let comment = comment.map_or(Value::Null, Value::text);
    let attestation = attest(&content, &comment)?;
    Ok(Draft {
        appended_at: now,
        payload_type: payload_type.into(),
        key: Some(key.into()),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(&content, &comment, &attestation)
            .map_err(|e| anyhow::anyhow!("body: {e}"))?,
    })
}

/// A draft with a JSON content, an optional comment and an actor's attestation.
pub fn draft(
    payload_type: &str,
    key: &str,
    content: &serde_json::Value,
    actor: &str,
    comment: Option<&str>,
    now: u64,
) -> Result<Draft> {
    Ok(Draft {
        appended_at: now,
        payload_type: payload_type.into(),
        key: Some(key.into()),
        revid: None,
        logid: None,
        page_id: None,
        body: Body::core(
            &Value::from_json(content),
            &comment.map_or(Value::Null, Value::text),
            &Value::map(vec![(Value::text("actor"), Value::text(actor))]),
        )
        .map_err(|e| anyhow::anyhow!("body: {e}"))?,
    })
}

/// Reads or creates the instance signing key: 32 seed bytes in hex.
pub fn signing_key(path: &std::path::Path) -> Result<ed25519_dalek::SigningKey> {
    if path.exists() {
        let hex = std::fs::read_to_string(path).context("read key file")?;
        let bytes = decode_hex(hex.trim()).context("key file is 64 hex digits")?;
        return Ok(ed25519_dalek::SigningKey::from_bytes(&bytes));
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).context("random key")?;
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let hex = scatter_log::hash::hex(&seed);
    std::fs::write(path, format!("{hex}\n")).context("write key file")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .context("key file mode")?;
    }
    Ok(key)
}

fn decode_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

/// What the operator says of the source wiki of a dump or export (0090 §5, A8): a dump's
/// `<siteinfo>` has no timezone and no aliases, so a conversion of its talk pages reads
/// unzoned signature times as UTC and knows only the dump's own names unless told.
#[derive(Debug, Clone, Default, clap::Args, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WikiArgs {
    /// The source wiki's timezone, a tz database name such as `Europe/Berlin`, for its talk
    /// pages' signatures; UTC without it.
    #[arg(long, value_name = "ZONE")]
    pub timezone: Option<String>,
    /// An alias of the source's User namespace, as its signatures may link it; repeatable.
    #[arg(long = "user-alias", value_name = "NAME")]
    pub user_alias: Vec<String>,
    /// An alias of the source's User talk namespace; repeatable.
    #[arg(long = "user-talk-alias", value_name = "NAME")]
    pub user_talk_alias: Vec<String>,
    /// An alias of the source's Special namespace; repeatable.
    #[arg(long = "special-alias", value_name = "NAME")]
    pub special_alias: Vec<String>,
    /// The source's name for `Special:Contributions`; repeatable.
    #[arg(long = "contributions-alias", value_name = "NAME")]
    pub contributions_alias: Vec<String>,
}

impl WikiArgs {
    /// As the conversion takes them.
    #[must_use]
    pub fn names(&self) -> triplespace_api_ingest::talk_import::WikiNames {
        triplespace_api_ingest::talk_import::WikiNames {
            timezone: self.timezone.clone(),
            user: self.user_alias.clone(),
            user_talk: self.user_talk_alias.clone(),
            special: self.special_alias.clone(),
            contributions: self.contributions_alias.clone(),
        }
    }
}
