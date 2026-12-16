//! `triplespace-web`: the stateless web tier (0057 §1–2).
//!
//! It serves the site ([`triplespace_ui`]) from the instance's public API, which it
//! reaches over HTTP ([`triplespace_client::HttpTransport`]). It keeps nothing between
//! requests and links no store, key or API handler (`cargo xtask deps` holds it to that).
//! With the site's router (one origin, an API client) and the `read` class's page scope,
//! which claim rules 2 to 4, this implements 0057 §1 (A4). So any number of replicas can
//! stand behind the edge, which sends the API's paths to the API and the rest here
//! (`triplespace-web routes`, 0057 §3).
//!
//! ```text
//! triplespace-web --api http://api.svc:8080
//! triplespace-web routes --format caddy
//! triplespace-web record --api … --host wiki.example --out set.json /wiki/Item:Q6 …
//! ```
//!
//! `record` renders each path given through the site, as a browser at `--host` would ask
//! for it, and writes every API exchange the pages made to `--out`: a recording the
//! parity harness of the skin migration replays (`triplespace_client::replay`;
//! 0097 §16). `--cookie` records as a signed-in viewer.

#![forbid(unsafe_code)]

// The process allocator is mimalloc (0033 §2, A24): glibc's `malloc` and `free` were a
// third of a Wikidata sync's instructions (docs/testing/performance.md §8). Built without the
// default `mimalloc` feature, the binary uses the system allocator, for heap tools.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod observe;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use clap::{Parser, Subcommand};
use triplespace_client::cache::{Cached, ResponseCache};
use triplespace_client::replay::Record;
use triplespace_client::{Client, HttpTransport, Incoming};
use triplespace_ui::routes::{Format, print};

/// The Triplespace web tier.
#[derive(Debug, Parser)]
#[command(
    name = "triplespace-web",
    version,
    about,
    args_conflicts_with_subcommands = true
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    serve: Serve,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Prints the edge proxy's routing: which paths go to the API, which to the web tier.
    Routes {
        /// `caddy`, `nginx`, `haproxy`, or `json` for tools.
        #[arg(long, default_value = "caddy")]
        format: String,
    },
    /// Renders pages from a real instance and records the API exchanges they made, for
    /// the parity harness (`cargo xtask skin-parity`).
    Record {
        /// The API's base URL, as `--api`.
        #[arg(long, env = "TRIPLESPACE_WEB_API")]
        api: String,
        /// The wiki's host, as the browser would send it.
        #[arg(long)]
        host: String,
        /// Where to write the recording, a JSON list of exchanges.
        #[arg(long)]
        out: PathBuf,
        /// A `Cookie` header value, to record as a signed-in viewer.
        #[arg(long)]
        cookie: Option<String>,
        /// A file holding the forwarder key, as `--forwarder-key-file`.
        #[arg(long)]
        forwarder_key_file: Option<PathBuf>,
        /// The paths to render, `/wiki/Item:Q6`, `/w/index.php?title=…`.
        #[arg(required = true)]
        paths: Vec<String>,
    },
}

