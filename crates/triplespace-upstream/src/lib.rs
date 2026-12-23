//! The live upstream client (22 §2.1). What is here so far is what a follower needs
//! (0092 §1, §10): one MediaWiki API client per followed wiki that sends one request at a
//! time, identifies itself, asks for `maxlag`, honours `Retry-After`, and optionally logs
//! in with a bot password for the higher limits. A read the wiki refuses for the lag of a
//! service beside its database (Wikidata's query service) is sent again without `maxlag`,
//! one request each wait the wiki asks for, once the wiki has said that its database is not
//! behind too, and the client says what it was told (0092 A17, A18). The cache, the rate
//! limits and the error mapping of 0012 §6, and the other requests the crate map lists, come
//! with their features.
//!
//! The client is an HTTP client and nothing more: which requests to send, and what their
//! answers mean, are the adapters' (`scatter-adapter-mediawiki`, `scatter-adapter-wikibase`).

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;

/// The `maxlag` a follower asks for (0092 §1): a replica this far behind answers "try
/// later", and the client waits.
pub const MAXLAG: u32 = 5;
/// How long one request may take.
const TIMEOUT: Duration = Duration::from_mins(1);
/// How many times a lagged or rate-limited request is retried before it is an error.
const RETRIES: u32 = 5;
/// The longest the client will wait on one `Retry-After`.
const LONGEST_WAIT: u64 = 120;

/// The kinds of lag a `maxlag` refusal names (its `type`) that are of a service beside the
/// wiki's database, which a read neither waits on nor adds to (0092 A17): Wikidata's query
/// service, whose lag is there to slow editors. Any other kind, the database's (`db`)
/// first, stops a read as it stops a write. A refusal names only the larger lag, so the
/// client asks after the database's before it reads on (0092 A18).
pub const BESIDE_THE_DATABASE: &[&str] = &["wikibase-queryservice"];
/// How long reads go without `maxlag` after such a refusal before one asks again whether
/// the lag has passed.
const ASK_AGAIN: Duration = Duration::from_mins(1);

/// What the wiki said when it last refused a request for lag (0092 A17).
#[derive(Debug, Clone, PartialEq)]
pub struct Lagged {
    /// The kind of lag, the refusal's `type`: `db`, `wikibase-queryservice`, …; empty when
    /// the wiki named none. Also `db` when the refusal named a service and the wiki then
    /// said that its database is behind too, or did not say how far behind it is (0092 A18).
    pub kind: String,
    /// The host the wiki was waiting for, when it named one.
    pub host: Option<String>,
    /// The lag as `maxlag` counts it. A wiki may scale a service's lag for this figure, as
    /// Wikidata divides its query service's by sixty. `None` when the wiki gave no figure.
    pub lag: Option<f64>,
    /// The service's own lag in seconds, when the refusal gives it (`queryserviceLag`).
    pub seconds: Option<u64>,
    /// The seconds the wiki asked the client to wait (`Retry-After`).
    pub wait: u64,
    /// When it was said, in epoch seconds.
    pub at: u64,
    /// Whether reads go on, slowly, without `maxlag`: the kind is one of
    /// [`BESIDE_THE_DATABASE`].
    pub reading: bool,
}

#[derive(Debug, Default)]
struct Lag {
    last: Option<Lagged>,
    /// Until when reads go without `maxlag`.
    without_until: Option<Instant>,
}

/// What the wiki answered one request.
struct Answer {
    status: u16,
    retry_after: Option<u64>,
    body: String,
}

/// A client for one wiki's `api.php`.
#[derive(Debug, Clone)]
pub struct Wiki {
    api: String,
    http: reqwest::Client,
    /// One request in flight at a time (0092 §1): a follower is one client of the wiki.
    gate: Arc<Mutex<()>>,
    lag: Arc<std::sync::Mutex<Lag>>,
    high_limits: bool,
    user: Option<String>,
}

