//! `triplespace credential`: the issuer of a credential registry (25 §4.2; 0122 §9).
//!
//! An issuer is a subsidiary with a signing key, in the registry's `credential-issuer`
//! group. It is a client of the API like any other, and holds no database connection
//! and no instance key: it signs in with its subsidiary's password, reads the pending
//! requests with what its checks need from `GET /credential/requests`, lets
//! [`triplespace_credentials::issue`] decide each, and carries the decision out with
//! writes it signs itself (25 §4.3):
//!
//! - a refusal, as its own signed log event;
//! - an award, as the signed Open Badges credential uploaded under the award's ID and
//!   one signed create of the award item under that ID;
//! - a revocation, as the `revoked` statement on the award and the status list signed
//!   again.
//!
//! **The bytes a signature covers are the server's, checked** (0122 A21). The server
//! stores an entity in its own form: every snak with its datatype, a calendar model as
//! the tenant names it. The issuer does not repeat those rules. It sends its write with
//! a signature over its own form; where the server answers `ts-bad-signature` with the
//! bytes it would append, the issuer reads them, checks that they say what it meant
//! and nothing more ([`same`]), and signs those.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use triplespace_client::{
    ApiRequest, ApiResponse, Client, ClientError, Incoming, Signer, Transport, UploadAsk,
};
use triplespace_credentials::Contexts;
use triplespace_credentials::badge::{Achievement, Registry};
use triplespace_credentials::issue::{
    self, Act, AwardFacts, Grant, Holder, Link, NameSource, Reason, Request, RequestRef,
    RevokeFacts, Standing, Step,
};
use triplespace_credentials::proof::{self, ProofOptions};
use triplespace_credentials::status::{Position, StatusList};
use triplespace_projections::feed::{iso8601, parse_timestamp};

use crate::accounts::secret_from;

const REST: &str = "/w/rest.php/triplespace/v0";

/// `triplespace credential`.
#[derive(Debug, Subcommand)]
pub enum Credential {
    /// Carry out a registry's pending credential requests (25 §4.3).
    Issue(Issue),
    /// Show an issuer's signing key, or make one: the key ID, and the public half to
    /// register on the issuer's subsidiary (07 §5.4).
    Key(KeyArgs),
}

/// `triplespace credential issue`.
#[derive(Debug, Args)]
pub struct Issue {
    /// The registry's address, such as `https://registry.example`.
    #[arg(long)]
    pub api: String,
    /// The issuer subsidiary's login name, `{subsidiary}@{key label}` (07 §5.2).
    #[arg(long)]
    pub username: String,
    /// A file holding the subsidiary's password (else `TRIPLESPACE_PASSWORD`).
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// The file holding the issuer's signing key, as `credential key --generate` wrote
    /// it.
    #[arg(long, env = "TRIPLESPACE_ISSUER_KEY_FILE")]
    pub signing_key_file: PathBuf,
    /// Carry out what is pending now and stop, rather than keep watching.
    #[arg(long)]
    pub once: bool,
    /// Seconds between looks at the requests.
    #[arg(long, default_value_t = 30)]
    pub interval: u64,
}

/// `triplespace credential key`.
#[derive(Debug, Args)]
pub struct KeyArgs {
    /// The key file.
    #[arg(long, env = "TRIPLESPACE_ISSUER_KEY_FILE")]
    pub signing_key_file: PathBuf,
    /// Make a new key and write it to the file, which must not exist yet.
    #[arg(long)]
    pub generate: bool,
}

/// Runs `credential`.
pub async fn run(command: Credential) -> Result<()> {
    match command {
        Credential::Key(args) => run_key(&args),
        Credential::Issue(args) => run_issue(args).await,
    }
}

fn run_key(args: &KeyArgs) -> Result<()> {
    use base64::Engine as _;
    if args.generate {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).context("random key")?;
        write_seed(&args.signing_key_file, &seed)?;
    }
    let signer = Signer::from_seed(&read_seed(&args.signing_key_file)?);
    println!("key ID:     {}", signer.key_id());
    println!(
        "public key: {}",
        base64::engine::general_purpose::STANDARD.encode(signer.public_key())
    );
    Ok(())
}

fn write_seed(path: &Path, seed: &[u8; 32]) -> Result<()> {
    scatter_log::durable::create_private(path, format!("{}\n", hex(seed)).as_bytes())
        .with_context(|| format!("create key file {}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The 32-byte seed a key file holds, as 64 hexadecimal digits.
pub fn read_seed(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read key file {}", path.display()))?;
    let text = text.trim();
    let mut seed = [0u8; 32];
    if text.len() != 64 || !text.is_ascii() {
        bail!(
            "{} does not hold a key: 64 hexadecimal digits",
            path.display()
        );
    }
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
            .map_err(|_| anyhow!("{} does not hold a key", path.display()))?;
    }
    Ok(seed)
}

async fn run_issue(args: Issue) -> Result<()> {
    let password = secret_from(args.password_file.as_deref(), "TRIPLESPACE_PASSWORD")?;
    let seed = read_seed(&args.signing_key_file)?;
    let base = url::Url::parse(&args.api).with_context(|| format!("--api {}", args.api))?;
    if base.scheme() != "https" && !matches!(base.host_str(), Some("localhost" | "127.0.0.1")) {
        bail!("--api must be an https address: the password and the session travel on it");
    }
    let origin = base.origin().ascii_serialization();
    let client = Client::new(Direct {
        client: reqwest::Client::builder()
            .timeout(Duration::from_mins(1))
            .build()?,
        base,
    });
    let mut issuer = Issuer::new(Session::new(client, None, &origin, None), &seed);
    let mut waiting = false;
    while let Err(e) = issuer.session.login(&args.username, &password).await {
        // The registry is away, or is being rebuilt (0013 A134): asked again as after a pass
        // that failed. What it refuses, it refuses again.
        let away = matches!(
            e.downcast_ref::<ClientError>(),
            Some(ClientError::Unreachable(_))
        );
        if args.once || !away {
            return Err(e);
        }
        if !waiting {
            eprintln!("credential issue: waits: {e:#}");
        }
        waiting = true;
        tokio::time::sleep(Duration::from_secs(args.interval.max(1))).await;
    }
    // The account's name stays out of the output: it is half of what signs in.
    eprintln!(
        "credential issue: signed in, key {}",
        issuer.signer.key_id()
    );
    loop {
        match issuer.pass(now_micros()).await {
            Ok(report) => report.print(),
            Err(e) if args.once => return Err(e),
            Err(e) => {
                eprintln!("credential issue: {e:#}");
                // A session that lapsed is the usual reason; sign in again.
                let _ = issuer.session.login(&args.username, &password).await;
            }
        }
        if args.once {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(args.interval.max(1))).await;
    }
}

fn now_micros() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_micros()),
    )
    .unwrap_or(u64::MAX)
}

