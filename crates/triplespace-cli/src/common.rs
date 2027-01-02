//! What every command needs: a connection, a pool-backed store, the pipeline, the clock.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use scatter_actors::issuer::IssuerRegistry;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::durable::create_private;
use scatter_log::store::Draft;
use scatter_projection::Pipeline;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_postgres::{Client, NoTls};
use triplespace_api_ingest::{PgIngest, composition};
use triplespace_db::pool::{tls, wants_tls};
use triplespace_projections::tenants::TenantEntry;
use triplespace_projections::{Farm, PgBackend, milestone_pipeline};

/// The farm a database serves (0046 §6; 0079 §4): the instance `config`'s `farm` record,
/// which `instance create` writes and nothing changes.
pub async fn farm_of(client: &Client) -> Result<Farm> {
    if let Some(farm) = triplespace_projections::tenants::farm(client).await? {
        return Ok(farm);
    }
    let config = scatter_log::header::CONFIG_PARTITION;
    if scatter_log_postgres::registry::describe(client, config)
        .await?
        .is_some_and(|p| p.next_offset > 0)
    {
        bail!(
            "the views hold no `farm` record, though this database's log is an instance's: they \
             were not made from it, or a rebuild of an earlier version stopped before its end; \
             run `triplespace rebuild`"
        );
    }
    bail!(NO_INSTANCE)
}

/// The farm as a log holds it: the newest `farm` record of the instance `config` partition.
/// For what makes the views and so cannot read it from them: a restore, whose database has
/// none yet, and a rebuild, which empties them before it replays anything, so that one run
/// after another that stopped finds no farm there (03 §6.1; 0013 A131); and for a backup and
/// a server that starts, which work whatever state the views are in (0013 A133).
pub async fn farm_in<S: scatter_log::store::LogStore>(log: &S) -> Result<Farm> {
    farm_from(&instance_config(log).await?)
}

/// The farm as the entries of the instance `config` give it ([`farm_in`]).
pub(crate) fn farm_from(config: &BTreeMap<String, serde_json::Value>) -> Result<Farm> {
    // Its key is `farm`; the registry gives it the code `farm` too.
    let farm = config.get("farm:farm").or_else(|| config.get("farm"));
    let c = farm.context("the instance config partition holds no `farm` record")?;
    let text = |k: &str| {
        c.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .with_context(|| format!("the `farm` record's `{k}`"))
    };
    Ok(Farm {
        slug: text("slug")?,
        code: text("code")?,
        base: text("base")?,
    })
}

/// The farm of the database at `database` and its registered tenants, by slug, as its log
/// holds them ([`triplespace_projections::tenants::tenants`] is the views' answer): for a
/// server that starts, whatever state the views are in (0013 A133).
///
/// # Errors
///
/// As [`instance_in`].
pub async fn registered_at(database: &str) -> Result<(Farm, Vec<TenantEntry>)> {
    let log = scatter_log_postgres::PgLog::new(connect_to_log(database).await?);
    let farm = instance_in(&log).await?;
    let mut tenants = registered(&instance_config(&log).await?);
    tenants.retain(|t| t.status != "erased");
    Ok((farm, tenants))
}

/// The tenants the entries of the instance `config` register, by slug, erased ones too.
pub(crate) fn registered(config: &BTreeMap<String, serde_json::Value>) -> Vec<TenantEntry> {
    let entry = |(key, config): (&String, _)| {
        TenantEntry::from_config(key.strip_prefix("tenant:")?.to_owned(), config)
    };
    config.iter().filter_map(entry).collect()
}