/// What a login did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedIn {
    /// The account name the wiki reports.
    pub user: String,
    /// Whether the account has `apihighlimits`.
    pub high_limits: bool,
}

/// A request that did not succeed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpstreamError {
    /// The client could not be set up, or the request failed to send.
    #[error("upstream: {0}")]
    Transport(String),
    /// The wiki answered with an HTTP status other than 200, after any retries.
    #[error("upstream answered {0}")]
    Status(u16),
    /// The wiki answered an API error, after any retries for `maxlag`.
    #[error("upstream API error `{code}`: {info}")]
    Api {
        /// The error code.
        code: String,
        /// Its message.
        info: String,
    },
    /// A login was refused.
    #[error("login refused: {0}")]
    Login(String),
}

impl Wiki {
    /// A client for the wiki at `api` (`https://…/w/api.php`), identifying as `user_agent`.
    ///
    /// # Errors
    ///
    /// If the TLS backend cannot be set up.
    pub fn new(api: &str, user_agent: &str) -> Result<Self, UpstreamError> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(user_agent)
            .cookie_store(true)
            .build()
            .map_err(|e| UpstreamError::Transport(e.to_string()))?;
        Ok(Wiki {
            api: api.to_string(),
            http,
            gate: Arc::new(Mutex::new(())),
            lag: Arc::default(),
            high_limits: false,
            user: None,
        })
    }

    /// The API endpoint.
    #[must_use]
    pub fn api(&self) -> &str {
        &self.api
    }

    /// The account the client is logged in as, if any.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Whether the client may ask for the higher limits (`apihighlimits`).
    #[must_use]
    pub fn high_limits(&self) -> bool {
        self.high_limits
    }

    /// The most rows one list request may ask for.
    #[must_use]
    pub fn list_limit(&self) -> u32 {
        if self.high_limits { 5000 } else { 500 }
    }

    /// The most IDs or titles one request may name.
    #[must_use]
    pub fn ids_limit(&self) -> usize {
        if self.high_limits { 500 } else { 50 }
    }

    /// What the wiki said when it last refused a request for lag, until a request that
    /// asked for `maxlag` is answered (0092 A17).
    #[must_use]
    pub fn lagged(&self) -> Option<Lagged> {
        self.lag.lock().ok()?.last.clone()
    }

    /// A `GET` with `params`, `format=json`, `formatversion=2` and `maxlag`, answered as the
    /// body text. A lagged replica (`maxlag`), a `429` or a `503` is retried after the wait
    /// the wiki asks for. A refusal for the lag of a service beside the database
    /// ([`BESIDE_THE_DATABASE`]) is not waited out: the client asks the wiki for its
    /// database's own lag, which such a refusal hides, and where that is within
    /// [`MAXLAG`] the request is sent again without `maxlag`, and so is each `GET` of the
    /// next minute, one request each wait, before one asks with `maxlag` again (0092 A17,
    /// A18). A database that is behind too is waited out like any replica.
    ///
    /// # Errors
    ///
    /// [`UpstreamError`] after the retries, or at once for any other failure.
    pub async fn get(&self, params: &[(&str, String)]) -> Result<String, UpstreamError> {
        self.send(params, false, true).await
    }

    /// A `GET` on behalf of a reader waiting for a page, without `maxlag`, which the API's
    /// etiquette asks of work no one waits for (0070 A13): the label cache's reads. A `429`
    /// or a `503` is still retried.
    ///
    /// # Errors
    ///
    /// As [`Wiki::get`].
    pub async fn get_interactive(
        &self,
        params: &[(&str, String)],
    ) -> Result<String, UpstreamError> {
        self.send(params, false, false).await
    }

    /// A `POST`, as [`Wiki::get`] except that it always asks for `maxlag` and waits out
    /// every kind of lag: a write adds to what lags (0092 A17).
    ///
    /// # Errors
    ///
    /// As [`Wiki::get`].
    pub async fn post(&self, params: &[(&str, String)]) -> Result<String, UpstreamError> {
        self.send(params, true, true).await
    }

    async fn send(
        &self,
        params: &[(&str, String)],
        post: bool,
        maxlag: bool,
    ) -> Result<String, UpstreamError> {
        let _gate = self.gate.lock().await;
        let mut params: Vec<(&str, String)> = params.to_vec();
        for (k, v) in [("format", "json"), ("formatversion", "2")] {
            if !params.iter().any(|(key, _)| *key == k) {
                params.push((k, v.to_string()));
            }
        }
        // 0092 A17: a read within a minute of a refusal for the lag of a service
        // beside the database goes without `maxlag`, after the wait the wiki asked for.
        let mut asks = maxlag;
        if maxlag && !post {
            let slowly = self.lag.lock().ok().and_then(|l| {
                let reading = l.without_until.is_some_and(|until| Instant::now() < until);
                reading.then(|| l.last.as_ref().map_or(u64::from(MAXLAG), |s| s.wait))
            });
            if let Some(wait) = slowly {
                asks = false;
                pause(wait).await;
            }
        }
        if asks {
            params.push(("maxlag", MAXLAG.to_string()));
        }
        let mut tries = 0;
        loop {
            tries += 1;
            let Answer {
                status,
                retry_after,
                body,
            } = self.ask(&params, post).await?;
            let wait = match status {
                200 => match api_error(&body) {
                    Some((code, mut info)) if code == "maxlag" => {
                        let wait = retry_after.unwrap_or(u64::from(MAXLAG));
                        let mut said = lagged(&body, wait, !post);
                        if said.reading {
                            // The refusal names only the larger lag, so the database may be
                            // behind too: ask, in a request of its own (0092 A18).
                            pause(wait).await;
                            let database = self.database_lag().await;
                            // A wiki that does not say stops the read as its database's
                            // lag does, with no figure to keep.
                            let (host, lag) = match &database {
                                Ok(Some((host, lag))) => (host.clone(), Some(*lag)),
                                Ok(None) | Err(_) => (None, None),
                            };
                            if lag.is_none_or(|lag| lag > f64::from(MAXLAG)) {
                                info = lag.map_or_else(
                                    || "The wiki does not give its database's lag.".to_string(),
                                    |lag| {
                                        format!("Waiting for the database: {lag} seconds lagged.")
                                    },
                                );
                                said = Lagged {
                                    kind: "db".to_string(),
                                    host,
                                    lag,
                                    seconds: None,
                                    wait,
                                    at: epoch(),
                                    reading: false,
                                };
                            }
                            if let Err(e) = database {
                                self.refused(said);
                                return Err(e);
                            }
                        }
                        let reading = said.reading;
                        self.refused(said);
                        if reading {
                            params.retain(|(k, _)| *k != "maxlag");
                            asks = false;
                            tries = 0;
                        } else if tries > RETRIES {
                            return Err(UpstreamError::Api { code, info });
                        }
                        wait
                    }
                    Some((code, info)) => return Err(UpstreamError::Api { code, info }),
                    None => {
                        // An answer to a request that asked for `maxlag`: nothing lags.
                        if asks && let Ok(mut l) = self.lag.lock() {
                            *l = Lag::default();
                        }
                        return Ok(body);
                    }
                },
                429 | 503 if tries <= RETRIES => retry_after.unwrap_or(u64::from(MAXLAG)),
                other => return Err(UpstreamError::Status(other)),
            };
            pause(wait).await;
        }
    }

    /// Keeps what a refusal for lag said, and whether the reads after it go without
    /// `maxlag` (0092 A17).
    fn refused(&self, said: Lagged) {
        if let Ok(mut l) = self.lag.lock() {
            l.without_until = said.reading.then(|| Instant::now() + ASK_AGAIN);
            l.last = Some(said);
        }
    }

    /// One request, answered with whatever the wiki said.
    async fn ask(&self, params: &[(&str, String)], post: bool) -> Result<Answer, UpstreamError> {
        let req = if post {
            self.http.post(&self.api).form(params)
        } else {
            self.http.get(&self.api).query(params)
        };
        let resp = req
            .send()
            .await
            .map_err(|e| UpstreamError::Transport(e.to_string()))?;
        Ok(Answer {
            status: resp.status().as_u16(),
            retry_after: resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok()),
            body: resp
                .text()
                .await
                .map_err(|e| UpstreamError::Transport(e.to_string()))?,
        })
    }

    /// The lag of the wiki's most lagged replica and its host, where it names one, from
    /// `siprop=dbrepllag`: the figure `maxlag` compares before a wiki counts anything else
    /// in (0092 A18). Asked without `maxlag`, which would refuse it. `None` when the answer
    /// does not say.
    async fn database_lag(&self) -> Result<Option<(Option<String>, f64)>, UpstreamError> {
        let params = [
            ("action", "query".to_string()),
            ("meta", "siteinfo".to_string()),
            ("siprop", "dbrepllag".to_string()),
            ("format", "json".to_string()),
            ("formatversion", "2".to_string()),
        ];
        let mut tries = 0;
        loop {
            tries += 1;
            let answer = self.ask(&params, false).await?;
            match answer.status {
                200 => return Ok(replica_lag(&answer.body)),
                429 | 503 if tries <= RETRIES => {
                    pause(answer.retry_after.unwrap_or(u64::from(MAXLAG))).await;
                }
                other => return Err(UpstreamError::Status(other)),
            }
        }
    }

    /// Logs in with a bot password (0092 §10) and learns whether the account has the
    /// higher limits. On refusal the client stays anonymous.
    ///
    /// # Errors
    ///
    /// [`UpstreamError::Login`] when the wiki refuses the password; otherwise as
    /// [`Wiki::get`].
    pub async fn login(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<LoggedIn, UpstreamError> {
        let body = self
            .get(&[
                ("action", "query".into()),
                ("meta", "tokens".into()),
                ("type", "login".into()),
            ])
            .await?;
        let token = field(&body, &["query", "tokens", "logintoken"])
            .ok_or_else(|| UpstreamError::Login("no login token".into()))?;
        let body = self
            .post(&[
                ("action", "login".into()),
                ("lgname", username.into()),
                ("lgpassword", password.into()),
                ("lgtoken", token),
            ])
            .await?;
        let result = field(&body, &["login", "result"]).unwrap_or_default();
        if result != "Success" {
            let reason = field(&body, &["login", "reason"]).unwrap_or(result);
            return Err(UpstreamError::Login(reason));
        }
        let user = field(&body, &["login", "lgusername"]).unwrap_or_else(|| username.into());
        let body = self
            .get(&[
                ("action", "query".into()),
                ("meta", "userinfo".into()),
                ("uiprop", "rights".into()),
            ])
            .await?;
        let rights: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let high_limits = rights
            .pointer("/query/userinfo/rights")
            .and_then(|r| r.as_array())
            .is_some_and(|r| r.iter().any(|v| v.as_str() == Some("apihighlimits")));
        self.user = Some(user.clone());
        self.high_limits = high_limits;
        Ok(LoggedIn { user, high_limits })
    }
}