// ---------------------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------------------

/// The registry's API over the network, called as itself: no proxy hop stands between
/// the issuer and the registry, so the request leaves as the session built it.
struct Direct {
    client: reqwest::Client,
    base: url::Url,
}

impl Transport for Direct {
    fn send(
        &self,
        request: ApiRequest,
    ) -> triplespace_client::transport::BoxFuture<'_, Result<ApiResponse, ClientError>> {
        Box::pin(async move {
            let url = self
                .base
                .join(request.path_and_query.trim_start_matches('/'))
                .map_err(|e| ClientError::Unexpected(e.to_string()))?;
            let resp = self
                .client
                .request(request.method, url)
                .headers(request.headers)
                .body(request.body)
                .send()
                .await
                .map_err(|e| ClientError::Unreachable(e.without_url().to_string()))?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let body = resp
                .bytes()
                .await
                .map_err(|e| ClientError::Unreachable(e.without_url().to_string()))?
                .to_vec();
            Ok(ApiResponse {
                status,
                headers,
                body,
            })
        })
    }

    fn embedded(&self) -> bool {
        // The headers go as given, as they do in process: this is the caller itself.
        true
    }
}

/// A signed-in session with the registry: the client, and the cookies it was given.
pub struct Session {
    client: Client,
    headers: HeaderMap,
    cookies: BTreeMap<String, String>,
    peer: Option<SocketAddr>,
}

impl Session {
    /// A session over `client`. `host` is the tenant's host where the transport does
    /// not give one, as in process; `origin` is the registry's own origin, which its
    /// writes name; `peer` is the address an in-process call is seen to come from.
    #[must_use]
    pub fn new(client: Client, host: Option<&str>, origin: &str, peer: Option<SocketAddr>) -> Self {
        let mut headers = HeaderMap::new();
        if let Some(Ok(h)) = host.map(HeaderValue::from_str) {
            headers.insert(header::HOST, h);
        }
        if let Ok(o) = HeaderValue::from_str(origin) {
            headers.insert(header::ORIGIN, o);
        }
        Self {
            client,
            headers,
            cookies: BTreeMap::new(),
            peer,
        }
    }

    fn incoming(&self) -> Incoming {
        let mut headers = self.headers.clone();
        if !self.cookies.is_empty() {
            let cookie = self
                .cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            if let Ok(v) = HeaderValue::from_str(&cookie) {
                headers.insert(header::COOKIE, v);
            }
        }
        Incoming::new(&headers, self.peer)
    }

    fn keep(&mut self, headers: &HeaderMap) {
        for v in headers.get_all(header::SET_COOKIE) {
            let Ok(text) = v.to_str() else { continue };
            let pair = text.split(';').next().unwrap_or_default();
            if let Some((name, value)) = pair.split_once('=') {
                self.cookies
                    .insert(name.trim().to_owned(), value.trim().to_owned());
            }
        }
    }

    async fn token(&mut self, kind: &str) -> Result<String> {
        let got = self.client.token(&self.incoming(), kind).await?;
        for v in &got.set_cookies {
            let mut one = HeaderMap::new();
            one.append(header::SET_COOKIE, v.clone());
            self.keep(&one);
        }
        Ok(got.value.value)
    }

    /// Signs in with a subsidiary's login name and password (`action=login`).
    ///
    /// # Errors
    ///
    /// The registry's refusal, or the API away.
    pub async fn login(&mut self, name: &str, password: &str) -> Result<()> {
        self.cookies.clear();
        let token = self.token("login").await?;
        let r = self
            .client
            .post_form(
                &self.incoming(),
                "/w/api.php",
                &[
                    ("action", "login"),
                    ("format", "json"),
                    ("formatversion", "2"),
                    ("lgname", name),
                    ("lgpassword", password),
                    ("lgtoken", &token),
                ],
            )
            .await?;
        self.keep(&r.headers);
        let body: Value = serde_json::from_slice(&r.body).context("login: the answer")?;
        if body["login"]["result"] != "Success" {
            let why = body["login"]["reason"]
                .as_str()
                .or_else(|| body["error"]["code"].as_str())
                .or_else(|| body["login"]["result"].as_str())
                .unwrap_or("refused");
            bail!("the registry refused the login: {why}");
        }
        Ok(())
    }

    async fn get(&self, path: &str) -> Result<ApiResponse> {
        Ok(self
            .client
            .get(&self.incoming(), &format!("{REST}{path}"))
            .await?)
    }
}