#[derive(Debug, clap::Args)]
struct Serve {
    /// The API's base URL (`web.api`): `https://…`, or plain `http://…` to a host that
    /// resolves only to internal addresses (0057 §4).
    #[arg(long, env = "TRIPLESPACE_WEB_API")]
    api: Option<String>,
    /// Where to listen (`web.listen`).
    #[arg(long, env = "TRIPLESPACE_WEB_LISTEN", default_value = "127.0.0.1:8081")]
    listen: String,
    /// A separate listener for `/healthz` and `/readyz` (`web.admin_listen`).
    #[arg(long, env = "TRIPLESPACE_WEB_ADMIN_LISTEN")]
    admin_listen: Option<String>,
    /// A file holding this tier's forwarder key, sent to the API in
    /// `Triplespace-Forwarder` (0057 §10). Read from a file so that it never appears in
    /// a process listing.
    #[arg(long, env = "TRIPLESPACE_WEB_FORWARDER_KEY_FILE")]
    forwarder_key_file: Option<PathBuf>,
    /// `production` or `development` (`web.mode`): in `production` the tier refuses to
    /// start with a setting it can see is unsafe, as the server does (0056 §10);
    /// `development` starts anyway and says what it would have refused.
    #[arg(long, env = "TRIPLESPACE_WEB_MODE", default_value = "production")]
    mode: String,
    /// `forward` or `fixed` (`web.upstream_host`, 0057 §4). `forward` sends the API the
    /// host the browser asked for. `fixed`, in `development` mode only, sends the API's
    /// own host, for an API that is not this instance's: www.wikidata.org, or a
    /// MediaWiki reference install. Such an API is sent no cookie, credential,
    /// forwarded header or forwarder key.
    #[arg(long, env = "TRIPLESPACE_WEB_UPSTREAM_HOST", default_value = "forward")]
    upstream_host: String,
    /// A base URL that serves the hashed assets in place of this binary
    /// (`web.assets_from`, 0057 §9): a store that keeps every release's files, so that a
    /// page an earlier release drew still loads them.
    #[arg(long, env = "TRIPLESPACE_WEB_ASSETS_FROM")]
    assets_from: Option<String>,
    /// `memory`, `valkey` or `off` (`web.cache`, 0057 §5): where API responses that are
    /// the same for everyone are kept. Every use revalidates with the API, except what
    /// no purge can change.
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE", default_value = "memory")]
    cache: String,
    /// The Valkey of `--cache valkey` (`web.cache.valkey_url`): `redis://host:port/db`, or
    /// `rediss://` for TLS, which a Valkey that is not at an internal address needs. The
    /// URL carries no password: that comes from a file.
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE_VALKEY_URL")]
    cache_valkey_url: Option<String>,
    /// A PEM file of the certificate authority that signed that Valkey's certificate
    /// (`web.cache.valkey_ca_file`), where it is not one the system trusts.
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE_VALKEY_CA_FILE")]
    cache_valkey_ca_file: Option<PathBuf>,
    /// A file holding that Valkey's password (`web.cache.valkey_password_file`).
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE_VALKEY_PASSWORD_FILE")]
    cache_valkey_password_file: Option<PathBuf>,
    /// How long, in seconds, a response whose `max-age` allows it is used without asking
    /// the API (`web.cache.max_ttl`): 60 at most, and by default.
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE_MAX_TTL", default_value_t = 60)]
    cache_max_ttl: u64,
    /// How long a proxy or CDN in front of the web tier keeps a public page
    /// (`web.cache.s_maxage`; 03 §10.1, 0014 A48): shorter where it cannot purge by tag,
    /// as the server's `cache.s_maxage`. 60 by default.
    #[arg(long, env = "TRIPLESPACE_WEB_CACHE_S_MAXAGE", default_value_t = triplespace_ui::pages::S_MAXAGE)]
    cache_s_maxage: u32,
    /// The least severe level logged, to standard error: `error`, `warn`, `info`,
    /// `debug` or `trace` (`web.log_level`). At `debug` each page and each call to the
    /// API is a line, with its request ID.
    #[arg(long, env = "TRIPLESPACE_WEB_LOG_LEVEL", default_value = "info")]
    log_level: String,
    /// A directory of installed skins beside the shipped ones (`web.skins`, 0097 §8).
    #[arg(long, env = "TRIPLESPACE_WEB_SKINS")]
    skins: Option<PathBuf>,
    /// A running Vite dev server (`npm run dev` in `ui/`), such as
    /// `http://localhost:5173`, to take the site's assets from in place of the built
    /// ones, so that a change under `ui/src` reaches the open page without a rebuild
    /// (`web.vite`, 0034 §8). Development only: a release build has no such option.
    #[cfg(debug_assertions)]
    #[arg(long, env = "TRIPLESPACE_WEB_VITE")]
    vite: Option<String>,
}

fn main() -> Result<()> {
    // Before the runtime starts: the `.env` file is read into the environment (23 §5.1).
    if let Some(path) = load_env_file()? {
        eprintln!("configuration from {}", path.display());
    }
    run()
}

/// Reads the `.env` file, by the rules of `triplespace_cli::env_file`, which this crate
/// may not depend on (22 §1.2 rule 6): the file `TRIPLESPACE_ENV_FILE` names, which must
/// exist, else `./.env` if there is one; never overriding a variable already set.
fn load_env_file() -> Result<Option<PathBuf>> {
    let (path, required) = match std::env::var_os("TRIPLESPACE_ENV_FILE") {
        Some(p) if !p.is_empty() => (PathBuf::from(p), true),
        _ => (PathBuf::from(".env"), false),
    };
    match dotenvy::from_path(&path) {
        Ok(()) => Ok(Some(path)),
        Err(e) if e.not_found() && !required => Ok(None),
        Err(e) if e.not_found() => Err(e).with_context(|| {
            format!(
                "TRIPLESPACE_ENV_FILE names {}, which does not exist",
                path.display()
            )
        }),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

#[tokio::main]
async fn run() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Some(Command::Routes { format }) => {
            let Some(f) = Format::parse(&format) else {
                bail!("--format is caddy, nginx, haproxy or json, not `{format}`");
            };
            print!("{}", print(f));
            Ok(())
        }
        Some(Command::Record {
            api,
            host,
            out,
            cookie,
            forwarder_key_file,
            paths,
        }) => {
            record(
                &api,
                &host,
                &out,
                cookie.as_deref(),
                forwarder_key_file.as_deref(),
                &paths,
            )
            .await
        }
        None => serve(args.serve).await,
    }
}

