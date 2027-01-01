//! `assert` and `assertuser` (18 §1.8; 0012 §4, A113): a request that says whose it is, and is
//! not, is refused by every module before it does anything, with MediaWiki's codes. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_cli::instance;

const DB: &str = "tsassert_test";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
const AUTH: &str = "auth.example";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let name = &triplespace_db::scratch::name(name);
    let admin = admin_config().expect("checked by the caller");
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(name);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap()
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn setup(name: &str) -> Option<(String, PathBuf)> {
    admin_config()?;
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["wikidata".into()],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file))
}

async fn site(database: &str, key_file: &std::path::Path) -> Router {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&signing.to_bytes()),
        ServerConfig {
            mode: ServerMode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: Some(format!("https://{AUTH}")),
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let api = router_with(app, triplespace_api_rest::routes());
    api.clone()
        .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
            triplespace_client::ServiceTransport::new(api),
        )))
}

/// A client, with the cookie or the key it sends.
#[derive(Default, Clone)]
struct Client {
    cookie: Option<String>,
    bearer: Option<String>,
}

/// An answer, its `Cache-Control` and the session it set.
struct Got {
    body: Value,
    cache: String,
    cookie: Option<String>,
}

impl Got {
    /// The error's code, which the header has to say too; `ok` without one.
    fn code(&self) -> &str {
        self.body["error"]["code"].as_str().unwrap_or("ok")
    }
}

impl Client {
    async fn send(&self, router: &Router, method: &str, path: &str, ct: &str, body: String) -> Got {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, ct);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(b) = &self.bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {b}"));
        }
        let r = router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let says = |name: &str| {
            let v = r.headers().get(name)?;
            Some(v.to_str().unwrap().to_owned())
        };
        let (error, cache) = (says("mediawiki-api-error"), says("cache-control"));
        let cookie = says("set-cookie").and_then(|c| {
            let c = c.strip_prefix("triplespace_session=")?;
            Some(c.split(';').next()?.to_owned())
        });
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let code = [&body["error"]["code"], &body["errors"][0]["code"]]
            .into_iter()
            .find_map(Value::as_str);
        if path.starts_with("/w/api.php") {
            assert_eq!(code, error.as_deref(), "{body}");
        }
        Got {
            body,
            cache: cache.unwrap_or_default(),
            cookie,
        }
    }

    async fn get(&self, router: &Router, query: &str) -> Got {
        let path = format!("/w/api.php?{query}&format=json&formatversion=2");
        self.send(router, "GET", &path, "text/plain", String::new())
            .await
    }

    async fn post(&self, router: &Router, query: &str, form: &str) -> Got {
        let path = format!("/w/api.php?{query}&format=json&formatversion=2");
        let ct = "application/x-www-form-urlencoded";
        self.send(router, "POST", &path, ct, form.into()).await
    }

    async fn token(&self, router: &Router, kind: &str) -> String {
        let g = self
            .get(router, &format!("action=query&meta=tokens&type={kind}"))
            .await;
        let t = &g.body["query"]["tokens"][format!("{kind}token")];
        enc(t.as_str().unwrap_or_else(|| panic!("{}", g.body)))
    }

    /// A route of the REST API that answers with what it made.
    async fn make(&self, router: &Router, path: &str, mut body: Value) -> Value {
        let token = self.token(router, "csrf").await;
        body["token"] = json!(
            url::form_urlencoded::parse(format!("t={token}").as_bytes())
                .next()
                .unwrap()
                .1
        );
        let path = format!("/w/rest.php/triplespace/v0{path}");
        self.send(router, "POST", &path, "application/json", body.to_string())
            .await
            .body
    }
}

/// The owner's session.
async fn owner(router: &Router) -> Client {
    let mut c = Client::default();
    let g = c.get(router, "action=query&meta=tokens&type=login").await;
    c.cookie = g.cookie;
    let token = enc(g.body["query"]["tokens"]["logintoken"].as_str().unwrap());
    let form = format!(
        "username=Owner&password=owner-secret-1234&logintoken={token}&loginreturnurl=https://{HOST}/"
    );
    let g = c.post(router, "action=clientlogin", &form).await;
    assert_eq!(g.body["clientlogin"]["status"], "PASS", "{}", g.body);
    c.cookie = g.cookie;
    c
}