/// The instance `config` partition's entries by key: of each key, the newest record that
/// still has its content, as the registry's projection keeps it (0126 A29), and nothing
/// where that retired it.
pub(crate) async fn instance_config<S: scatter_log::store::LogStore>(
    log: &S,
) -> Result<BTreeMap<String, serde_json::Value>> {
    use scatter_log::header::CONFIG_PARTITION;
    const PAGE: usize = 500;
    let size = log
        .head(CONFIG_PARTITION)
        .await
        .context("the instance config partition")?
        .size;
    let mut entries = BTreeMap::new();
    let mut from = 0;
    while from < size {
        let records = log.scan(CONFIG_PARTITION, from, PAGE).await?;
        let Some((last, _)) = records.last() else {
            break;
        };
        from = last + 1;
        for (_, record) in records {
            let Some(key) = record.header().key.clone() else {
                continue;
            };
            if record.body().content().is_erased() {
                continue;
            }
            match triplespace_projections::common::content(&record) {
                Ok(Some(v)) => {
                    entries.insert(key, triplespace_projections::common::to_jsonb(&v));
                }
                Ok(None) => {
                    entries.remove(&key);
                }
                Err(e) => bail!("the record of `{key}` in the instance config: {e}"),
            }
        }
    }
    Ok(entries)
}

/// [`farm_in`] for a database that may hold no instance, which the error then says.
///
/// # Errors
///
/// As [`farm_in`].
pub async fn instance_in<S: scatter_log::store::LogStore>(log: &S) -> Result<Farm> {
    farm_in(log).await.context(NO_INSTANCE)
}

/// What a database that holds no instance is refused with.
pub(crate) const NO_INSTANCE: &str =
    "this database holds no instance (no `farm` record); run `instance create` first";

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

