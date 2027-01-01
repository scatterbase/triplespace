//! `triplespace-server`: the Action API and the `triplespace/v0` REST API over axum
//! (0033 §3; 0056 §10), and the site embedded unless `--ui off` (0057 §1.4).

#![forbid(unsafe_code)]

// The process allocator is mimalloc (0033 §2, A24): glibc's `malloc` and `free` were a
// third of a Wikidata sync's instructions (docs/testing/performance.md §8). Built without the
// default `mimalloc` feature, the binary uses the system allocator, for heap tools.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;
use triplespace_api_action::{App, Config, Mode, router_with};
use triplespace_client::{Client, ServiceTransport};

mod work;

use work::Works;

/// The Triplespace server.
#[derive(Debug, Parser)]
#[command(name = "triplespace-server", version, about)]
struct Args {
    /// The Postgres URL the public API and the write path connect with: a login granted
    /// `ts_server` (0013 §4). Without the two below, every part connects with it.
    #[arg(long, env = "TRIPLESPACE_DATABASE_URL")]
    database: String,
    /// The Postgres URL the accounts service connects with: a login granted `ts_accounts`,
    /// the role that reads and writes `private` (0013 §4, A99).
    #[arg(long, env = "TRIPLESPACE_ACCOUNTS_DATABASE_URL")]
    accounts_database: Option<String>,
    /// The Postgres URL the notifier connects with: a login granted `ts_notify`.
    #[arg(long, env = "TRIPLESPACE_NOTIFY_DATABASE_URL")]
    notify_database: Option<String>,
    /// Where to listen.
    #[arg(long, env = "TRIPLESPACE_LISTEN", default_value = "127.0.0.1:8080")]
    listen: String,
    /// A separate listener for health and debug routes (`server.admin_listen`).
    #[arg(long, env = "TRIPLESPACE_ADMIN_LISTEN")]
    admin_listen: Option<String>,
    /// `production` or `development` (`server.mode`).
    #[arg(long, env = "TRIPLESPACE_MODE", default_value = "production")]
    mode: String,
    /// Proxies whose X-Forwarded-* headers are trusted by address: addresses and CIDR
    /// ranges (`server.trusted_proxies`, 0057 §10). Forwarder keys need no setting here.
    #[arg(
        long = "trusted-proxy",
        env = "TRIPLESPACE_TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    trusted_proxies: Vec<String>,
    /// In development mode, the tenant an unregistered host (localhost) is served as.
    #[arg(long, env = "TRIPLESPACE_DEV_TENANT")]
    dev_tenant: Option<String>,
    /// The instance key file; sessions' tokens derive from it.
    #[arg(long, env = "TRIPLESPACE_KEY_FILE", default_value = "triplespace.key")]
    key_file: PathBuf,
    /// Connections in the pool.
    #[arg(long, default_value_t = 16)]
    pool: usize,
    /// Worker tasks over the work queue (03 §6.1): fan-out past the synchronous budget
    /// and the tier-3 consumers (reports). `0` runs none, nor the worker that signs the
    /// log's heads (01 §4.2), for a process that only serves while another runs the workers.
    #[arg(long, env = "TRIPLESPACE_WORKERS", default_value_t = 2)]
    workers: usize,
    /// Job runner tasks over `ops.job_queue` (0104 §4; 16 §2.2): each runs one queued job
    /// at a time, one running job per partition between them. `0` runs none, for a
    /// process that only serves while another runs the jobs.
    #[arg(long, env = "TRIPLESPACE_JOB_RUNNERS", default_value_t = 1)]
    job_runners: usize,
    /// The auth host, `server.auth_base` (0089 §1): where a person authenticates to the
    /// instance; required once the instance has a second tenant.
    #[arg(long, env = "TRIPLESPACE_AUTH_BASE")]
    auth_base: Option<String>,
    /// `embedded` to serve the site from this process, over the API's own router;
    /// `off` when a separate web tier serves it (`server.ui`, 0057 §1.4).
    #[arg(long, env = "TRIPLESPACE_UI", default_value = "embedded")]
    ui: String,
    /// A directory of installed skins beside the shipped ones (`server.skins`, 0097 §8).
    #[arg(long, env = "TRIPLESPACE_SKINS")]
    skins: Option<std::path::PathBuf>,
    /// A running Vite dev server (`npm run dev` in `ui/`), such as
    /// `http://localhost:5173`, to take the site's assets from in place of the built
    /// ones, so that a change under `ui/src` reaches the open page without a rebuild
    /// (`server.vite`, 0034 §8). Development only: a release build has no such option.
    #[cfg(debug_assertions)]
    #[arg(long, env = "TRIPLESPACE_VITE")]
    vite: Option<String>,
    /// How the instance sends mail (`mail.transport`, 0100 §5): `none`, `log`, `smtp` or
    /// `postmark`. `log` is refused in production.
    #[arg(long, env = "TRIPLESPACE_MAIL_TRANSPORT", default_value = "none")]
    mail_transport: String,
    /// The instance's one sender address (`mail.from`), required unless the transport is
    /// `none`.
    #[arg(long, env = "TRIPLESPACE_MAIL_FROM")]
    mail_from: Option<String>,
    /// Where the `log` transport writes each message as an `.eml` file (`mail.log_dir`).
    #[arg(long, env = "TRIPLESPACE_MAIL_LOG_DIR", default_value = "data/mail")]
    mail_log_dir: PathBuf,
    /// Where `triplespace dump` writes each tenant's dumps, which `{base}/dumps/` serves
    /// (`dumps.dir`, 0013 A78).
    #[arg(long, env = "TRIPLESPACE_DUMPS_DIR", default_value = "data/dumps")]
    dumps_dir: PathBuf,
    /// The blob store's directory, its `fs` backend (03 §8): where a queued export's file
    /// is kept until it is fetched or expires (0104 A9). Every replica that serves
    /// `GET /export/{id}` and every runner must see the same directory.
    #[arg(long, env = "TRIPLESPACE_BLOB_DIR", default_value = "data/blobs")]
    blob_dir: PathBuf,
    /// The SMTP relay (`mail.smtp.url`): `smtps://user@host` for implicit TLS,
    /// `smtp://user@host` with STARTTLS required, plaintext only to a loopback host.
    #[arg(long, env = "TRIPLESPACE_MAIL_SMTP_URL")]
    mail_smtp_url: Option<String>,
    /// The relay's password, read from a file (`mail.smtp.password_file`).
    #[arg(long, env = "TRIPLESPACE_MAIL_SMTP_PASSWORD_FILE")]
    mail_smtp_password_file: Option<PathBuf>,
    /// Where the purge queue is sent (`purge.url`; 03 §9.6): the purge address of the
    /// caching proxy or CDN in front of the instance, `{tenant}` standing for a tenant's
    /// slug. Unset, nothing is sent and the queue is read by `GET /purges` alone.
    #[arg(long, env = "TRIPLESPACE_PURGE_URL")]
    purge_url: Option<String>,
    /// How long, in seconds, the proxy or CDN in front of the instance keeps a public
    /// answer (`cache.s_maxage`; 03 §9.6 step 3, §10.1): shorter where it cannot purge by
    /// tag, so that a restriction reaches it sooner; longer where it can.
    #[arg(long, env = "TRIPLESPACE_CACHE_S_MAXAGE", default_value_t = triplespace_api_action::http_cache::S_MAXAGE)]
    cache_s_maxage: u32,
    /// The Valkey that holds L1 (`cache.valkey_url`; 03 §9.2): `redis://host:port/db`, or
    /// `rediss://` for TLS, which a Valkey not at an internal address needs. One endpoint,
    /// not a cluster. Unset, there is no L1.
    #[arg(long, env = "TRIPLESPACE_CACHE_VALKEY_URL")]
    cache_valkey_url: Option<String>,
    /// A file holding that Valkey's password (`cache.valkey_password_file`).
    #[arg(long, env = "TRIPLESPACE_CACHE_VALKEY_PASSWORD_FILE")]
    cache_valkey_password_file: Option<PathBuf>,
    /// The one authority a `rediss://` Valkey's certificate is verified against
    /// (`cache.valkey_ca_file`), for a private one.
    #[arg(long, env = "TRIPLESPACE_CACHE_VALKEY_CA_FILE")]
    cache_valkey_ca_file: Option<PathBuf>,
    /// How long a Valkey command may take before Valkey counts as not answering
    /// (`cache.valkey_timeout`; 03 §9.8): `250ms`, `1s`.
    #[arg(long, env = "TRIPLESPACE_CACHE_VALKEY_TIMEOUT", default_value = "250ms", value_parser = triplespace_cache::settings::parse_timeout)]
    cache_valkey_timeout: std::time::Duration,
    /// The method of a purge request (`purge.method`): `POST`, or what the cache asks
    /// for, such as `PURGE`.
    #[arg(long, env = "TRIPLESPACE_PURGE_METHOD", default_value = "POST")]
    purge_method: String,
    /// The header that carries a purge's tags, space-separated (`purge.tags_header`);
    /// unset, they are the JSON body `{"tags": [...]}`.
    #[arg(long, env = "TRIPLESPACE_PURGE_TAGS_HEADER")]
    purge_tags_header: Option<String>,
    /// The `Authorization` header of a purge request, read from a file
    /// (`purge.authorization_file`).
    #[arg(long, env = "TRIPLESPACE_PURGE_AUTHORIZATION_FILE")]
    purge_authorization_file: Option<PathBuf>,
    /// Postmark's server token, read from a file (`mail.postmark.token_file`).
    #[arg(long, env = "TRIPLESPACE_MAIL_POSTMARK_TOKEN_FILE")]
    mail_postmark_token_file: Option<PathBuf>,
    /// The HTTP Basic password Postmark's bounce and complaint webhook presents, read
    /// from a file (`mail.postmark.webhook_secret_file`); without it the webhook is 404.
    #[arg(long, env = "TRIPLESPACE_MAIL_POSTMARK_WEBHOOK_SECRET_FILE")]
    mail_postmark_webhook_secret_file: Option<PathBuf>,
    /// Postmark's stream for codes and security notices (`mail.postmark.stream`).
    #[arg(
        long,
        env = "TRIPLESPACE_MAIL_POSTMARK_STREAM",
        default_value = "outbound"
    )]
    mail_postmark_stream: String,
    /// Postmark's stream for notifications and digests
    /// (`mail.postmark.notification_stream`), a broadcast stream the operator creates.
    #[arg(
        long,
        env = "TRIPLESPACE_MAIL_POSTMARK_NOTIFICATION_STREAM",
        default_value = "broadcast"
    )]
    mail_postmark_notification_stream: String,
    /// Report what the server uses from the catalogues (permissions, settings, log events)
    /// to this file, one `{kind} {name}` line each, for `tools/probe_report.py` (0107 §1).
    /// For test runs; off unless set.
    #[arg(long, env = "TRIPLESPACE_PROBE")]
    probe: Option<PathBuf>,
}

