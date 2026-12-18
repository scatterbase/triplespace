//! The counters and short-lived state of 03 §12.3 in the server (0119 §2; 03 §9.8; 07
//! §6.3): with a Valkey that answers, the `read` class and the `badlogin` counters count
//! there and a challenge is spent there; with one configured that does not answer, the
//! `read` class counts in process and the rest in `private`, and a challenge spent there
//! is not accepted again once Valkey answers. Needs `TRIPLESPACE_TEST_DATABASE_URL` and
//! `TRIPLESPACE_TEST_VALKEY_URL`; vacuous without them.

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_accounts::challenge::{self, Unsolved};
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with, shared};
use triplespace_cache::L1;
use triplespace_cache::settings::{Checked, DEFAULT_TIMEOUT};
use triplespace_cache::state;
use triplespace_cli::instance;

const DB: &str = "tssharedcounters_test";
const HOST: &str = "librarybase.org";
/// The address the test's requests come from, and its address key (07 §6.3).
const ADDRESS: [u8; 4] = [198, 51, 100, 7];
const ADDRESS_KEY: &str = "198.51.100.7";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(DB);
    let (client, connection) = admin_config()
        .unwrap()
        .connect(NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap()
}

async fn connect(database: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(database, NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

async fn app_at(database: &str, l1: L1) -> App {
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    assert!(app.set_l1(l1));
    app
}

fn valkey(url: &str) -> L1 {
    L1::new(&Checked {
        url: url.into(),
        password: None,
        ca: None,
        timeout: DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap()
}

struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn send(router: &Router, method: &str, path: &str, form: Option<String>) -> Got {
    send_as(router, method, path, None, form).await
}

async fn send_as(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    form: Option<String>,
) -> Got {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={c}"));
    }
    if form.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let mut req = req.body(form.map_or_else(Body::empty, Body::from)).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((ADDRESS, 50000))));
    let r = router.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    Got {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A failed `password` login for Alice.
async fn fail_login(router: &Router) {
    let r = send(
        router,
        "GET",
        "/w/api.php?action=query&meta=tokens&type=login&format=json",
        None,
    )
    .await;
    let cookie = r.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .strip_prefix("triplespace_session=")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let v: Value = serde_json::from_str(&r.body).unwrap();
    let token = v["query"]["tokens"]["logintoken"].as_str().unwrap();
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("action", "clientlogin")
        .append_pair("format", "json")
        .append_pair("username", "Alice")
        .append_pair("password", "not-the-password")
        .append_pair("logintoken", token)
        .append_pair("loginreturnurl", &format!("https://{HOST}/"))
        .finish();
    let r = send_as(router, "POST", "/w/api.php", Some(&cookie), Some(form)).await;
    assert!(r.body.contains("wrongpassword"), "{}", r.body);
}

/// A challenge for `tenant`, issued and solved.
fn solved(app: &App, tenant: &str) -> (String, String) {
    let c = challenge::issue(
        app.secret(),
        "s1",
        tenant,
        scatter_challenge::Trigger::CreateAccount,
        4,
    )
    .unwrap();
    let solution = scatter_challenge::solve(&c.to_string(), 4).to_string();
    (c.to_string(), solution)
}

async fn redeem(
    app: &App,
    db: &tokio_postgres::Client,
    tenant: &str,
    c: &(String, String),
) -> Result<(), Unsolved> {
    shared::redeem(
        app,
        db,
        app.secret(),
        "s1",
        tenant,
        scatter_challenge::Trigger::CreateAccount,
        Some(&c.0),
        Some(&c.1),
    )
    .await
    .unwrap()
}

async fn rows(db: &tokio_postgres::Client, sql: &str) -> i64 {
    db.query_one(sql, &[]).await.unwrap().get(0)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn counters_and_challenges_follow_valkey() {
    let (Some(_), Ok(url)) = (admin_config(), std::env::var("TRIPLESPACE_TEST_VALKEY_URL")) else {
        eprintln!(
            "TRIPLESPACE_TEST_DATABASE_URL or TRIPLESPACE_TEST_VALKEY_URL is not set; skipping"
        );
        return;
    };
    // A tenant of this run's own, since the keys of 03 §12.3 carry no epoch to set apart
    // runs sharing one Valkey.
    let tenant = format!("sc{}", std::process::id());
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tssharedcounters-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: tenant.clone(),
        base: format!("https://{HOST}"),
        name: Some("Librarybase".into()),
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
    let db = connect(&database).await;
    let l1 = valkey(&url);
    assert!(l1.probe().await, "the test Valkey answers");
    // At the database's cache epoch, as the server takes it at start.
    l1.set_epoch(triplespace_cache::epoch::read(&db).await.unwrap());

    // 07 §6.3; 03 §12.3: with a Valkey that answers, an anonymous read is counted in
    // `rl:read:{tenant}:{address key}`, and not in process.
    let up = app_at(&database, l1.clone()).await;
    let mut policy = scatter_actors::ratelimit::RateLimitPolicy::defaults();
    policy.set(
        "read",
        "universe",
        scatter_actors::ratelimit::Limit::per_minute(5),
    );
    assert!(up.set_rate_limits(policy.clone()));
    let api = router_with(up.clone(), triplespace_api_rest::routes());
    let read_key = format!("{tenant}:{ADDRESS_KEY}");
    let shared_read = state::rate("read", &read_key);
    let path = "/w/api.php?action=query&meta=userinfo&format=json";
    let r = send(&api, "GET", path, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(l1.count(&shared_read).await.unwrap(), 1);
    assert_eq!(up.rates().count("read", &read_key), 0);

    // 07 §6.3: the limit holds across the pool. Reads another replica counted refuse
    // this one's, which has counted only one.
    for _ in 0..4 {
        l1.hit(&shared_read, Duration::from_mins(1)).await.unwrap();
    }
    let r = send(&api, "GET", path, None).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = r.headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&wait), "{wait}");

    // 0087 §2; 03 §12.3: a failed login is counted in `ch:{tenant}:bad:{key}` and
    // `ch:{tenant}:badu:{account}`, and nothing is written to `private.rate_event`.
    let roomy = app_at(&database, l1.clone()).await;
    let api = router_with(roomy.clone(), triplespace_api_rest::routes());
    fail_login(&api).await;
    assert_eq!(
        l1.count(&state::badlogin_address(&tenant, ADDRESS_KEY))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        l1.count(&state::badlogin_account(&tenant, "alice"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows(&db, "SELECT count(*) FROM private.rate_event").await,
        0
    );
    // What Valkey counted is what decides whether a login is challenged.
    for _ in 0..2 {
        l1.hit(
            &state::badlogin_address(&tenant, ADDRESS_KEY),
            Duration::from_mins(5),
        )
        .await
        .unwrap();
    }
    assert!(
        shared::badlogin_applies(&roomy, &db, &tenant, ADDRESS_KEY, "Alice")
            .await
            .unwrap()
    );

    // 03 §9.8: with a Valkey configured that does not answer, a read is counted in
    // process, and a failed login in `private.rate_event`.
    let down = app_at(&database, valkey("redis://127.0.0.1:1/0")).await;
    assert!(down.set_rate_limits(policy));
    let api = router_with(down.clone(), triplespace_api_rest::routes());
    let r = send(&api, "GET", path, None).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "the shared count is not consulted"
    );
    assert_eq!(down.rates().count("read", &read_key), 1);
    fail_login(&api).await;
    assert_eq!(
        rows(
            &db,
            "SELECT count(*) FROM private.rate_event WHERE class LIKE 'badlogin-%'"
        )
        .await,
        2
    );
    assert!(
        !shared::badlogin_applies(&down, &db, &tenant, ADDRESS_KEY, "Alice")
            .await
            .unwrap(),
        "an outage counts afresh in private"
    );

    // 0087 §3; 03 §9.8: a challenge spent while Valkey does not answer is spent in
    // `private`, and is not accepted again once Valkey answers.
    let during = solved(&down, &tenant);
    assert_eq!(redeem(&down, &db, &tenant, &during).await, Ok(()));
    assert_eq!(
        rows(&db, "SELECT count(*) FROM private.challenge_spent").await,
        1
    );
    assert_eq!(
        redeem(&up, &db, &tenant, &during).await,
        Err(Unsolved::Spent)
    );

    // 0087 §3; 03 §12.3: with a Valkey that answers, a challenge is spent there, once.
    let after = solved(&up, &tenant);
    assert_eq!(redeem(&up, &db, &tenant, &after).await, Ok(()));
    assert_eq!(
        redeem(&roomy, &db, &tenant, &after).await,
        Err(Unsolved::Spent),
        "spent on every replica"
    );
    assert_eq!(
        rows(&db, "SELECT count(*) FROM private.challenge_spent").await,
        1,
        "nothing more in private"
    );
}