// ---------------------------------------------------------------------------------------
// The issuer
// ---------------------------------------------------------------------------------------

/// What a pass did, by request ID.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Awards written, by the award's ID.
    pub awarded: Vec<String>,
    /// Requests refused, with the reason's code.
    pub refused: Vec<(String, &'static str)>,
    /// Awards revoked, by the award's ID.
    pub revoked: Vec<String>,
    /// Requests found already carried out.
    pub done: Vec<String>,
    /// Requests left alone, and why: nothing was written for them.
    pub skipped: Vec<(String, String)>,
    /// Status lists signed.
    pub lists: Vec<u64>,
}

impl Report {
    fn print(&self) {
        for id in &self.awarded {
            eprintln!("credential issue: awarded {id}");
        }
        for (id, code) in &self.refused {
            eprintln!("credential issue: refused {id}: {code}");
        }
        for id in &self.revoked {
            eprintln!("credential issue: revoked {id}");
        }
        for (id, why) in &self.skipped {
            eprintln!("credential issue: left {id}: {why}");
        }
        for n in &self.lists {
            eprintln!("credential issue: signed status list {n}");
        }
    }
}

/// The registry as `GET /credential/requests` describes it to an issuer.
struct Info {
    /// The base of the registry's documents: where its credential routes are served.
    base: String,
    /// The registry's own address, which its issuer profile shows.
    site: String,
    name: String,
    language: String,
    roles: BTreeMap<String, String>,
    /// How long a status list is valid, in µs.
    validity: u64,
}

impl Info {
    fn read(v: &Value) -> Result<Self> {
        let text = |k: &str| {
            v[k].as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("the registry's answer has no `{k}`"))
        };
        Ok(Self {
            base: text("base")?,
            site: text("site")?,
            name: text("name")?,
            language: text("language")?,
            roles: v["roles"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, p)| Some((k.clone(), p.as_str()?.to_owned())))
                .collect(),
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            validity: (v["status_validity"].as_f64().unwrap_or(365.0 * 86_400.0) * 1e6) as u64,
        })
    }

    fn registry(&self) -> Registry<'_> {
        Registry {
            base: &self.base,
            name: &self.name,
        }
    }

    fn role(&self, role: &str) -> Result<&str> {
        self.roles.get(role).map(String::as_str).ok_or_else(|| {
            anyhow!("the registry names no property for `{role}`: set credentials.property.{role}")
        })
    }
}

/// An issuer: a session and the key it signs with.
pub struct Issuer {
    /// The session.
    pub session: Session,
    signer: Signer,
    key: ed25519_dalek::SigningKey,
    contexts: Contexts,
}

impl Issuer {
    /// An issuer over a session, signing with the key whose seed this is.
    #[must_use]
    pub fn new(session: Session, seed: &[u8; 32]) -> Self {
        Self {
            session,
            signer: Signer::from_seed(seed),
            key: ed25519_dalek::SigningKey::from_bytes(seed),
            contexts: Contexts::pinned(),
        }
    }

    /// One pass (25 §4.3): reads the requests, carries out each pending one, oldest
    /// first, and signs the status lists that are due. A request that cannot be judged
    /// or written is reported and left pending; the rest go on.
    ///
    /// # Errors
    ///
    /// The requests cannot be read: the API away, the session lapsed, the caller no
    /// issuer.
    pub async fn pass(&mut self, now: u64) -> Result<Report> {
        let r = self.session.get("/credential/requests").await?;
        let body: Value = serde_json::from_slice(&r.body).context("the requests")?;
        if r.status != StatusCode::OK {
            bail!(
                "the requests: {}",
                body["code"].as_str().unwrap_or(r.status.as_str())
            );
        }
        let Some(registry) = body.get("registry") else {
            bail!("this account is no issuer of the registry: it is not in credential-issuer");
        };
        let info = Info::read(registry)?;
        let requests = body["requests"].as_array().cloned().unwrap_or_default();
        let number = |id: &str| id.strip_prefix('Q').and_then(|n| n.parse::<u64>().ok());
        // The awards the registry has, and those of them that are revoked (25 §5.1). An
        // award request stays `awarded` once its award is revoked; what says so is the
        // revocation request's own state, which names the award in its `request`. Every
        // list is rebuilt from all of them on each pass, so a list signed again keeps
        // every earlier revocation (0122 A21).
        let (mut awards, mut revoked) = standing_awards(&requests);
        let mut report = Report::default();
        let mut touched = BTreeSet::new();
        for v in requests.iter().rev().filter(|v| v["state"] == "pending") {
            let id = v["id"].as_str().unwrap_or_default().to_owned();
            match self.carry_out(&info, v, now).await {
                Ok(Carried::Done) => report.done.push(id),
                Ok(Carried::Refused(reason)) => report.refused.push((id, reason.code())),
                Ok(Carried::Awarded(award)) => {
                    if let Some(n) = number(&award) {
                        awards.insert(n);
                    }
                    report.awarded.push(award);
                }
                Ok(Carried::Revoked(award)) => {
                    if let Some(n) = number(&award) {
                        revoked.insert(n);
                        touched.insert(Position::of(n).list);
                    }
                    report.revoked.push(award);
                }
                Err(e) => report.skipped.push((id, format!("{e:#}"))),
            }
        }
        let lists: BTreeSet<u64> = awards.iter().map(|n| Position::of(*n).list).collect();
        for list in lists {
            match self
                .sign_list(&info, list, &revoked, touched.contains(&list), now)
                .await
            {
                Ok(true) => report.lists.push(list),
                Ok(false) => {}
                Err(e) => report
                    .skipped
                    .push((format!("status list {list}"), format!("{e:#}"))),
            }
        }
        Ok(report)
    }