/// The forwarder key a file holds.
fn read_key(path: Option<&std::path::Path>) -> Result<Option<String>> {
    match path {
        Some(path) => {
            let k = std::fs::read_to_string(path)
                .with_context(|| format!("read {}", path.display()))?
                .trim()
                .to_string();
            if k.is_empty() {
                bail!("{} is empty", path.display());
            }
            Ok(Some(k))
        }
        None => Ok(None),
    }
}

/// Renders each path through the site over a recording transport and writes the
/// exchanges.
async fn record(
    api: &str,
    host: &str,
    out: &std::path::Path,
    cookie: Option<&str>,
    key_file: Option<&std::path::Path>,
    paths: &[String],
) -> Result<()> {
    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt as _;

    let transport = HttpTransport::new(api, read_key(key_file)?)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let recorder = std::sync::Arc::new(Record::new(transport));
    let client = Client::new(Shared(recorder.clone()));
    for path in paths {
        let mut req = Request::get(path).header(header::HOST, host);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        let site = triplespace_ui::Site::new(client.clone()).with_build(VERSION_JSON);
        let r = triplespace_ui::router_for(site)
            .oneshot(req.body(Body::empty()).context("request")?)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        eprintln!("{} {path}", r.status());
    }
    // One entry per distinct request: the frame asks for `siteinfo` on every page.
    let exchanges: Vec<_> = triplespace_client::replay::Replay::new(recorder.exchanges())
        .exchanges()
        .cloned()
        .collect();
    let text = serde_json::to_string_pretty(&exchanges).context("encode the recording")?;
    std::fs::write(out, text).with_context(|| format!("write {}", out.display()))?;
    eprintln!("{} exchanges written to {}", exchanges.len(), out.display());
    Ok(())
}

/// A transport shared with the recorder, so that the exchanges can be read after the
/// client is done with it.
struct Shared<T>(std::sync::Arc<Record<T>>);

impl<T: triplespace_client::Transport> triplespace_client::Transport for Shared<T> {
    fn send(
        &self,
        request: triplespace_client::ApiRequest,
    ) -> triplespace_client::transport::BoxFuture<
        '_,
        Result<triplespace_client::ApiResponse, triplespace_client::ClientError>,
    > {
        self.0.send(request)
    }

    fn embedded(&self) -> bool {
        self.0.embedded()
    }

    fn forwarder_key(&self) -> Option<&str> {
        self.0.forwarder_key()
    }

    fn fixed_host(&self) -> bool {
        self.0.fixed_host()
    }
}

/// `web.cache` (0057 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheChoice {
    Off,
    Memory,
    Valkey,
}

/// `web.mode` (0057 §2), as `server.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Production,
    Development,
}

/// What the settings come to once checked: the mode, whether the API is sent its own
/// host, and what `development` let through that `production` refuses.
#[derive(Debug, PartialEq, Eq)]
struct Checked {
    #[cfg_attr(not(test), allow(dead_code))]
    mode: Mode,
    fixed_host: bool,
    cache: CacheChoice,
    level: tracing::Level,
    warnings: Vec<String>,
}

/// Whether two listen addresses name one listener: the same port, at the same address
/// or with either of them every address. Names are resolved, so `localhost:8081` is
/// `127.0.0.1:8081`; an address that does not resolve is compared as written.
fn same_listener(a: &str, b: &str) -> bool {
    use std::net::ToSocketAddrs as _;
    let (Ok(a_addrs), Ok(b_addrs)) = (a.to_socket_addrs(), b.to_socket_addrs()) else {
        return a == b;
    };
    let b_addrs: Vec<_> = b_addrs.collect();
    a_addrs.into_iter().any(|x| {
        b_addrs.iter().any(|y| {
            x.port() == y.port()
                && (x.ip() == y.ip() || x.ip().is_unspecified() || y.ip().is_unspecified())
        })
    })
}

