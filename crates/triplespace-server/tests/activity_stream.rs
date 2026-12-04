//! `GET /activity/stream` end to end (16 §4.4; 0020 §5, A23): a feed as server-sent
//! events. A stream opened on a wiki sends the rows written after it opened, as
//! `GET /activity` gives them, under the feed's filters, and resumes after the ID of any
//! of its events. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::instance;

const DB: &str = "tsactivitystream_test";
const TENANT: &str = "feedtest";
const HOST: &str = "feed.example";
const REST: &str = "/w/rest.php/triplespace/v0";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    let admin = admin_config().expect("checked by the caller");
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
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

async fn setup() -> Option<(String, PathBuf)> {
    admin_config()?;
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsactivitystream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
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
        providers: vec![],
        adopt: None,
        owner: Some(1),
        owner_name: "Librarybase".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file))
}

struct Client {
    router: Router,
    cookie: Option<String>,
}

impl Client {
    async fn call(&mut self, method: &str, uri: &str, form: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match form {
            Some(f) => req
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(f.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        if let Some(sc) = response.headers().get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap_or_default()
                .to_string();
            self.cookie = (!value.is_empty()).then_some(value);
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&mut self, query: &str) -> Value {
        self.call(
            "GET",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            None,
        )
        .await
        .1
    }

    async fn post(&mut self, query: &str, form: &str) -> Value {
        self.call(
            "POST",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            Some(form),
        )
        .await
        .1
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// One server-sent event: its `event`, `id` and `data` fields.
#[derive(Debug, Clone)]
struct Sse {
    event: String,
    id: String,
    data: String,
}

/// An open stream, read an event at a time.
struct Stream {
    body: Body,
    buffer: String,
}

impl Stream {
    /// The next event; comments (the keep-alive) are passed over. Panics when none comes
    /// in ten seconds.
    async fn next(&mut self) -> Sse {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let field = |name: &str| {
                    block
                        .lines()
                        .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                        .map(str::to_string)
                };
                if let (Some(event), Some(id), Some(data)) =
                    (field("event"), field("id"), field("data"))
                {
                    return Sse { event, id, data };
                }
                continue;
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                .await
                .expect("an event within ten seconds")
                .expect("the stream is open")
                .unwrap();
            self.buffer
                .push_str(&String::from_utf8_lossy(frame.data_ref().unwrap()));
        }
    }

    /// Whether nothing arrives for a poll and a half.
    async fn is_quiet(&mut self) -> bool {
        if self.buffer.contains("\nevent: ") || self.buffer.starts_with("event: ") {
            return false;
        }
        match tokio::time::timeout(Duration::from_millis(1500), self.body.frame()).await {
            Err(_) => true,
            Ok(Some(Ok(frame))) => {
                self.buffer
                    .push_str(&String::from_utf8_lossy(frame.data_ref().unwrap()));
                !self.buffer.contains("event: ")
            }
            Ok(_) => false,
        }
    }
}

// 16 §4.4; 0020 §5 (A23)
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_stream_sends_the_rows_written_after_it_opened() {
    let Some((database, key_file)) = setup().await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(&key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&signing.to_bytes()),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let router = router_with(app.clone(), triplespace_api_rest::routes());
    let mut api = Client {
        router: router.clone(),
        cookie: None,
    };
    let tokens = api.get("action=query&meta=tokens&type=login").await;
    let login = tokens["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = api
        .post(
            "action=clientlogin",
            &format!(
                "username=Librarybase&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(&login)
            ),
        )
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let csrf = api.get("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    let mut label = async |target: &str, text: &str| -> String {
        let data = json!({"labels": {"en": {"language": "en", "value": text}}});
        let out = api
            .post(
                "action=wbeditentity",
                &format!(
                    "{target}&data={}&token={}",
                    enc(&data.to_string()),
                    enc(&csrf)
                ),
            )
            .await;
        assert_eq!(out["success"], 1, "{out}");
        out["entity"]["id"].as_str().unwrap().to_string()
    };
    let open = async |uri: &str, last: Option<&str>| {
        let mut req = Request::builder()
            .uri(format!("{REST}{uri}"))
            .header(header::HOST, HOST);
        if let Some(id) = last {
            req = req.header("last-event-id", id);
        }
        router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    };
    let stream = async |uri: &str, last: Option<&str>| {
        let r = open(uri, last).await;
        assert_eq!(r.status(), StatusCode::OK, "{uri}");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "private, no-store");
        Stream {
            body: r.into_body(),
            buffer: String::new(),
        }
    };

    // Written before any stream opens: no stream sends it.
    let first = label("new=item", "Before the stream").await;

    // A stream opens with `ready`, whose ID is where it starts.
    let mut everything = stream("/activity/stream", None).await;
    let ready = everything.next().await;
    assert_eq!(ready.event, "ready", "{ready:?}");
    let start: Value = serde_json::from_str(&ready.id).expect("the ID is a vector of marks");
    assert!(
        start
            .as_object()
            .is_some_and(|m| !m.is_empty() && m.values().all(Value::is_i64)),
        "{start}"
    );
    let mut one_target = stream(&format!("/activity/stream?target=entity:{first}"), None).await;
    assert_eq!(one_target.next().await.event, "ready");

    // Two writes, to another entity and then to the first: the everything stream sends
    // both in commit order, each as `GET /activity` gives it; the one-target stream only
    // its target's.
    let second = label("new=item", "After the stream opened").await;
    label(&format!("id={first}"), "Renamed while streaming").await;
    let a = everything.next().await;
    let b = everything.next().await;
    assert_eq!((a.event.as_str(), b.event.as_str()), ("change", "change"));
    let (row_a, row_b): (Value, Value) = (
        serde_json::from_str(&a.data).unwrap(),
        serde_json::from_str(&b.data).unwrap(),
    );
    assert_eq!(row_a["target"]["id"], second.as_str(), "{row_a}");
    assert_eq!(row_a["flags"]["new"], true, "{row_a}");
    assert_eq!(row_b["target"]["id"], first.as_str(), "{row_b}");
    assert_ne!(a.id, b.id, "each event has its own ID");
    let (_, page) = api
        .call("GET", &format!("{REST}/activity?limit=2"), None)
        .await;
    assert_eq!(
        page["rows"],
        json!([row_b, row_a]),
        "the events are the feed's rows"
    );
    let only = one_target.next().await;
    let row: Value = serde_json::from_str(&only.data).unwrap();
    assert_eq!(row, row_b, "the one-target stream sends its target's row");
    assert!(one_target.is_quiet().await, "and nothing else");
    assert!(everything.is_quiet().await, "an idle stream sends nothing");

    // Resumed after `ready`, a stream sends everything written since; after the first
    // change, the second alone. `from` does what `Last-Event-ID` does.
    let mut resumed = stream("/activity/stream", Some(&ready.id)).await;
    assert_eq!(
        resumed.next().await.id,
        ready.id,
        "it opens where it resumes"
    );
    let again = resumed.next().await;
    assert_eq!((again.id.as_str(), again.data.as_str()), (&*a.id, &*a.data));
    assert_eq!(resumed.next().await.data, b.data);
    let mut later = stream(&format!("/activity/stream?from={}", enc(&a.id)), None).await;
    assert_eq!(later.next().await.event, "ready");
    assert_eq!(later.next().await.data, b.data);
    assert!(later.is_quiet().await);

    // What a stream cannot take is refused.
    for uri in [
        "/activity/stream?limit=5",
        "/activity/stream?continue=1%7C2%7C3",
        "/activity/stream?dir=newer",
        "/activity/stream?from=1%7C2%7C3",
        "/activity/stream?kind=nope",
    ] {
        let r = open(uri, None).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{uri}");
    }
    let r = open("/activity/stream", Some("not marks")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}
