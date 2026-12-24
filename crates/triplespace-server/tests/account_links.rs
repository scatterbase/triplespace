//! Public account links end to end (ADR 0122 §4; 07 §3.1), with a fake provider behind
//! [`Upstream`]: `POST /account/links` and the callback that concludes it; the global
//! Wikimedia account linked by its username and never by its central ID, GitHub and
//! LinkedIn by their keys; an identity bound to no login becoming a sign-in method; a
//! provider account that signs in to someone else refused; the username and the display
//! name following the provider's profile at the next login; and
//! `DELETE /account/links/{target}`, which erases the record; and, with those accounts,
//! credential requests (0122 §8, §9; 25 §4.1, §4.3): filing, the issuers' list with its
//! facts, and a refusal. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_actors::issuer::OAuthEndpoints;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_accounts::oauth::{
    self, BoxFuture, Client as OAuthClient, Profile, SourceUser, Upstream, UpstreamError,
};
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::instance;

const DB: &str = "tslinks_test";
const HOST: &str = "registry.example";
const TENANT: &str = "registry";
const REST: &str = "/w/rest.php/triplespace/v0";
const WIKIMEDIA: &str = "wikimedia-central";
mod common;

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    let (client, connection) = admin_config()
        .unwrap()
        .connect(NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {DB} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {DB}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(DB);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{DB}"))
        .unwrap()
}

/// What an exchange was sent: code, verifier, client ID, secret, redirect URI.
type Exchange = (String, String, String, String, String);

/// What the provider answers for a code: subject, username, display name.
type Answer = (String, String, Option<String>);

/// A provider and a source wiki that answer from tables, and remember what they were
/// sent.
#[derive(Default)]
struct Fake {
    /// code → (sub, username, display name)
    codes: Mutex<BTreeMap<String, Answer>>,
    /// username → user on the source wiki
    source: BTreeMap<String, SourceUser>,
    /// The (code, verifier, client_id, secret, redirect_uri) of each exchange.
    seen: Mutex<Vec<Exchange>>,
}

impl Upstream for Fake {
    fn identify<'a>(
        &'a self,
        _endpoints: &'a OAuthEndpoints,
        client: &'a OAuthClient,
        code: &'a str,
        verifier: &'a str,
    ) -> BoxFuture<'a, Result<Profile, UpstreamError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push((
                code.into(),
                verifier.into(),
                client.client_id.clone(),
                client.secret.clone(),
                client.redirect_uri.clone(),
            ));
            let (sub, username, name) = self
                .codes
                .lock()
                .unwrap()
                .get(code)
                .cloned()
                .ok_or_else(|| UpstreamError("invalid_grant".into()))?;
            Ok(Profile {
                sub,
                username,
                name,
            })
        })
    }

    fn source_user<'a>(
        &'a self,
        users_api: &'a str,
        username: &'a str,
    ) -> BoxFuture<'a, Result<Option<SourceUser>, UpstreamError>> {
        Box::pin(async move {
            let _ = users_api;
            Ok(self.source.get(username).cloned())
        })
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A browser: one session cookie, one address.
struct Browser {
    router: Router,
    cookie: Option<String>,
    address: SocketAddr,
}

struct Reply {
    status: StatusCode,
    location: Option<String>,
    body: Value,
}

impl Browser {
    fn new(router: &Router, address: [u8; 4]) -> Self {
        Self {
            router: router.clone(),
            cookie: None,
            address: SocketAddr::from((address, 50000)),
        }
    }

    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        ct: Option<&str>,
        body: Option<String>,
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(ct) = ct {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        let mut req = req.body(body.map_or_else(Body::empty, Body::from)).unwrap();
        req.extensions_mut().insert(ConnectInfo(self.address));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        if let Some(sc) = response.headers().get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap()
                .to_string();
            self.cookie = if value.is_empty() { None } else { Some(value) };
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Reply {
            status,
            location,
            body,
        }
    }