/// `web.log_level`: one of five levels.
fn log_level(name: &str) -> Result<tracing::Level> {
    name.parse()
        .map_err(|_| anyhow::anyhow!("--log-level is error, warn, info, debug or trace"))
}

/// Checks the settings against the mode (0056 §10 lines 9 and 11). With the settings
/// read above and the site embedded by `triplespace-server`, this implements 0057 §2 (A21):
/// `web.upstream_host = fixed` is a development setting; health and metrics are never on
/// the public listener; a secret's file is readable by its owner alone. `production`
/// refuses the first failure; `development` starts and reports each.
fn check(args: &Serve) -> Result<Checked> {
    let mode = match args.mode.as_str() {
        "production" => Mode::Production,
        "development" => Mode::Development,
        other => bail!("--mode is production or development, not `{other}`"),
    };
    let fixed_host = match args.upstream_host.as_str() {
        "forward" => false,
        "fixed" if mode == Mode::Development => true,
        "fixed" => bail!("--upstream-host fixed is a development-mode setting (0057 §4)"),
        other => bail!("--upstream-host is forward or fixed, not `{other}`"),
    };
    let cache = match args.cache.as_str() {
        "off" => CacheChoice::Off,
        "memory" => CacheChoice::Memory,
        "valkey"
            if args
                .cache_valkey_url
                .as_deref()
                .is_some_and(|u| !u.is_empty()) =>
        {
            CacheChoice::Valkey
        }
        "valkey" => bail!("--cache valkey needs --cache-valkey-url"),
        other => bail!("--cache is memory, valkey or off, not `{other}`"),
    };
    let ceiling = triplespace_client::cache::MAX_TTL.as_secs();
    if args.cache_max_ttl > ceiling {
        bail!(
            "--cache-max-ttl is {} seconds at most, not {} (0057 §5)",
            ceiling,
            args.cache_max_ttl
        );
    }
    let level = log_level(&args.log_level)?;
    let mut failures = Vec::new();
    if cache == CacheChoice::Valkey {
        let url = args.cache_valkey_url.as_deref().unwrap_or_default();
        let tls = url.starts_with("rediss://");
        if args.cache_valkey_ca_file.is_some() && !tls {
            bail!("--cache-valkey-ca-file is for a rediss:// --cache-valkey-url");
        }
        let internal = valkey_is_internal(url);
        if valkey_url_has_password(url) {
            failures.push(
                "--cache-valkey-url carries a password: secrets come from files \
                 (--cache-valkey-password-file; 0033 §12)"
                    .to_string(),
            );
        }
        if let Some(path) = &args.cache_valkey_password_file {
            if readable_by_others(path) {
                failures.push(format!(
                    "{} is readable by others than its owner (0056 §10)",
                    path.display()
                ));
            }
        } else if !internal {
            failures.push(
                "--cache-valkey-url names a Valkey that is neither at an internal address nor \
                 given a password (--cache-valkey-password-file; 0056 §10)"
                    .to_string(),
            );
        }
        if !internal && !tls {
            failures.push(
                "--cache-valkey-url names a Valkey that is neither at an internal address nor \
                 reached over TLS (rediss://; 0056 §10)"
                    .to_string(),
            );
        }
    }
    let admin = args.admin_listen.as_deref();
    if admin.is_some_and(|admin| same_listener(admin, &args.listen)) {
        failures.push(format!(
            "--admin-listen is the public listener {}: health and metrics are served apart from it (0056 §10)",
            args.listen
        ));
    }
    if let Some(path) = &args.forwarder_key_file
        && readable_by_others(path)
    {
        failures.push(format!(
            "{} is readable by others than its owner (0056 §10)",
            path.display()
        ));
    }
    if mode == Mode::Production
        && let Some(first) = failures.first()
    {
        bail!("{first}; --mode development starts anyway");
    }
    Ok(Checked {
        mode,
        fixed_host,
        cache,
        level,
        warnings: failures,
    })
}

/// Whether a Valkey URL carries a password of its own, which belongs in a file (0033 §12).
fn valkey_url_has_password(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    authority
        .rsplit_once('@')
        .and_then(|(userinfo, _)| userinfo.split_once(':'))
        .is_some_and(|(_, p)| !p.is_empty())
}

/// Whether a Valkey URL names an internal address (0056 §10 line 3): a literal loopback,
/// private or link-local address, or `localhost`. A name is not resolved here: a Valkey
/// reached by name is given a password and TLS.
fn valkey_is_internal(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(triplespace_client::transport::is_internal)
}