    async fn carry_out(&mut self, info: &Info, v: &Value, now: u64) -> Result<Carried> {
        let reference = RequestRef {
            partition: v["partition"]
                .as_u64()
                .ok_or_else(|| anyhow!("the request has no partition"))?
                .to_string(),
            offset: v["offset"]
                .as_u64()
                .ok_or_else(|| anyhow!("the request has no offset"))?,
        };
        let params = json!({"act": v["act"], "achievement": v["achievement"], "award": v["award"]});
        let request = Request::read(
            reference,
            v["time"].as_str().unwrap_or_default(),
            &params,
            &v["request"],
        )?;
        let facts = &v["facts"];
        let entitled = facts["entitled"].as_bool().unwrap_or(false);
        let step = match &request.act {
            Act::Award { achievement, .. } => {
                let holder = facts["holder"].as_object().map(|h| Holder {
                    account: h["account"].as_str().unwrap_or_default().to_owned(),
                    vanished: h["vanished"].as_bool().unwrap_or(true),
                    links: h["links"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|l| Link {
                            issuer: l["issuer"].as_str().unwrap_or_default().to_owned(),
                            display_name: l["name"].as_str().map(str::to_owned),
                        })
                        .collect(),
                    own_name: h["own_name"].as_str().map(str::to_owned),
                });
                let facts = AwardFacts {
                    entitled,
                    required_link: facts["required_link"].as_str().map(str::to_owned),
                    holder,
                    achievement: self.achievement(achievement).await?,
                    outcome: None,
                };
                issue::award(&request, &facts)
            }
            Act::Revoke { .. } => issue::revoke(
                &request,
                &RevokeFacts {
                    entitled,
                    award: match facts["award"].as_str() {
                        Some("stands") => Some(Standing::Stands),
                        Some("revoked") => Some(Standing::Revoked),
                        _ => None,
                    },
                    refused: false,
                },
            ),
        };
        match step {
            Step::Done => Ok(Carried::Done),
            Step::Refuse(reason) => {
                self.refuse(v, reason, now).await?;
                Ok(Carried::Refused(reason))
            }
            Step::Award(grant) => {
                let source = match &grant.name_source {
                    NameSource::Holder => "The name was provided by the holder.".to_owned(),
                    NameSource::Issuer(code) => {
                        let named = facts["holder"]["links"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|l| l["issuer"].as_str() == Some(code))
                            .and_then(|l| l["issuer_name"].as_str())
                            .unwrap_or(code);
                        format!("The name is as {named} gives it.")
                    }
                };
                self.award(info, &grant, source, now).await?;
                Ok(Carried::Awarded(grant.item.clone()))
            }
            Step::Revoke { award, at, reason } => {
                self.revoke(info, &request.id, &award, &at, &reason).await?;
                Ok(Carried::Revoked(award))
            }
        }
    }

    /// The achievement `id` names, as the registry serves it (25 §5.2); `None` where it
    /// serves none, which is what an ID that is no achievement's gets.
    async fn achievement(&self, id: &str) -> Result<Option<Achievement>> {
        let local = id
            .strip_prefix('Q')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !local {
            return Ok(None);
        }
        let r = self
            .session
            .get(&format!("/credential/achievement/{id}"))
            .await?;
        if r.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if r.status != StatusCode::OK {
            bail!("the achievement {id}: HTTP {}", r.status);
        }
        let doc: Value = serde_json::from_slice(&r.body).context("the achievement")?;
        Ok(Some(Achievement {
            item: id.to_owned(),
            name: doc["name"]
                .as_str()
                .ok_or_else(|| anyhow!("the achievement {id} has no name"))?
                .to_owned(),
            description: doc["description"].as_str().unwrap_or_default().to_owned(),
            criteria: doc["criteria"]["id"].as_str().map(str::to_owned),
        }))
    }

    /// The issuer's own signed refusal (25 §4.3).
    async fn refuse(&mut self, v: &Value, reason: Reason, now: u64) -> Result<()> {
        let event = json!({"type": "credential", "action": "refuse", "time": now,
            "target": {"kind": "record", "partition": v["partition"], "offset": v["offset"]},
            "params": {"reason": reason.code()}});
        let signature = self.signer.sign(&event, None)?;
        let token = self.session.token("csrf").await?;
        let id = v["id"].as_str().unwrap_or_default();
        let r = self
            .session
            .client
            .send_json(
                &self.session.incoming(),
                Method::POST,
                &format!("{REST}/credential/requests/{id}/refusal"),
                &json!({"reason": reason.code(), "time": now,
                    "ts-signature": signature.to_json(), "token": token}),
            )
            .await?;
        if r.status != StatusCode::OK {
            let body: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            bail!(
                "the refusal: {}",
                body["code"].as_str().unwrap_or(r.status.as_str())
            );
        }
        Ok(())
    }

    fn sign_document(&self, info: &Info, doc: &Value, now: u64) -> Result<Vec<u8>> {
        let signed = proof::sign(
            doc,
            &ProofOptions {
                created: iso8601(now),
                verification_method: info.registry().key(self.signer.key_id().as_str()),
            },
            &self.contexts,
            &self.key,
        )?;
        Ok(serde_json::to_vec(&signed)?)
    }