/// What to tell the operator of a log whose newest record is dated ahead of the database's
/// clock (03 §2.1), or nothing. A restore from a machine whose clock was ahead leaves one,
/// and so does the migration of a log that a server with such a clock wrote to.
///
/// # Errors
///
/// The database's.
pub async fn ahead_of_clock(client: &Client) -> Result<Option<String>> {
    let us = scatter_log_postgres::log::ahead_of_clock(client).await?;
    Ok((us > 0).then(|| {
        format!(
            "warning: the newest record of the log is dated {} s ahead of this database's \
             clock. Until the clock has passed it, everything written is dated within a \
             moment of that record, and a program that names the page it read by its time \
             alone, as Pywikibot does, is refused with an edit conflict on a page that \
             others have edited since. Check the clocks of the database's machine and of \
             every server",
            us.div_ceil(1_000_000)
        )
    }))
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

/// A connection for a command, refused while a rebuild has emptied the views and not made
/// them all again (03 §6.1; 0013 A133): what a command reads of them would lack what hides
/// or restricts it, and what it wrote by them would be wrong for good.
///
/// Nearly every command reads the views, so this is the connection there is, and one that
/// works from the log alone asks for [`connect_to_log`] by name.
///
/// # Errors
///
/// As [`connect_to_log`], and where the mark stands, naming what to run.
pub async fn connect(database: &str) -> Result<Client> {
    let client = connect_to_log(database).await?;
    views_whole(&client).await?;
    Ok(client)
}

/// Refuses while the mark of a rebuild that has not finished stands. A command that reads
/// the views in a snapshot asks again inside it, since a rebuild may have begun since it
/// connected.
///
/// # Errors
///
/// The mark stands, or the database's.
pub async fn views_whole<C: tokio_postgres::GenericClient>(client: &C) -> Result<()> {
    if let Some(mark) = triplespace_db::rebuild::standing(client).await? {
        bail!(mark.why());
    }
    Ok(())
}

/// Keeps a rebuild from emptying the views until the transaction `client` is in ends, for one
/// that writes the log, or goes by the views, and is not a store's unit of work, which does
/// this as it begins (03 §6.1; 0013 A134). It is the first thing such a transaction does.
///
/// # Errors
///
/// A rebuild has the views, or waits for them; or the database's.
pub async fn hold_views<C: tokio_postgres::GenericClient>(client: &C) -> Result<()> {
    if let Some(why) = triplespace_db::rebuild::share(client).await? {
        bail!(why);
    }
    Ok(())
}

/// How often a command that waits for a rebuild asks after it.
const ASKED: Duration = Duration::from_secs(1);

/// Runs `work` for a command that runs until it is stopped, and again after each rebuild that
/// it was refused for, as the server's background work does (0013 A134): a service that
/// ended instead would be started again, to end again, until its manager gave it up. It says
/// once, as `who`, that it waits, and once that it goes on.
///
/// `work` may have done a part of what it does when it is refused, and starts over from what
/// the log then holds.
///
/// # Errors
///
/// `work`'s, where no rebuild is the cause; or the database's, while it waits.
pub async fn past_rebuilds<T>(
    who: &str,
    database: &str,
    mut work: impl AsyncFnMut() -> Result<T>,
) -> Result<T> {
    loop {
        match work().await {
            Err(e) if refused_for_a_rebuild(&e) => wait_until_whole(who, database, &e).await?,
            done => return done,
        }
    }
}

/// Whether what failed was refused because a rebuild or a restore has not ended, or is about
/// to begin.
#[must_use]
pub fn refused_for_a_rebuild(e: &anyhow::Error) -> bool {
    triplespace_db::rebuild::refused(&format!("{e:#}"))
}

/// Waits until units of work open again, for one that was refused with `why`.
///
/// # Errors
///
/// The database's.
pub async fn wait_until_whole(who: &str, database: &str, why: &anyhow::Error) -> Result<()> {
    eprintln!("{who}: waits: {why:#}");
    let client = connect_to_log(database).await?;
    while triplespace_db::rebuild::share(&client).await?.is_some() {
        tokio::time::sleep(ASKED).await;
    }
    eprintln!("{who}: the views are whole again; it goes on");
    Ok(())
}

/// A plain connection, over TLS when the URL says `sslmode=require` (0033 A25), whatever
/// state the views are in: for what reads the log and makes the views or asks how they
/// stand, and reads nothing they hold.
///
/// # Errors
///
/// A URL that does not parse, or the server's.
pub async fn connect_to_log(database: &str) -> Result<Client> {
    let config = triplespace_db::pool::config(database).context("database URL")?;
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

/// Says what a run of the migrator waits for ([`triplespace_db::migrate::Beside`]).
pub(crate) fn say_waiting(waits: &str) {
    eprintln!("waiting for {waits}");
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

/// A connection that listens on `channel`: its client, for statements of the caller's own,
/// and the payload of each notification from the moment this returns. The receiver ends
/// when the connection does.
///
/// # Errors
///
/// As [`connect`], or the database's.
pub async fn listen(database: &str, channel: &str) -> Result<(Client, UnboundedReceiver<String>)> {
    let config = triplespace_db::pool::config(database).context("database URL")?;
    let (heard, payloads) = unbounded_channel();
    let client = if wants_tls(&config) {
        let (client, connection) = config
            .connect(tls().context("TLS")?)
            .await
            .context("connect")?;
        tokio::spawn(hear(connection, heard));
        client
    } else {
        let (client, connection) = config.connect(NoTls).await.context("connect")?;
        tokio::spawn(hear(connection, heard));
        client
    };
    client.batch_execute(&format!("LISTEN {channel}")).await?;
    Ok((client, payloads))
}

/// Runs a connection's I/O, passing on what is notified, until it ends.
async fn hear<S, T>(
    mut connection: tokio_postgres::Connection<S, T>,
    heard: tokio::sync::mpsc::UnboundedSender<String>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    while let Some(message) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
        match message {
            Ok(tokio_postgres::AsyncMessage::Notification(n)) => {
                // Nobody listening any more is no reason to stop: the client may be in use.
                let _ = heard.send(n.payload().to_string());
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("connection: {e}");
                return;
            }
        }
    }
}

/// The store and its pipeline.
pub fn store(database: &str, farm: &Farm) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    store_sized(database, farm, 8)
}

/// [`store`] for a command that writes many records, once what is behind of `tenant` and of
/// the instance is composed ([`composition::catch_up`]): the command's units of work then
/// hold the partitions they write to for their own records, and not for a backlog. A
/// command that writes one or two takes [`store`]: what it finds behind where it writes is
/// seldom much, and what is behind elsewhere is not its to wait for.
///
/// # Errors
///
/// As [`store`]; or the database's, reading what is behind.
pub async fn store_to_fill(
    database: &str,
    farm: &Farm,
    tenant: Option<&str>,
) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    caught_up(store(database, farm)?, tenant).await
}

/// A store and its pipeline, once what is behind is composed ([`store_to_fill`]).
///
/// # Errors
///
/// The database's, reading what is behind.
pub async fn caught_up(
    (store, pipeline): (PgIngest, Pipeline<PgIngest>),
    tenant: Option<&str>,
) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    composition::catch_up(&store, &pipeline, tenant)
        .await
        .context("compose what is behind")?;
    Ok((store, pipeline))
}

