//! Connection pools (0033 §4): `deadpool-postgres` over `tokio-postgres`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio_postgres::config::SslMode;
use tokio_postgres::{CancelToken, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

/// Why a pool could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PoolError {
    /// The URL does not parse as a connection string.
    #[error("database URL: {0}")]
    Url(#[from] tokio_postgres::Error),
    /// The URL asks for TLS and the TLS client could not be configured.
    #[error("TLS: {0}")]
    Tls(#[from] rustls::Error),
    /// The pool refused its configuration.
    #[error("pool: {0}")]
    Build(String),
}

/// The connection string `url`, with the program's name for its connections where it gives
/// none (`application_name`): `triplespace-server`, or `triplespace` and the command. Postgres
/// shows it beside every connection, and what waits for one names it by that
/// ([`crate::migrate`]; 0013 A142).
///
/// # Errors
///
/// It does not parse.
pub fn config(url: &str) -> Result<tokio_postgres::Config, tokio_postgres::Error> {
    let mut config: tokio_postgres::Config = url.parse()?;
    if config.get_application_name().is_none() {
        config.application_name(name_of(std::env::args_os().take(2)));
    }
    Ok(config)
}

/// The name a program gives its connections, from how it was called: its own, and its first
/// argument where that is a command and not an option or a value.
fn name_of(mut called: impl Iterator<Item = std::ffi::OsString>) -> String {
    let program = called.next().unwrap_or_default();
    let program = std::path::Path::new(&program)
        .file_stem()
        .map_or_else(|| "triplespace".into(), |n| n.to_string_lossy());
    let command = called.next().and_then(|a| a.into_string().ok());
    let command = command.filter(|a| {
        a.starts_with(|c: char| c.is_ascii_lowercase())
            && a.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    });
    command.map_or_else(|| program.to_string(), |c| format!("{program} {c}"))
}

/// Whether connections to `config` go over TLS (0033 A25): when its `sslmode` is `require`.
/// `disable` and `prefer`, `tokio-postgres`'s default, connect in plaintext as before, so a
/// local server, or one behind a TLS-terminating proxy, is unaffected.
#[must_use]
pub fn wants_tls(config: &tokio_postgres::Config) -> bool {
    matches!(config.get_ssl_mode(), SslMode::Require)
}

/// The TLS connector for a connection whose URL says `sslmode=require` (0033 A25): rustls on
/// the aws-lc-rs provider (0033 §6), the server's certificate checked against the platform's
/// roots by `rustls-platform-verifier`, as the web tier's HTTP client checks the API's.
/// A managed Postgres that requires TLS (Neon, RDS, Supabase) is reached directly.
pub fn tls() -> Result<MakeRustlsConnect, rustls::Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

/// How long a request waits for a connection before failing: a pool that has run out
/// answers with errors rather than holding every request that asks.
pub const WAIT: Duration = Duration::from_secs(30);

/// A pool of at most `size` connections to `url`, each verified with a fast check when
/// recycled; over TLS when the URL says `sslmode=require` ([`wants_tls`]). A caller waits
/// at most [`WAIT`] for a connection.
pub fn pool(url: &str, size: usize) -> Result<Pool, PoolError> {
    let config = config(url)?;
    let manager_config = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let manager = if wants_tls(&config) {
        Manager::from_config(config, tls()?, manager_config)
    } else {
        Manager::from_config(config, NoTls, manager_config)
    };
    Pool::builder(manager)
        .max_size(size)
        .wait_timeout(Some(WAIT))
        .runtime(deadpool_postgres::Runtime::Tokio1)
        .build()
        .map_err(|e| PoolError::Build(e.to_string()))
}

/// How a cancel request reaches the server pool's Postgres (0014 A32): over TLS exactly
/// when its connections are ([`wants_tls`]), since a cancel request is a connection of
/// its own and `tokio-postgres` refuses a plaintext one where the URL requires TLS.
#[derive(Clone)]
pub struct Canceller {
    tls: Option<MakeRustlsConnect>,
}

impl Canceller {
    /// Cancel requests in plaintext: a pool whose URL does not require TLS.
    #[must_use]
    pub fn plain() -> Self {
        Self { tls: None }
    }

    /// Cancel requests as the connections to `url` are made.
    pub fn for_url(url: &str) -> Result<Self, PoolError> {
        let config: tokio_postgres::Config = url.parse()?;
        Ok(Self {
            tls: if wants_tls(&config) {
                Some(tls()?)
            } else {
                None
            },
        })
    }

    /// Asks Postgres to cancel whatever the connection `token` came from is running.
    ///
    /// # Errors
    ///
    /// The cancel request's, when it cannot be delivered.
    pub async fn cancel(&self, token: &CancelToken) -> Result<(), tokio_postgres::Error> {
        match &self.tls {
            Some(tls) => token.cancel_query(tls.clone()).await,
            None => token.cancel_query(NoTls).await,
        }
    }
}

/// A [`bounded`] run that reached its limit; its query has been cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedOut(pub Duration);

/// Cancels the query in flight on a connection when dropped armed (0014 A32).
struct CancelOnDrop {
    token: Option<CancelToken>,
    canceller: Canceller,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let Some(token) = self.token.take() else {
            return;
        };
        let canceller = self.canceller.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = canceller.cancel(&token).await;
            });
        }
    }
}