async fn direct(database: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(database, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// How many records the log holds.
async fn records(db: &tokio_postgres::Client) -> i64 {
    db.query_one("SELECT count(*) FROM log.record", &[])
        .await
        .unwrap()
        .get(0)
}

const ME: &str = "action=query&meta=userinfo";

// 18 §1.8: an expired session's write is refused as MediaWiki refuses it, and writes nothing.
#[tokio::test]
async fn a_write_whose_session_has_expired_is_refused() {
    let Some((database, key)) = setup(&format!("{DB}_expired")).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let r = site(&database, &key).await;
    let db = direct(&database).await;
    let owner = owner(&r).await;
    let edit = |title: &str, token: &str| format!("title={title}&text=Hello.&token={token}");
    let token = owner.token(&r, "csrf").await;

    // In the session the assertion holds, and the write is made.
    let before = records(&db).await;
    let g = owner
        .post(&r, "action=edit&assert=user", &edit("Project:One", &token))
        .await;
    assert_eq!(g.body["edit"]["result"], "Success", "{}", g.body);
    let after = records(&db).await;
    assert!(after > before);

    let n = db
        .execute(
            "UPDATE private.session SET expires = now() - interval '1 minute' WHERE id = $1",
            &[owner.cookie.as_ref().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    // With the session's token and with the one anyone has; named in the URL or the body.
    for token in [token.as_str(), "%2B%5C"] {
        let form = edit("Project:Two", token);
        for (query, form) in [
            ("action=edit&assert=user", form.clone()),
            ("action=edit", format!("{form}&assert=user")),
        ] {
            let g = owner.post(&r, query, &form).await;
            assert_eq!(g.code(), "assertuserfailed", "{}", g.body);
            assert_eq!(
                g.body["error"]["info"],
                "You are no longer logged in, so the action could not be completed."
            );
        }
        let g = owner.post(&r, "action=edit&assertuser=Owner", &form).await;
        assert_eq!(g.code(), "assertnameduserfailed", "{}", g.body);
        // Without the assertion the request gets as far as the module.
        let g = owner.post(&r, "action=edit", &form).await;
        assert!(
            ["badtoken", "permissiondenied"].contains(&g.code()),
            "{}",
            g.body
        );
    }
    assert_eq!(records(&db).await, after);

    // Every module, a login and one that there is none of among them, and before it finds
    // anything wrong with its own parameters.
    let g = owner.get(&r, "action=paraminfo&modules=main").await;
    let modules = g.body["paraminfo"]["modules"][0]["parameters"][0]["type"].clone();
    let modules = modules.as_array().unwrap();
    assert!(modules.len() > 40, "{modules:?}");
    for m in modules.iter().chain([&json!("nonesuch")]) {
        let action = format!("action={}&assert=user", m.as_str().unwrap());
        let g = owner.post(&r, &action, "").await;
        assert_eq!(g.code(), "assertuserfailed", "{m}: {}", g.body);
        let g = owner.get(&r, &action).await;
        assert_eq!(g.code(), "assertuserfailed", "{m}: {}", g.body);
    }
    assert_eq!(records(&db).await, after);
}

// 18 §1.8: what each assertion holds of: no one, a session, a key, and an account with the
// `bot` right.
#[tokio::test]
async fn each_assertion_is_held_to_who_is_asking() {
    let Some((database, key)) = setup(&format!("{DB}_who")).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let r = site(&database, &key).await;
    let anon = Client::default();
    let owner = owner(&r).await;
    // A bot with no flag yet, whose key may use one.
    let made = owner
        .make(&r, "/account/subsidiaries", json!({"name": "OwnerBot"}))
        .await;
    assert_eq!(made["created"]["name"], "OwnerBot", "{made}");
    let made = owner
        .make(
            &r,
            "/account/subsidiaries/OwnerBot/keys",
            json!({"label": "tool", "grants": ["highvolume"], "expires_days": 1}),
        )
        .await;
    let bot = Client {
        bearer: Some(made["issued"]["bearer"].as_str().unwrap().into()),
        ..Client::default()
    };

    for (who, asserted, code) in [
        (&anon, "assert=anon", "ok"),
        (&anon, "assert=user", "assertuserfailed"),
        (&anon, "assert=bot", "assertbotfailed"),
        (&anon, "assertuser=Owner", "assertnameduserfailed"),
        // The name `meta=userinfo` gives no one is no account's.
        (&anon, "assertuser=127.0.0.1", "assertnameduserfailed"),
        (&owner, "assert=anon", "assertanonfailed"),
        (&owner, "assert=user", "ok"),
        (&owner, "assert=user&assertuser=Owner", "ok"),
        (&owner, "assertuser=owner_", "ok"),
        (&owner, "assertuser=OWNER", "assertnameduserfailed"),
        (&owner, "assertuser=", "assertnameduserfailed"),
        (
            &owner,
            "assert=user&assertuser=OwnerBot",
            "assertnameduserfailed",
        ),
        (&bot, "assert=anon", "assertanonfailed"),
        (&bot, "assert=user&assertuser=OwnerBot", "ok"),
        (&bot, "assert=bot", "assertbotfailed"),
        // Any site's request is no one's (18 §1.7).
        (&owner, "assert=user&origin=*", "assertuserfailed"),
        (&owner, "assert=admin", "badvalue"),
        (&owner, "assert=", "badvalue"),
    ] {
        let g = who.get(&r, &format!("{ME}&{asserted}")).await;
        assert_eq!(g.code(), code, "{asserted}: {}", g.body);
    }

    let token = owner.token(&r, "userrights").await;
    let form = format!("user=OwnerBot&add=bot&token={token}");
    let g = owner.post(&r, "action=userrights", &form).await;
    assert_eq!(g.code(), "ok", "{}", g.body);
    let g = bot.get(&r, &format!("{ME}&assert=bot")).await;
    assert_eq!(g.code(), "ok", "{}", g.body);

    // The refusal as a message, which is the request's and not a module's (18 §2.6).
    let q = format!("{ME}&assertuser=A%20%3Cb%3E&errorformat=raw");
    let g = anon.get(&r, &q).await;
    assert!(g.body["errors"].is_array(), "{}", g.body);
    assert_eq!(
        g.body["errors"],
        json!([{
            "code": "assertnameduserfailed",
            "key": "apierror-assertnameduserfailed",
            "params": [{"plaintext": "A <b>"}],
            "module": "main",
        }])
    );

    // No proxy keeps an answer that held of no one for someone who is logged in.
    let siteinfo = "action=query&meta=siteinfo";
    let g = anon.get(&r, siteinfo).await;
    assert!(g.cache.contains("public"), "{}", g.cache);
    for asserted in ["assert=anon", "assert=user"] {
        let g = anon.get(&r, &format!("{siteinfo}&{asserted}")).await;
        assert_eq!(g.cache, "private, no-cache", "{asserted}");
    }
}