/// Whether a file's mode lets its group or anyone else read it.
fn readable_by_others(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o044 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[allow(clippy::too_many_lines)]
async fn serve(args: Serve) -> Result<()> {
    let Some(api) = args.api.clone() else {
        bail!("--api (or TRIPLESPACE_WEB_API) names the API's base URL");
    };
    let checked = check(&args)?;
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(checked.level)
        .init();
    let recorder = observe::recorder()?;
    let metrics = recorder.handle();
    metrics::set_global_recorder(recorder)
        .map_err(|e| anyhow::anyhow!("install the metrics recorder: {e}"))?;
    for w in &checked.warnings {
        eprintln!("warning: {w}");
    }
    let key = read_key(args.forwarder_key_file.as_deref())?;
    let mut transport = HttpTransport::new(&api, key)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if checked.fixed_host {
        transport = transport.with_fixed_host();
        eprintln!(
            "the API is sent its own host, not the browser's (--upstream-host fixed): \
             no cookie, credential or forwarded header reaches it"
        );
    }
    let assets_from = args
        .assets_from
        .as_deref()
        .filter(|a| !a.is_empty())
        .map(triplespace_ui::assets::AssetBase::new)
        .transpose()?;
    let max_ttl = std::time::Duration::from_secs(args.cache_max_ttl);
    let cache = match checked.cache {
        CacheChoice::Off => None,
        CacheChoice::Memory => Some(ResponseCache::memory(max_ttl)),
        CacheChoice::Valkey => {
            let password = read_key(args.cache_valkey_password_file.as_deref())?;
            let url = args.cache_valkey_url.as_deref().unwrap_or_default();
            let ca = args
                .cache_valkey_ca_file
                .as_deref()
                .map(|p| std::fs::read(p).with_context(|| format!("read {}", p.display())))
                .transpose()?;
            Some(
                ResponseCache::valkey(url, password.as_deref(), ca.as_deref(), max_ttl)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
            )
        }
    };
    // An API that is not the instance's is not asked to keep the cache's rules.
    let cache = cache.filter(|_| !checked.fixed_host);
    let client = match &cache {
        Some(c) => {
            eprintln!("response cache: {}", c.backend_name());
            // The cache in front, so that a span and a count are a call the API got.
            Client::new(Cached::new(observe::Observed(transport), c.clone()))
        }
        None => Client::new(observe::Observed(transport)),
    };
    if let Some(admin) = &args.admin_listen {
        let client = client.clone();
        let cache_stats = cache.as_ref().map(ResponseCache::stats);
        let admin_router = axum::Router::new()
            .route("/healthz", axum::routing::get(|| async { "ok" }))
            .route(
                "/metrics",
                axum::routing::get(move || {
                    let text = observe::render(&metrics, cache_stats.as_deref());
                    async move {
                        (
                            [(
                                axum::http::header::CONTENT_TYPE,
                                "text/plain; version=0.0.4; charset=utf-8",
                            )],
                            text,
                        )
                    }
                }),
            )
            .route(
                "/readyz",
                axum::routing::get({
                    let last = Readiness::default();
                    move || {
                        let client = client.clone();
                        let last = last.clone();
                        async move { ready(&client, &last).await }
                    }
                }),
            );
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
        "triplespace-web {} on {} ({}), API at {api}",
        env!("CARGO_PKG_VERSION"),
        args.listen,
        args.mode
    );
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
    let site = triplespace_ui::Site::new(client)
        .with_build(VERSION_JSON)
        .with_skins_dir(args.skins.as_deref())
        .with_assets_from(assets_from)
        .with_dev_assets(dev);
    axum::serve(
        listener,
        with_s_maxage(triplespace_ui::router_for(site), args.cache_s_maxage)
            .layer(axum::middleware::from_fn(observe::page))
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("serve")?;
    Ok(())
}

/// The site's router with `web.cache.s_maxage` in every public page's `Cache-Control` in
/// place of the default (03 §10.1; 0014 A48), as the server's `cache.s_maxage` is in its
/// answers and its embedded site's pages. A page with another `s-maxage`, or none, keeps
/// what it said.
fn with_s_maxage(router: axum::Router, s_maxage: u32) -> axum::Router {
    if s_maxage == triplespace_ui::pages::S_MAXAGE {
        return router;
    }
    router.layer(axum::middleware::map_response(
        move |mut r: axum::response::Response| async move {
            let header = axum::http::header::CACHE_CONTROL;
            if let Some(v) = r
                .headers()
                .get(&header)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| triplespace_ui::pages::with_s_maxage(v, s_maxage))
                .and_then(|v| axum::http::HeaderValue::from_str(&v).ok())
            {
                r.headers_mut().insert(header, v);
            }
            r
        },
    ))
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

/// The header the API's `/healthz` reports its `api_version` in, which needs no tenant's
/// host to ask (0057 §9).
const API_VERSION_HEADER: &str = "triplespace-api-version";

/// Why the tier is not ready, or `None` when it is (0057 §9; 0097 §5): the API answers
/// its health check, and reports an `api_version` of the major this tier was built
/// against, at its minor or above. An API that is not the instance's
/// (`web.upstream_host = fixed`) has no version to check: it is ready when it answers.
fn not_ready(
    status: StatusCode,
    reported: Option<&str>,
    built: triplespace_client::version::ApiVersion,
    fixed_host: bool,
) -> Option<String> {
    if fixed_host {
        return status
            .is_server_error()
            .then(|| format!("the API answered {status}"));
    }
    if status != StatusCode::OK {
        return Some(format!("the API answered {status}"));
    }
    let Some(reported) = reported else {
        return Some(format!(
            "the API does not report its api_version: it is older than this web tier, \
             which was built against {built}"
        ));
    };
    let Some(api) = triplespace_client::version::ApiVersion::parse(reported) else {
        return Some(format!(
            "the API reports the api_version `{reported}`, which is not one"
        ));
    };
    if api.major != built.major {
        return Some(format!(
            "the API's api_version is {api}; this web tier was built against {built}, \
             another major"
        ));
    }
    if api.minor < built.minor {
        return Some(format!(
            "the API's api_version is {api}, older than the {built} this web tier was \
             built against"
        ));
    }
    None
}

/// How long an answer of `/readyz` stands before the API is asked again (0057 §11):
/// a probe every second from each of several load balancers is one question to the API
/// every few seconds.
const READY_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// The last readiness check: when, and why the tier was not ready, if it was not.
type Readiness = std::sync::Arc<tokio::sync::Mutex<Option<(std::time::Instant, Option<String>)>>>;

/// `/readyz`: `200 ok`, or `503` with the reason ([`not_ready`]). The API is asked at
/// most once in [`READY_FOR`]; the probes in between get the last answer.
async fn ready(client: &Client, last: &Readiness) -> axum::response::Response {
    let mut last = last.lock().await;
    let why = match &*last {
        Some((at, why)) if at.elapsed() < READY_FOR => why.clone(),
        _ => {
            let why = match client.get(&Incoming::default(), "/healthz").await {
                Ok(r) => not_ready(
                    r.status,
                    r.headers
                        .get(API_VERSION_HEADER)
                        .and_then(|v| v.to_str().ok()),
                    triplespace_ui::MIN_API_VERSION,
                    client.transport().fixed_host(),
                ),
                Err(e) => Some(e.to_string()),
            };
            *last = Some((std::time::Instant::now(), why.clone()));
            why
        }
    };
    match why {
        None => "ok\n".into_response(),
        Some(why) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("not ready: {why}\n"),
        )
            .into_response(),
    }
}

const VERSION_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/version.json"));

#[cfg(test)]
mod tests {
    use super::*;

    fn serve_args(extra: &[&str]) -> Serve {
        let mut argv = vec!["triplespace-web", "--api", "http://127.0.0.1:1"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv)
            .expect("the arguments parse")
            .serve
    }

    // 03 §10.1; 0014 A48: `web.cache.s_maxage` replaces a public page's default
    // `s-maxage`, and a page that is not public keeps what it said.
    #[tokio::test]
    async fn the_web_tier_sets_its_pages_s_maxage() {
        use tower::ServiceExt as _;
        assert_eq!(serve_args(&[]).cache_s_maxage, 60);
        let args = serve_args(&["--cache-s-maxage", "10"]);
        let page = |public: bool| async move {
            let mut h = axum::http::HeaderMap::new();
            let input = triplespace_client::CacheInfo {
                public,
                ..Default::default()
            };
            triplespace_ui::pages::caching(&mut h, None, &[input]);
            (h, "page")
        };
        let router = axum::Router::new()
            .route("/public", axum::routing::get(move || page(true)))
            .route("/private", axum::routing::get(move || page(false)));
        let cc = |router: axum::Router, path: &'static str| async move {
            let r = router
                .oneshot(
                    axum::http::Request::get(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            r.headers()[axum::http::header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .to_string()
        };
        let set = with_s_maxage(router.clone(), args.cache_s_maxage);
        assert_eq!(
            cc(set.clone(), "/public").await,
            "public, max-age=0, s-maxage=10, stale-while-revalidate=50"
        );
        assert_eq!(cc(set, "/private").await, "private, no-cache");
        assert_eq!(
            cc(with_s_maxage(router, 60), "/public").await,
            "public, max-age=0, s-maxage=60, stale-while-revalidate=300"
        );
    }

    // 0057 §2: `web.mode` is `production` or `development`, as `server.mode`.
    #[test]
    fn the_mode_is_production_unless_development_is_asked_for() {
        assert_eq!(check(&serve_args(&[])).unwrap().mode, Mode::Production);
        let dev = check(&serve_args(&["--mode", "development"])).unwrap();
        assert_eq!(dev.mode, Mode::Development);
        assert!(dev.warnings.is_empty());
        assert!(check(&serve_args(&["--mode", "staging"])).is_err());
    }

    // 0057 §4: `web.upstream_host = fixed` in `development` mode only.
    #[test]
    fn a_fixed_upstream_host_is_a_development_setting() {
        assert!(!check(&serve_args(&[])).unwrap().fixed_host);
        let e = check(&serve_args(&["--upstream-host", "fixed"])).unwrap_err();
        assert!(e.to_string().contains("development-mode"), "{e}");
        let dev = check(&serve_args(&[
            "--mode",
            "development",
            "--upstream-host",
            "fixed",
        ]))
        .unwrap();
        assert!(dev.fixed_host);
        assert!(check(&serve_args(&["--upstream-host", "browser"])).is_err());
    }

    // 0056 §10 lines 9 and 11, for the web tier: refused in production, reported in
    // development.
    #[test]
    fn production_refuses_what_development_reports() {
        let same = [
            "--listen",
            "127.0.0.1:8081",
            "--admin-listen",
            "127.0.0.1:8081",
        ];
        assert!(check(&serve_args(&same)).is_err());
        // The same listener under another spelling: a name, or every address.
        for admin in ["localhost:8081", "0.0.0.0:8081"] {
            let also = ["--listen", "127.0.0.1:8081", "--admin-listen", admin];
            assert!(check(&serve_args(&also)).is_err(), "{admin}");
        }
        let apart = [
            "--listen",
            "127.0.0.1:8081",
            "--admin-listen",
            "127.0.0.1:8082",
        ];
        assert!(check(&serve_args(&apart)).is_ok());
        let mut dev = same.to_vec();
        dev.extend(["--mode", "development"]);
        assert_eq!(check(&serve_args(&dev)).unwrap().warnings.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let path = std::env::temp_dir().join(format!("ts-web-key-{}", std::process::id()));
            std::fs::write(&path, "k1.secret\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let p = path.to_str().unwrap();
            assert!(check(&serve_args(&["--forwarder-key-file", p])).is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(check(&serve_args(&["--forwarder-key-file", p])).is_ok());
            let _ = std::fs::remove_file(&path);
        }
    }

    // 0057 §2: `web.log_level` is one of five levels, `info` unless it is set.
    #[test]
    fn the_log_level_is_read() {
        assert_eq!(check(&serve_args(&[])).unwrap().level, tracing::Level::INFO);
        for (name, level) in [
            ("error", tracing::Level::ERROR),
            ("warn", tracing::Level::WARN),
            ("debug", tracing::Level::DEBUG),
            ("trace", tracing::Level::TRACE),
        ] {
            let c = check(&serve_args(&["--log-level", name])).unwrap();
            assert_eq!(c.level, level);
        }
        let e = check(&serve_args(&["--log-level", "loud"])).unwrap_err();
        assert!(e.to_string().contains("--log-level"), "{e}");
    }

    // 0057 §5: `web.cache` is `memory` (the default), `valkey` or `off`; the Valkey is
    // named, and held to 0056 §10 line 3; `web.cache.max_ttl` is 60 seconds at most.
    #[test]
    fn the_cache_settings_are_read_and_checked() {
        assert_eq!(check(&serve_args(&[])).unwrap().cache, CacheChoice::Memory);
        assert_eq!(
            check(&serve_args(&["--cache", "off"])).unwrap().cache,
            CacheChoice::Off
        );
        assert!(check(&serve_args(&["--cache", "disk"])).is_err());
        assert!(check(&serve_args(&["--cache", "valkey"])).is_err());
        let local = [
            "--cache",
            "valkey",
            "--cache-valkey-url",
            "redis://10.0.0.5:6379/2",
        ];
        assert_eq!(
            check(&serve_args(&local)).unwrap().cache,
            CacheChoice::Valkey
        );
        // A Valkey on a public address, or reached by name, is given a password and TLS.
        for host in ["203.0.113.9:6379", "cache.example:6379"] {
            let plain = format!("redis://{host}");
            let open = ["--cache", "valkey", "--cache-valkey-url", plain.as_str()];
            let e = check(&serve_args(&open)).unwrap_err();
            assert!(e.to_string().contains("password"), "{e}");
            let mut dev = open.to_vec();
            dev.extend(["--mode", "development"]);
            assert_eq!(check(&serve_args(&dev)).unwrap().warnings.len(), 2);
            // Over TLS, the password is all it lacks.
            let tls = format!("rediss://{host}");
            let mut dev = vec!["--cache", "valkey", "--cache-valkey-url", tls.as_str()];
            dev.extend(["--mode", "development"]);
            let w = check(&serve_args(&dev)).unwrap().warnings;
            assert_eq!(w.len(), 1, "{w:?}");
            assert!(w[0].contains("password"), "{w:?}");
        }
        // With a password file, plain text to a public address is still refused.
        let path = std::env::temp_dir().join(format!("ts-web-valkey-{}", std::process::id()));
        std::fs::write(&path, "secret").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let file = path.to_str().unwrap();
        let with = |url: &'static str| {
            check(&serve_args(&[
                "--cache",
                "valkey",
                "--cache-valkey-url",
                url,
                "--cache-valkey-password-file",
                file,
            ]))
        };
        let e = with("redis://cache.example:6379").unwrap_err();
        assert!(e.to_string().contains("TLS"), "{e}");
        assert!(with("rediss://cache.example:6379").is_ok());
        let _ = std::fs::remove_file(&path);
        // A password in the URL is on the command line, where no secret belongs.
        let e = check(&serve_args(&[
            "--cache",
            "valkey",
            "--cache-valkey-url",
            "redis://:secret@10.0.0.5:6379",
        ]))
        .unwrap_err();
        assert!(e.to_string().contains("secrets come from files"), "{e}");
        // A CA file is for a TLS URL.
        assert!(
            check(&serve_args(&[
                "--cache",
                "valkey",
                "--cache-valkey-url",
                "redis://10.0.0.5:6379",
                "--cache-valkey-ca-file",
                "/nonexistent",
            ]))
            .is_err()
        );
        assert!(valkey_is_internal("redis://localhost"));
        assert!(valkey_is_internal("rediss://[::1]:6379/0"));
        assert!(!valkey_is_internal("redis://:secret@cache.example:6379"));
        assert!(valkey_url_has_password(
            "redis://:secret@cache.example:6379"
        ));
        assert!(!valkey_url_has_password("redis://user@cache.example:6379"));
        assert!(check(&serve_args(&["--cache-max-ttl", "30"])).is_ok());
        assert!(check(&serve_args(&["--cache-max-ttl", "0"])).is_ok());
        let e = check(&serve_args(&["--cache-max-ttl", "61"])).unwrap_err();
        assert!(e.to_string().contains("60 seconds at most"), "{e}");
    }

    // 0057 §9; 0097 §5: not ready unless the API's major is the one the tier was built
    // against and its minor at least that, and the reason is said.
    #[test]
    fn readiness_follows_the_apis_version() {
        use triplespace_client::version::ApiVersion;
        let built = ApiVersion::new(0, 7, 0);
        let ok = StatusCode::OK;
        assert_eq!(not_ready(ok, Some("0.7.0"), built, false), None);
        assert_eq!(not_ready(ok, Some("0.9.3"), built, false), None);
        let older = not_ready(ok, Some("0.6.0"), built, false).unwrap();
        assert!(
            older.contains("0.6.0") && older.contains("older than the 0.7.0"),
            "{older}"
        );
        let major = not_ready(ok, Some("1.0.0"), built, false).unwrap();
        assert!(major.contains("another major"), "{major}");
        let silent = not_ready(ok, None, built, false).unwrap();
        assert!(
            silent.contains("does not report its api_version"),
            "{silent}"
        );
        assert!(not_ready(ok, Some("seven"), built, false).is_some());
        let down = not_ready(StatusCode::BAD_GATEWAY, Some("0.7.0"), built, false).unwrap();
        assert!(down.contains("502"), "{down}");
        // An API that is not the instance's has no version: ready when it answers.
        assert_eq!(not_ready(StatusCode::NOT_FOUND, None, built, true), None);
        assert!(not_ready(StatusCode::BAD_GATEWAY, None, built, true).is_some());
    }
}