/// Runs `work`, whose queries go to `client`, for at most `limit` (0014 A32). Dropping
/// `work` does not stop a query Postgres is running: a search whose caller has gone, or
/// that has run too long, would hold its connection and a backend until it ended. So if
/// `work` has not finished when the limit passes, or when this future is itself dropped
/// (the request was), a cancel request is sent for `client`'s connection, and the query
/// in flight on it ends with an error that nobody reads. When `work` finishes, nothing is
/// sent.
///
/// `work` must have a query in flight whenever it waits, as a sequence of queries does:
/// a cancel that arrives when the connection is idle is ignored by Postgres, but one sent
/// as the query in flight finishes could reach the next query on that connection.
///
/// # Errors
///
/// [`TimedOut`] when `limit` passed first.
pub async fn bounded<F: Future>(
    client: &tokio_postgres::Client,
    canceller: &Canceller,
    limit: Duration,
    work: F,
) -> Result<F::Output, TimedOut> {
    let mut guard = CancelOnDrop {
        token: Some(client.cancel_token()),
        canceller: canceller.clone(),
    };
    let out = tokio::time::timeout(limit, work).await;
    if out.is_ok() {
        guard.token = None;
    }
    out.map_err(|_| TimedOut(limit))
}

/// The server's pools, one for each of the roles its parts connect as (0013 §4, A99): the
/// public API and the write path as `ts_server`, the accounts service as `ts_accounts`, the
/// notifier as `ts_notify`. Each comes from its own URL, naming a login the deployment
/// has granted that role, so that the public API's connections cannot read `private`.
///
/// [`Pools::shared`] puts one pool in every place: the single-URL deployment, connecting
/// as the owner, which the database does not hold to the roles' grants. The server says
/// so when it starts.
#[derive(Clone)]
pub struct Pools {
    /// The public API, the site's reads and the write path: `ts_server`.
    pub server: Pool,
    /// The accounts service: credentials, sessions, preferences, the watch set: `ts_accounts`.
    pub accounts: Pool,
    /// The notifier: addressing and delivery: `ts_notify`.
    pub notify: Pool,
    /// Cancel requests for the server pool's connections ([`bounded`]).
    pub cancel: Canceller,
}

impl Pools {
    /// One pool for every part, with cancel requests in plaintext: a pool whose URL
    /// requires TLS is given its [`Canceller`] by [`Pools::new`].
    #[must_use]
    pub fn shared(pool: Pool) -> Self {
        Self {
            server: pool.clone(),
            accounts: pool.clone(),
            notify: pool,
            cancel: Canceller::plain(),
        }
    }

    /// A pool of `size` for each URL; a part without a URL of its own shares the server's.
    pub fn new(
        server: &str,
        accounts: Option<&str>,
        notify: Option<&str>,
        size: usize,
    ) -> Result<Self, PoolError> {
        let cancel = Canceller::for_url(server)?;
        let server = pool(server, size)?;
        let own = |url: Option<&str>| -> Result<Pool, PoolError> {
            match url {
                Some(url) => pool(url, size),
                None => Ok(server.clone()),
            }
        };
        Ok(Self {
            accounts: own(accounts)?,
            notify: own(notify)?,
            server,
            cancel,
        })
    }
}

impl From<Pool> for Pools {
    fn from(pool: Pool) -> Self {
        Self::shared(pool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0033 A25: only `sslmode=require` selects TLS; the default stays plaintext.
    #[test]
    fn tls_only_when_required() {
        let parse = |url: &str| url.parse::<tokio_postgres::Config>().expect("url");
        assert!(!wants_tls(&parse("postgres://u@localhost/db")));
        assert!(!wants_tls(&parse(
            "postgres://u@localhost/db?sslmode=disable"
        )));
        assert!(!wants_tls(&parse(
            "postgres://u@localhost/db?sslmode=prefer"
        )));
        assert!(wants_tls(&parse(
            "postgres://u@db.example/db?sslmode=require"
        )));
    }

    // 03 §1.4; 0013 A142: what waits for a connection can say whose it is.
    #[test]
    fn a_connection_says_whose_it_is() {
        let named = |url: &str| {
            config(url)
                .unwrap()
                .get_application_name()
                .map(str::to_owned)
        };
        let given = named("postgresql://h/db?application_name=mine");
        assert_eq!(given.as_deref(), Some("mine"));
        assert!(named("postgresql://h/db").is_some_and(|n| n.starts_with("triplespace")));
        let name = |called: &[&str]| name_of(called.iter().map(std::ffi::OsString::from));
        assert_eq!(
            name(&["/opt/bin/triplespace", "provision", "--once"]),
            "triplespace provision"
        );
        assert_eq!(
            name(&["triplespace-server", "--config", "x"]),
            "triplespace-server"
        );
        assert_eq!(
            name(&["triplespace", "postgresql://u:p@h/db"]),
            "triplespace"
        );
        assert_eq!(name(&[]), "triplespace");
    }

    // 0033 A25: the connector builds with the aws-lc-rs provider and the platform verifier.
    #[test]
    fn tls_connector_builds() {
        tls().expect("TLS client config");
    }

    // 0033 A25: a pool for a `require` URL builds without connecting.
    #[test]
    fn pool_builds_for_require() {
        pool("postgres://u@db.example/db?sslmode=require", 2).expect("pool");
    }
}