/// The `error.code` and `error.info` of an API error body, if it is one.
fn api_error(body: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let e = v.get("error")?;
    Some((
        e.get("code")?.as_str()?.to_string(),
        e.get("info")
            .and_then(|i| i.as_str())
            .unwrap_or("")
            .to_string(),
    ))
}

/// What a `maxlag` refusal says (0092 A17): the kind of lag, the host, the lag as `maxlag`
/// counts it and, where given, the service's own. `read` is whether the request was a
/// read, which goes on for a kind in [`BESIDE_THE_DATABASE`].
fn lagged(body: &str, wait: u64, read: bool) -> Lagged {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let e = &v["error"];
    let kind = e["type"].as_str().unwrap_or("").to_string();
    Lagged {
        reading: read && BESIDE_THE_DATABASE.contains(&kind.as_str()),
        kind,
        host: e["host"].as_str().map(str::to_string),
        lag: e["lag"].as_f64(),
        seconds: e["queryserviceLag"].as_u64(),
        wait,
        at: epoch(),
    }
}

/// The largest lag a `siprop=dbrepllag` answer gives, with its host unless the wiki keeps
/// its hosts' names to itself (an empty `host`); `None` when it gives none (0092 A18).
fn replica_lag(body: &str) -> Option<(Option<String>, f64)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v["query"]["dbrepllag"]
        .as_array()?
        .iter()
        .filter_map(|r| {
            let host = r["host"].as_str().filter(|h| !h.is_empty());
            Some((host.map(str::to_string), r["lag"].as_f64()?))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

/// Waits `seconds`, at least one and at most [`LONGEST_WAIT`].
async fn pause(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds.clamp(1, LONGEST_WAIT))).await;
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn field(body: &str, path: &[&str]) -> Option<String> {
    let mut v: serde_json::Value = serde_json::from_str(body).ok()?;
    for key in path {
        v = v.get(key)?.clone();
    }
    v.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_api_error_body_is_recognised() {
        assert_eq!(
            api_error(r#"{"error":{"code":"maxlag","info":"Waiting for a replica"}}"#),
            Some(("maxlag".into(), "Waiting for a replica".into()))
        );
        assert_eq!(api_error(r#"{"query":{}}"#), None);
        assert_eq!(api_error("not json"), None);
    }

    // 0092 A17: the refusal Wikidata gave on 2026-12-20, and a replica's.
    #[test]
    fn a_refusal_says_which_lag_and_whether_reads_go_on() {
        let service = r#"{"error":{"code":"maxlag","info":"Waiting for wdqs1021: 680.8 seconds lagged.","host":"wdqs1021","lag":680.8,"type":"wikibase-queryservice","queryserviceLag":40848}}"#;
        let said = lagged(service, 5, true);
        assert_eq!(said.kind, "wikibase-queryservice");
        assert_eq!(said.host.as_deref(), Some("wdqs1021"));
        assert_eq!(
            (said.lag, said.seconds, said.wait),
            (Some(680.8), Some(40848), 5)
        );
        assert!(said.reading, "a read goes on past a query service's lag");
        assert!(!lagged(service, 5, false).reading, "a write does not");
        let replica = r#"{"error":{"code":"maxlag","info":"Waiting for db1: 7 seconds lagged.","host":"db1","lag":7,"type":"db"}}"#;
        assert!(
            !lagged(replica, 5, true).reading,
            "nor a read past the database's"
        );
        let unnamed = r#"{"error":{"code":"maxlag","info":"Waiting"}}"#;
        let said = lagged(unnamed, 5, true);
        assert!(!said.reading, "nor past a lag the wiki did not name");
        assert_eq!(said.lag, None, "of which it gave no figure");
    }

    // 0092 A18: the shapes MediaWiki gives `siprop=dbrepllag`.
    #[test]
    fn the_databases_lag_is_its_most_lagged_replicas() {
        let one = r#"{"batchcomplete":true,"query":{"dbrepllag":[{"host":"","lag":0.4}]}}"#;
        assert_eq!(replica_lag(one), Some((None, 0.4)));
        let all = r#"{"query":{"dbrepllag":[{"host":"db1","lag":1},{"host":"db2","lag":9},{"host":"db3","lag":0}]}}"#;
        assert_eq!(replica_lag(all), Some((Some("db2".into()), 9.0)));
        for silent in ["{}", r#"{"query":{"dbrepllag":[]}}"#, "not json"] {
            assert_eq!(replica_lag(silent), None, "{silent}");
        }
    }

    #[test]
    fn limits_follow_the_login() {
        let w = Wiki::new("https://example.org/w/api.php", "test").unwrap();
        assert_eq!((w.list_limit(), w.ids_limit()), (500, 50));
        assert!(w.user().is_none());
    }
}