    /// Uploads `bytes` as `filename`. `Ok(false)` where the title has a file already
    /// and `replace` is not set: another run's upload stands (25 §4.3).
    async fn upload(&mut self, filename: &str, bytes: Vec<u8>, replace: bool) -> Result<bool> {
        let token = self.session.token("csrf").await?;
        let answer = self
            .session
            .client
            .upload(
                &self.session.incoming(),
                &UploadAsk {
                    filename: filename.to_owned(),
                    file: Some(bytes),
                    comment: filename.trim_end_matches(".json").to_owned(),
                    ignore_warnings: replace,
                    token,
                    ..UploadAsk::default()
                },
            )
            .await;
        let answer = match answer {
            Ok(a) => a,
            // The same bytes as the version that stands: nothing to store.
            Err(ClientError::Api { code, .. }) if code == "fileexists-no-change" => {
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        };
        match answer["result"].as_str() {
            Some("Success") => Ok(true),
            Some("Warnings")
                if answer["warnings"].get("exists").is_some()
                    || answer["warnings"].get("duplicate").is_some() =>
            {
                Ok(false)
            }
            _ => bail!("the upload of {filename}: {answer}"),
        }
    }

    /// An award (25 §4.3): the signed credential, uploaded under the award's ID, and one
    /// signed create of the item under that ID.
    async fn award(&mut self, info: &Info, grant: &Grant, source: String, now: u64) -> Result<()> {
        let mut credential = triplespace_credentials::badge::credential(
            &info.registry(),
            &grant.award(Some(source)),
        )?;
        credential["issuer"] =
            triplespace_credentials::badge::at_site(credential["issuer"].take(), &info.site);
        let entity = award_item(info, grant)?;
        let bytes = self.sign_document(info, &credential, now)?;
        self.upload(&file_name(&grant.item), bytes, false).await?;
        let content = json!({"op": "create", "id": grant.item, "entity": entity});
        let mut signature = self.signer.sign(&content, None)?;
        let token = self.session.token("csrf").await?;
        for _ in 0..2 {
            let answer = self
                .session
                .client
                .create_entity_signed(
                    &self.session.incoming(),
                    "item",
                    &grant.item,
                    &entity,
                    None,
                    std::slice::from_ref(&signature),
                    &token,
                )
                .await?;
            match answer {
                Ok(_) => return Ok(()),
                // Another issuer wrote it first (0122 A20).
                Err(r) if r.code == "ts-credential-awarded" || r.code == "editconflict" => {
                    return Ok(());
                }
                Err(r) if r.code == "ts-bad-signature" => {
                    let expected = r
                        .expected
                        .ok_or_else(|| anyhow!("the award: {}: {}", r.code, r.info))?;
                    signature = self.sign_expected(&content, &expected)?;
                }
                Err(r) => bail!("the award: {}: {}", r.code, r.info),
            }
        }
        bail!("the award: the registry did not take the signature over its own bytes")
    }

    /// A signature over the bytes the server would append, once they say what `meant`
    /// says and no more ([`same`]), with no comment.
    fn sign_expected(
        &self,
        meant: &Value,
        expected: &triplespace_client::Expected,
    ) -> Result<triplespace_client::WriteSignature> {
        let theirs = scatter_log::cbor::decode(&expected.content)
            .map_err(|e| anyhow!("the bytes to sign: {e}"))?
            .to_json()
            .map_err(|e| anyhow!("the bytes to sign: {e}"))?;
        if !same(meant, &theirs) {
            bail!("the registry would append something other than what was asked: not signed");
        }
        if expected.comment != [0xf6] {
            bail!("the registry would append a comment that was not sent: not signed");
        }
        Ok(self.signer.sign_parts(&expected.content, &expected.comment))
    }

    /// A revocation (25 §4.3): the `revoked` statement on the award, with its reason.
    async fn revoke(
        &mut self,
        info: &Info,
        request: &RequestRef,
        award: &str,
        at: &str,
        reason: &str,
    ) -> Result<()> {
        let property = info.role("revoked")?;
        let mut statement = statement(award, request, "revoked", time_snak(property, at)?);
        statement["qualifiers"] = json!({
            info.role("revocation-reason")?:
                [string_snak(info.role("revocation-reason")?, reason)],
        });
        let data = json!({"claims": [statement]});
        // An edit's record is the change against the award as it stands: here, one
        // statement added.
        let meant = json!({"op": "add", "id": award, "claims": {property: [data["claims"][0]]}});
        let mut signature = self.signer.sign(&meant, None)?;
        let token = self.session.token("csrf").await?;
        for _ in 0..2 {
            let answer = self
                .session
                .client
                .edit_entity_signed(
                    &self.session.incoming(),
                    award,
                    &data,
                    None,
                    std::slice::from_ref(&signature),
                    &token,
                )
                .await?;
            match answer {
                Ok(_) => return Ok(()),
                Err(r) if r.code == "ts-bad-signature" => {
                    let expected = r
                        .expected
                        .ok_or_else(|| anyhow!("the revocation: {}: {}", r.code, r.info))?;
                    signature = self.sign_expected(&meant, &expected)?;
                }
                Err(r) => bail!("the revocation: {}: {}", r.code, r.info),
            }
        }
        bail!("the revocation: the registry did not take the signature over its own bytes")
    }

    /// Signs status list `list` again where it is due (25 §5.1): after a revocation
    /// that touches it (`force`), where the registry serves none yet, and once a quarter
    /// of the standing one's validity has passed. Whether it signed.
    async fn sign_list(
        &mut self,
        info: &Info,
        list: u64,
        revoked: &BTreeSet<u64>,
        force: bool,
        now: u64,
    ) -> Result<bool> {
        // A list is never signed earlier than the one that stands: the registry serves
        // no list older, by `validFrom`, than one it has stored (25 §6), and another
        // issuer's clock may run ahead of this one's.
        let r = self
            .session
            .get(&format!("/credential/status/{list}"))
            .await?;
        let mut now = now;
        if r.status == StatusCode::OK {
            let standing: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            let signed = standing["validFrom"].as_str().and_then(parse_timestamp);
            if !force && signed.is_some_and(|t| now < t.saturating_add(info.validity / 4)) {
                return Ok(false);
            }
            now = now.max(signed.unwrap_or(0));
        } else if r.status != StatusCode::NOT_FOUND {
            bail!("HTTP {}", r.status);
        }
        let doc = StatusList::of_revoked(list, revoked.iter().copied()).credential(
            &info.registry(),
            list,
            &iso8601(now),
            &iso8601(now.saturating_add(info.validity)),
        );
        let bytes = self.sign_document(info, &doc, now)?;
        self.upload(&format!("Credential status {list}.json"), bytes, true)
            .await
    }
}

/// The awards the requests show, by number, and those of them that are revoked: an
/// award request in the state `awarded` names an award in `award`, a revocation request
/// in the state `revoked` names its award in `request.award` (25 §4.1, §5.1).
fn standing_awards(requests: &[Value]) -> (BTreeSet<u64>, BTreeSet<u64>) {
    let number = |id: &Value| {
        id.as_str()
            .and_then(|id| id.strip_prefix('Q'))
            .and_then(|n| n.parse::<u64>().ok())
    };
    let mut awards = BTreeSet::new();
    let mut revoked = BTreeSet::new();
    for v in requests {
        match (v["act"].as_str(), v["state"].as_str()) {
            (Some("award"), Some("awarded" | "revoked")) => {
                if let Some(n) = number(&v["award"]) {
                    awards.insert(n);
                }
            }
            (Some("revoke"), Some("revoked")) => {
                if let Some(n) = number(&v["request"]["award"]) {
                    awards.insert(n);
                    revoked.insert(n);
                }
            }
            _ => {}
        }
    }
    (awards, revoked)
}

enum Carried {
    Done,
    Refused(Reason),
    Awarded(String),
    Revoked(String),
}

// ---------------------------------------------------------------------------------------
// The award item
// ---------------------------------------------------------------------------------------

/// The title of the upload that holds an award's credential, without its namespace.
fn file_name(award: &str) -> String {
    format!("Credential {award}.json")
}

/// A statement's ID, drawn from the request and the role it fills, so that every
/// issuer writes the same statement for one request (25 §4.3).
fn statement_id(entity: &str, request: &RequestRef, role: &str) -> String {
    let mut h: [u8; 32] = Sha256::digest(format!("{request}:{role}")).into();
    h[6] = (h[6] & 0x0f) | 0x40;
    h[8] = (h[8] & 0x3f) | 0x80;
    let hex = hex(&h[..16]);
    format!(
        "{entity}${}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn statement(entity: &str, request: &RequestRef, role: &str, mainsnak: Value) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), statement_id(entity, request, role).into());
    out.insert("type".into(), "statement".into());
    out.insert("rank".into(), "normal".into());
    out.insert("mainsnak".into(), mainsnak);
    Value::Object(out)
}

fn string_snak(property: &str, value: &str) -> Value {
    json!({"snaktype": "value", "property": property,
        "datavalue": {"type": "string", "value": value}})
}

/// A time to the second, as a request or its expiry gives it in UTC.
fn time_snak(property: &str, at: &str) -> Result<Value> {
    let whole = at.len() == 20 && at.ends_with('Z') && parse_timestamp(at).is_some();
    if !whole {
        bail!("`{at}` is not a time to the second in UTC");
    }
    Ok(json!({"snaktype": "value", "property": property,
        "datavalue": {"type": "time", "value": {
            "time": format!("+{at}"), "timezone": 0, "before": 0, "after": 0,
            "precision": 14,
            "calendarmodel": "http://www.wikidata.org/entity/Q1985727"}}}))
}

/// The award item of a grant, with every statement of 25 §3, as the issuer asks for
/// it: the server's own form of it is what is signed ([`same`]).
fn award_item(info: &Info, grant: &Grant) -> Result<Value> {
    let (item, request) = (grant.item.as_str(), &grant.request);
    let mut claims = Map::new();
    let mut add = |role: &str, mainsnak: Value| -> Result<()> {
        let property = info.role(role)?.to_owned();
        claims.insert(property, json!([statement(item, request, role, mainsnak)]));
        Ok(())
    };
    let property = |role: &str| info.role(role).map(str::to_owned);
    add(
        "achievement",
        json!({"snaktype": "value", "property": property("achievement")?,
            "datavalue": {"type": "wikibase-entityid",
                "value": {"entity-type": "item", "id": grant.achievement.item}}}),
    )?;
    add(
        "recipient",
        string_snak(&property("recipient")?, &grant.recipient),
    )?;
    add("awarded", time_snak(&property("awarded")?, &grant.awarded)?)?;
    if let Some(expires) = &grant.expires {
        add("expires", time_snak(&property("expires")?, expires)?)?;
    }
    add(
        "request",
        string_snak(&property("request")?, &request.to_string()),
    )?;
    add(
        "credential",
        string_snak(&property("credential")?, &file_name(item)),
    )?;
    let source = match &grant.name_source {
        NameSource::Holder => "self",
        NameSource::Issuer(code) => code,
    };
    let name_property = property("recipient-name")?;
    let source_property = property("name-source")?;
    let mut name = statement(
        item,
        request,
        "recipient-name",
        string_snak(&name_property, &grant.name),
    );
    name["qualifiers"] =
        json!({ source_property.clone(): [string_snak(&source_property, source)] });
    claims.insert(name_property, json!([name]));
    let label = format!("{}: {}", grant.achievement.name, grant.name);
    Ok(json!({
        "id": item,
        "type": "item",
        "labels": {info.language.clone(): {"language": info.language, "value": label}},
        "descriptions": {},
        "aliases": {},
        "claims": claims,
        "sitelinks": {},
    }))
}

// ---------------------------------------------------------------------------------------
// What the server would append, against what was meant
// ---------------------------------------------------------------------------------------

/// A snak as it is compared: what it says, without what the server adds in storing it
/// (its datatype, its hash) and without the calendar model, which the server writes as
/// the tenant names Wikidata's items.
fn plain_snak(snak: &Value) -> Value {
    let mut value = snak["datavalue"].clone();
    if value["type"] == "time"
        && let Some(v) = value["value"].as_object_mut()
    {
        v.remove("calendarmodel");
    }
    json!({"snaktype": snak["snaktype"], "property": snak["property"], "datavalue": value})
}

fn plain_statement(statement: &Value) -> Value {
    let qualifiers: BTreeMap<&String, Vec<Value>> = statement["qualifiers"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(p, snaks)| {
            (
                p,
                snaks
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(plain_snak)
                    .collect(),
            )
        })
        .collect();
    json!({
        "id": statement["id"],
        "type": statement["type"],
        "rank": statement["rank"],
        "mainsnak": plain_snak(&statement["mainsnak"]),
        "qualifiers": qualifiers,
        "references": statement.get("references").cloned().unwrap_or_else(|| json!([])),
    })
}

fn plain_claims(claims: &Value) -> BTreeMap<String, Vec<Value>> {
    claims
        .as_object()
        .into_iter()
        .flatten()
        .map(|(p, list)| {
            (
                p.clone(),
                list.as_array()
                    .into_iter()
                    .flatten()
                    .map(plain_statement)
                    .collect(),
            )
        })
        .collect()
}

fn plain_create(op: &Value) -> Value {
    let e = &op["entity"];
    json!({
        "op": op["op"], "id": op["id"],
        "entity": {"id": e["id"], "type": e["type"], "labels": e["labels"],
            "descriptions": e["descriptions"], "aliases": e["aliases"],
            "sitelinks": e["sitelinks"], "claims": plain_claims(&e["claims"])},
    })
}

/// Whether the operation the server would append says what the issuer's says: for a
/// create, the same ID, terms and statements, value for value; for statements added,
/// the same ID and statements; and in either no member the issuer's has not.
#[must_use]
pub fn same(meant: &Value, theirs: &Value) -> bool {
    let known = |v: &Value, keys: &[&str]| {
        v.as_object()
            .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
    };
    if meant["op"] == "add" {
        return known(theirs, &["op", "id", "claims"]) && plain_add(meant) == plain_add(theirs);
    }
    meant["op"] == "create"
        && known(theirs, &["op", "id", "entity"])
        && known(
            &theirs["entity"],
            &[
                "id",
                "type",
                "labels",
                "descriptions",
                "aliases",
                "claims",
                "sitelinks",
            ],
        )
        && plain_create(meant) == plain_create(theirs)
}

fn plain_add(op: &Value) -> Value {
    json!({"op": op["op"], "id": op["id"], "claims": plain_claims(&op["claims"])})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 25 §5.1, 0122 A21: a revocation request carried out marks its award revoked, and
    /// an award request keeps `awarded` after the revocation, so every pass sees every
    /// earlier revocation.
    #[test]
    fn revocations_come_from_revocation_requests() {
        let requests = vec![
            json!({"act": "award", "award": "Q5", "state": "awarded"}),
            json!({"act": "award", "award": "Q6", "state": "awarded"}),
            json!({"act": "award", "award": "Q7", "state": "pending"}),
            json!({"act": "revoke", "award": "Q0", "state": "revoked",
                "request": {"award": "Q5", "reason": "Issued in error"}}),
            json!({"act": "revoke", "award": "Q0", "state": "pending",
                "request": {"award": "Q6", "reason": "Not yet"}}),
            json!({"act": "revoke", "award": "Q0", "state": "refused",
                "request": {"award": "Q9", "reason": "No award"}}),
        ];
        let (awards, revoked) = standing_awards(&requests);
        assert_eq!(awards, BTreeSet::from([5, 6]));
        assert_eq!(revoked, BTreeSet::from([5]));
    }

    fn info() -> Info {
        let roles = [
            ("achievement", "P1"),
            ("recipient", "P2"),
            ("recipient-name", "P3"),
            ("awarded", "P4"),
            ("expires", "P5"),
            ("revoked", "P6"),
            ("request", "P7"),
            ("credential", "P8"),
            ("criteria", "P9"),
            ("name-source", "P10"),
            ("revocation-reason", "P11"),
        ];
        Info {
            base: "https://registry.example/w/rest.php/triplespace/v0".into(),
            site: "https://registry.example".into(),
            name: "Registry".into(),
            language: "en".into(),
            roles: roles
                .iter()
                .map(|(r, p)| ((*r).to_owned(), (*p).to_owned()))
                .collect(),
            validity: 365 * 86_400_000_000,
        }
    }

    fn grant() -> Grant {
        Grant {
            item: "Q40".into(),
            request: RequestRef {
                partition: "77".into(),
                offset: 41,
            },
            achievement: Achievement {
                item: "Q12".into(),
                name: "API Readiness".into(),
                description: String::new(),
                criteria: None,
            },
            recipient: "https://registry.example/user/abc".into(),
            name: "Jane Doe".into(),
            name_source: NameSource::Holder,
            awarded: "2026-12-18T10:00:00Z".into(),
            expires: Some("2028-12-18T10:00:00Z".into()),
        }
    }

    // 25 §3, §4.3; 0122 A21: the award carries every statement of the table, under IDs
    // that the request and the role give, so two issuers write the same item.
    #[test]
    fn an_award_item_has_every_statement_and_the_same_ids_whoever_builds_it() {
        let item = award_item(&info(), &grant()).unwrap();
        let claims = item["claims"].as_object().unwrap();
        let mut properties: Vec<&str> = claims.keys().map(String::as_str).collect();
        properties.sort_unstable();
        assert_eq!(properties, ["P1", "P2", "P3", "P4", "P5", "P7", "P8"]);
        assert_eq!(claims["P7"][0]["mainsnak"]["datavalue"]["value"], "77/41");
        assert_eq!(
            claims["P8"][0]["mainsnak"]["datavalue"]["value"],
            "Credential Q40.json"
        );
        assert_eq!(
            claims["P3"][0]["qualifiers"]["P10"][0]["datavalue"]["value"],
            "self"
        );
        assert_eq!(item, award_item(&info(), &grant()).unwrap());
        let id = claims["P1"][0]["id"].as_str().unwrap();
        assert!(id.starts_with("Q40$") && id.len() == 40, "{id}");
        assert_ne!(claims["P1"][0]["id"], claims["P2"][0]["id"]);
        // A time that is not whole seconds in UTC is not guessed at.
        let mut odd = grant();
        odd.expires = Some("2028-12-18".into());
        assert!(award_item(&info(), &odd).is_err());
    }

    // 0122 A21: the server's form of the create is signed only where it says what the
    // issuer's says.
    #[test]
    fn the_servers_bytes_are_signed_only_where_they_say_the_same() {
        let entity = award_item(&info(), &grant()).unwrap();
        let meant = json!({"op": "create", "id": "Q40", "entity": entity});
        // As the server stores it: datatypes, qualifier order, its own calendar model.
        let mut theirs = meant.clone();
        for (_, list) in theirs["entity"]["claims"].as_object_mut().unwrap() {
            let s = &mut list[0];
            s["mainsnak"]["datatype"] = json!("string");
            if s["mainsnak"]["datavalue"]["type"] == "time" {
                s["mainsnak"]["datavalue"]["value"]["calendarmodel"] = json!("WDQ1985727");
            }
            if s.get("qualifiers").is_some() {
                s["qualifiers-order"] = json!(["P10"]);
                s["qualifiers"]["P10"][0]["datatype"] = json!("string");
            }
        }
        assert!(same(&meant, &theirs));
        let mut other = theirs.clone();
        other["entity"]["claims"]["P2"][0]["mainsnak"]["datavalue"]["value"] =
            json!("https://registry.example/user/someone-else");
        assert!(!same(&meant, &other), "another recipient");
        let mut more = theirs.clone();
        more["entity"]["claims"]["P99"] = json!([{"id": "Q40$x", "type": "statement",
            "rank": "normal", "mainsnak": {"snaktype": "novalue", "property": "P99"}}]);
        assert!(!same(&meant, &more), "a statement that was not asked for");
        let mut extra = theirs.clone();
        extra["entity"]["redirect"] = json!("Q1");
        assert!(!same(&meant, &extra), "a member the issuer's has not");
        let mut when = theirs.clone();
        when["entity"]["claims"]["P4"][0]["mainsnak"]["datavalue"]["value"]["time"] =
            json!("+2020-01-01T00:00:00Z");
        assert!(!same(&meant, &when), "another time");
        let mut another = theirs;
        another["id"] = json!("Q41");
        assert!(!same(&meant, &another), "another ID");
    }

    // 0122 A21: a revocation's record adds the one statement and nothing else.
    #[test]
    fn a_revocation_is_signed_only_where_it_adds_the_one_statement() {
        let request = RequestRef {
            partition: "77".into(),
            offset: 50,
        };
        let mut revoked = statement(
            "Q40",
            &request,
            "revoked",
            time_snak("P6", "2026-12-19T09:00:00Z").unwrap(),
        );
        revoked["qualifiers"] = json!({"P11": [string_snak("P11", "Issued in error")]});
        let meant = json!({"op": "add", "id": "Q40", "claims": {"P6": [revoked]}});
        let mut theirs = meant.clone();
        theirs["claims"]["P6"][0]["mainsnak"]["datatype"] = json!("time");
        theirs["claims"]["P6"][0]["mainsnak"]["datavalue"]["value"]["calendarmodel"] =
            json!("WDQ1985727");
        theirs["claims"]["P6"][0]["qualifiers-order"] = json!(["P11"]);
        assert!(same(&meant, &theirs));
        let mut other = theirs.clone();
        other["id"] = json!("Q41");
        assert!(!same(&meant, &other), "another award");
        let mut more = theirs.clone();
        more["claims"]["P2"] = json!([]);
        assert!(!same(&meant, &more), "another property touched");
        let mut removes = theirs.clone();
        removes["remove"] = json!(["Q40$x"]);
        assert!(!same(&meant, &removes), "a member the issuer's has not");
        let mut why = theirs;
        why["claims"]["P6"][0]["qualifiers"]["P11"][0]["datavalue"]["value"] = json!("Fraud");
        assert!(!same(&meant, &why), "another reason");
        assert!(!same(&json!({"op": "remove"}), &json!({"op": "remove"})));
    }

    #[test]
    fn a_key_file_is_sixty_four_hexadecimal_digits() {
        let dir = std::env::temp_dir().join(format!("ts-issuer-key-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        write_seed(&dir, &[0xab; 32]).unwrap();
        assert_eq!(read_seed(&dir).unwrap(), [0xab; 32]);
        assert!(write_seed(&dir, &[1; 32]).is_err(), "never overwritten");
        std::fs::write(&dir, "not a key").unwrap();
        assert!(read_seed(&dir).is_err());
        let _ = std::fs::remove_file(&dir);
    }
}
