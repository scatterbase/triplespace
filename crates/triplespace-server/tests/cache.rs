//! L1 in the server (0119; 03 §9.2, §9.4, §9.8): what `siprop=triplespace` and
//! `Special:Version` report of it, and the cache epoch a rebuild moves. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`, vacuous without it; the parts that need a Valkey that
//! answers also need `TRIPLESPACE_TEST_VALKEY_URL`.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cache::L1;
use triplespace_cache::settings::Checked;
use triplespace_cli::instance;

const DB: &str = "tscache_server_test";
const HOST: &str = "librarybase.org";
const TENANT: &str = "lbwiki";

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

async fn app(database: &str) -> App {
    App::new(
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
    .unwrap()
}

/// A Valkey handle with a generous command timeout: these tests check what is reported, not
/// how fast Valkey answers, and on a loaded runner a command the request sends could take
/// longer than the 250 ms default and be reported as not answering.
fn valkey(url: &str) -> L1 {
    L1::new(&Checked {
        url: url.into(),
        password: None,
        ca: None,
        timeout: std::time::Duration::from_secs(5),
        failures: vec![],
    })
    .unwrap()
}

async fn get(router: &Router, path: &str) -> Value {
    let mut req = Request::get(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let r = router.clone().oneshot(req).await.unwrap();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn cache_report(app: &App) -> Value {
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let v = get(
        &api,
        "/w/api.php?action=query&meta=siteinfo&siprop=triplespace&format=json&formatversion=2",
    )
    .await;
    v["query"]["triplespace"]["cache"].clone()
}

async fn services(app: &App) -> Vec<String> {
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let v = get(&api, "/w/rest.php/triplespace/v0/version").await;
    v["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{} {}",
                s["name"].as_str().unwrap(),
                s["state"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn the_cache_reported_and_the_epoch_followed() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tscache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["internetdomains".into()],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: None,
    })
    .await
    .expect("instance create");

    // 0119 A1: without a Valkey, the report says so, and Special:Version lists none
    // (0077 A2).
    let plain = app(&database).await;
    triplespace_api_action::version::refresh(&plain).await;
    assert_eq!(cache_report(&plain).await, json!({"backend": "none"}));
    assert_eq!(services(&plain).await, ["PostgreSQL connected"]);

    // 0119 §2, A1: a configured Valkey that does not answer is reported as such, from
    // what the process last saw; Special:Version shows it unreachable.
    let down = app(&database).await;
    assert!(down.set_l1(valkey("redis://127.0.0.1:1/0")));
    assert_eq!(
        cache_report(&down).await,
        json!({"backend": "valkey", "answering": false})
    );
    triplespace_api_action::version::refresh(&down).await;
    assert_eq!(
        services(&down).await,
        ["PostgreSQL connected", "Valkey unreachable"]
    );

    // 0119 A5: a new database's cache epoch starts from the clock, so a database made
    // afresh beside a Valkey that kept running never meets the keys of the one before.
    let (client, connection) = tokio_postgres::connect(&database, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let start = triplespace_cache::epoch::read(&client).await.unwrap();
    assert!(
        start > 1_700_000_000_000_000,
        "microseconds since 1970: {start}"
    );

    // 03 §9.4: a rebuild's notice moves L1's epoch, and the listener reads it on connect.
    down.l0().changed("cache-epoch:5");
    assert_eq!(down.l1().epoch(), 5);
    tokio::spawn(triplespace_api_action::l0::listen(
        down.l0().clone(),
        database.clone(),
    ));
    let mut read = false;
    for _ in 0..50 {
        if down.l1().epoch() == start {
            read = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(read, "the listener reads the epoch when it connects");

    // 03 §9.4 (0119 A18): a rebuild moves the epoch on and every listening server takes it.
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    triplespace_cli::status::rebuild_database(&database, &farm)
        .await
        .unwrap();
    let moved = triplespace_cache::epoch::read(&client).await.unwrap();
    assert!(moved > start, "{moved} after {start}");
    let mut heard = false;
    for _ in 0..50 {
        if down.l1().epoch() == moved {
            heard = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(heard, "the rebuild's notice moves the epoch on");

    // With a Valkey that answers: reported answering, and listed connected with its
    // version.
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping the rest");
        return;
    };
    let up = app(&database).await;
    let l1 = valkey(&url);
    assert!(l1.probe().await);
    assert!(up.set_l1(l1));
    assert_eq!(
        cache_report(&up).await,
        json!({"backend": "valkey", "answering": true})
    );
    triplespace_api_action::version::refresh(&up).await;
    assert_eq!(
        services(&up).await,
        ["PostgreSQL connected", "Valkey connected"]
    );
}