/// The mail transport the settings choose (0100 §5; 16 §5.7), and what the handlers are
/// told of it.
fn mail_transport(
    args: &Args,
    mode: Mode,
) -> Result<(
    Option<std::sync::Arc<dyn scatter_mail::MailTransport>>,
    triplespace_api_action::MailSettings,
)> {
    use std::sync::Arc;
    let read_secret = |path: &Option<PathBuf>, what: &str| -> Result<Option<String>> {
        path.as_ref()
            .map(|p| {
                std::fs::read_to_string(p)
                    .map(|s| s.trim().to_string())
                    .with_context(|| format!("{what} {}", p.display()))
            })
            .transpose()
    };
    let transport: Option<Arc<dyn scatter_mail::MailTransport>> = match args.mail_transport.as_str()
    {
        "none" => None,
        "log" => {
            if mode == Mode::Production {
                bail!(
                    "--mail-transport log is a development sink and is refused in production (0100 §5)"
                );
            }
            Some(Arc::new(scatter_mail::log::LogTransport::new(
                &args.mail_log_dir,
            )?))
        }
        "smtp" => {
            let url = args
                .mail_smtp_url
                .as_deref()
                .filter(|u| !u.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--mail-transport smtp needs --mail-smtp-url"))?;
            let password = read_secret(&args.mail_smtp_password_file, "--mail-smtp-password-file")?;
            Some(Arc::new(scatter_mail::smtp::SmtpTransport::new(
                url,
                password.as_deref(),
            )?))
        }
        "postmark" => {
            let token = read_secret(&args.mail_postmark_token_file, "--mail-postmark-token-file")?
                .ok_or_else(|| {
                    anyhow::anyhow!("--mail-transport postmark needs --mail-postmark-token-file")
                })?;
            Some(Arc::new(scatter_mail::postmark::PostmarkTransport::new(
                &token,
                &args.mail_postmark_stream,
                &args.mail_postmark_notification_stream,
            )?))
        }
        other => bail!("--mail-transport is none, log, smtp or postmark, not `{other}`"),
    };
    let from = args.mail_from.clone().filter(|f| !f.is_empty());
    if transport.is_some() {
        let f = from.as_deref().ok_or_else(|| {
            anyhow::anyhow!("--mail-from is required unless --mail-transport is none (0100 §5)")
        })?;
        triplespace_accounts::email::parse(f)
            .map_err(|_| anyhow::anyhow!("--mail-from `{f}` is not an email address"))?;
    }
    let settings = triplespace_api_action::MailSettings {
        transport: args.mail_transport.clone(),
        from,
        postmark_webhook_secret: read_secret(
            &args.mail_postmark_webhook_secret_file,
            "--mail-postmark-webhook-secret-file",
        )?,
    };
    Ok((transport, settings))
}

/// L1 from the settings (0119 §1; 03 §9.2). Configuration that cannot be right stops the
/// start in any mode; a deployment requirement it fails stops a `production` start and is
/// a warning in `development`; whether the Valkey answers is not checked here (03 §9.8).
///
/// implements 0119 §1
fn l1(args: &Args, mode: Mode) -> Result<triplespace_cache::L1> {
    let settings = triplespace_cache::Settings {
        url: args.cache_valkey_url.clone(),
        password_file: args.cache_valkey_password_file.clone(),
        ca_file: args.cache_valkey_ca_file.clone(),
        timeout: args.cache_valkey_timeout,
    };
    let Some(checked) = settings.check().map_err(|e| anyhow::anyhow!(e))? else {
        return Ok(triplespace_cache::L1::absent());
    };
    if let Some(first) = checked.failures.first() {
        if mode == Mode::Production {
            bail!("{first}; --mode development starts anyway");
        }
        for f in &checked.failures {
            eprintln!("warning: {f}");
        }
    }
    triplespace_cache::L1::new(&checked).map_err(|e| anyhow::anyhow!(e))
}

/// The delivery worker (16 §5.7): a pass over due rows whenever a row is staged
/// (`LISTEN ts_delivery`), when the next retry is due, and at least every minute.
async fn deliver(
    app: triplespace_api_action::App,
    database: String,
    transport: std::sync::Arc<dyn scatter_mail::MailTransport>,
) {
    use std::sync::Arc;
    let wake = Arc::new(tokio::sync::Notify::new());
    {
        // A connection of its own listens; its notifications wake the worker.
        let wake = wake.clone();
        let database = database.clone();
        tokio::spawn(async move {
            loop {
                match listen(&database, &wake).await {
                    Ok(()) => {}
                    Err(e) => eprintln!("mail: listener: {e}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }
    loop {
        let pass = match app.notify_pool().get().await {
            Ok(mut client) => {
                triplespace_notify::mail::deliver_once(&mut client, transport.as_ref())
                    .await
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        };
        let wait = match pass {
            Ok(p) if !p.idle() => continue,
            Ok(_) => match app.pool().get().await {
                Ok(client) => triplespace_notify::mail::next_due(&**client)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|t| t.duration_since(std::time::SystemTime::now()).ok())
                    .unwrap_or(DELIVERY_IDLE)
                    .min(DELIVERY_IDLE),
                Err(_) => DELIVERY_IDLE,
            },
            Err(e) => {
                eprintln!("mail: delivery: {e}");
                WORKER_IDLE
            }
        };
        tokio::select! {
            () = wake.notified() => {}
            () = tokio::time::sleep(wait.max(std::time::Duration::from_millis(100))) => {}
        }
    }
}

/// How long the delivery worker sleeps with nothing due.
const DELIVERY_IDLE: std::time::Duration = std::time::Duration::from_mins(1);

/// Holds a connection on `LISTEN ts_delivery` and notifies the worker of each message.
async fn listen(database: &str, wake: &tokio::sync::Notify) -> Result<()> {
    let (_listening, mut heard) =
        triplespace_cli::common::listen(database, triplespace_notify::mail::CHANNEL).await?;
    while heard.recv().await.is_some() {
        wake.notify_one();
    }
    Ok(())
}

/// How long an idle worker waits before looking again.
const WORKER_IDLE: std::time::Duration = std::time::Duration::from_secs(1);

/// Idle batches (16 §2.2; 0104 A14): a keyed batch that has taken no write for its
/// tenant's `batches.idle_close` is closed, looked for every minute.
async fn idle_batches(app: triplespace_api_action::App) {
    let mut every = tokio::time::interval(PROBE_EVERY);
    loop {
        every.tick().await;
        let client = match app.pool().get().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("idle batches: {e}");
                continue;
            }
        };
        let now = triplespace_api_ingest::tenant_requests::now_micros();
        if let Err(e) =
            triplespace_api_ingest::batch::close_idle(app.store(), app.pipeline(), &**client, now)
                .await
        {
            eprintln!("idle batches: {e}");
        }
    }
}

/// The services' states and versions for Special:Version and siteinfo: read now and every
/// minute, never while answering a request (0077 §4).
async fn probes(app: &triplespace_api_action::App) {
    triplespace_api_action::version::refresh(app).await;
    let app = app.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(PROBE_EVERY);
        every.tick().await;
        loop {
            every.tick().await;
            triplespace_api_action::version::refresh(&app).await;
        }
    });
}

/// The position-based asynchronous step (addressing), behind every write by about this
/// much (0013 §7).
async fn addressing(app: triplespace_api_action::App) {
    let mut every = tokio::time::interval(WORKER_IDLE);
    loop {
        every.tick().await;
        if let Err(e) = app.catch_up_async().await {
            eprintln!("asynchronous projections: {e}");
        }
    }
}

/// What a write left uncomposed (03 §6.2; 0083 A9): a write composes what it wrote when it
/// commits, so this finds work only after a request died between its two transactions or a
/// composition failed.
async fn composition(app: triplespace_api_action::App) {
    let mut every = tokio::time::interval(WORKER_IDLE);
    loop {
        every.tick().await;
        if let Err(e) = app.compose_behind().await {
            eprintln!("composition: {e}");
        }
    }
}

/// The update stream's housekeeping (02 §6.2; 03 §4.11): streams follow their tenants'
/// `updates.enabled`, and deltas past `updates.retention` are swept, the first on every
/// pass and the second on every sixtieth, which is hourly.
async fn update_streams(app: triplespace_api_action::App) {
    let mut every = tokio::time::interval(PROBE_EVERY);
    let mut pass: u32 = 0;
    loop {
        every.tick().await;
        let client = match app.pool().get().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("update stream: {e}");
                continue;
            }
        };
        if let Err(e) = triplespace_rdf::updates::reconcile(&**client).await {
            eprintln!("update stream: {e}");
        }
        if pass.is_multiple_of(60)
            && let Err(e) = triplespace_rdf::updates::sweep(&**client).await
        {
            eprintln!("update stream: retention sweep: {e}");
        }
        pass = pass.wrapping_add(1);
    }
}

/// One of the workers over the work queue (03 §6.1). Each runs a pass, then goes again at
/// once while there is work and waits when there is none; the queue's per-tenant locks share
/// the tenants between them. A consumer's failure is logged once per batch and recorded on
/// the items, which are retried a bounded number of times.
async fn worker(n: usize, app: triplespace_api_action::App) {
    loop {
        match app.work_once().await {
            Ok(ran) => {
                for f in &ran.failures {
                    eprintln!(
                        "worker {n}: {} for tenant {:?} failed on {} item(s): {}",
                        f.consumer,
                        f.tenant,
                        f.ids.len(),
                        f.error
                    );
                }
                if ran.idle() {
                    tokio::time::sleep(WORKER_IDLE).await;
                }
            }
            Err(e) => {
                eprintln!("worker {n}: {e}");
                tokio::time::sleep(WORKER_IDLE).await;
            }
        }
    }
}

/// The projections' own background work: the asynchronous steps, the housekeeping that goes
/// by the settings they hold, and the workers.
fn background(works: &mut Works, app: &triplespace_api_action::App, workers: usize) {
    works.on(app, addressing);
    works.on(app, composition);
    works.on(app, update_streams);
    works.on(app, idle_batches);
    for n in 0..workers {
        works.on(app, move |app| worker(n, app));
    }
}

/// Starts the probe (0107 §1), with the API's observers of the modules and routes served,
/// which the CLI library cannot install (0108 §1).
fn start_probe(path: &std::path::Path) -> Result<()> {
    triplespace_cli::probe::start(path)?;
    triplespace_api_action::observe_modules(triplespace_cli::probe::module);
    triplespace_api_action::observe_routes(triplespace_cli::probe::route);
    eprintln!("probe: reporting to {}", path.display());
    Ok(())
}

fn main() -> Result<()> {
    // Before the runtime starts: the `.env` file is read into the environment (23 §5.1).
    if let Some(path) = triplespace_cli::env_file::load()? {
        eprintln!("configuration from {}", path.display());
    }
    run()
}

#[tokio::main]
#[allow(clippy::too_many_lines)]
async fn run() -> Result<()> {
    let args = Args::parse();
    if let Some(path) = &args.probe {
        start_probe(path)?;
    }
    let embedded = match args.ui.as_str() {
        "embedded" => true,
        "off" => false,
        other => bail!("--ui is embedded or off, not `{other}`"),
    };
    let mode = Mode::parse(&args.mode)
        .with_context(|| format!("--mode is production or development, not `{}`", args.mode))?;
    if mode == Mode::Production && args.dev_tenant.is_some() {
        bail!("--dev-tenant is a development-mode setting (0056 §10)");
    }
    let key = triplespace_cli::common::signing_key(&args.key_file)?;
    let secret = triplespace_accounts_secret(&key);
    let client = triplespace_cli::common::connect_to_log(&args.database).await?;
    // A database behind this binary's migrations would answer every read that touches a
    // missing table with an internal error; refuse up front and name the fix.
    // One ahead of them would be read and written by code that does not know its
    // schema: refuse that too (0033 A31).
    let newer = triplespace_db::migrator()
        .unknown(&client)
        .await
        .context("migrations")?;
    if !newer.is_empty() {
        return Err(triplespace_db::MigrateError::Newer(newer).into());
    }
    let pending = triplespace_db::migrator()
        .pending(&client)
        .await
        .context("migrations")?;
    if !pending.is_empty() {
        bail!(
            "the database has not applied {}; run `triplespace migrate` first",
            pending
                .iter()
                .map(|(c, n)| format!("{c}/{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    // From the log, since the server starts whatever state the views are in: it answers 503
    // until a rebuild that emptied them has ended (0013 A133).
    let (farm, tenants) = triplespace_cli::common::registered_at(&args.database).await?;
    // Sessions and sealed secrets derive from the key, and the log is signed with it: a
    // server with another's would serve logins that hold nowhere else and sign nothing
    // (01 §4.3; 0006 A75). Development, where a copy may be tried without the instance's
    // key, starts all the same. A chain that does not verify names no current key, so the
    // server serves, and the signing worker says what is wrong with it.
    let mut signs = args.workers > 0;
    if let Ok(false) = triplespace_cli::tenant::is_current(&client, &key).await {
        let why = format!(
            "{} is not the instance's current key: --key-file or TRIPLESPACE_KEY_FILE must name \
             the file that holds it (01 §4.3)",
            args.key_file.display()
        );
        if mode == Mode::Production {
            bail!(why);
        }
        eprintln!("key: warning: {why}. Nothing is signed, and logins hold on this server only");
        signs = false;
    }
    let auth_base = auth_base(&tenants, &farm, args.auth_base.as_deref())?;
    let l1 = l1(&args, mode)?;
    if l1.configured() {
        l1.set_epoch(
            triplespace_cache::epoch::read(&client)
                .await
                .context("the cache epoch")?,
        );
    }
    drop(client);
    let (transport, mail) = mail_transport(&args, mode)?;
    let pools = pools(&args).await?;
    let app = App::new(
        pools,
        secret,
        Config {
            mode,
            trusted_proxies: args.trusted_proxies.clone(),
            dev_tenant: args.dev_tenant.clone(),
            farm,
            auth_base,
            // Clients parse a MediaWiki version out of this (Pywikibot refuses anything
            // under 1.31); the reference install this API is measured against is 1.43.9
            // (mediawiki-compat.md), so that is the version claimed.
            generator: format!(
                "MediaWiki 1.43.9 (Triplespace {})",
                env!("CARGO_PKG_VERSION")
            ),
            version: Some(VERSION_JSON),
        },
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    app.set_mail(mail);
    app.set_dumps_dir(args.dumps_dir.clone());
    app.set_s_maxage(args.cache_s_maxage);
    // Bytes whose long life at the proxy rests on a purge take it only where the proxy is
    // sent one (03 §9.6 step 3; 0127 A10).
    app.set_purges(args.purge_url.is_some());
    if l1.configured() {
        // A Valkey that does not answer does not stop the start (03 §9.8): it is said, and
        // the handle finds it once it answers.
        if l1.probe().await {
            eprintln!("cache: L1 in Valkey, epoch {}", l1.epoch());
        } else {
            eprintln!("cache: the Valkey does not answer; L1 is absent until it does (03 §9.8)");
        }
    }
    app.set_l1(l1);
    app.set_instance_key(key.clone());
    app.set_blobs(
        scatter_blob::BlobStore::filesystem(&args.blob_dir)
            .with_context(|| format!("the blob store at {}", args.blob_dir.display()))?,
    );
    if let Some(transport) = transport {
        eprintln!("mail: transport {}", transport.name());
        let notify = args.notify_database.as_ref().unwrap_or(&args.database);
        tokio::spawn(deliver(app.clone(), notify.clone(), transport));
    }
    probes(&app).await;
    // What reads the views or writes by them, which runs while they are whole (0013 A133).
    let mut works = Works::default();
    background(&mut works, &app, args.workers);
    // The signing worker (01 §4.2; 0006 A74): the log's heads and sealed segments, signed
    // with the instance key as it grows. A process that runs no workers signs nothing.
    if signs {
        let (database, farm) = (args.database.clone(), app.config().farm.clone());
        works.add(move || {
            triplespace_cli::signer::run_forever(database.clone(), key.clone(), farm.clone())
        });
    }
    // The purge queue's consumer (03 §9.6; 0056 A30): the cache in front of the instance
    // is told what a restriction, an erasure or a purge made stale.
    // The queue's consumers this server runs, by the names of their positions.
    let mut purge_consumers: Vec<String> = Vec::new();
    if let Some(url) = &args.purge_url {
        let authorization = args
            .purge_authorization_file
            .as_ref()
            .map(|p| {
                std::fs::read_to_string(p)
                    .map(|s| s.trim().to_string())
                    .with_context(|| format!("--purge-authorization-file {}", p.display()))
            })
            .transpose()?;
        let hook = triplespace_api_action::purge_hook::Hook::new(
            url,
            &args.purge_method,
            args.purge_tags_header.as_deref(),
            authorization.as_deref(),
        )
        .map_err(|e| anyhow::anyhow!(e))?;
        eprintln!("purge hook: {} requests to the configured URL", hook.method);
        purge_consumers.push(hook.url.clone());
        tokio::spawn(triplespace_api_action::purge_hook::run_forever(
            app.pool().clone(),
            hook,
        ));
    }
    // L1's consumer of the same queue (03 §9.6 step 2): the keys an erasure or a
    // restriction left behind are deleted from Valkey rather than left to their TTL.
    if app.l1().configured() {
        purge_consumers.push(triplespace_api_action::l1_purge::POSITION.to_string());
        tokio::spawn(triplespace_api_action::l1_purge::run_forever(
            app.pool().clone(),
            app.l1().clone(),
        ));
    }
    // The queue's keeping (03 §9.6; 0126 A29, A34): a row every consumer has passed is
    // deleted once it is older than `purge.keep_days`.
    tokio::spawn(triplespace_api_action::purge_keep::run_forever(
        app.pool().clone(),
        purge_consumers,
    ));
    // The erasure worker (01 §5.2; 0013 A121, A130): the tables an erasure left old row
    // versions in are vacuumed as soon as it commits, not when autovacuum next comes to
    // them. The public API's role vacuums those of `log` and `view`, and the accounts
    // service's those of `private`, which the first has no privilege on.
    tokio::spawn(triplespace_projections::vacuum::run_forever(
        app.pool().clone(),
        triplespace_projections::vacuum::PUBLIC,
    ));
    tokio::spawn(triplespace_projections::vacuum::run_forever(
        app.accounts_pool().clone(),
        triplespace_projections::vacuum::PRIVATE,
    ));
    // The job that destroys bytes (12 §5.3): a hash an erasure left with no reference is
    // deleted as soon as the erasure commits, and the sweeps of lapsed stash entries and
    // unreferenced objects run hourly.
    works.on(&app, triplespace_api_action::blob_worker::run_forever);
    // A dump that is withdrawn has its tag queued, so a proxy that keeps its files drops
    // them (09 §9.7; 0118 A28).
    works.on(&app, triplespace_api_action::dump_worker::run_forever);
    // L0 serves what can go stale only while it hears the projections' changes (03 §9.2;
    // 0014 A38).
    tokio::spawn(triplespace_api_action::l0::listen(
        app.l0().clone(),
        args.database.clone(),
    ));
    // The queued kinds, import and revert, write public partitions only: the runners
    // connect as the public API (0013 §4, A101). An adoption, which appends to accounts
    // partitions, is run by `triplespace adopt` as the owner until it joins the queue.
    job_runners(
        &mut works,
        &app,
        &args,
        &[(
            triplespace_api_ingest::jobs::Kind::Export,
            triplespace_api_rest::export_job::export_work(app.clone()),
        )],
    )?;
    tokio::spawn(works.run_while_whole(app.clone()));
    if let Some(admin) = &args.admin_listen {
        let admin_router =
            axum::Router::new().route("/healthz", axum::routing::get(|| async { "ok" }));
        let listener = tokio::net::TcpListener::bind(admin)
            .await
            .with_context(|| format!("bind {admin}"))?;
        eprintln!("admin on {admin}");
        tokio::spawn(async move {
            let _ = axum::serve(listener, admin_router).await;
        });
    }
    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("bind {}", args.listen))?;
    eprintln!(
        "triplespace-server {} on {} ({}, site {})",
        env!("CARGO_PKG_VERSION"),
        args.listen,
        args.mode,
        args.ui
    );
    let page_app = app.clone();
    let api = router_with(app, triplespace_api_rest::routes());
    #[cfg(debug_assertions)]
    let dev = match args.vite.as_deref() {
        Some(url) => {
            let dev = triplespace_ui::assets::DevServer::new(url)?;
            eprintln!("assets from the Vite dev server at {}", dev.origin());
            Some(dev)
        }
        None => None,
    };
    #[cfg(not(debug_assertions))]
    let dev = None;
    let router = if embedded {
        with_site(api, &page_app, args.skins.as_deref(), dev)
    } else {
        api
    };
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("serve")?;
    Ok(())
}

/// Resolves when the process is asked to stop: `SIGTERM`, which an orchestrator sends
/// before it removes a replica, or an interrupt from the terminal. The server then stops
/// accepting, finishes what is in flight, and exits (0057 §11; 22 §4.7).
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// The API's router with the site as its fallback, calling the API in process (0057 §1.4,
/// §2): whatever the API does not route, the site serves, except the API's own paths,
/// which the site refuses.
fn with_site(
    api: axum::Router,
    app: &triplespace_api_action::App,
    skins: Option<&std::path::Path>,
    dev: Option<triplespace_ui::assets::DevServer>,
) -> axum::Router {
    let client = Client::new(ServiceTransport::new(api.clone()));
    let site = triplespace_ui::Site::new(client)
        .with_skins_dir(skins)
        .with_dev_assets(dev);
    // A page is counted once in the `read` class and its session resolved once, for
    // every sub-request it makes (0057 §4).
    api.fallback_service(triplespace_ui::router_for(site).layer(
        axum::middleware::from_fn_with_state(app.clone(), triplespace_api_action::rate::page),
    ))
}

/// The pools of each part, from its URL (0013 §4, A99), reported as they connect.
async fn pools(args: &Args) -> Result<triplespace_db::pool::Pools> {
    let pools = triplespace_db::pool::Pools::new(
        &args.database,
        args.accounts_database.as_deref(),
        args.notify_database.as_deref(),
        args.pool,
    )
    .context("pool")?;
    report_privacy(&pools).await;
    Ok(pools)
}

/// Says, for each pool, whether its login is held to its role (0013 §4, A99): a public
/// pool that can read `private`, as the owner can, means the database does not enforce
/// the privacy of `private` and the private partitions, and the server says so.
async fn report_privacy(pools: &triplespace_db::pool::Pools) {
    use triplespace_db::grants::role;
    let parts = [
        ("public API", &pools.server, role::SERVER),
        ("accounts service", &pools.accounts, role::ACCOUNTS),
        ("notifier", &pools.notify, role::NOTIFY),
    ];
    for (part, pool, want) in parts {
        let client = match pool.get().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("database: the {part} cannot connect: {e}");
                continue;
            }
        };
        let row = client
            .query_one(
                "SELECT current_user::text, has_schema_privilege('private', 'USAGE')",
                &[],
            )
            .await;
        match row {
            Ok(r) => {
                let (user, reads_private): (String, bool) = (r.get(0), r.get(1));
                if want == role::SERVER && reads_private {
                    eprintln!(
                        "database: warning: the {part} connects as `{user}`, which can read \
                         `private`; the database does not enforce its privacy. Connect it as a \
                         login granted {want}, and the accounts service and the notifier with \
                         --accounts-database and --notify-database (0013 §4)"
                    );
                } else {
                    eprintln!("database: the {part} connects as `{user}`");
                }
            }
            Err(e) => eprintln!("database: the {part}: {e}"),
        }
    }
}

/// The job runners (0104 §4): background tasks claiming `ops.job_queue`, each with a
/// store of its own, since a job's units of work are its own transactions. Each of the
/// `n` runs imports, reverts, dumps into `dumps_dir` (A6), and adoptions and syncs of
/// dumps this process can read (A9), on the public API's login. One more runs the
/// followers alone, on the accounts login, since a follower reads its upstream password
/// from `private` (0092 §10; 0013 A103).
fn job_runners(
    works: &mut Works,
    app: &triplespace_api_action::App,
    args: &Args,
    kinds: &[(
        triplespace_api_ingest::jobs::Kind,
        std::sync::Arc<dyn triplespace_api_ingest::jobs::Work>,
    )],
) -> Result<()> {
    use triplespace_api_ingest::jobs::{Runner, run_forever};
    let mut add = |database: &str, runner: Runner| -> Result<()> {
        // Each start makes a store of its own; one is made here to say what is wrong with it
        // before the server serves.
        let made = {
            let (database, farm) = (database.to_owned(), app.config().farm.clone());
            move || triplespace_cli::common::store(&database, &farm)
        };
        made().with_context(|| runner.name.clone())?;
        works.add(move || {
            let (made, runner) = (made(), runner.clone());
            async move {
                match made {
                    Ok((store, pipeline)) => {
                        let now = triplespace_cli::common::now;
                        run_forever(store, pipeline, runner, WORKER_IDLE, now).await;
                    }
                    Err(e) => eprintln!("{}: {e:#}", runner.name),
                }
            }
        });
        Ok(())
    };
    for i in 0..args.job_runners {
        let mut runner = triplespace_cli::job_work::with_loads(
            Runner::new(format!("runner {i}")).with_dumps(&args.dumps_dir),
            &args.database,
        );
        for (kind, work) in kinds {
            runner = runner.with_work(*kind, work.clone());
        }
        add(&args.database, runner)?;
    }
    if args.job_runners > 0 {
        let accounts = args.accounts_database.as_deref().unwrap_or(&args.database);
        let runner = triplespace_cli::job_work::with_followers(
            Runner::only("runner follow"),
            accounts,
            &args.key_file,
        );
        add(accounts, runner)?;
    }
    Ok(())
}

/// How often the services are probed for Special:Version (0077 §4), in seconds.
const PROBE_SECS: u64 = 60;
const PROBE_EVERY: std::time::Duration = std::time::Duration::from_secs(PROBE_SECS);

/// This binary's build and its part of the component manifest (0077 §15), written by
/// `build.rs`.
const VERSION_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/version.json"));

fn triplespace_accounts_secret(key: &ed25519_dalek::SigningKey) -> triplespace_accounts::Secret {
    triplespace_accounts::Secret::derive(&key.to_bytes())
}

/// The auth base (0089 §1): required once there is a second tenant, and neither a tenant
/// base nor the farm base.
fn auth_base(
    tenants: &[triplespace_projections::tenants::TenantEntry],
    farm: &triplespace_projections::Farm,
    given: Option<&str>,
) -> Result<Option<String>> {
    let auth_base = given.filter(|a| !a.is_empty()).map(str::to_owned);
    match &auth_base {
        None if tenants.len() > 1 => bail!(
            "ts-auth-base-required: this instance has {} tenants and needs an auth host; set --auth-base (server.auth_base, 0089 §1)",
            tenants.len()
        ),
        Some(a) => {
            let host = triplespace_api_action::tenant::host_of(a)
                .with_context(|| format!("--auth-base `{a}` is not a URL"))?;
            let clash = |base: &str| {
                triplespace_api_action::tenant::host_of(base)
                    .is_some_and(|h| h.eq_ignore_ascii_case(&host))
            };
            if clash(&farm.base) || tenants.iter().any(|t| clash(&t.base)) {
                bail!("--auth-base `{a}` is the farm base or a tenant's base (0089 §1)");
            }
        }
        None => {}
    }
    Ok(auth_base)
}