    async fn api(&mut self, query: &str) -> Value {
        let r = self
            .send(
                "GET",
                &format!("/w/api.php?{query}&format=json&formatversion=2"),
                None,
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn post(&mut self, form: &str) -> Value {
        let r = self
            .send(
                "POST",
                "/w/api.php",
                Some("application/x-www-form-urlencoded"),
                Some(format!("{form}&format=json&formatversion=2")),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn token(&mut self, kind: &str) -> String {
        self.api(&format!("action=query&meta=tokens&type={kind}"))
            .await["query"]["tokens"][format!("{kind}token")]
        .as_str()
        .unwrap()
        .to_string()
    }

    async fn whoami(&mut self) -> Option<String> {
        let v = self.api("action=query&meta=userinfo").await;
        let u = &v["query"]["userinfo"];
        (u["anon"].as_bool() != Some(true) && u["id"].as_u64() != Some(0))
            .then(|| u["name"].as_str().unwrap_or_default().to_string())
    }

    /// The site's door: posts the login button and follows the provider back with `code`.
    async fn sign_in(&mut self, issuer: &str, code: &str) -> Reply {
        let token = self.token("login").await;
        let r = self
            .send(
                "POST",
                &format!("{REST}/auth/{issuer}/start"),
                Some("application/x-www-form-urlencoded"),
                Some(format!(
                    "purpose=login&logintoken={}&returnto=Main_Page",
                    enc(&token)
                )),
            )
            .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
        let state = query_of(r.location.as_deref().unwrap())["state"].clone();
        self.callback(issuer, &state, code).await
    }

    /// `POST /account/links`: the provider's URL, or where a refusal sends the browser.
    async fn link_start(&mut self, issuer: &str, token: &str) -> Reply {
        self.send(
            "POST",
            &format!("{REST}/account/links"),
            Some("application/x-www-form-urlencoded"),
            Some(format!("issuer={issuer}&token={}", enc(token))),
        )
        .await
    }

    /// Links the account to the provider's account `code` stands for; the callback's reply.
    async fn link(&mut self, issuer: &str, code: &str) -> Reply {
        let token = self.token("csrf").await;
        let r = self.link_start(issuer, &token).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
        let to = r.location.as_deref().unwrap();
        assert!(!to.contains("tserror"), "{to}");
        let state = query_of(to)["state"].clone();
        self.callback(issuer, &state, code).await
    }

    /// The provider's answer, as the browser follows it back.
    async fn callback(&mut self, issuer: &str, state: &str, code: &str) -> Reply {
        self.send(
            "GET",
            &format!(
                "{REST}/auth/{issuer}/callback?state={}&code={code}",
                enc(state)
            ),
            None,
            None,
        )
        .await
    }

    async fn account(&mut self) -> Value {
        let r = self
            .send("GET", &format!("{REST}/account"), None, None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn unlink(&mut self, target: &str, token: Option<&str>) -> Reply {
        let query = token.map_or_else(String::new, |t| format!("?token={}", enc(t)));
        self.send(
            "DELETE",
            &format!("{REST}/account/links/{}{query}", enc(target)),
            None,
            None,
        )
        .await
    }
}

/// What is left of a link once it is erased, and why: the sign-in method the link was made
/// through stays (0122 A5), and its row keeps what the provider's profile last called the
/// account, privately (07 §2.7). No other column of any store holds either text.
const SIGN_IN_NAME: &str = "private.binding.name";
const SIGN_IN_USERNAME: &str = "private.binding.username";

fn query_of(url: &str) -> BTreeMap<String, String> {
    let u = url::Url::parse(url)
        .unwrap_or_else(|_| url::Url::parse(&format!("https://{HOST}{url}")).unwrap());
    u.query_pairs().into_owned().collect()
}

fn link_named<'a>(account: &'a Value, issuer: &str) -> Option<&'a Value> {
    account["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["issuer"] == issuer)
}

/// How many links the tenant's view holds.
async fn records(db: &tokio_postgres::Client) -> i64 {
    db.query_one(
        "SELECT count(*) FROM view.account_link WHERE tenant = $1",
        &[&TENANT],
    )
    .await
    .unwrap()
    .get(0)
}

fn codes_of(account: &Value, field: &str) -> Vec<String> {
    account[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["issuer"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn account_links() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tslinks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Registry".into()),
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    let code = |sub: &str, username: &str, name: Option<&str>| {
        (
            sub.to_string(),
            username.to_string(),
            name.map(str::to_owned),
        )
    };
    let fake = Arc::new(Fake {
        codes: Mutex::new(
            [
                (
                    "wm-bob",
                    code("mw:CentralAuth:5001", "Bob", Some("Bob Example")),
                ),
                ("wm-robert", code("5001", "Robert", Some("Robert Example"))),
                ("wm-carol", code("7001", "Carol", None)),
                ("gh-bob", code("583231", "octocat", Some("The Octocat"))),
                (
                    "gh-bob-renamed",
                    code("583231", "octocat", Some("Octo Cat")),
                ),
                // LinkedIn's profile has no username.
                ("li-bob", code("782bbtaQ", "", Some("Bob B."))),
            ]
            .into_iter()
            .map(|(c, p)| (c.to_string(), p))
            .collect(),
        ),
        source: BTreeMap::new(),
        seen: Mutex::default(),
    });
    let secret = Secret::derive(&[7u8; 32]);
    let pool = triplespace_db::scratch::pools(&database, 4);
    let app = App::with_upstream(
        pool.clone(),
        secret.clone(),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
        fake.clone(),
    )
    .unwrap();
    let router = router_with(app.clone(), triplespace_api_rest::routes());
    let db = pool.accounts.get().await.unwrap();
    let registry = scatter_actors::issuer::IssuerRegistry::default_registry();
    for issuer in [WIKIMEDIA, "github", "linkedin"] {
        oauth::set_client(
            &**db,
            &secret,
            registry,
            "",
            issuer,
            "client-123",
            "s3cret",
            &oauth::callback_url(&format!("https://{HOST}"), issuer),
        )
        .await
        .unwrap();
    }

    // Bob signs in with Wikimedia and makes an account. Nothing is linked by that: a
    // binding is private, and a link is never inferred from one (0007 §7).
    let mut bob = Browser::new(&router, [203, 0, 113, 21]);
    let r = bob.sign_in(WIKIMEDIA, "wm-bob").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let token = bob.token("createaccount").await;
    let v = bob
        .post(&format!(
            "action=createaccount&username=Bob&createpreservestate=1&createtoken={}&createreturnurl=https://{HOST}/",
            enc(&token)
        ))
        .await;
    assert_eq!(v["createaccount"]["status"], "PASS", "{v}");
    assert_eq!(bob.whoami().await.as_deref(), Some("Bob"));
    let a = bob.account().await;
    assert_eq!(a["links"], json!([]), "{a}");
    assert_eq!(
        codes_of(&a, "can_link"),
        [WIKIMEDIA, "github", "linkedin"],
        "every offered issuer can be linked: {a}"
    );
    let me = a["actor"]["key"].as_str().unwrap().to_string();

    // 0122 §4: only the holder's own request starts a link, in their session, with its
    // CSRF token.
    let r = bob.link_start(WIKIMEDIA, "wrong").await;
    assert!(
        r.location
            .as_deref()
            .unwrap()
            .contains("tserror=ts-oauth-state"),
        "a link needs the session's token"
    );
    let mut anon = Browser::new(&router, [203, 0, 113, 22]);
    let r = anon.link_start(WIKIMEDIA, "+\\").await;
    assert!(
        r.location
            .as_deref()
            .unwrap()
            .contains("tserror=ts-oauth-state"),
        "a link needs an account"
    );

    // The global Wikimedia account, authenticated again, is linked by its username: the
    // central ID stays on the private binding (0122 §4; 07 §1.1).
    let r = bob.link(WIKIMEDIA, "wm-bob").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        r.location.as_deref(),
        Some("/wiki/Special:Account?tsnotice=ts-link-made#linked-accounts")
    );
    let a = bob.account().await;
    assert_eq!(
        a["links"],
        json!([{
            "target": "wikimedia-central:Bob",
            "issuer": WIKIMEDIA,
            "label": "Wikimedia",
            "username": "Bob",
            "name": "Bob Example",
            "url": "https://meta.wikimedia.org/wiki/Special:CentralAuth/Bob",
        }]),
        "{a}"
    );
    assert_eq!(codes_of(&a, "can_link"), ["github", "linkedin"]);
    let row = db
        .query_one(
            "SELECT local_actor, foreign_actor, issuer, username, name
             FROM view.account_link WHERE tenant = $1",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), me);
    assert_eq!(
        row.get::<_, Option<String>>(1),
        None,
        "no key: no central ID"
    );
    assert_eq!(row.get::<_, String>(2), WIKIMEDIA);
    // Linking again changes nothing.
    let r = bob.link(WIKIMEDIA, "wm-bob").await;
    assert!(r.location.as_deref().unwrap().contains("ts-link-made"));
    assert_eq!(records(&db).await, 1);

    // A GitHub account Bob's login does not sign in with yet: linking it makes it a
    // sign-in method too, since a link is made through a binding (0122 A5), and names it
    // by its numeric ID, with the page of the login the profile gave.
    assert_eq!(codes_of(&a, "bindings"), [WIKIMEDIA]);
    let r = bob.link("github", "gh-bob").await;
    assert!(
        r.location.as_deref().unwrap().contains("ts-link-made"),
        "{:?}",
        r.location
    );
    let a = bob.account().await;
    assert_eq!(
        link_named(&a, "github"),
        Some(&json!({
            "target": "github:583231",
            "issuer": "github",
            "label": "GitHub",
            "username": "octocat",
            "name": "The Octocat",
            "url": "https://github.com/octocat",
        })),
        "{a}"
    );
    let mut bound = codes_of(&a, "bindings");
    bound.sort();
    assert_eq!(bound, ["github", WIKIMEDIA]);

    // LinkedIn gives no username and has no page the instance can name: the link shows
    // the provider and the display name.
    let r = bob.link("linkedin", "li-bob").await;
    assert!(r.location.as_deref().unwrap().contains("ts-link-made"));
    let a = bob.account().await;
    assert_eq!(
        link_named(&a, "linkedin"),
        Some(&json!({
            "target": "linkedin:782bbtaQ",
            "issuer": "linkedin",
            "label": "LinkedIn",
            "username": null,
            "name": "Bob B.",
            "url": null,
        })),
        "{a}"
    );
    assert_eq!(codes_of(&a, "can_link"), Vec::<String>::new());
    assert_eq!(records(&db).await, 3);
    // 0126 §3; 03 §9.11: what each link says is where the search after an erasure sees it.
    common::held_first(&database, &["Bob Example", "octocat", "The Octocat"]).await;

    // A foreign account is linked to at most one local account: Carol cannot link the
    // GitHub account that signs in to Bob.
    let mut carol = Browser::new(&router, [203, 0, 113, 23]);
    carol.sign_in(WIKIMEDIA, "wm-carol").await;
    let token = carol.token("createaccount").await;
    let v = carol
        .post(&format!(
            "action=createaccount&username=Carol&createpreservestate=1&createtoken={}&createreturnurl=https://{HOST}/",
            enc(&token)
        ))
        .await;
    assert_eq!(v["createaccount"]["status"], "PASS", "{v}");
    let r = carol.link("github", "gh-bob").await;
    assert_eq!(
        r.location.as_deref(),
        Some("/wiki/Special:Account?tserror=ts-oauth-bound-elsewhere#linked-accounts")
    );
    assert_eq!(carol.account().await["links"], json!([]));
    // A profile with no display name links without one.
    let r = carol.link(WIKIMEDIA, "wm-carol").await;
    assert!(r.location.as_deref().unwrap().contains("ts-link-made"));
    let a = carol.account().await;
    assert_eq!(a["links"][0]["target"], "wikimedia-central:Carol");
    assert_eq!(a["links"][0]["name"], Value::Null);
    assert_eq!(records(&db).await, 4);

    // A global rename is carried to the link at the holder's next login, and so is a new
    // display name (0122 §4): the old record is erased, so the old name is in no history.
    let before: i64 = db
        .query_one(
            "SELECT \"offset\" FROM view.account_link WHERE tenant = $1 AND username = 'Bob'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let mut bob2 = Browser::new(&router, [203, 0, 113, 24]);
    let r = bob2.sign_in(WIKIMEDIA, "wm-robert").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(bob2.whoami().await.as_deref(), Some("Bob"));
    let a = bob2.account().await;
    assert_eq!(
        link_named(&a, WIKIMEDIA),
        Some(&json!({
            "target": "wikimedia-central:Robert",
            "issuer": WIKIMEDIA,
            "label": "Wikimedia",
            "username": "Robert",
            "name": "Robert Example",
            "url": "https://meta.wikimedia.org/wiki/Special:CentralAuth/Robert",
        })),
        "{a}"
    );
    assert_eq!(records(&db).await, 4, "the link moved; none was added");
    let erased: i16 = db
        .query_one(
            "SELECT r.erased FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'actors' AND r.\"offset\" = $2",
            &[&TENANT, &before],
        )
        .await
        .unwrap()
        .get(0);
    assert_ne!(erased, 0, "the record under the old name is erased");
    // 0126 §3: no column of any store holds the display name the erased record gave.
    common::held_only(&database, &["Bob Example"], &[], "after the link moved").await;
    common::held_first(&database, &["Robert Example"]).await;
    // The same through the link flow: GitHub now gives another display name.
    let r = bob2.link("github", "gh-bob-renamed").await;
    assert!(r.location.as_deref().unwrap().contains("ts-link-made"));
    let a = bob2.account().await;
    assert_eq!(link_named(&a, "github").unwrap()["name"], "Octo Cat");
    assert_eq!(records(&db).await, 4);
    common::held_only(&database, &["The Octocat"], &[], "after the name changed").await;
    common::held_first(&database, &["octocat", "Octo Cat"]).await;

    // Unlinking erases the link (0007 §7). It takes the session's token, removes only
    // the caller's own link, and leaves the sign-in method.
    let r = bob2.unlink("github:583231", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);
    let carols = carol.token("csrf").await;
    let r = carol.unlink("github:583231", Some(&carols)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let token = bob2.token("csrf").await;
    let r = bob2.unlink("github:583231", Some(&token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body, json!({"unlinked": "github:583231"}));
    // 0126 §2; 03 §9.10: a link is erased through the path an edit's erasure takes, so
    // the erased record's tag is queued for the caches and its table for the VACUUM.
    let views = pool.server.get().await.unwrap();
    let purged: i64 = views
        .query_one(
            "SELECT count(*) FROM ops.purge
             WHERE tenant = $1 AND reason = 'erase' AND tag LIKE 'record:%'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert!(purged > 0, "the erased link's record is purged");
    // The erasure deletes the link's row itself, as replaying the erased record does.
    let rows: i64 = views
        .query_one(
            "SELECT count(*) FROM view.account_link
             WHERE tenant = $1 AND foreign_actor = 'github:583231'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 0, "the erased link has no row");
    let vacuums: i64 = views
        .query_one(
            "SELECT count(*) FROM ops.erase_vacuum WHERE relation LIKE 'log.%'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        vacuums > 0,
        "the erased link's table is queued for the VACUUM"
    );
    // 0126 §3; 03 §9.11: and what the link said is in no store but the sign-in method's
    // own row, which unlinking leaves.
    common::held_only(
        &database,
        &["octocat", "Octo Cat"],
        &[SIGN_IN_NAME, SIGN_IN_USERNAME],
        "after the unlink",
    )
    .await;
    let a = bob2.account().await;
    assert_eq!(link_named(&a, "github"), None, "{a}");
    assert_eq!(codes_of(&a, "can_link"), ["github"]);
    assert!(
        codes_of(&a, "bindings").contains(&"github".to_string()),
        "the sign-in method stays"
    );
    let r = bob2.unlink("github:583231", Some(&token)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-link", "{}", r.body);
    // A link by name is unlinked by the name it is listed under.
    let r = bob2.unlink("wikimedia-central:Robert", Some(&token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(records(&db).await, 2);
    common::held_only(
        &database,
        &["Robert Example"],
        &[SIGN_IN_NAME],
        "after the unlink by name",
    )
    .await;
    // And linked again.
    let r = bob2.link("github", "gh-bob").await;
    assert!(r.location.as_deref().unwrap().contains("ts-link-made"));
    assert_eq!(records(&db).await, 3);

    // 0122 §4; 25 §2.1: a credential registry asks a new holder for links as soon as the
    // account is made, and the authentication that made it stands in for authenticating
    // again while it is under five minutes old.
    let mut alice = Browser::new(&router, [203, 0, 113, 25]);
    let lt = alice.token("login").await;
    let v = alice
        .post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&lt)
        ))
        .await;
    assert_eq!(v["clientlogin"]["status"], "PASS", "{v}");
    // Off the registry, a new account is not sent anywhere, and linking always goes to
    // the provider: Carol's sign-in is as old as her account.
    let token = carol.token("csrf").await;
    let r = carol.link_start("linkedin", &token).await;
    assert!(
        r.location
            .as_deref()
            .unwrap()
            .starts_with("https://www.linkedin.com/"),
        "{:?}",
        r.location
    );
    let prefs = carol
        .send("GET", &format!("{REST}/account/preferences"), None, None)
        .await;
    assert!(
        prefs.body["preferences"]["timezone"].is_object()
            && prefs.body["preferences"]["credentials.name"].is_null(),
        "a wiki that awards nothing asks for no name: {}",
        prefs.body
    );
    let token = alice.token("csrf").await;
    let base = alice
        .send("GET", &format!("{REST}/settings"), None, None)
        .await
        .body["base"]
        .clone();
    let r = alice
        .send(
            "PATCH",
            &format!("{REST}/settings"),
            Some("application/json"),
            Some(
                json!({"set": {"credentials.registry": true}, "base": base, "token": token})
                    .to_string(),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    fake.codes.lock().unwrap().insert(
        "gh-dana".into(),
        code("990001", "dana-dev", Some("Dana Dev")),
    );
    let mut dana = Browser::new(&router, [203, 0, 113, 26]);
    dana.sign_in("github", "gh-dana").await;
    let token = dana.token("createaccount").await;
    let v = dana
        .post(&format!(
            "action=createaccount&username=Dana&createpreservestate=1&createtoken={}&createreturnurl=https://{HOST}/",
            enc(&token)
        ))
        .await;
    assert_eq!(v["createaccount"]["status"], "PASS", "{v}");
    assert_eq!(
        v["createaccount"]["tslinkprompt"], true,
        "the site offers linking next: {v}"
    );
    assert_eq!(
        dana.account().await["links"],
        json!([]),
        "nothing is linked unasked"
    );
    // The account she just signed in with links at once, with no trip to GitHub.
    let token = dana.token("csrf").await;
    let r = dana.link_start("github", &token).await;
    assert_eq!(
        r.location.as_deref(),
        Some("/wiki/Special:Account?tsnotice=ts-link-made#linked-accounts")
    );
    let a = dana.account().await;
    assert_eq!(
        link_named(&a, "github"),
        Some(&json!({
            "target": "github:990001",
            "issuer": "github",
            "label": "GitHub",
            "username": "dana-dev",
            "name": "Dana Dev",
            "url": "https://github.com/dana-dev",
        })),
        "{a}"
    );
    // 07 §3.1; 0122 §4: the public profile shows anyone the links, and nothing private.
    let key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Dana'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let mut stranger = Browser::new(&router, [203, 0, 113, 27]);
    let r = stranger
        .send("GET", &format!("{REST}/actor/{}", enc(&key)), None, None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body,
        json!({
            "key": key,
            "name": "Dana",
            "kind": "registered",
            "status": "active",
            "links": [{
                "target": "github:990001",
                "issuer": "github",
                "label": "GitHub",
                "username": "dana-dev",
                "name": "Dana Dev",
                "url": "https://github.com/dana-dev",
            }],
            "subsidiaries": [],
            // 0122 §6: on a registry the profile is the user page, and says which
            // issuer's link an award requires.
            "registry": {"required_link": "wikimedia-central"},
        }),
        "the profile is the public record and no more"
    );
    // The route takes a name as well as a key.
    let by_name = stranger
        .send("GET", &format!("{REST}/actor/Dana"), None, None)
        .await;
    assert_eq!(by_name.body, r.body, "{}", by_name.body);
    let r = stranger
        .send("GET", &format!("{REST}/actor/nobody:0"), None, None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "actor-not-found", "{}", r.body);
    // Any other account she links by signing in to it.
    let r = dana.link_start(WIKIMEDIA, &token).await;
    assert!(
        r.location
            .as_deref()
            .unwrap()
            .starts_with("https://meta.wikimedia.org/"),
        "{:?}",
        r.location
    );
    // 0122 §7; 25 §3: a holder may give a name themselves. It is a preference, so
    // private, and a registry offers it.
    let r = dana
        .send(
            "PATCH",
            &format!("{REST}/account/preferences"),
            Some("application/json"),
            Some(
                json!({"set": {"credentials.name": "Dana D. Developer"}, "token": token})
                    .to_string(),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let prefs = dana
        .send("GET", &format!("{REST}/account/preferences"), None, None)
        .await;
    let name = &prefs.body["preferences"]["credentials.name"];
    assert_eq!(name["value"], "Dana D. Developer", "{name}");
    assert_eq!(name["group"], "interface", "{name}");
    let a = dana.account().await;
    assert!(
        !a.to_string().contains("Dana D. Developer"),
        "the account's public links do not carry it: {a}"
    );
    let rows = db
        .query(
            "SELECT 1 FROM log.record
             WHERE position(convert_to('Dana D. Developer', 'UTF8') in body) > 0",
            &[],
        )
        .await
        .unwrap();
    assert!(rows.is_empty(), "nothing in the log holds the name");
    // Once the sign-in is older than five minutes, it no longer stands in.
    let unlinked = dana.unlink("github:990001", Some(&token)).await;
    assert_eq!(unlinked.status, StatusCode::OK, "{}", unlinked.body);
    db.execute(
        "UPDATE private.binding SET added = now() - interval '6 minutes'
         WHERE issuer = 'github' AND subject = '990001'",
        &[],
    )
    .await
    .unwrap();
    let r = dana.link_start("github", &token).await;
    assert!(
        r.location
            .as_deref()
            .unwrap()
            .starts_with("https://github.com/login/oauth/authorize"),
        "{:?}",
        r.location
    );

    // 0122 §8, §9, A16–A18; 25 §4.1, §4.3: credential requests. Carol is staff, Bob an
    // issuer, and Dana a holder with the required link.
    fake.codes.lock().unwrap().insert(
        "wm-dana".into(),
        code("9001", "Dana W", Some("Dana Developer")),
    );
    let r = dana.link(WIKIMEDIA, "wm-dana").await;
    assert!(
        r.location.as_deref().unwrap().contains("ts-link-made"),
        "{:?}",
        r.location
    );
    let rights = alice.token("userrights").await;
    for (user, group) in [("Carol", "credential-staff"), ("Bob", "credential-issuer")] {
        let v = alice
            .post(&format!(
                "action=userrights&user={user}&add={group}&token={}",
                enc(&rights)
            ))
            .await;
        assert_eq!(v["error"], Value::Null, "{v}");
    }
    let requests = format!("{REST}/credential/requests");
    let file = |token: &str, holder: &str| {
        json!({"act": "award", "achievement": "Q12", "holder": holder,
            "name": "Dana D. Developer", "name_source": "self",
            "reason": "Completed the course", "token": token})
        .to_string()
    };
    // Filing is an account's, with the right.
    let r = stranger
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(file("+\\", "Dana W")),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    let dana_token = dana.token("csrf").await;
    let r = dana
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(file(&dana_token, "Dana W")),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = dana.send("GET", &requests, None, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let carol_token = carol.token("csrf").await;
    let r = carol
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(file("wrong", "Dana W")),
        )
        .await;
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);
    // A request without what its act needs is not filed.
    let r = carol
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(json!({"act": "award", "achievement": "Q12", "token": carol_token}).to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(
        r.body["code"], "ts-credential-request-invalid",
        "{}",
        r.body
    );
    // Carol files one: it is pending, and its award's ID is minted with it (A17).
    let r = carol
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(file(&carol_token, "Dana W")),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let filed = r.body["request"].clone();
    assert_eq!(filed["state"], "pending", "{filed}");
    assert_eq!(filed["act"], "award", "{filed}");
    assert_eq!(filed["request"]["holder"], "Dana W", "{filed}");
    let id = filed["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 26, "128 random bits in z-base-32: {id}");
    let award = filed["award"].as_str().unwrap().to_string();
    assert!(
        award
            .strip_prefix('Q')
            .is_some_and(|n| n.parse::<u64>().is_ok()),
        "{award}"
    );
    assert!(filed["partition"].as_u64().is_some(), "{filed}");
    let under: i64 = db
        .query_one(
            "SELECT count(*) FROM log.record WHERE key = $1 AND \"offset\" = $2",
            &[
                &format!("credential:{id}"),
                &i64::try_from(filed["offset"].as_u64().unwrap()).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(under, 1, "the request is keyed by its identifier");
    // A second award request is given the next ID.
    let r = carol
        .send(
            "POST",
            &requests,
            Some("application/json"),
            Some(file(&carol_token, "Nobody")),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let other = r.body["request"].clone();
    assert_ne!(other["award"], filed["award"], "{other}");
    let other_id = other["id"].as_str().unwrap().to_string();

    // Whoever files requests reads them with their states, and without the facts.
    let r = carol.send("GET", &requests, None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let listed = r.body["requests"].as_array().unwrap().clone();
    assert_eq!(listed.len(), 2, "{}", r.body);
    assert_eq!(listed[0]["id"], other_id.as_str(), "newest first");
    assert!(
        listed.iter().all(|e| e.get("facts").is_none()),
        "{}",
        r.body
    );
    assert_eq!(listed[1]["reason"], "Completed the course");
    // 0128 §1 (A9): whoever filed it is an actor, its key and the name its reader may see.
    let who = &listed[1]["actor"];
    assert_eq!(
        who["key"].as_str(),
        carol.account().await["actor"]["key"].as_str(),
        "{who}"
    );
    assert!(who["name"].as_str().is_some_and(|n| !n.is_empty()), "{who}");

    // An issuer reads each pending request with what its checks need (A16): the holder
    // the required link's name resolves to, the links, and the name the holder
    // provided, which no public route gives.
    let r = bob2.send("GET", &requests, None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let listed = r.body["requests"].as_array().unwrap().clone();
    let facts = &listed[1]["facts"];
    assert_eq!(facts["entitled"], true, "{facts}");
    assert_eq!(facts["required_link"], WIKIMEDIA, "{facts}");
    let holder = &facts["holder"];
    assert_eq!(holder["key"], key.as_str(), "{facts}");
    assert_eq!(
        holder["account"],
        format!("https://{HOST}/user/{}", key.split_once(':').unwrap().1).as_str(),
        "{facts}"
    );
    assert_eq!(holder["vanished"], false, "{facts}");
    assert_eq!(holder["own_name"], "Dana D. Developer", "{facts}");
    assert!(
        holder["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["issuer"] == WIKIMEDIA
                && l["username"] == "Dana W"
                && l["name"] == "Dana Developer"
                // 0122 A21: the login issuer by name, for the words a credential shows.
                && l["issuer_name"].as_str().is_some_and(|n| !n.is_empty() && n != WIKIMEDIA)),
        "{facts}"
    );
    assert_eq!(
        listed[0]["facts"]["holder"],
        Value::Null,
        "no account is linked as Nobody"
    );

    // An issuer refuses the request that names no one; only an issuer may, only with a
    // reason of 25 §4.3, and only once.
    let refusal = format!("{requests}/{other_id}/refusal");
    let refuse = |token: &str, reason: &str| {
        json!({"reason": reason, "comment": "No such holder", "token": token}).to_string()
    };
    let r = carol
        .send(
            "POST",
            &refusal,
            Some("application/json"),
            Some(refuse(&carol_token, "ts-credential-recipient")),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let bob_token = bob2.token("csrf").await;
    let r = bob2
        .send(
            "POST",
            &refusal,
            Some("application/json"),
            Some(refuse(&bob_token, "because")),
        )
        .await;
    assert_eq!(
        r.body["code"], "ts-credential-request-invalid",
        "{}",
        r.body
    );
    let r = bob2
        .send(
            "POST",
            &refusal,
            Some("application/json"),
            Some(refuse(&bob_token, "ts-credential-recipient")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["refused"], true, "{}", r.body);
    let r = bob2
        .send(
            "POST",
            &refusal,
            Some("application/json"),
            Some(refuse(&bob_token, "ts-credential-name")),
        )
        .await;
    assert_eq!(
        r.body["refused"], false,
        "a second refusal appends nothing: {}",
        r.body
    );
    let r = bob2
        .send(
            "POST",
            &format!("{requests}/nosuchrequest/refusal"),
            Some("application/json"),
            Some(refuse(&bob_token, "ts-credential-recipient")),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let r = carol.send("GET", &requests, None, None).await;
    let listed = r.body["requests"].as_array().unwrap().clone();
    assert_eq!(listed[0]["state"], "refused", "{}", r.body);
    assert_eq!(
        listed[0]["refusal"],
        json!({"reason": "ts-credential-recipient", "comment": "No such holder"}),
        "{}",
        r.body
    );
    assert_eq!(listed[1]["state"], "pending", "{}", r.body);
    let under: i64 = db
        .query_one(
            "SELECT count(*) FROM log.record WHERE key = $1",
            &[&format!("credential:{other_id}")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(under, 2, "the request and one refusal");
    // 25 §4.1: nothing projects `request`, so the public log shows that a request was
    // filed and for which achievement, and not whom it names.
    let v = stranger.api("action=query&list=logevents&lelimit=50").await;
    let events = v["query"]["logevents"].to_string();
    assert!(events.contains("credential"), "{events}");
    assert!(
        !events.contains("Dana D. Developer") && !events.contains("Nobody"),
        "{events}"
    );
    let r = stranger
        .send(
            "GET",
            &format!("{REST}/record/{}/{}", filed["partition"], filed["offset"]),
            None,
            None,
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "the registry's log is not a published partition: {}",
        r.body
    );
    let _ = std::fs::remove_dir_all(&dir);
}
