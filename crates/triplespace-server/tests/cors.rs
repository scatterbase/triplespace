//! Requests to `api.php` from pages of other sites (18 §1.7; 0012 §4, A109, A111): what a
//! browser is told, whose request each one is, and who may extend the farm's list. The answers
//! are held to Wikidata's of 2026-12-31. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without
//! it.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_cli::instance;

mod common;

const DB: &str = "tscors_test";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
const AUTH: &str = "auth.example";
const TOOL: &str = "https://tools.wiki.example";
const EVIL: &str = "https://evil.example";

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

/// A page of some site, in a browser that has a cookie or a key to send.
#[derive(Default, Clone)]
struct Page {
    site: Option<&'static str>,
    cookie: Option<String>,
    bearer: Option<String>,
}

struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Got {
    fn says(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// Whether a browser lets the page read the answer to a request with credentials.
    fn readable_by(&self, site: &str) -> bool {
        self.says("access-control-allow-origin") == Some(site)
            && self.says("access-control-allow-credentials") == Some("true")
    }
}

impl Page {
    async fn send(
        &self,
        router: &Router,
        method: &str,
        path: &str,
        more: &[(&str, &str)],
        body: String,
    ) -> Got {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST);
        if let Some(s) = self.site {
            req = req.header(header::ORIGIN, s);
        }
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(b) = &self.bearer {
            req = req.header(header::AUTHORIZATION, format!("Bearer {b}"));
        }
        for (k, v) in more {
            req = req.header(*k, *v);
        }
        let r = router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let headers = r.headers().clone();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        Got {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&self, router: &Router, query: &str) -> Got {
        let path = format!("/w/api.php?{query}&format=json&formatversion=2");
        self.send(router, "GET", &path, &[], String::new()).await
    }

    async fn post(&self, router: &Router, query: &str, form: &str) -> Got {
        let path = format!("/w/api.php?{query}&format=json&formatversion=2");
        let form_type = [("content-type", "application/x-www-form-urlencoded")];
        self.send(router, "POST", &path, &form_type, form.into())
            .await
    }

    /// What a browser asks before a request it would not send unasked.
    async fn preflight(&self, router: &Router, query: &str, headers: &str) -> Got {
        let ask = [
            ("access-control-request-method", "POST"),
            ("access-control-request-headers", headers),
        ];
        let path = format!("/w/api.php?{query}");
        self.send(router, "OPTIONS", &path, &ask, String::new())
            .await
    }

    async fn rest(&self, router: &Router, method: &str, path: &str, body: &Value) -> Got {
        let path = format!("/w/rest.php/triplespace/v0{path}");
        let json_type = [("content-type", "application/json")];
        self.send(router, method, &path, &json_type, body.to_string())
            .await
    }

    async fn csrf(&self, router: &Router, query: &str) -> String {
        let g = self
            .get(router, &format!("action=query&meta=tokens{query}"))
            .await;
        let t = &g.json()["query"]["tokens"]["csrftoken"];
        t.as_str().unwrap_or_else(|| panic!("{}", g.body)).into()
    }
}

/// The owner's session, opened on the wiki itself.
async fn owner(router: &Router) -> Page {
    let mut p = Page::default();
    let cookie = |g: &Got| {
        let c = g.says("set-cookie").expect("a session")["triplespace_session=".len()..].to_owned();
        c.split(';').next().unwrap().to_owned()
    };
    let g = p.get(router, "action=query&meta=tokens&type=login").await;
    p.cookie = Some(cookie(&g));
    let token = enc(g.json()["query"]["tokens"]["logintoken"].as_str().unwrap());
    let form = format!(
        "username=Owner&password=owner-secret-1234&logintoken={token}&loginreturnurl=https://{HOST}/"
    );
    let g = p.post(router, "action=clientlogin", &form).await;
    assert_eq!(g.json()["clientlogin"]["status"], "PASS", "{}", g.body);
    p.cookie = Some(cookie(&g));
    p
}

const WHO: &str = "action=query&meta=userinfo";

fn name(g: &Got) -> String {
    let v = g.json();
    let u = &v["query"]["userinfo"];
    if u["anon"] == true || u["id"] == 0 {
        return "anonymous".into();
    }
    u["name"].as_str().unwrap_or(&g.body).into()
}

// 18 §1.7: `origin=*` is any site's request and nobody's.
#[tokio::test]
async fn any_site_is_anonymous() {
    let Some((database, key)) = setup(&format!("{DB}_any")).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let r = site(&database, &key).await;
    let mut page = owner(&r).await;
    assert_eq!(name(&page.get(&r, WHO).await), "Owner");
    page.site = Some(EVIL);

    let g = page.get(&r, &format!("{WHO}&origin=*")).await;
    assert_eq!(g.status, StatusCode::OK);
    assert_eq!(name(&g), "anonymous", "{}", g.body);
    assert_eq!(g.says("access-control-allow-origin"), Some("*"));
    assert_eq!(g.says("access-control-allow-credentials"), Some("false"));
    assert_eq!(g.says("mediawiki-login-suppressed"), Some("true"));
    assert!(
        g.says("access-control-expose-headers")
            .unwrap()
            .contains("MediaWiki-API-Error")
    );

    // No token, as Wikidata answers, and no session: neither the URL nor the body can take
    // back what the other says.
    for (query, form) in [
        ("origin=*", ""),
        ("origin=*", "origin=https%3A%2F%2Fevil.example"),
        ("x=1", "origin=*"),
    ] {
        let g = page
            .post(&r, &format!("action=query&meta=tokens&{query}"), form)
            .await;
        let v = g.json();
        assert_eq!(
            v["warnings"]["tokens"]["warnings"],
            "Tokens may not be obtained when the same-origin policy is not applied.",
            "{query} {form}: {v}"
        );
        assert!(v["query"]["tokens"].is_null(), "{v}");
        assert_eq!(g.says("set-cookie"), None);
    }
    let g = page
        .post(&r, "action=login&origin=*", "lgname=Owner&lgpassword=x")
        .await;
    assert_eq!(g.json()["login"]["result"], "Aborted", "{}", g.body);
    assert_eq!(g.says("set-cookie"), None);
    // The reader's own token is no use to it: the session it is of was dropped.
    let token = enc(&owner(&r).await.csrf(&r, "").await);
    let g = page
        .post(
            &r,
            "action=edit&origin=*",
            &format!("title=Project:X&text=x&token={token}"),
        )
        .await;
    assert_eq!(g.json()["error"]["code"], "badtoken", "{}", g.body);

    // Before that a browser asks, and the headers a page may send are MediaWiki's.
    let g = page
        .preflight(&r, "action=query&origin=*", "content-type, api-user-agent")
        .await;
    assert_eq!(g.status, StatusCode::OK);
    assert_eq!(g.says("access-control-allow-origin"), Some("*"));
    assert_eq!(
        g.says("access-control-allow-headers"),
        Some("content-type, api-user-agent")
    );
    assert_eq!(
        g.says("access-control-allow-methods"),
        Some("POST, GET, HEAD")
    );
    let g = page.preflight(&r, "action=query&origin=*", "x-foo").await;
    assert_eq!(g.says("access-control-allow-origin"), None);
    assert_eq!(
        g.says("mediawiki-cors-rejection"),
        Some("Unsupported header requested in preflight")
    );

    // A request that names no site is answered as it always was.
    let g = page.get(&r, WHO).await;
    assert_eq!(g.says("access-control-allow-origin"), None);
    assert_eq!(g.says("mediawiki-login-suppressed"), None);
}

// 18 §1.7: a logged-in request is a listed site's, and an owner of the farm lists it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_listed_site_is_logged_in() {
    let Some((database, key)) = setup(&format!("{DB}_listed")).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let r = site(&database, &key).await;
    let home = owner(&r).await;
    let tool = Page {
        site: Some(TOOL),
        ..home.clone()
    };
    let named = format!("{WHO}&origin={}", enc(TOOL));

    // The list starts empty: the request is answered, and the page cannot read it.
    let g = tool.get(&r, &named).await;
    assert_eq!(g.status, StatusCode::OK);
    assert!(!g.readable_by(TOOL));
    assert_eq!(g.says("access-control-allow-origin"), None);
    assert_eq!(g.says("mediawiki-cors-rejection"), Some("Origin mismatch"));
    assert!(
        g.headers
            .get_all(header::VARY)
            .iter()
            .any(|v| v == "Origin")
    );
    let g = tool.preflight(&r, &named, "content-type").await;
    assert_eq!(g.says("access-control-allow-origin"), None);
    assert_eq!(g.says("mediawiki-cors-rejection"), Some("Origin mismatch"));

    // Only an exact https origin is taken.
    let token = home.csrf(&r, "").await;
    let write = |list: Value| json!({"set": {"api.cors_origins": list}, "token": token});
    for bad in [
        "*",
        "null",
        "tools.wiki.example",
        "https://tools.wiki.example/",
        "https://tools.wiki.example/page",
        "https://tools.wiki.example:443",
        "https://*.wiki.example",
        "https://Tools.wiki.example",
        "https://a@tools.wiki.example",
        "http://tools.wiki.example",
        "ftp://tools.wiki.example",
    ] {
        let g = home
            .rest(
                &r,
                "PATCH",
                "/settings?scope=instance",
                &write(json!([bad])),
            )
            .await;
        assert_eq!(g.status, StatusCode::BAD_REQUEST, "{bad}: {}", g.body);
        assert_eq!(g.json()["code"], "ts-invalid-setting", "{bad}: {}", g.body);
    }
    // It is the farm's setting, not a wiki's.
    let g = home
        .rest(&r, "PATCH", "/settings", &write(json!([TOOL])))
        .await;
    assert!(!g.status.is_success(), "{}", g.body);
    let g = home
        .rest(
            &r,
            "PATCH",
            "/settings?scope=instance",
            &write(json!([TOOL, "http://localhost:5173"])),
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);

    // Now the page may ask, read who the reader is, and write as them.
    let g = tool.preflight(&r, &named, "Content-Type").await;
    assert!(g.readable_by(TOOL), "{:?}", g.headers);
    assert_eq!(g.says("access-control-allow-headers"), Some("Content-Type"));
    let g = tool.get(&r, &named).await;
    assert!(g.readable_by(TOOL), "{:?}", g.headers);
    assert_eq!(name(&g), "Owner");
    assert_eq!(g.says("timing-allow-origin"), Some(TOOL));
    assert_eq!(g.says("mediawiki-login-suppressed"), None);
    let from = format!("&origin={}", enc(TOOL));
    let token = enc(&tool.csrf(&r, &from).await);
    let g = tool
        .post(
            &r,
            &format!("action=edit{from}"),
            &format!("title=Project:X&text=x&token={token}"),
        )
        .await;
    assert_eq!(g.json()["edit"]["result"], "Success", "{}", g.body);
    assert!(g.readable_by(TOOL));

    // Where the cookie is not sent, a key says whose the request is.
    let token = home.csrf(&r, "").await;
    let g = home
        .rest(
            &r,
            "POST",
            "/account/subsidiaries",
            &json!({"name": "OwnerBot", "token": token}),
        )
        .await;
    assert!(g.status.is_success(), "{}", g.body);
    let g = home
        .rest(
            &r,
            "POST",
            "/account/subsidiaries/OwnerBot/keys",
            &json!({"label": "tool", "grants": ["editpage"], "token": token}),
        )
        .await;
    assert_eq!(g.status, StatusCode::CREATED, "{}", g.body);
    let keyed = Page {
        site: Some(TOOL),
        cookie: None,
        bearer: g.json()["issued"]["bearer"].as_str().map(Into::into),
    };
    let g = keyed.get(&r, &named).await;
    assert!(g.readable_by(TOOL));
    assert_eq!(name(&g), "OwnerBot");
    // From any site, not even a key does.
    assert_eq!(
        name(&keyed.get(&r, &format!("{WHO}&origin=*")).await),
        "anonymous"
    );

    // Another site is not let in by naming the listed one, nor by its own name.
    let evil = Page {
        site: Some(EVIL),
        ..home.clone()
    };
    let g = evil.get(&r, &named).await;
    assert_eq!(g.status, StatusCode::FORBIDDEN);
    assert_eq!(g.body, "'origin' parameter does not match Origin header\n");
    assert_eq!(g.says("access-control-allow-origin"), None);
    let g = evil.get(&r, &format!("{WHO}&origin={}", enc(EVIL))).await;
    assert!(!g.readable_by(EVIL));
    let g = home.get(&r, &named).await;
    assert_eq!(g.status, StatusCode::FORBIDDEN, "no Origin header at all");
}
