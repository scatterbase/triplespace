//! The `read` rate class and the embedded page's one session (ADR 0057 §1.4, §4; 07 §6.2,
//! §6.3): a page of the embedded site costs one session lookup and one count, however
//! many API calls it makes; a request to the API costs one of each; a caller over its
//! limit is refused with 429 and `Retry-After`. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::instance;
use triplespace_client::{Client, ServiceTransport};

const DB: &str = "tsreadclass_test";
const HOST: &str = "librarybase.org";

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

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

struct Got {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Got {
    /// The value of the first hidden input of a name.
    fn hidden(&self, name: &str) -> String {
        let marker = format!("name=\"{name}\" value=\"");
        let at = self
            .body
            .find(&marker)
            .unwrap_or_else(|| panic!("no {name} field"));
        let rest = &self.body[at + marker.len()..];
        rest[..rest.find('"').unwrap()]
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }
}

async fn send(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    form: Option<String>,
    extra: &[(&str, &str)],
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
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let mut req = req.body(form.map_or_else(Body::empty, Body::from)).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([198, 51, 100, 7], 50000))));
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

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Logs the owner in through the API and returns the session cookie's value.
async fn log_in(router: &Router) -> String {
    let r = send(
        router,
        "GET",
        "/w/api.php?action=query&meta=tokens&type=login&format=json",
        None,
        None,
        &[],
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
    let token = v["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = send(
        router,
        "POST",
        "/w/api.php",
        Some(&cookie),
        Some(form(&[
            ("action", "clientlogin"),
            ("format", "json"),
            ("username", "Alice"),
            ("password", "owner-secret-1234"),
            ("logintoken", &token),
            ("loginreturnurl", &format!("https://{HOST}/")),
        ])),
        &[],
    )
    .await;
    assert!(r.body.contains("PASS"), "{}", r.body);
    r.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .strip_prefix("triplespace_session=")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

/// The embedded site as the server assembles it: the API's router with the site as its
/// fallback, the site calling the API in process inside the page's scope. `calls` counts
/// the sub-requests.
fn embedded(app: &App, calls: &Arc<AtomicUsize>) -> Router {
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let calls = calls.clone();
    let counted = api.clone().layer(axum::middleware::from_fn(
        move |req, next: axum::middleware::Next| {
            calls.fetch_add(1, Ordering::Relaxed);
            next.run(req)
        },
    ));
    api.fallback_service(
        triplespace_ui::router(Client::new(ServiceTransport::new(counted))).layer(
            axum::middleware::from_fn_with_state(app.clone(), triplespace_api_action::rate::page),
        ),
    )
}

async fn app_at(database: &str) -> App {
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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_page_costs_one_session_lookup_and_one_count() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsreadclass-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: "lbwiki".into(),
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
    let app = app_at(&database).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let site = embedded(&app, &calls);
    let stats = app.stats().clone();
    // The address the test's requests come from, as the counters key it (07 §6.3).
    let anon = "lbwiki:198.51.100.7";

    // 0057 §4: a signed-in page makes several API calls and looks its session up once.
    let cookie = log_in(&site).await;
    let (lookups, made) = (stats.session_lookups(), calls.load(Ordering::Relaxed));
    let r = send(
        &site,
        "GET",
        "/wiki/Special:Preferences",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Alice"), "the page is Alice's");
    let made = calls.load(Ordering::Relaxed) - made;
    assert!(made >= 3, "the page made {made} API calls");
    assert_eq!(
        stats.session_lookups() - lookups,
        1,
        "one session lookup for a page of {made} API calls"
    );

    // 0057 §4; 07 §6.2: an anonymous page is one count in the `read` class, by address
    // key, whatever its sub-requests.
    let (counted, made) = (
        app.rates().count("read", anon),
        calls.load(Ordering::Relaxed),
    );
    let r = send(&site, "GET", "/wiki/Special:RecentChanges", None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let made = calls.load(Ordering::Relaxed) - made;
    assert!(made >= 2, "the page made {made} API calls");
    assert_eq!(
        app.rates().count("read", anon) - counted,
        1,
        "one count for a page of {made} API calls"
    );
    // The site's own files are not counted.
    let counted = app.rates().count("read", anon);
    send(&site, "GET", "/ui/assets/none.css", None, None, &[]).await;
    assert_eq!(app.rates().count("read", anon), counted);

    // A request to the API itself is one count and one lookup (07 §6.2).
    let (lookups, counted) = (stats.session_lookups(), app.rates().count("read", anon));
    let path = "/w/api.php?action=query&meta=userinfo&format=json";
    let r = send(&site, "GET", path, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(app.rates().count("read", anon) - counted, 1);
    assert_eq!(stats.session_lookups(), lookups, "no credential, no lookup");
    let r = send(&site, "GET", path, Some(&cookie), None, &[]).await;
    assert!(r.body.contains("Alice"), "{}", r.body);
    assert_eq!(stats.session_lookups() - lookups, 1);

    // Who is asking is shared by a page's sub-requests and by nothing else: the next
    // request, without the cookie, is nobody's (0057 §4).
    let r = send(&site, "GET", "/wiki/Special:Preferences", None, None, &[]).await;
    assert!(!r.body.contains("Alice"));
    // A page whose form logs the viewer out looks the session up again afterwards, so
    // nothing drawn after the write is drawn for the session it ended.
    let r = send(
        &site,
        "GET",
        "/wiki/Special:UserLogout",
        Some(&cookie),
        None,
        &[],
    )
    .await;
    let token = r.hidden("token");
    let lookups = stats.session_lookups();
    let r = send(
        &site,
        "POST",
        "/wiki/Special:UserLogout",
        Some(&cookie),
        Some(form(&[("token", &token)])),
        &[],
    )
    .await;
    assert!(
        r.status.is_redirection() || r.status.is_success(),
        "{}",
        r.status
    );
    assert!(stats.session_lookups() - lookups >= 1);
    let r = send(&site, "GET", path, Some(&cookie), None, &[]).await;
    assert!(
        !r.body.contains("Alice"),
        "the session is ended: {}",
        r.body
    );

    // 07 §6.3: over the limit, 429 with `Retry-After`; the Action API's `ratelimited`.
    let limited = app_at(&database).await;
    let mut policy = scatter_actors::ratelimit::RateLimitPolicy::defaults();
    policy.set(
        "read",
        "universe",
        scatter_actors::ratelimit::Limit::per_minute(2),
    );
    assert!(limited.set_rate_limits(policy));
    let site = embedded(&limited, &calls);
    for _ in 0..2 {
        let r = send(&site, "GET", "/wiki/Special:RecentChanges", None, None, &[]).await;
        assert_eq!(r.status, StatusCode::OK, "sub-requests are not counted");
    }
    let r = send(&site, "GET", "/wiki/Special:RecentChanges", None, None, &[]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    let r = send(&site, "GET", path, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.headers["mediawiki-api-error"], "ratelimited");
    assert!(r.body.contains("\"code\":\"ratelimited\""), "{}", r.body);
    // 18 §1.7: a page of another site can read that it was refused, and when to try again.
    let any = format!("{path}&origin=*");
    let r = send(&site, "GET", &any, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    // Another address has its own count.
    let mut req = Request::get(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    assert_eq!(
        site.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    // 0057 §14: each target a purge names is one act of the `parse` class, counted
    // before any is looked at, so a page that is not there costs what one that is does.
    let purging = app_at(&database).await;
    let mut policy = scatter_actors::ratelimit::RateLimitPolicy::defaults();
    policy.set(
        "parse",
        "universe",
        scatter_actors::ratelimit::Limit::per_minute(3),
    );
    for group in ["user", "sysop", "bureaucrat"] {
        policy.set(
            "parse",
            group,
            scatter_actors::ratelimit::Limit::per_minute(1),
        );
    }
    assert!(purging.set_rate_limits(policy));
    let site = embedded(&purging, &calls);
    let purge = "/w/api.php?action=purge&format=json&formatversion=2";
    let titles = |t: &str| Some(form(&[("titles", t)]));
    let r = send(&site, "POST", purge, None, titles("Main Page|Nowhere"), &[]).await;
    assert!(r.body.contains("\"purge\":["), "{}", r.body);
    assert_eq!(purging.rates().count("parse", anon), 2);
    let r = send(&site, "POST", purge, None, titles("Main Page|Nowhere"), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "an Action API error");
    assert_eq!(r.headers["mediawiki-api-error"], "ratelimited");
    assert!(r.body.contains("\"retry-after\":"), "{}", r.body);
    // Reading is another class, and the caller's own.
    let r = send(&site, "GET", path, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK);
    // The owner holds `noratelimit`, and is not held to the row of any of its groups.
    let cookie = log_in(&site).await;
    let r = send(&site, "POST", purge, Some(&cookie), titles("A|B|C|D"), &[]).await;
    assert!(r.body.contains("\"purge\":["), "{}", r.body);
}