/// [`store`] with a pool of `size` connections, for a command that holds several units of
/// work at once (a bootstrap load's writers, 0013 A82).
pub fn store_sized(
    database: &str,
    farm: &Farm,
    size: usize,
) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let pool = triplespace_db::pool::pool(database, size).context("pool")?;
    over(PgBackend::new(pool), farm)
}

/// [`store`] whatever state the views are in: for what asks how far each stands
/// ([`Pipeline::lags`]), and neither reads what they hold nor writes to them.
pub fn store_in_any_state(database: &str, farm: &Farm) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let pool = triplespace_db::pool::pool(database, 8).context("pool")?;
    over(PgBackend::new(pool).in_any_state(), farm)
}

/// [`store`] without addressing, which writes `private`: for a login that may not. What is
/// written through it is addressed by the server, behind it as behind every write.
pub(crate) fn store_unaddressed(
    database: &str,
    farm: &Farm,
) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let pool = triplespace_db::pool::pool(database, 8).context("pool")?;
    unaddressed(PgBackend::new(pool), farm)
}

fn unaddressed(backend: PgBackend, farm: &Farm) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let pipeline = milestone_pipeline(IssuerRegistry::default_registry().clone(), farm.clone())
        .context("pipeline")?;
    Ok((PgIngest::new(backend), pipeline))
}

fn over(backend: PgBackend, farm: &Farm) -> Result<(PgIngest, Pipeline<PgIngest>)> {
    let (store, pipeline) = unaddressed(backend, farm)?;
    let pipeline = triplespace_notify::with_addressing(pipeline).context("pipeline")?;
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

/// The signing key at `path`, which must exist: a command given a path that is wrong is
/// told so, and never goes on with a key made on the spot (01 §4.3; 0006 A75).
///
/// # Errors
///
/// No file there, or one that is not a key's.
pub fn signing_key(path: &std::path::Path) -> Result<ed25519_dalek::SigningKey> {
    let hex = std::fs::read_to_string(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => anyhow::anyhow!(
            "no key file at {}: --key-file or TRIPLESPACE_KEY_FILE names the file that \
             `triplespace instance create` wrote the instance key to",
            path.display()
        ),
        _ => anyhow::Error::new(e).context(format!("read the key file {}", path.display())),
    })?;
    let bytes = decode_hex(hex.trim())
        .with_context(|| format!("the key file {} is not 64 hex digits", path.display()))?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&bytes))
}

/// Makes a signing key and writes it to `path`, readable by its owner alone: what
/// `instance create` and `key rotate` do, and no other command. The file is on the disk
/// when this returns ([`create_private`]): the record that names the key is appended after
/// it, and a log whose current key no file holds can sign nothing again (01 §4.3).
///
/// # Errors
///
/// A file that exists already, or that cannot be written and forced to the disk; no file
/// is then left.
pub fn new_signing_key(path: &std::path::Path) -> Result<ed25519_dalek::SigningKey> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).context("random key")?;
    let text = format!("{}\n", scatter_log::hash::hex(&seed));
    create_private(path, text.as_bytes())
        .with_context(|| format!("write the key file {}", path.display()))?;
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 01 §4.3; 0006 A75: a key is made only where one is asked for, and never over another.
    #[test]
    fn a_key_file_is_read_or_made_never_both() {
        let dir = std::env::temp_dir().join(format!("tskey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.key");
        let missing = signing_key(&path).unwrap_err();
        assert!(format!("{missing:#}").contains("no key file at"));
        assert!(!path.exists());
        let made = new_signing_key(&path).unwrap();
        assert_eq!(signing_key(&path).unwrap().to_bytes(), made.to_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let held = std::fs::metadata(&path).unwrap().permissions();
            assert_eq!(held.mode() & 0o777, 0o600);
        }
        new_signing_key(&path).unwrap_err();
        assert_eq!(signing_key(&path).unwrap().to_bytes(), made.to_bytes());
        std::fs::write(&path, "not a key\n").unwrap();
        assert!(format!("{:#}", signing_key(&path).unwrap_err()).contains("64 hex digits"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
