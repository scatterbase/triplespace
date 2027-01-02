//! The thread routes end to end (0019 §9; 18 §3.2): starting a thread on a page's talk
//! page, reading it in tree order, replies, statuses, collapsing, editing with a base,
//! pinning and the talk page's listing, and the refusals. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{instance, settings};

const DB: &str = "tsthreads_test";
const HOST: &str = "librarybase.org";
mod common;

const TENANT: &str = "lbwiki";
const REST: &str = "/w/rest.php/triplespace/v0";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

/// A fresh database for one test; each test in this file has its own, so they run in
/// parallel.
async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = triplespace_db::scratch::name(&format!("{DB}_{name}"));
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
    triplespace_db::scratch::drop_at_thread_end(&db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap()
}

/// Lowers the tenant's registration challenge, as `tools/acl_check.sh` does: 8 bits rising to
/// 10, thousands of hashes rather than millions. The default of 20 bits, one more for each
/// account from the same address (0087 §4), costs a debug build about five seconds per
/// account and double for the next; what is under test here is not proof-of-work.
async fn cheap_challenge(database: &str, key_file: &std::path::Path) {
    for (key, value) in [("challenge.bits", "8"), ("challenge.max_bits", "10")] {
        settings::run(settings::Settings::Set(settings::Set {
            at: settings::Where {
                key_file: key_file.to_path_buf(),
                database: database.to_string(),
                tenant: Some(TENANT.into()),
                instance: false,
            },
            key: key.into(),
            value: value.into(),
            default: false,
            lock: false,
            tenancy: false,
            summary: None,
        }))
        .await
        .expect("settings set");
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A client with one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl Client {
    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Option<String>,
        extra: &[(header::HeaderName, &str)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        for (name, value) in extra {
            req = req.header(name, *value);
        }
        let mut req = req.body(body.map_or_else(Body::empty, Body::from)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        if let Some(sc) = headers.get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap()
                .to_string();
            self.cookie = if value.is_empty() { None } else { Some(value) };
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Reply {
            status,
            headers,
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
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn api_post(&mut self, form: &str) -> Value {
        let r = self
            .send(
                "POST",
                "/w/api.php",
                Some("application/x-www-form-urlencoded"),
                Some(format!("{form}&format=json&formatversion=2")),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let body = body.map(|b| b.to_string());
        let ct = body.as_ref().map(|_| "application/json");
        self.send(method, &format!("{REST}{path}"), ct, body, &[])
            .await
    }

    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn threads_over_rest() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database("rest").await;
    let dir = std::env::temp_dir().join(format!("tsthreads-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Library Base".into()),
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
    cheap_challenge(&database, &dir.join("triplespace.key")).await;
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let writer_app = app.clone();
    let mut c = Client {
        router: router_with(app, triplespace_api_rest::routes()),
        cookie: None,
    };

    // Anyone may read; writing needs an account.
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Hi", "target": {"kind": "page", "id": 1}, "text": "x"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(
        c.rest("GET", "/thread/999999", None).await.status,
        StatusCode::NOT_FOUND
    );

    let t = c.api("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = c
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let token = c.csrf().await;

    // A page to talk about.
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=What%20we%20cover.&createonly=1&token={}",
            enc(&token)
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().expect("the page was created");

    // A session's write needs its token.
    let start = json!({"subject": "why_is P31 wrong", "target": {"kind": "page", "id": page}, "text": "Because."});
    let r = c.rest("POST", "/thread", Some(start.clone())).await;
    assert_eq!(r.body["code"], "badtoken", "{}", r.body);

    let mut with = start.clone();
    with["token"] = json!(token);
    let r = c.rest("POST", "/thread", Some(with)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    assert!(
        r.body["title"]
            .as_str()
            .unwrap()
            .ends_with("/Why is P31 wrong"),
        "{}",
        r.body
    );

    // Replies, a status, and a collapse.
    let path = format!("/thread/{thread}");
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": opening, "text": "Really?", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply = r.body["revid"].as_u64().unwrap();
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": reply, "text": "Yes.", "status": "resolved", "token": token})),
        )
        .await;
    let answer = r.body["revid"].as_u64().unwrap();
    let r = c
        .rest("POST", &format!("{path}/post"), Some(json!({"text": "Off topic.", "collapse": {"first": reply, "last": answer}, "token": token})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": 12_345_678, "text": "?", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-not-a-post", "{}", r.body);
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"text": "x", "status": "nonsense", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-unknown-status", "{}", r.body);

    // The thread in tree order.
    let r = c.rest("GET", &path, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let t = &r.body;
    assert_eq!(t["subject"], "Why is P31 wrong");
    assert_eq!(t["status"], "resolved");
    assert_eq!(t["category"], "closed");
    assert_eq!(t["home"]["talk_page"]["ns"], 5, "{t}");
    assert_eq!(t["home"]["talk_page"]["title"], "Scope");
    let posts = t["posts"].as_array().unwrap();
    let ids: Vec<u64> = posts.iter().map(|p| p["id"].as_u64().unwrap()).collect();
    assert_eq!(ids[..3], [opening, reply, answer]);
    assert_eq!(posts[2]["depth"], 2);
    assert_eq!(posts[1]["collapsed"], true);
    assert_eq!(posts[0]["content"], "Because.");
    assert_eq!(posts[3]["collapse"]["first"], reply);
    let base = t["base"].as_u64().unwrap();

    // An edit needs a base, and the thread as it stands.
    let r = c
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": "Because, really.", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-base-required", "{}", r.body);
    let r = c
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": "Because, really.", "base": 1, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    let r = c
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": "Because, really.", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let base = r.body["base"].as_u64().unwrap();
    let r = c.rest("GET", &path, None).await;
    assert_eq!(r.body["posts"][0]["content"], "Because, really.");
    assert!(r.body["posts"][0]["updated"].is_string());

    // Pin it, and read the talk page's listing: a second thread, pinned first.
    let r = c
        .rest("POST", &format!("{path}/pin"), Some(json!({"target": {"kind": "page", "id": page}, "base": base, "summary": "FAQ", "token": token})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mut second = start.clone();
    second["subject"] = json!("Another question");
    second["token"] = json!(token);
    assert_eq!(
        c.rest("POST", "/thread", Some(second)).await.status,
        StatusCode::CREATED
    );
    let talk = c.rest("GET", &path, None).await.body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let r = c.rest("GET", &format!("/page/{talk}/threads"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let listed = r.body["threads"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], thread);
    assert!(listed[0]["pinned"].is_string());
    assert_eq!(listed[0]["category"], "closed");
    assert_eq!(listed[1]["subject"], "Another question");
    assert_eq!(
        c.rest("GET", &format!("/page/{page}/threads"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Rename keeps the date.
    let base = c.rest("GET", &path, None).await.body["base"]
        .as_u64()
        .unwrap();
    let r = c
        .rest(
            "POST",
            &format!("{path}/rename"),
            Some(json!({"subject": "P31 is fine", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["title"].as_str().unwrap().ends_with("/P31 is fine"));

    // Every thread record is an activity row on the thread (16 §6.1). The talk page's
    // history is composite: its threads' rows, oldest first here.
    let r = c
        .rest("GET", &format!("/page/{talk}/history?dir=newer"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let rows = r.body["rows"].as_array().unwrap();
    let ops: Vec<&str> = rows
        .iter()
        .map(|row| row["summary"]["op"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(
        ops,
        [
            "create", "post", "post", "post", "edit", "pin", "create", "rename"
        ],
        "{}",
        r.body
    );
    assert_eq!(rows[0]["target"]["id"], thread.to_string());
    assert_eq!(rows[0]["flags"]["new"], true);
    assert_eq!(rows[0]["log"]["type"], "create");
    assert!(rows[0]["logid"].is_u64(), "{}", rows[0]);
    assert!(rows[1].get("logid").is_none() && rows[1].get("log").is_none());
    assert_eq!(rows[5]["log"]["action"], "pin");
    assert_eq!(rows[7]["log"]["type"], "move");
    // A thread's own history is its rows; the subject page's is its own.
    let r = c
        .rest("GET", &format!("/page/{thread}/history"), None)
        .await;
    assert_eq!(r.body["rows"].as_array().unwrap().len(), 7, "{}", r.body);
    let r = c.rest("GET", &format!("/page/{page}/history"), None).await;
    assert_eq!(r.body["rows"].as_array().unwrap().len(), 1, "{}", r.body);
    assert_eq!(
        c.rest("GET", "/page/999999/history", None).await.status,
        StatusCode::NOT_FOUND
    );
    // The log events, in the log; posts are not log events.
    let l = c
        .api("action=query&list=logevents&leprop=type%7Ctitle%7Cids&lelimit=50")
        .await;
    let events: Vec<String> = l["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{}/{}",
                e["type"].as_str().unwrap_or("?"),
                e["action"].as_str().unwrap_or("?")
            )
        })
        .collect();
    for want in ["create/create", "thread/pin", "move/move"] {
        assert!(events.iter().any(|e| e == want), "{want} in {events:?}");
    }
    assert!(!events.iter().any(|e| e.starts_with("thread/post")));
    // Recent changes show posts as edits to the thread.
    let rc = c
        .api("action=query&list=recentchanges&rcprop=title%7Cids&rclimit=50")
        .await;
    assert!(
        rc["query"]["recentchanges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["revid"] == reply && e["ns"] == 214),
        "{rc}"
    );

    // `prop=revisions` lists a thread's revisions, and each one's content is the thread as
    // it stood after it (0041 §5): the `GET /thread` body.
    let title = c.rest("GET", &path, None).await.body["title"]
        .as_str()
        .unwrap()
        .to_string();
    let r = c
        .api(&format!(
            "action=query&prop=revisions&titles={}&rvprop=ids%7Ccontent&rvslots=main&rvlimit=50&rvdir=newer",
            enc(&format!("Thread:{title}"))
        ))
        .await;
    let revs = r["query"]["pages"][0]["revisions"].as_array().unwrap();
    assert_eq!(revs.len(), 7, "{r}");
    let as_of = |k: usize| -> Value {
        let slot = &revs[k]["slots"]["main"];
        assert_eq!(slot["contentmodel"], "triplespace-thread", "{slot}");
        serde_json::from_str(slot["content"].as_str().unwrap()).unwrap()
    };
    assert_eq!(as_of(0)["posts"].as_array().unwrap().len(), 1);
    assert_eq!(as_of(0)["status"], "open");
    assert_eq!(as_of(2)["status"], "resolved");
    assert!(as_of(4)["home"]["pinned"].is_null());
    assert!(as_of(5)["home"]["pinned"].is_string());
    assert_eq!(as_of(6)["subject"], "P31 is fine");
    let cmp = c
        .api(&format!("action=compare&fromrev={opening}&torev={reply}"))
        .await;
    assert!(cmp["compare"]["body"].is_string(), "{cmp}");
    // `action=parse` on the thread and on its talk page: the posts, each rendered in its
    // own markup, assembled (0019 A39), with the talk wikitext as `prop=wikitext`.
    let parsed = c
        .api(&format!(
            "action=parse&pageid={thread}&prop=text|wikitext|sections|revid"
        ))
        .await;
    let html = parsed["parse"]["text"].as_str().expect("text").to_string();
    assert!(
        html.starts_with("<div class=\"mw-parser-output\"><div class=\"ts-thread\""),
        "{html}"
    );
    assert!(
        !html.contains("<h2"),
        "a thread page has no thread heading: {html}"
    );
    assert!(html.contains("Really?"), "{html}");
    assert!(
        html.contains("<p class=\"ts-post__sig\"><a href=\"/wiki/User:Alice\">Alice</a> (<a href=\"/wiki/User_talk:Alice\">talk</a>) "),
        "{html}"
    );
    let wikitext = parsed["parse"]["wikitext"].as_str().expect("wikitext");
    assert!(
        wikitext.starts_with(
            "== P31 is fine ==\nStatus: resolved\nBecause, really. [[User:Alice|Alice]]"
        ),
        "{wikitext}"
    );
    // The collapsed range, in both: a hat titled with the collapsing post's first line.
    assert!(
        wikitext.contains("\n{{collapse top|Off topic.}}\n:Really? ")
            && wikitext.contains("\n{{collapse bottom}}\nOff topic. "),
        "{wikitext}"
    );
    assert!(
        html.contains("<p class=\"ts-thread__status\">Status: resolved</p>"),
        "{html}"
    );
    assert!(
        html.contains(
            "<details class=\"ts-hat\"><summary>Off topic.</summary><div class=\"ts-post\" id=\"post-"
        ),
        "{html}"
    );
    assert!(
        html.contains("data-depth=\"2\"><div class=\"ts-markdown\"><p>Yes.</p>"),
        "{html}"
    );
    assert_eq!(parsed["parse"]["sections"], json!([]), "{parsed}");
    let talk_id = c.rest("GET", &path, None).await.body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let parsed = c
        .api(&format!(
            "action=parse&pageid={talk_id}&prop=text|wikitext|sections"
        ))
        .await;
    let html = parsed["parse"]["text"].as_str().expect("text");
    assert!(
        html.contains("<h2 id=\"P31_is_fine\">P31 is fine</h2>"),
        "{html}"
    );
    assert_eq!(
        parsed["parse"]["sections"][0]["line"], "P31 is fine",
        "{parsed}"
    );
    assert_eq!(parsed["parse"]["sections"][0]["anchor"], "P31_is_fine");
    // The talk page's wikitext is its threads', this one first (it is pinned).
    assert!(
        parsed["parse"]["wikitext"]
            .as_str()
            .is_some_and(|t| t.starts_with(wikitext) && t.contains("\n\n== Another question ==\n")),
        "{parsed}"
    );
    assert_eq!(
        parsed["parse"]["sections"].as_array().map(Vec::len),
        Some(2)
    );
    // As of an earlier revision: the thread before the reply.
    let old = c
        .api(&format!("action=parse&oldid={opening}&prop=text|wikitext"))
        .await;
    let old_html = old["parse"]["text"].as_str().expect("text");
    assert!(!old_html.contains("Really?"), "{old_html}");

    // A post's text can be revision-deleted now that it has an activity row.
    let off_topic = c.rest("GET", &path, None).await.body["posts"][3]["id"]
        .as_u64()
        .unwrap();
    let h = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={off_topic}&hide=content&reason=Spam&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true, "{h}");
    let mut viewer = Client {
        router: c.router.clone(),
        cookie: None,
    };
    let r = viewer.rest("GET", &path, None).await;
    let hidden = r.body["posts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == off_topic)
        .unwrap();
    assert_eq!(hidden["texthidden"], true, "{hidden}");
    assert!(hidden["content"].is_null(), "{hidden}");

    // Another actor's post, written through the one writer as Bob: Alice holds
    // `ts-editpost` (as `owner`), so she may edit it, and the post then names her.
    let bob_key = format!(
        "{}:8",
        triplespace_cli::common::issuer_at(&database, TENANT)
            .await
            .unwrap()
    );
    let bob = {
        let store = writer_app.store();
        let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
        let w = triplespace_api_ingest::threads::write(
            store,
            writer_app.pipeline(),
            &mut cx,
            &scatter_ingest::Request::new(
                TENANT,
                scatter_ingest::Attestation::by(&bob_key),
                triplespace_api_action::edit::now_micros(),
            ),
            triplespace_api_ingest::threads::ThreadWrite {
                thread: Some(thread),
                op: scatter_threads::ThreadOp::Post {
                    in_reply_to: Some(opening),
                    status: None,
                    media_type: None,
                    heading: None,
                    collapse: None,
                    uncollapse: None,
                    imported_from: None,
                },
                text: Some("Bob here.".into()),
                writer: scatter_threads::Writer::Editor,
                limits: scatter_threads::Limits::default(),
                date: None,
                signer: None,
            },
        )
        .await
        .unwrap();
        scatter_projection::Backend::commit(store, cx)
            .await
            .unwrap();
        w.revid
    };
    let read = c.rest("GET", &path, None).await;
    let alice = read.body["posts"][0]["attributedTo"].clone();
    let base = read.body["base"].as_u64().unwrap();
    let r = c
        .rest(
            "PUT",
            &format!("{path}/post/{bob}"),
            Some(json!({"text": "Bob here, typo fixed.", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let read = c.rest("GET", &path, None).await;
    let post = read.body["posts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == bob)
        .unwrap()
        .clone();
    assert_eq!(post["attributedTo"], bob_key, "{post}");
    assert_eq!(post["content"], "Bob here, typo fixed.");
    assert_eq!(post["editedBy"], json!([alice]), "{post}");
    // By name too with `html=1`, for the site's "edited by" note (19 §6.1).
    let shown = c.rest("GET", &format!("{path}?html=1"), None).await;
    let named = shown.body["posts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == bob)
        .unwrap();
    assert_eq!(named["editors"], json!(["Alice"]), "{named}");
    // Her own edits name nobody.
    assert!(read.body["posts"][0].get("editedBy").is_none());

    // ACLs, as the moderation modules will write them (0023 §3–§5); written to view.acl
    // directly here, since those modules do not exist yet.
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let acl = |target: String, group: &'static str, kind: &'static str, extra: Option<Value>| {
        let db = &db;
        async move { common::write_acl(db, TENANT, &target, group, kind, extra).await }
    };
    let pages: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'pages'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let pages = scatter_log_postgres::ids::partition_from_db(pages);
    let offset_of = |revid: u64| {
        let db = &db;
        async move {
            let r = i64::try_from(revid).unwrap();
            db.query_one(
                "SELECT latest_offset FROM view.post WHERE tenant = $1 AND revid = $2",
                &[&TENANT, &r],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        }
    };
    let mut anon = Client {
        router: c.router.clone(),
        cookie: None,
    };

    // A reply's text hidden from everyone but `owner`, which Alice is in; the answer's
    // author hidden by the suppression group, which nobody is in and `owner` does not
    // read as (0016 A37).
    let reply_offset = offset_of(reply).await;
    acl(
        format!("acl:record:{pages}:{reply_offset}"),
        "owner",
        "moderation",
        Some(json!({"parts": ["text"]})),
    )
    .await;
    let answer_offset = offset_of(answer).await;
    acl(
        format!("acl:record:{pages}:{answer_offset}"),
        "suppress",
        "moderation",
        Some(json!({"parts": ["attestation"]})),
    )
    .await;
    let note = |body: &Value, id: u64| {
        body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .unwrap()
    };
    let read = anon.rest("GET", &path, None).await;
    // A thread is a page: its public answer carries the page's tag, which restricting or
    // deleting it queues, and its tenant's (03 §9.6; 0014 A36).
    let tags = read.headers["cache-tag"].to_str().unwrap();
    assert!(tags.contains(&format!("page:{thread}")), "{tags}");
    assert!(tags.contains("tenant:"), "{tags}");
    let seen = read.body;
    assert_eq!(note(&seen, reply)["texthidden"], true, "{seen}");
    assert_eq!(note(&seen, reply)["content"], Value::Null);
    assert_eq!(note(&seen, answer)["userhidden"], true);
    assert_eq!(note(&seen, answer)["attributedTo"], Value::Null);
    assert_eq!(note(&seen, answer)["content"], "Yes.");
    let seen = c.rest("GET", &path, None).await.body;
    assert_eq!(note(&seen, reply)["texthidden"], true);
    assert_eq!(
        note(&seen, reply)["content"],
        "Really?",
        "the group sees the text"
    );
    assert_eq!(note(&seen, answer)["attributedTo"], Value::Null);

    // A deleted thread: 410 outside its deletion group, readable and marked for it, off
    // the listing for everyone else, and closed to every write.
    acl(format!("acl:page:{thread}"), "owner", "moderation", None).await;
    let r = anon.rest("GET", &path, None).await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.body);
    assert_eq!(r.body["code"], "ts-thread-deleted");
    let r = c.rest("GET", &path, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["deleted"], true);
    let listed = anon
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await
        .body;
    assert_eq!(listed["threads"].as_array().unwrap().len(), 1, "{listed}");
    let listed = c
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await
        .body;
    assert_eq!(listed["threads"][0]["deleted"], true, "{listed}");
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"text": "Still here?", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.body);
    assert_eq!(r.body["code"], "ts-thread-deleted");

    // A confidential thread is absent for those outside its group; `owner` reads it by
    // definition (0016 A37).
    let other = listed["threads"][1]["id"].as_u64().unwrap();
    acl(format!("acl:page:{other}"), "board", "confidential", None).await;
    let r = anon.rest("GET", &format!("/thread/{other}"), None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-thread-not-found");
    let listed = anon
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await
        .body;
    assert_eq!(listed["threads"].as_array().unwrap().len(), 0, "{listed}");
    let r = c.rest("GET", &format!("/thread/{other}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A deleted page takes no new threads, and its talk page answers 410 outside the
    // group that deleted it.
    acl(
        format!("acl:page:{page}"),
        "suppress",
        "moderation",
        Some(json!({"talk": true})),
    )
    .await;
    let mut fresh = start.clone();
    fresh["subject"] = json!("A third question");
    fresh["token"] = json!(token);
    let r = c.rest("POST", "/thread", Some(fresh)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-target");
    let r = c.rest("GET", &format!("/page/{talk}/threads"), None).await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.body);
}

/// A fresh instance with Alice signed in: her client, its CSRF token, and a page to talk
/// about.
async fn signed_in(tag: &str) -> (Client, String, u64) {
    let (c, token, page, _) = signed_in_at(tag).await;
    (c, token, page)
}

/// [`signed_in`], and the database's address.
async fn signed_in_at(tag: &str) -> (Client, String, u64, String) {
    let database = fresh_database(tag).await;
    let dir = std::env::temp_dir().join(format!("tsthreads-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Library Base".into()),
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
    cheap_challenge(&database, &dir.join("triplespace.key")).await;
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let mut c = Client {
        router: router_with(app, triplespace_api_rest::routes()),
        cookie: None,
    };
    let t = c.api("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = c
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let token = c.csrf().await;
    let e = c
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=What%20we%20cover.&createonly=1&token={}",
            enc(&token)
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().expect("the page was created");
    (c, token, page, database)
}

/// An imported post is history (16 §6.1; 0090 A10): its activity row shows at the post's
/// original time, so recent changes and contributions do not show a converted discussion
/// as new.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_imported_post_shows_at_its_original_time() {
    use scatter_threads::{ImportedFrom, Limits, Target, ThreadOp, Writer};
    use triplespace_api_ingest::threads::{ThreadWrite, write};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope) = signed_in("importtime").await;
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let database = url
        .rsplit_once('/')
        .map(|(head, _)| {
            format!(
                "{head}/{}",
                triplespace_db::scratch::name(&format!("{DB}_importtime"))
            )
        })
        .unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(&database, 2),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let issuer = triplespace_cli::common::issuer_at(&database, TENANT)
        .await
        .unwrap();
    let store = app.store();
    let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
    let w = write(
        store,
        app.pipeline(),
        &mut cx,
        &scatter_ingest::Request::new(
            TENANT,
            scatter_ingest::Attestation::by(&format!("{issuer}:7")),
            triplespace_api_action::edit::now_micros(),
        ),
        ThreadWrite {
            thread: None,
            op: ThreadOp::Create {
                name: "Merge proposal".into(),
                target: Target::Page(scope),
                also: Vec::new(),
                status: None,
                pinned: false,
                media_type: Some(scatter_threads::WIKITEXT.into()),
                imported_from: Some(ImportedFrom {
                    page: Some("Talk:Scope".into()),
                    timestamp: Some("2019-04-12T09:30:00Z".into()),
                    ..ImportedFrom::default()
                }),
            },
            text: Some("Merge these? [[User:Alice|Alice]] 09:30, 12 April 2019 (UTC)".into()),
            writer: Writer::Import,
            limits: Limits::default(),
            date: Some("2019-04-12".into()),
            signer: None,
        },
    )
    .await
    .unwrap();
    scatter_projection::Backend::commit(store, cx)
        .await
        .unwrap();
    // A reply written here, now.
    let r = c
        .rest(
            "POST",
            &format!("/thread/{}/post", w.thread),
            Some(json!({"inReplyTo": w.revid, "text": "Still open?", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply = r.body["revid"].as_u64().unwrap();

    let stamp = |v: &Value, list: &str, revid: u64| -> String {
        v["query"][list]
            .as_array()
            .and_then(|a| a.iter().find(|e| e["revid"] == revid))
            .and_then(|e| e["timestamp"].as_str())
            .unwrap_or_else(|| panic!("no row for {revid} in {v}"))
            .to_string()
    };
    let rc = c
        .api("action=query&list=recentchanges&rcprop=ids|timestamp|title&rclimit=50")
        .await;
    assert_eq!(stamp(&rc, "recentchanges", w.revid), "2019-04-12T09:30:00Z");
    // Its own time, whatever year this runs in.
    assert!(
        stamp(&rc, "recentchanges", reply).as_str() > "2026-",
        "{rc}"
    );
    // Newest first: the reply is above the imported post.
    let order: Vec<u64> = rc["query"]["recentchanges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["revid"].as_u64())
        .collect();
    let at = |r: u64| order.iter().position(|x| *x == r).unwrap();
    assert!(at(reply) < at(w.revid), "{rc}");
    let uc = c
        .api("action=query&list=usercontribs&ucuser=Alice&ucprop=ids|timestamp&uclimit=50")
        .await;
    assert_eq!(stamp(&uc, "usercontribs", w.revid), "2019-04-12T09:30:00Z");
}

/// A `create` that lists the thread elsewhere and pins it is the `create`, an `attach` for
/// each listing and a `pin`, each a log event of its own (16 §6.1; 0019 A37), written
/// together or not at all.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_creates_listings_and_pin_are_events_of_their_own() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope) = signed_in("alsoevents").await;
    let maps = new_page(&mut c, &token, "Project:Maps").await;
    let atlas = new_page(&mut c, &token, "Project:Atlas").await;
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"subject": "Coverage", "target": {"kind": "page", "id": scope},
                "also": [{"kind": "page", "id": maps}, {"kind": "page", "id": atlas}],
                "pinned": true, "text": "Maps too?", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();

    // The thread as before: its home pinned, its two listings, one post.
    let read = c.rest("GET", &format!("/thread/{thread}"), None).await;
    assert!(read.body["home"]["pinned"].is_string(), "{}", read.body);
    assert_eq!(read.body["listings"].as_array().unwrap().len(), 2);
    assert_eq!(read.body["posts"].as_array().unwrap().len(), 1);
    assert_eq!(read.body["posts"][0]["id"], opening);
    // The answer's base is the last record's, so the next write follows on.
    assert_eq!(read.body["base"], r.body["base"]);

    // Four log events, oldest first: the create, the two listings, the pin.
    let log = c
        .api(&format!(
            "action=query&list=logevents&letitle={}&ledir=newer&lelimit=50",
            enc(&format!("Thread:{}", read.body["title"].as_str().unwrap()))
        ))
        .await;
    let events: Vec<String> = log["query"]["logevents"]
        .as_array()
        .expect("logevents")
        .iter()
        .map(|e| {
            format!(
                "{}/{}",
                e["type"].as_str().unwrap_or("?"),
                e["action"].as_str().unwrap_or("?")
            )
        })
        .collect();
    assert_eq!(
        events,
        [
            "create/create",
            "thread/attach",
            "thread/attach",
            "thread/pin"
        ],
        "{log}"
    );
    let ids: std::collections::BTreeSet<u64> = log["query"]["logevents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["logid"].as_u64())
        .collect();
    assert_eq!(ids.len(), 4, "each has its own log ID: {log}");
    // A listing's talk page has the thread's events in its log (0019 A35), its own
    // attach among them, naming it.
    let on_maps = c
        .api("action=query&list=logevents&letitle=Project_talk:Maps&letype=thread&lelimit=50")
        .await;
    let here: Vec<&Value> = on_maps["query"]["logevents"]
        .as_array()
        .expect("logevents")
        .iter()
        .filter(|e| e["action"] == "attach" && e["params"]["target"]["id"] == maps)
        .collect();
    assert_eq!(here.len(), 1, "{on_maps}");

    // All or nothing: a listing that is refused writes no thread at all.
    let before = c
        .rest(
            "GET",
            &format!("/page/{}/threads", read.body["home"]["talk_page_id"]),
            None,
        )
        .await
        .body["threads"]
        .as_array()
        .unwrap()
        .len();
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"subject": "Twice", "target": {"kind": "page", "id": scope},
                "also": [{"kind": "page", "id": scope}], "text": "x", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let after = c
        .rest(
            "GET",
            &format!("/page/{}/threads", read.body["home"]["talk_page_id"]),
            None,
        )
        .await
        .body["threads"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(after, before, "the create was rolled back with its listing");
}

/// A talk page in one read (0019 A38): `GET /page/{id}/threads?posts=html` gives each
/// thread as `GET /thread/{id}?html=1` does; and siteinfo reports the depth a thread
/// indents to and the statuses a post may set (14 §2.1).
#[tokio::test]
async fn a_talk_page_in_one_read() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope, database) = signed_in_at("oneread").await;
    let mut ids = Vec::new();
    for (subject, text) in [
        ("Coverage", "Maps too? See [[Project:Scope]]."),
        ("Dates", "Before 1900?"),
    ] {
        let r = c
            .rest(
                "POST",
                "/thread",
                Some(json!({"subject": subject, "target": {"kind": "page", "id": scope}, "text": text, "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        ids.push(r.body["thread"].as_u64().unwrap());
    }
    let talk = c
        .rest("GET", &format!("/thread/{}", ids[0]), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();

    // Without `posts`, the listing as before.
    let plain = c.rest("GET", &format!("/page/{talk}/threads"), None).await;
    assert!(
        plain.body["threads"][0].get("thread").is_none(),
        "{}",
        plain.body
    );
    // With `posts=html`, each entry carries the thread exactly as its own read gives it.
    let full = c
        .rest("GET", &format!("/page/{talk}/threads?posts=html"), None)
        .await;
    assert_eq!(full.status, StatusCode::OK, "{}", full.body);
    let listed = full.body["threads"].as_array().expect("threads");
    assert_eq!(listed.len(), 2, "{}", full.body);
    for entry in listed {
        let id = entry["id"].as_u64().unwrap();
        let own = c.rest("GET", &format!("/thread/{id}?html=1"), None).await;
        assert_eq!(entry["thread"], own.body, "thread {id}");
        assert!(entry["thread"]["posts"][0]["html"].is_string());
    }
    // `posts=1` leaves the rendering out.
    let raw = c
        .rest("GET", &format!("/page/{talk}/threads?posts=1"), None)
        .await;
    assert!(raw.body["threads"][0]["thread"]["posts"][0]["content"].is_string());
    assert!(
        raw.body["threads"][0]["thread"]["posts"][0]
            .get("html")
            .is_none()
    );
    let bad = c
        .rest("GET", &format!("/page/{talk}/threads?posts=all"), None)
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);

    // Siteinfo: the statuses in menu order, and no depth until the instance sets one.
    let si = c.api("action=query&meta=siteinfo&siprop=triplespace").await;
    let thread = &si["query"]["triplespace"]["thread"];
    assert!(thread["max_depth"].is_null(), "{si}");
    let names: Vec<&str> = thread["statuses"]
        .as_array()
        .expect("statuses")
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(names[..3], ["open", "in-progress", "blocked"], "{si}");
    let resolved = thread["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "resolved")
        .unwrap();
    assert_eq!(resolved["category"], "closed", "{si}");
    settings::run(settings::Settings::Set(settings::Set {
        at: settings::Where {
            // signed_in_at("oneread")'s instance key.
            key_file: std::env::temp_dir()
                .join(format!("tsthreads-oneread-{}", std::process::id()))
                .join("triplespace.key"),
            database: database.clone(),
            tenant: None,
            instance: true,
        },
        key: "thread.max_depth".into(),
        value: "3".into(),
        default: false,
        lock: false,
        tenancy: false,
        summary: None,
    }))
    .await
    .expect("set thread.max_depth");
    let si = c.api("action=query&meta=siteinfo&siprop=triplespace").await;
    assert_eq!(si["query"]["triplespace"]["thread"]["max_depth"], 3, "{si}");
}

/// The text and media type of each post, in tree order.
async fn posts(c: &mut Client, thread: u64) -> (Vec<(String, String)>, u64) {
    let r = c.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let posts = r.body["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["content"].as_str().unwrap_or_default().to_string(),
                p["mediaType"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    (posts, r.body["base"].as_u64().unwrap())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn signatures_and_markup() {
    // 14 §1.6; 0019 A28.
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, page) = signed_in("markup").await;

    // A trailing signature is removed without comment.
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Scope", "target": {"kind": "page", "id": page}, "text": "Does this cover maps? --~~~~", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let path = format!("/thread/{thread}/post");
    let r = c
        .rest(
            "POST",
            &path,
            Some(json!({"inReplyTo": opening, "text": "It does. ~~~~ and ~~~ stay mid-text in markdown. \u{2014} ~~~~~\n", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A post that is only a signature is empty, unless it sets a status.
    let r = c
        .rest("POST", &path, Some(json!({"text": "~~~~", "token": token})))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-empty-post", "{}", r.body);
    let r = c
        .rest(
            "POST",
            &path,
            Some(json!({"text": " ~~~~ ", "status": "resolved", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A markdown tenant refuses a wikitext post.
    let r = c
        .rest(
            "POST",
            &path,
            Some(json!({"text": "'''Bold'''", "mediaType": "text/x-wiki", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-bad-media-type", "{}", r.body);

    let (p, _) = posts(&mut c, thread).await;
    assert_eq!(
        p[0],
        ("Does this cover maps?".into(), "text/markdown".into())
    );
    assert_eq!(
        p[1].0, "It does. ~~~~ and ~~~ stay mid-text in markdown.",
        "only the trailing signature goes"
    );
    assert_eq!(p[2].0, "");

    // The tenant switches to wikitext: new posts are wikitext and get the pre-save
    // transform; the markdown posts keep their markup.
    let base = c.rest("GET", "/settings", None).await.body["base"].clone();
    let r = c
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"thread.markup": "wikitext"}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let si = c.api("action=query&meta=siteinfo&siprop=triplespace").await;
    assert_eq!(
        si["query"]["triplespace"]["thread"]["markup"], "wikitext",
        "{si}"
    );
    let r = c
        .rest(
            "POST",
            &path,
            Some(json!({"inReplyTo": opening, "text": "'''Yes.''' <small>Struck by ~~~</small> --~~~~", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let wikitext_post = r.body["revid"].as_u64().unwrap();
    let r = c
        .rest(
            "POST",
            &path,
            Some(json!({"text": "plain", "mediaType": "text/markdown", "token": token})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-bad-media-type", "{}", r.body);

    let (p, base) = posts(&mut c, thread).await;
    let w = p
        .iter()
        .find(|(t, _)| t.starts_with("'''Yes.'''"))
        .expect("the wikitext post");
    assert_eq!(w.1, "text/x-wiki");
    assert_eq!(
        w.0, "'''Yes.''' <small>Struck by [[User:Alice|Alice]] ([[User talk:Alice|talk]])</small>",
        "a mid-text signature expands; the trailing one is removed"
    );
    assert_eq!(
        p[0].1, "text/markdown",
        "posts keep the markup they were written in"
    );

    // An edit takes its post's markup without naming it, and loses a trailing signature.
    let r = c
        .rest(
            "PUT",
            &format!("/thread/{thread}/post/{wikitext_post}"),
            Some(json!({"text": "'''Yes, really.''' ~~~~", "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let (p, base) = posts(&mut c, thread).await;
    assert!(
        p.iter()
            .any(|(t, m)| t == "'''Yes, really.'''" && m == "text/x-wiki"),
        "{p:?}"
    );

    // Back to markdown: editing the opening post keeps it markdown.
    let r = c
        .rest(
            "PUT",
            &format!("/thread/{thread}/post/{opening}"),
            Some(
                json!({"text": "Does this cover maps and atlases?", "base": base, "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let (p, _) = posts(&mut c, thread).await;
    assert_eq!(
        p[0],
        (
            "Does this cover maps and atlases?".into(),
            "text/markdown".into()
        )
    );

    // Read for display: each post rendered by its own markup.
    let r = c
        .rest("GET", &format!("/thread/{thread}?html=1"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let html: Vec<&str> = r.body["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["html"].as_str().unwrap_or_default())
        .collect();
    assert!(html[0].contains("ts-markdown"), "{}", html[0]);
    assert!(
        html.iter()
            .any(|h| h.contains("<b>Yes, really.</b>") && h.contains("mw-parser-output")),
        "{html:?}"
    );
    assert!(
        c.rest("GET", &format!("/thread/{thread}"), None).await.body["posts"][0]
            .get("html")
            .is_none(),
        "html only when asked"
    );
}

/// Creates a document page and answers its ID.
async fn new_page(c: &mut Client, token: &str, title: &str) -> u64 {
    let e = c
        .api_post(&format!(
            "action=edit&title={title}&text=x&createonly=1&token={}",
            enc(token)
        ))
        .await;
    e["edit"]["pageid"].as_u64().expect("created")
}

/// A thread's current base.
async fn thread_base(c: &mut Client, thread: u64) -> u64 {
    c.rest("GET", &format!("/thread/{thread}"), None).await.body["base"]
        .as_u64()
        .unwrap()
}

/// A page's history as `(log action or "edit", revid)` pairs, newest first.
async fn history(c: &mut Client, talk: u64) -> Vec<(String, u64)> {
    let r = c
        .rest("GET", &format!("/page/{talk}/history?limit=50"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["log"]["action"]
                    .as_str()
                    .map_or_else(|| "edit".to_string(), str::to_string),
                row["revid"].as_u64().unwrap_or(0),
            )
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn a_talk_pages_history_is_composite() {
    // 16 §6.1; 14 §1.3, §3.7.
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope) = signed_in("history").await;
    let maps = new_page(&mut c, &token, "Project:Maps").await;
    let atlas = new_page(&mut c, &token, "Project:Atlas").await;

    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Coverage", "target": {"kind": "page", "id": scope}, "text": "Maps too?", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": opening, "text": "Yes.", "token": token})),
        )
        .await;
    let reply = r.body["revid"].as_u64().unwrap();
    let b = thread_base(&mut c, thread).await;
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/attach"),
            Some(json!({"target": {"kind": "page", "id": maps}, "base": b, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let t = c.rest("GET", &format!("/thread/{thread}"), None).await.body;
    let scope_talk = t["home"]["talk_page_id"].as_u64().unwrap();
    let maps_talk = t["listings"][0]["talk_page_id"].as_u64().unwrap();

    // Listed, the thread brings its whole history to the listing page.
    let h = history(&mut c, maps_talk).await;
    assert_eq!(
        h.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["attach", "edit", "create"],
        "{h:?}"
    );
    assert_eq!(h[1].1, reply);
    assert_eq!(
        h,
        history(&mut c, scope_talk).await,
        "the home shows the same rows"
    );

    // Detached, it takes its rows away; the detach stays on the page it left.
    let b = thread_base(&mut c, thread).await;
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/detach"),
            Some(json!({"target": {"kind": "page", "id": maps}, "base": b, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let h = history(&mut c, maps_talk).await;
    assert_eq!(
        h.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["detach"],
        "{h:?}"
    );
    assert_eq!(history(&mut c, scope_talk).await.len(), 4);

    // Moved, it takes its rows to its new home; the move stays on the old one too.
    let b = thread_base(&mut c, thread).await;
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/move"),
            Some(json!({"target": {"kind": "page", "id": atlas}, "base": b, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let atlas_talk =
        c.rest("GET", &format!("/thread/{thread}"), None).await.body["home"]["talk_page_id"]
            .as_u64()
            .unwrap();
    let old = history(&mut c, scope_talk).await;
    assert_eq!(
        old.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["move"],
        "{old:?}"
    );
    let new = history(&mut c, atlas_talk).await;
    assert_eq!(
        new.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["move", "detach", "attach", "edit", "create"],
        "{new:?}"
    );
    // A thread's own history is all its rows, wherever it lives.
    assert_eq!(history(&mut c, thread).await, new);

    // `list=logevents&letitle=` reads a talk page's log as its history does (0019 A35):
    // the page the thread left keeps the move, and its new home has its events.
    let log = |v: &Value| -> Vec<String> {
        v["query"]["logevents"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| {
                        format!(
                            "{}/{}",
                            e["type"].as_str().unwrap_or("?"),
                            e["action"].as_str().unwrap_or("?")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let left = c
        .api("action=query&list=logevents&letitle=Project_talk:Scope&lelimit=50")
        .await;
    assert_eq!(log(&left), ["move/move"], "{left}");
    let home = c
        .api("action=query&list=logevents&letitle=Project_talk:Atlas&lelimit=50")
        .await;
    assert_eq!(
        log(&home),
        [
            "move/move",
            "thread/detach",
            "thread/attach",
            "create/create"
        ],
        "{home}"
    );
    // A page that is not a talk page keeps its own log.
    let own = c
        .api("action=query&list=logevents&letitle=Project:Scope&lelimit=50")
        .await;
    assert!(!log(&own).iter().any(|e| e.starts_with("thread/")), "{own}");
}

#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn a_talk_pages_revisions_and_diffs_are_wikitext() {
    // 16 §6.1; 0019 A29.
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope) = signed_in("talktext").await;
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Coverage", "target": {"kind": "page", "id": scope}, "text": "Maps too?", "token": token})),
        )
        .await;
    let first = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let talk = c.rest("GET", &format!("/thread/{first}"), None).await.body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let r = c
        .rest(
            "POST",
            &format!("/thread/{first}/post"),
            Some(json!({"inReplyTo": opening, "text": "Yes, and atlases.", "token": token})),
        )
        .await;
    let reply = r.body["revid"].as_u64().unwrap();
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Scope of dates", "target": {"kind": "page", "id": scope}, "text": "Before 1900?", "token": token})),
        )
        .await;
    let second = r.body["revid"].as_u64().unwrap();

    // The talk page's revisions are its threads', newest first, with parents and content.
    let v = c
        .api(&format!(
            "action=query&prop=revisions&pageids={talk}&rvprop=ids|content&rvslots=main&rvlimit=10"
        ))
        .await;
    let page = &v["query"]["pages"][0];
    let revs = page["revisions"].as_array().expect("revisions");
    let ids: Vec<u64> = revs.iter().map(|r| r["revid"].as_u64().unwrap()).collect();
    assert_eq!(ids, [second, reply, opening], "{v}");
    assert_eq!(revs[0]["parentid"], reply);
    assert_eq!(revs[2]["parentid"], 0);
    let content = |r: &Value| r["slots"]["main"]["content"].as_str().unwrap().to_string();
    assert_eq!(revs[0]["slots"]["main"]["contentmodel"], "triplespace-talk");
    assert_eq!(revs[0]["slots"]["main"]["contentformat"], "text/x-wiki");
    let latest = content(&revs[0]);
    assert!(
        latest.starts_with(
            "== Coverage ==\nMaps too? [[User:Alice|Alice]] ([[User talk:Alice|talk]]) "
        ),
        "{latest}"
    );
    assert!(
        latest.contains("\n:Yes, and atlases. [[User:Alice|Alice]]"),
        "{latest}"
    );
    assert!(
        latest.contains("\n\n== Scope of dates ==\nBefore 1900? "),
        "{latest}"
    );
    let oldest = content(&revs[2]);
    assert!(
        !oldest.contains("atlases") && !oldest.contains("Scope of dates"),
        "{oldest}"
    );

    // A diff between two of the talk page's revisions: the reply, as added lines.
    let d = c
        .api(&format!(
            "action=compare&fromid={talk}&fromrev={opening}&toid={talk}&torev={reply}&prop=diff|ids"
        ))
        .await;
    let diff = d["compare"]["body"].as_str().unwrap_or_default();
    assert!(diff.contains("Yes, and atlases."), "{d}");
    assert!(!diff.contains("Scope of dates"), "{d}");
    assert_eq!(d["compare"]["torevid"], reply);
    // From the talk page's latest revision to the one before it.
    let d = c
        .api(&format!(
            "action=compare&fromid={talk}&torelative=prev&prop=diff|ids"
        ))
        .await;
    assert_eq!(d["compare"]["fromrevid"], reply, "{d}");
    assert_eq!(d["compare"]["torevid"], second, "{d}");
    assert!(
        d["compare"]["body"]
            .as_str()
            .unwrap_or_default()
            .contains("Scope of dates"),
        "{d}"
    );
    // A revision named alone is its thread's, compared as the thread's JSON.
    let d = c
        .api(&format!(
            "action=compare&fromrev={opening}&torev={reply}&prop=diff|title"
        ))
        .await;
    assert!(
        d["compare"]["totitle"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Thread:"),
        "{d}"
    );
}

/// A markdown post's links (14 §1.6; 0019 §5, A34): an entity is mentioned by its label, a
/// missing page is marked, and the links are `view.page_link` rows from the thread's page,
/// so "What links here" lists the thread, until an edit takes a link away.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_posts_links() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope) = signed_in("postlinks").await;
    let made = c
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Douglas Adams"}}}"#),
            enc(&token)
        ))
        .await;
    let item = made["entity"]["id"].as_str().expect("an item").to_string();
    // The article count before any thread: the item, and no page with links yet.
    let articles = async |c: &mut Client| {
        c.api("action=query&meta=siteinfo&siprop=statistics").await["query"]["statistics"]
            ["articles"]
            .as_u64()
            .expect("articles")
    };
    let before = articles(&mut c).await;
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Authors", "target": {"kind": "page", "id": scope},
                "text": format!("See [[Item:{item}]], [[Item:{item}|him]], [[Project:Scope]] and [[Project:Nowhere]]."),
                "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let path = format!("/thread/{thread}");

    let shown = c.rest("GET", &format!("{path}?html=1"), None).await;
    let html = shown.body["posts"][0]["html"].as_str().unwrap().to_string();
    assert!(
        html.contains(&format!(
            "<a href=\"/wiki/Item:{item}\" data-wikilink=\"true\">Douglas Adams ({item})</a>"
        )),
        "{html}"
    );
    assert!(html.contains("data-wikilink=\"true\">him</a>"), "{html}");
    assert!(
        html.contains(
            "<a href=\"/wiki/Library_Base:Scope\" data-wikilink=\"true\">Project:Scope</a>"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "<a href=\"/w/index.php?title=Library_Base:Nowhere&amp;action=edit&amp;redlink=1\" class=\"new\" title=\"Library Base:Nowhere (page does not exist)\" data-wikilink=\"true\">Project:Nowhere</a>"
        ),
        "{html}"
    );

    // What links here, for the page and for the item.
    let backlinks = |v: &Value| -> Vec<u64> {
        v["query"]["backlinks"]
            .as_array()
            .map(|a| a.iter().filter_map(|b| b["pageid"].as_u64()).collect())
            .unwrap_or_default()
    };
    let to_scope = c
        .api("action=query&list=backlinks&bltitle=Project:Scope")
        .await;
    assert_eq!(backlinks(&to_scope), [thread], "{to_scope}");
    assert_eq!(to_scope["query"]["backlinks"][0]["ns"], 214, "{to_scope}");
    let to_item = c
        .api(&format!("action=query&list=backlinks&bltitle=Item:{item}"))
        .await;
    assert_eq!(backlinks(&to_item), [thread], "{to_item}");
    // A thread is not an article, though it links to pages (10 §3.3): the count
    // is of the main namespace and entities, and the Thread namespace is neither.
    assert_eq!(articles(&mut c).await, before);

    // A reply adds its links; a reply without any adds none.
    let r = c
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": opening, "text": "And [[Project:Maps]], `[[Project:Code]]` aside.", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let to_maps = c
        .api("action=query&list=backlinks&bltitle=Project:Maps")
        .await;
    assert_eq!(backlinks(&to_maps), [thread], "{to_maps}");
    let to_code = c
        .api("action=query&list=backlinks&bltitle=Project:Code")
        .await;
    assert!(
        backlinks(&to_code).is_empty(),
        "a link in code is not one: {to_code}"
    );

    // An edit that drops a link drops its row, and keeps the other posts' links.
    let base = c.rest("GET", &path, None).await.body["base"]
        .as_u64()
        .unwrap();
    let r = c
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": format!("See [[Item:{item}]] and [[Project:Atlases]]."), "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let to_scope = c
        .api("action=query&list=backlinks&bltitle=Project:Scope")
        .await;
    assert!(backlinks(&to_scope).is_empty(), "{to_scope}");
    for kept in [
        format!("Item:{item}"),
        "Project:Maps".into(),
        "Project:Atlases".into(),
    ] {
        let v = c
            .api(&format!(
                "action=query&list=backlinks&bltitle={}",
                enc(&kept)
            ))
            .await;
        assert_eq!(backlinks(&v), [thread], "{kept}: {v}");
    }
}

/// A second account, signed in.
async fn account(router: &Router, name: &str, password: &str) -> Client {
    let mut a = Client {
        router: router.clone(),
        cookie: None,
    };
    let v = a
        .api("action=query&meta=authmanagerinfo&amirequestsfor=create&amimergerequestfields=1")
        .await;
    let challenge = v["query"]["authmanagerinfo"]["fields"]["tschallengeid"]["value"]
        .as_str()
        .map(|id| {
            let bits = scatter_challenge::Challenge::parse(id).unwrap().bits;
            format!(
                "&tschallengeid={}&tschallengesolution={}",
                enc(id),
                scatter_challenge::solve(id, bits)
            )
        })
        .unwrap_or_default();
    let token = a.api("action=query&meta=tokens&type=createaccount").await["query"]["tokens"]
        ["createaccounttoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = a
        .api_post(&format!(
            "action=createaccount&username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
            enc(name),
            enc(password),
            enc(password),
            enc(&token)
        ))
        .await;
    assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
    let token = a.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = a
        .api_post(&format!(
            "action=clientlogin&username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(name),
            enc(password),
            enc(&token)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    a
}

/// An imported thread on the page (0090 §3, §6, §9; 13 §5.13): each post carries its
/// DiscussionTools ID as an anchor, a heading post is drawn as a heading, and the byline
/// gives the original time and "signed as" where the signature named someone else.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_imported_thread_on_the_page() {
    use scatter_threads::{ImportedFrom, Limits, Target, ThreadOp, Writer};
    use triplespace_api_ingest::threads::{ThreadWrite, write};
    type Op<'a> = Box<dyn Fn(&[u64]) -> ThreadOp + 'a>;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, _, scope) = signed_in("importedpage").await;
    // The same database, for the one writer: an import writes what no route does.
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let database = url
        .rsplit_once('/')
        .map(|(head, _)| {
            format!(
                "{head}/{}",
                triplespace_db::scratch::name(&format!("{DB}_importedpage"))
            )
        })
        .unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(&database, 2),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let issuer = triplespace_cli::common::issuer_at(&database, TENANT)
        .await
        .unwrap();
    let alice = format!("{issuer}:7");
    let from = |id: &str, signed_as: Option<&str>, timestamp: Option<&str>| ImportedFrom {
        name: Some(id.rsplit_once('-').map_or(id, |(n, _)| n).to_string()),
        id: Some(id.to_string()),
        signed_as: signed_as.map(str::to_string),
        timestamp: timestamp.map(str::to_string),
        ..ImportedFrom::default()
    };
    let wikitext = || Some(scatter_threads::WIKITEXT.to_string());
    let post =
        |in_reply_to: u64, heading: Option<u8>, imported_from: ImportedFrom| ThreadOp::Post {
            in_reply_to: Some(in_reply_to),
            status: None,
            media_type: wikitext(),
            heading,
            collapse: None,
            uncollapse: None,
            imported_from: Some(imported_from),
        };
    let store = app.store();
    let mut cx = scatter_projection::Backend::begin(store).await.unwrap();
    let mut revids = Vec::new();
    let mut thread = None;
    // Each write's operation, from the revision IDs written before it, and its text.
    let ops: Vec<(Op<'_>, &str)> = vec![
        (
            Box::new(|_| ThreadOp::Create {
                name: "Merge proposal".into(),
                target: Target::Page(scope),
                also: Vec::new(),
                status: None,
                pinned: false,
                media_type: wikitext(),
                imported_from: Some(ImportedFrom {
                    page: Some("Talk:Scope".into()),
                    ..from(
                        "c-Alice-2019-04-12T09:30:00.000Z-Merge_proposal",
                        Some("Alice"),
                        Some("2019-04-12T09:30:00Z"),
                    )
                }),
            }),
            "Merge these? [[User:Alice|Alice]] 09:30, 12 April 2019 (UTC)",
        ),
        (
            Box::new(|r| {
                post(
                    r[0],
                    Some(3),
                    from("h-Support-Merge_proposal-20190413101500", None, None),
                )
            }),
            "Support",
        ),
        (
            Box::new(|r| {
                post(
                    r[1],
                    None,
                    ImportedFrom {
                        // The legacy form, where it differs (0090 A12).
                        legacy_id: Some("c-SineBot_-2019-04-13T10:15:00.000Z-Support".into()),
                        ..from(
                            "c-SineBot-2019-04-13T10:15:00.000Z-Support",
                            Some("Bob"),
                            Some("2019-04-13T10:15:00Z"),
                        )
                    },
                )
            }),
            "Yes. <small>Preceding unsigned comment added by [[User:Bob|Bob]]</small>",
        ),
    ];
    for (op, text) in &ops {
        let w = write(
            store,
            app.pipeline(),
            &mut cx,
            &scatter_ingest::Request::new(
                TENANT,
                scatter_ingest::Attestation::by(&alice),
                triplespace_api_action::edit::now_micros(),
            ),
            ThreadWrite {
                thread,
                op: op(&revids),
                text: Some((*text).into()),
                writer: Writer::Import,
                limits: Limits::default(),
                date: Some("2019-04-12".into()),
                signer: None,
            },
        )
        .await
        .unwrap();
        thread = Some(w.thread);
        revids.push(w.revid);
    }
    scatter_projection::Backend::commit(store, cx)
        .await
        .unwrap();
    let thread = thread.unwrap();

    // The API sends what the import recorded of each post.
    let read = c
        .rest("GET", &format!("/thread/{thread}?html=1"), None)
        .await;
    let posts = read.body["posts"].as_array().expect("posts");
    let of = |revid: u64| posts.iter().find(|p| p["id"] == revid).unwrap().clone();
    assert_eq!(
        of(revids[0])["importedFrom"],
        json!({"name": "c-Alice-2019-04-12T09:30:00.000Z",
               "id": "c-Alice-2019-04-12T09:30:00.000Z-Merge_proposal",
               "signed_as": "Alice", "timestamp": "2019-04-12T09:30:00Z"}),
        "{}",
        read.body
    );
    let h = of(revids[1]);
    assert_eq!(h["heading"], 3, "{h}");
    assert_eq!(
        h["importedFrom"]["id"],
        "h-Support-Merge_proposal-20190413101500"
    );
    let drawn = h["html"].as_str().unwrap();
    assert!(
        drawn.contains("<h3") && drawn.contains("Support"),
        "{drawn}"
    );
    assert_eq!(of(revids[2])["importedFrom"]["signed_as"], "Bob");
    assert_eq!(
        of(revids[2])["importedFrom"]["legacy_id"],
        "c-SineBot_-2019-04-13T10:15:00.000Z-Support"
    );
    assert!(of(revids[0])["importedFrom"].get("legacy_id").is_none());

    // The page: anchors, the heading, and the byline.
    let title = read.body["title"].as_str().unwrap().to_string();
    assert!(title.starts_with("2019-04-12/"), "{title}");
    let mut site = Client {
        router: c.router.clone().fallback_service(triplespace_ui::router(
            triplespace_client::Client::new(triplespace_client::ServiceTransport::new(
                c.router.clone(),
            )),
        )),
        cookie: c.cookie.clone(),
    };
    for path in [
        format!("/wiki/Thread:{}", title.replace(' ', "_")),
        "/wiki/Project_talk:Scope".to_string(),
    ] {
        let page = site.send("GET", &path, None, None, &[]).await;
        assert_eq!(page.status, StatusCode::OK, "{path}: {}", page.body);
        let html = page.body.as_str().unwrap_or_default();
        for anchor in [
            "c-Alice-2019-04-12T09:30:00.000Z-Merge_proposal",
            "h-Support-Merge_proposal-20190413101500",
            "c-SineBot-2019-04-13T10:15:00.000Z-Support",
            "c-SineBot_-2019-04-13T10:15:00.000Z-Support",
        ] {
            assert!(
                html.contains(&format!(
                    "<span class=\"ts-post__anchor\" id=\"{anchor}\"></span>"
                )),
                "{path}: no anchor {anchor}: {html}"
            );
        }
        assert!(html.contains("ts-post--heading"), "{path}: {html}");
        assert!(html.contains("<h3"), "{path}: {html}");
        // The original times, not the import's; the bot's addition is signed as Bob.
        assert!(
            html.contains("09:30, 12 April 2019 (UTC)</a>"),
            "{path}: {html}"
        );
        assert!(
            html.contains("10:15, 13 April 2019 (UTC)</a>"),
            "{path}: {html}"
        );
        assert_eq!(
            html.matches("<span class=\"ts-post__signed-as\">(signed as Bob)</span>")
                .count(),
            1,
            "{path}: {html}"
        );
        // A heading post has no signature line of its own: two posts are signed.
        assert_eq!(
            html.matches("<p class=\"ts-post__sig\">").count(),
            2,
            "{path}: {html}"
        );
    }
}

/// One account's notifications as `(ts-reason, section, thread subject, agent)`, newest
/// first, and the unread counts by section.
async fn inbox(c: &mut Client) -> (Vec<(String, String, String, String)>, Value) {
    let n = c
        .api("action=query&meta=notifications&notprop=list%7Ccount&notgroupbysection=1&notlimit=50")
        .await;
    let n = &n["query"]["notifications"];
    let mut items: Vec<(i64, (String, String, String, String))> = Vec::new();
    for s in ["alert", "message"] {
        // The instance's making Alice owner is no thread's.
        for i in n[s]["list"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["ts-reason"] != "rights")
        {
            items.push((
                i["id"].as_i64().unwrap(),
                (
                    i["ts-reason"].as_str().unwrap().to_string(),
                    i["section"].as_str().unwrap().to_string(),
                    i["ts-thread"]["subject"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    i["agent"]["name"].as_str().unwrap_or_default().to_string(),
                ),
            ));
        }
    }
    items.sort_by_key(|(id, _)| -id);
    let counts = json!({"alert": n["alert"]["rawcount"], "message": n["message"]["rawcount"]});
    (items.into_iter().map(|(_, i)| i).collect(), counts)
}

fn note(
    reason: &str,
    section: &str,
    subject: &str,
    agent: &str,
) -> (String, String, String, String) {
    (reason.into(), section.into(), subject.into(), agent.into())
}

/// The preference matrix (0021 §3, A27; 16 §5.3): a reason whose `web` cell an account has
/// turned off is not delivered to its inbox; the cells are preferences, served resolved
/// and marked as cells; and `nottsreasons` narrows the inbox to the reasons it names.
#[tokio::test]
async fn the_preference_matrix() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, _, _) = signed_in("matrix").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let bt = bob.csrf().await;
    let ct = carol.csrf().await;

    // Carol turns mentions off on the web; every other cell stays on.
    let r = carol
        .api_post(&format!(
            "action=options&change=notifications.mention.web%3D0&token={}",
            enc(&ct)
        ))
        .await;
    assert_eq!(r["options"], "success", "{r}");
    let prefs = carol.rest("GET", "/account/preferences", None).await;
    assert_eq!(prefs.status, StatusCode::OK, "{}", prefs.body);
    let cell = &prefs.body["preferences"]["notifications.mention.web"];
    assert_eq!(cell["value"], false, "{cell}");
    assert_eq!(cell["own"], true, "{cell}");
    assert_eq!(cell["cell"], json!({"reason": "mention", "channel": "web"}));
    let talk = &prefs.body["preferences"]["notifications.talk.web"];
    assert_eq!(talk["value"], true, "a cell nobody set is on: {talk}");
    assert_eq!(talk["own"], false);
    assert!(
        prefs.body["preferences"]["notifications.talk.email"]["cell"].is_null(),
        "email is not a channel that delivers yet"
    );

    // Bob writes on Alice's talk page and mentions Carol: Alice is told, Carol is not.
    let post = |text: &str| {
        json!({
            "subject": text,
            "target": {"kind": "actor", "name": "Alice"},
            "text": format!("{text} [[User:Carol]]"),
            "token": bt,
        })
    };
    let r = bob.rest("POST", "/thread", Some(post("First"))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(
        reasons(&mut alice)
            .await
            .iter()
            .filter(|(r, _)| r == "talk")
            .count(),
        1
    );
    assert!(
        reasons(&mut carol)
            .await
            .iter()
            .all(|(r, _)| r != "mention"),
        "a reason turned off is not delivered"
    );

    // Back on, the next mention arrives; the one that was not delivered stays undelivered.
    let r = carol
        .api_post(&format!(
            "action=options&change=notifications.mention.web&token={}",
            enc(&ct)
        ))
        .await;
    assert_eq!(r["options"], "success", "{r}");
    let r = bob.rest("POST", "/thread", Some(post("Second"))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let got = reasons(&mut carol).await;
    assert_eq!(
        got.iter().filter(|(r, _)| r == "mention").count(),
        1,
        "{got:?}"
    );

    // `nottsreasons` narrows the inbox to the reasons it names.
    let list = |v: &Value| -> Vec<String> {
        v["query"]["notifications"]["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["ts-reason"].as_str().unwrap().to_string())
            .collect()
    };
    let only_talk = alice
        .api("action=query&meta=notifications&notprop=list&notlimit=50&nottsreasons=talk")
        .await;
    assert_eq!(list(&only_talk), ["talk", "talk"], "{only_talk}");
    let none = alice
        .api("action=query&meta=notifications&notprop=list&notlimit=50&nottsreasons=mention")
        .await;
    assert!(list(&none).is_empty(), "{none}");
    // Within a section: `talk` is a message, so it is no alert.
    let alerts = alice
        .api("action=query&meta=notifications&notprop=list&notsections=alert&nottsreasons=talk")
        .await;
    assert!(list(&alerts).is_empty(), "{alerts}");
    let bad = alice
        .api("action=query&meta=notifications&nottsreasons=nonsense")
        .await;
    assert_eq!(bad["error"]["code"], "badvalue", "{bad}");
}

/// Mentions in document pages, and renames (16 §5.2; 0021 A28): a page revision that links
/// to an account's user page where the text before it did not addresses the account, once;
/// and an account another account renames is told of it.
#[tokio::test]
async fn page_mentions_and_renames() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, at, _) = signed_in("pagemention").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let bt = bob.csrf().await;
    let mentions = |got: &[(String, String)]| -> Vec<String> {
        got.iter()
            .filter(|(r, _)| r == "mention")
            .map(|(_, title)| title.clone())
            .collect()
    };

    // Bob writes a page that links to Carol's user page, and to his own.
    let edit = |text: &str| {
        format!(
            "action=edit&title=Project:Roster&text={}&token={}",
            enc(text),
            enc(&bt)
        )
    };
    let r = bob
        .api_post(&edit("Ask [[User:Carol]] or [[User:Bob|me]]."))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    assert_eq!(
        mentions(&reasons(&mut carol).await).len(),
        1,
        "a link to a user page is a mention"
    );
    assert!(
        mentions(&reasons(&mut bob).await).is_empty(),
        "nobody is told of their own edit"
    );
    // The next revision keeps the link and adds one to Alice: Carol is not told again.
    let r = bob
        .api_post(&edit(
            "Ask [[User:Carol]], [[User:Alice]] or [[User:Bob|me]].",
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    assert_eq!(mentions(&reasons(&mut carol).await).len(), 1);
    assert_eq!(mentions(&reasons(&mut alice).await).len(), 1);

    // Alice renames Carol: Carol is told, Alice is not.
    let r = alice
        .api_post(&format!(
            "action=renameuser&user=Carol&newuser=Caroline&reason=asked&token={}",
            enc(&at)
        ))
        .await;
    assert_eq!(r["renameuser"]["to"], "Caroline", "{r}");
    let got = reasons(&mut carol).await;
    assert_eq!(
        got.iter().filter(|(r, _)| r == "rename").count(),
        1,
        "{got:?}"
    );
    assert!(reasons(&mut alice).await.iter().all(|(r, _)| r != "rename"));
    let n = carol
        .api("action=query&meta=notifications&notprop=list&nottsreasons=rename")
        .await;
    let item = &n["query"]["notifications"]["list"][0];
    assert_eq!(item["type"], "ts-rename", "{item}");
    assert_eq!(item["agent"]["name"], "Alice", "{item}");
}

/// 0129 §2 (A8); 22 §1.2 rule 14: an actor target given by name is normalized by the one
/// normalizer, so a thread started for `dana_smith` or ` Dana  smith` is on the talk page
/// of the account `Dana smith`, and a name nobody holds is still no target.
#[tokio::test]
async fn an_actor_target_by_name_is_normalized() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (alice, _, _) = signed_in("targetname").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut dana = account(&alice.router, "Dana smith", "dana-secret-1234").await;
    let bt = bob.csrf().await;
    let hello = |name: &str| {
        json!({
            "subject": format!("Hello {name}"),
            "target": {"kind": "actor", "name": name},
            "text": "Hi",
            "token": bt,
        })
    };
    let mut told = 0;
    for written in ["Dana smith", "dana_smith", " Dana  smith", "Dana_smith"] {
        let r = bob.rest("POST", "/thread", Some(hello(written))).await;
        assert_eq!(r.status, StatusCode::CREATED, "{written:?}: {}", r.body);
        told += 1;
        assert_eq!(
            reasons(&mut dana)
                .await
                .iter()
                .filter(|(r, _)| r == "talk")
                .count(),
            told,
            "{written:?} is Dana's talk page"
        );
    }
    let r = bob.rest("POST", "/thread", Some(hello("dana_smit"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-target", "{}", r.body);
}

/// Thread notifications (0019 §8; 16 §5.2; 0021 A20): `talk` on a user talk page, `reply`,
/// `mention` (and an edit's new mentions only), `thread-status`, one notification per
/// account per record, nothing of one's own acts, and what the reader may no longer see
/// leaving the inbox and its counts: a post hidden by revision deletion, a thread deleted.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn thread_notifications() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, at, page) = signed_in("notify").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let bt = bob.csrf().await;
    let ct = carol.csrf().await;
    let r = alice
        .api_post(&format!("action=echomarkread&all=1&token={}", enc(&at)))
        .await;
    assert_eq!(r["echomarkread"]["rawcount"], 0, "{r}");

    // Bob starts a topic on Alice's user talk page by her name, mentioning Carol, himself
    // and nobody.
    let r = bob
        .rest(
            "POST",
            "/thread",
            Some(json!({
                "subject": "Your edits",
                "target": {"kind": "actor", "name": "Alice"},
                "text": "Hello. [[User:Carol]] saw them too; so did [[User:Bob|I]] and [[User:Nobody]].",
                "token": bt,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let talk_thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let r = bob
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "x", "target": {"kind": "actor", "name": "Nobody"}, "text": "Hi", "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-target", "{}", r.body);

    // The change routes name a user talk page by its account too, as the site's forms do
    // (0019 §9, A30): Alice pins the thread on her talk page and unpins it, by her name.
    let at2 = alice.csrf().await;
    for (op, status) in [("pin", StatusCode::OK), ("unpin", StatusCode::OK)] {
        let base = alice
            .rest("GET", &format!("/thread/{talk_thread}"), None)
            .await
            .body["base"]
            .as_u64()
            .unwrap();
        let r = alice
            .rest(
                "POST",
                &format!("/thread/{talk_thread}/{op}"),
                Some(json!({"target": {"kind": "actor", "name": "Alice"}, "base": base, "token": at2})),
            )
            .await;
        assert_eq!(r.status, status, "{op}: {}", r.body);
    }
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{talk_thread}/pin"),
            Some(json!({"target": {"kind": "actor", "name": "Nobody"}, "base": 0, "token": at2})),
        )
        .await;
    assert_eq!(r.body["code"], "ts-no-target", "{}", r.body);

    let (items, counts) = inbox(&mut alice).await;
    assert_eq!(
        items,
        vec![note("talk", "message", "Your edits", "Bob")],
        "{items:?}"
    );
    assert_eq!(counts, json!({"alert": 0, "message": 1}));
    let (items, _) = inbox(&mut carol).await;
    assert_eq!(items, vec![note("mention", "alert", "Your edits", "Bob")]);
    assert!(inbox(&mut bob).await.0.is_empty(), "nothing of his own");

    // Alice answers Bob on her own talk page: Bob has a reply, Alice nothing.
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{talk_thread}/post"),
            Some(json!({"inReplyTo": opening, "text": "Thanks, [[User:Bob]].", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let (items, _) = inbox(&mut bob).await;
    assert_eq!(
        items,
        vec![note("reply", "alert", "Your edits", "Alice")],
        "one per record: {items:?}"
    );
    assert_eq!(inbox(&mut alice).await.0.len(), 1);

    // Carol posts there too: Alice's talk, and Bob nothing (a top-level post answers no one).
    let r = carol
        .rest(
            "POST",
            &format!("/thread/{talk_thread}/post"),
            Some(json!({"text": "Agreed.", "token": ct})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let carols = r.body["revid"].as_u64().unwrap();
    let (items, counts) = inbox(&mut alice).await;
    assert_eq!(
        items,
        vec![
            note("talk", "message", "Your edits", "Carol"),
            note("talk", "message", "Your edits", "Bob")
        ]
    );
    assert_eq!(counts, json!({"alert": 0, "message": 2}));
    assert_eq!(inbox(&mut bob).await.0.len(), 1);

    // Bob's thread on a page's talk page, closed by Carol's answer to him: thread-status,
    // the first reason that applies, not also a reply.
    let r = bob
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Scope question", "target": {"kind": "page", "id": page}, "text": "Is this in scope?", "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let scope_thread = r.body["thread"].as_u64().unwrap();
    let question = r.body["revid"].as_u64().unwrap();
    let scope_title = r.body["title"].as_str().unwrap().to_string();
    let r = carol
        .rest(
            "POST",
            &format!("/thread/{scope_thread}/post"),
            Some(json!({"inReplyTo": question, "text": "Yes.", "status": "resolved", "token": ct})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let (items, _) = inbox(&mut bob).await;
    assert_eq!(
        items[0],
        note("thread-status", "alert", "Scope question", "Carol")
    );
    assert_eq!(items.len(), 2);
    // Resolving again is not a move from open to closed: nothing more.
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{scope_thread}/post"),
            Some(json!({"text": "Closing for good.", "status": "resolved", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(inbox(&mut bob).await.0.len(), 2);

    // An edit notifies only the mentions it adds.
    let base = thread_base(&mut bob, talk_thread).await;
    let r = bob
        .rest(
            "PUT",
            &format!("/thread/{talk_thread}/post/{opening}"),
            Some(json!({"text": "Hello. [[User:Carol]] saw them; so did [[User:Alice]].", "base": base, "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        inbox(&mut carol).await.0.len(),
        1,
        "Carol was mentioned before"
    );
    // Alice owns the talk page, but an edit is not a new post there: a mention.
    let (items, counts) = inbox(&mut alice).await;
    assert_eq!(items[0], note("mention", "alert", "Your edits", "Bob"));
    assert_eq!(counts, json!({"alert": 1, "message": 2}));

    // A hidden post leaves every inbox it reached, and the counts.
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={carols}&hide=content&reason=Test&token={}",
            enc(&at)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let (items, counts) = inbox(&mut alice).await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(!items.contains(&note("talk", "message", "Your edits", "Carol")));
    assert_eq!(counts, json!({"alert": 1, "message": 1}));

    // A deleted thread leaves the inbox of whoever may no longer read it.
    let r = alice
        .api_post(&format!(
            "action=delete&title={}&token={}",
            enc(&format!("Thread:{scope_title}")),
            enc(&at)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let (items, counts) = inbox(&mut bob).await;
    assert_eq!(
        items,
        vec![note("reply", "alert", "Your edits", "Alice")],
        "{items:?}"
    );
    assert_eq!(counts, json!({"alert": 1, "message": 0}));

    // Reading the orange bar's messages: `echomarkread` narrowed to messages.
    let r = alice
        .api_post(&format!(
            "action=echomarkread&all=1&sections=message&token={}",
            enc(&at)
        ))
        .await;
    assert_eq!(r["echomarkread"]["message"]["rawcount"], 0, "{r}");
    assert_eq!(r["echomarkread"]["alert"]["rawcount"], 1, "{r}");
}

/// One account's notifications as `(ts-reason, title)`, newest first.
async fn reasons(c: &mut Client) -> Vec<(String, String)> {
    let n = c
        .api("action=query&meta=notifications&notprop=list&notlimit=50")
        .await;
    n["query"]["notifications"]["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["ts-reason"] != "rights")
        .map(|i| {
            (
                i["ts-reason"].as_str().unwrap().to_string(),
                i["title"]["full"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// The watch set (0020 §3, §5; 16 §4.2–4.3; 0021 A21): `action=watch` with expiry and
/// `tsnotify`, a talk page watched as its subject, a title watched before its page
/// exists, `prop=info` `watched` and `notificationtimestamp`, `list=watchlist` and
/// `list=watchlistraw`, `setnotificationtimestamp`, auto-watch on writes and the
/// `watchlist` parameter, the REST routes, and `watch` notifications for threads and pages.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_watch_set() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, at, page) = signed_in("watch").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bt = bob.csrf().await;
    let awt =
        alice.api("action=query&meta=tokens&type=watch").await["query"]["tokens"]["watchtoken"]
            .as_str()
            .unwrap()
            .to_string();

    // Alice watches the talk page, which is watching its subject, and asks to be notified.
    let r = alice
        .api_post(&format!(
            "action=watch&titles=Project%20talk:Scope&tsnotify=1&token={}",
            enc(&awt)
        ))
        .await;
    assert_eq!(r["watch"][0]["watched"], true, "{r}");
    assert_eq!(r["watch"][0]["watchlistexpiry"], "infinity", "{r}");
    let info = alice
        .api("action=query&prop=info&titles=Project:Scope&inprop=watched%7Cnotificationtimestamp")
        .await;
    let p = &info["query"]["pages"][0];
    assert_eq!(p["watched"], true, "{info}");
    assert_eq!(p["ts-notify"], true, "{info}");
    assert_eq!(p["notificationtimestamp"], "", "{info}");
    // A title with no page yet, with an expiry.
    let r = alice
        .api_post(&format!(
            "action=watch&titles=Project:Later&expiry=1%20week&tsnotify=1&token={}",
            enc(&awt)
        ))
        .await;
    assert!(
        r["watch"][0]["watchlistexpiry"]
            .as_str()
            .unwrap()
            .starts_with("20"),
        "{r}"
    );
    let r = alice
        .api_post(&format!(
            "action=watch&titles=Special:Nothing&token={}",
            enc(&awt)
        ))
        .await;
    assert_eq!(r["watch"][0]["invalid"], true, "{r}");
    // Nor is what no row could hold (03 §4.3; 0013 A143).
    let digits = (0..6_000).map(|n| char::from(b'1' + u8::try_from(n * n % 9).unwrap()));
    let long = format!("WDQ{}", digits.collect::<String>());
    let form = format!("action=watch&titles={long}&token={}", enc(&awt));
    let r = alice.api_post(&form).await;
    assert_eq!(r["watch"][0]["invalid"], true, "{r}");
    let csrf = alice.csrf().await;
    let path = format!("/watchlist/entity/{long}");
    let r = alice.rest("PUT", &path, Some(json!({"token": csrf}))).await;
    assert_eq!(r.body["code"], "bad-target", "{}", r.body);
    // A watch of it could still be ended, which an earlier release may have stored.
    let form = format!("action=watch&unwatch=1&titles={long}&token={}", enc(&awt));
    let r = alice.api_post(&form).await;
    assert_eq!(r["watch"][0]["unwatched"], true, "{r}");
    let body = json!({"token": csrf});
    let r = alice.rest("DELETE", &path, Some(body)).await;
    assert_eq!(r.body["removed"], false, "{}", r.body);

    // Bob starts a thread on the talk page: Alice is notified, and Bob watches the thread
    // by his auto-watch preference.
    let r = bob
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Scope again", "target": {"kind": "page", "id": page}, "text": "A question.", "token": bt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread_title = format!("Thread:{}", r.body["title"].as_str().unwrap());
    assert_eq!(
        reasons(&mut alice).await,
        vec![("watch".to_string(), thread_title.clone())]
    );
    let raw = bob.api("action=query&list=watchlistraw").await;
    let titles: Vec<&str> = raw["watchlistraw"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec![thread_title.as_str()], "{raw}");

    // Alice's watchlist has the thread's row, not yet seen; her own edits are seen.
    let wl = alice
        .api("action=query&list=watchlist&wlprop=title%7Cnotificationtimestamp%7Cuser")
        .await;
    let rows = wl["query"]["watchlist"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|r| r["title"] == thread_title.as_str())
        .unwrap_or_else(|| panic!("{wl}"));
    assert_ne!(row["notificationtimestamp"], "", "{wl}");
    let info = alice
        .api("action=query&prop=info&titles=Project:Scope&inprop=notificationtimestamp")
        .await;
    assert_ne!(
        info["query"]["pages"][0]["notificationtimestamp"], "",
        "{info}"
    );
    let r = alice
        .api_post(&format!(
            "action=setnotificationtimestamp&entirewatchlist=1&token={}",
            enc(&at)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let info = alice
        .api("action=query&prop=info&titles=Project:Scope&inprop=notificationtimestamp")
        .await;
    assert_eq!(
        info["query"]["pages"][0]["notificationtimestamp"], "",
        "{info}"
    );

    // A page edit by Bob reaches Alice's watch on the page; her own does not.
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Wider.&watchlist=nochange&token={}",
            enc(&bt)
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    assert!(
        r["edit"].get("watched").is_none(),
        "nochange leaves Bob unwatched: {r}"
    );
    alice
        .api_post(&format!(
            "action=edit&title=Project:Scope&text=Wider still.&token={}",
            enc(&at)
        ))
        .await;
    let got = reasons(&mut alice).await;
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(
        got[0],
        ("watch".to_string(), "Library Base:Scope".to_string())
    );

    // Bob creates the page Alice watched before it existed; he watches it (autowatch.create).
    let r = bob
        .api_post(&format!(
            "action=edit&title=Project:Later&text=Now.&token={}",
            enc(&bt)
        ))
        .await;
    assert_eq!(r["edit"]["watched"], true, "{r}");
    let got = reasons(&mut alice).await;
    assert_eq!(
        got[0],
        ("watch".to_string(), "Library Base:Later".to_string()),
        "{got:?}"
    );

    // REST: the list, a change of notify, and unwatching.
    let r = alice.rest("GET", "/watchlist", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let titles: Vec<&str> = r.body["watches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Library Base:Scope") && titles.contains(&"Library Base:Later"),
        "{}",
        r.body
    );
    let r = alice
        .rest(
            "PUT",
            &format!("/watchlist/page/{page}"),
            Some(json!({"notify": false, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["notify"], false, "{}", r.body);
    bob.api_post(&format!(
        "action=edit&title=Project:Scope&text=Narrower.&token={}",
        enc(&bt)
    ))
    .await;
    assert_eq!(reasons(&mut alice).await.len(), 3, "notify is off");
    let r = alice
        .api_post(&format!(
            "action=watch&titles=Project:Scope&unwatch=1&token={}",
            enc(&awt)
        ))
        .await;
    assert_eq!(r["watch"][0]["unwatched"], true, "{r}");
    let info = alice
        .api("action=query&prop=info&titles=Project:Scope&inprop=watched")
        .await;
    assert_eq!(info["query"]["pages"][0]["watched"], false, "{info}");
    let r = alice.rest("GET", "/watchlist", None).await;
    assert_eq!(r.body["watches"].as_array().unwrap().len(), 1, "{}", r.body);

    // Not logged in: no watchlist.
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let r = anon.api("action=query&list=watchlist").await;
    assert_eq!(r["error"]["code"], "notloggedin", "{r}");
}

/// Another actor's post is theirs: without `ts-editpost` an editor may edit only their
/// own (09 §8.1; 0019 §9).
#[tokio::test]
async fn anothers_post_needs_ts_editpost() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, token, scope) = signed_in("editpost").await;
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Coverage", "target": {"kind": "page", "id": scope}, "text": "Maps too?", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let path = format!("/thread/{thread}");

    let mut bob = account(&alice.router, "Bob", "bob-secret-12345").await;
    let bob_token = bob.csrf().await;
    let base = bob.rest("GET", &path, None).await.body["base"]
        .as_u64()
        .unwrap();
    let r = bob
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": "Maps only.", "base": base, "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["code"], "permissiondenied", "{}", r.body);
    assert!(r.body.to_string().contains("ts-editpost"), "{}", r.body);
    // Nothing was written: the post reads as Alice wrote it and names no editor.
    let read = bob.rest("GET", &path, None).await;
    assert_eq!(read.body["base"], base, "{}", read.body);
    assert_eq!(read.body["posts"][0]["content"], "Maps too?");
    assert!(read.body["posts"][0].get("editedBy").is_none());

    // His own post he may edit, with `edit` alone.
    let r = bob
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": opening, "text": "And atlsaes.", "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply = r.body["revid"].as_u64().unwrap();
    let base = bob.rest("GET", &path, None).await.body["base"]
        .as_u64()
        .unwrap();
    let r = bob
        .rest(
            "PUT",
            &format!("{path}/post/{reply}"),
            Some(json!({"text": "And atlases.", "base": base, "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// A hidden account's key is on none of its posts (09 §9.9, §6.3; 0128 §1, A12): the post
/// it wrote reads as one whose author is hidden, and the post it edited names an editor
/// who is `null`, in the thread's own read, with the posts rendered, and in the talk
/// page's one read. A reader in the ACL's group is shown the account as before.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_hidden_accounts_posts_name_no_one() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, token, scope, database) = signed_in_at("hiddenposter").await;
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"subject": "Shelving", "target": {"kind": "page", "id": scope},
                "text": "By sizee?", "token": token}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let path = format!("/thread/{thread}");

    // Bob may edit another's post, so he corrects Alice's and answers it.
    let mut bob = account(&alice.router, "Bob", "bob-secret-12345").await;
    let rights = alice
        .api("action=query&meta=tokens&type=userrights")
        .await["query"]["tokens"]["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    let r = alice
        .api_post(&format!(
            "action=userrights&user=Bob&add=sysop&token={}",
            enc(&rights)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let bob_token = bob.csrf().await;
    let read = bob.rest("GET", &path, None).await;
    let base = read.body["base"].as_u64().unwrap();
    let talk = read.body["home"]["talk_page_id"].as_u64().unwrap();
    let r = bob
        .rest(
            "PUT",
            &format!("{path}/post/{opening}"),
            Some(json!({"text": "By size?", "base": base, "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = bob
        .rest(
            "POST",
            &format!("{path}/post"),
            Some(json!({"inReplyTo": opening, "text": "By subject.", "token": bob_token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let reply = r.body["revid"].as_u64().unwrap();

    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let bob_key: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Bob'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let post = |body: &Value, id: u64| {
        body["posts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("post {id} in {body}"))
    };
    // Until he is hidden, every reader is shown him.
    let seen = anon.rest("GET", &path, None).await.body;
    assert_eq!(post(&seen, reply)["attributedTo"], bob_key, "{seen}");
    assert_eq!(post(&seen, opening)["editedBy"], json!([bob_key]), "{seen}");

    // His name is hidden from everyone outside `owner`, which Alice is in.
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:actor:{bob_key}"),
        "owner",
        "moderation",
        None,
    )
    .await;
    let quoted = format!("\"{bob_key}\"");
    let reads = [
        path.clone(),
        format!("{path}?html=1"),
        format!("/page/{talk}/threads?posts=1"),
        format!("/page/{talk}/threads?posts=html"),
    ];
    for uri in &reads {
        let r = anon.rest("GET", uri, None).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
        let text = r.body.to_string();
        assert!(!text.contains(&quoted), "{uri}: {text}");
        assert!(!text.contains("Bob"), "{uri}: {text}");
        let body = if uri.contains("/threads") {
            r.body["threads"][0]["thread"].clone()
        } else {
            r.body.clone()
        };
        let his = post(&body, reply);
        assert_eq!(his["attributedTo"], Value::Null, "{uri}: {his}");
        assert_eq!(his["userhidden"], true, "{uri}: {his}");
        assert_eq!(his["content"], "By subject.", "{uri}: {his}");
        assert!(his.get("author").is_none_or(Value::is_null), "{uri}: {his}");
        let hers = post(&body, opening);
        assert_eq!(hers["editedBy"], json!([null]), "{uri}: {hers}");
        assert!(hers.get("userhidden").is_none(), "{uri}: {hers}");
        if uri.contains("html") {
            assert_eq!(hers["editors"], json!([null]), "{uri}: {hers}");
            assert_eq!(hers["author"], "Alice", "{uri}: {hers}");
        }
    }
    // The ACL's group is shown him as before.
    let seen = alice
        .rest("GET", &format!("{path}?html=1"), None)
        .await
        .body;
    assert_eq!(post(&seen, reply)["attributedTo"], bob_key, "{seen}");
    assert_eq!(post(&seen, reply)["author"], "Bob", "{seen}");
    assert!(post(&seen, reply).get("userhidden").is_none(), "{seen}");
    assert_eq!(post(&seen, opening)["editedBy"], json!([bob_key]), "{seen}");
    assert_eq!(post(&seen, opening)["editors"], json!(["Bob"]), "{seen}");
}

/// A site over the API, as the server mounts it.
fn site_over(api: &Router) -> Router {
    api.clone()
        .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
            triplespace_client::ServiceTransport::new(api.clone()),
        )))
}

/// A tenant `namespace` record (0008 §7, A37).
async fn namespace_record(database: &str, id: i32, content: &Value) {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&store).await.unwrap();
    let config = scatter_ingest::store::IngestStore::partition(&store, &mut cx, TENANT, "config")
        .await
        .unwrap()
        .expect("the tenant has a config partition");
    let d = triplespace_cli::common::draft(
        scatter_log::registry::PAYLOAD_CONFIG,
        &format!("namespace:{id}"),
        content,
        &format!(
            "{}:7",
            triplespace_cli::common::issuer_at(database, TENANT)
                .await
                .unwrap()
        ),
        None,
        triplespace_cli::common::now(),
    )
    .unwrap();
    scatter_ingest::write::append_projected(
        &store,
        &pipeline,
        &mut cx,
        config,
        d,
        scatter_projection::Budget::NONE,
    )
    .await
    .unwrap();
    scatter_projection::Backend::commit(&store, cx)
        .await
        .unwrap();
}

/// `prop=info` on a thread and on a talk page (0019 §2; 10 §1.3 rule 2), the diff page the
/// site shows for each (16 §6.1; 19 §3.8), and a talk namespace this wiki calls something
/// else (0008 A55).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn info_diffs_and_a_renamed_talk_namespace() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, scope, database) = signed_in_at("talkinfo").await;
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Coverage", "target": {"kind": "page", "id": scope}, "text": "Maps too?", "token": token})),
        )
        .await;
    let thread = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let read = c.rest("GET", &format!("/thread/{thread}"), None).await;
    let talk = read.body["home"]["talk_page_id"].as_u64().unwrap();
    let thread_title = read.body["title"].as_str().unwrap().to_string();
    let r = c
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": opening, "text": "Yes, and atlases.", "token": token})),
        )
        .await;
    let reply = r.body["revid"].as_u64().unwrap();

    // `prop=info`, by ID and by title.
    let v = c
        .api(&format!("action=query&prop=info&pageids={talk}|{thread}"))
        .await;
    let pages = v["query"]["pages"].as_array().expect("pages");
    let of = |id: u64| pages.iter().find(|p| p["pageid"] == id).unwrap().clone();
    let t = of(talk);
    assert_eq!(t["ns"], 5, "{v}");
    assert_eq!(t["title"], "Library Base talk:Scope", "{v}");
    assert_eq!(t["contentmodel"], "triplespace-talk", "{v}");
    // Its latest revision is its threads' latest, as `prop=revisions` has it (0019 A38).
    assert_eq!(t["lastrevid"], reply, "{v}");
    let th = of(thread);
    assert_eq!(th["ns"], i64::from(scatter_threads::NS_THREAD), "{v}");
    assert_eq!(th["contentmodel"], "triplespace-thread", "{v}");
    assert_eq!(th["lastrevid"], reply, "{v}");
    let by_title = c
        .api(&format!(
            "action=query&prop=info&titles={}|Project_talk:Scope",
            enc(&format!("Thread:{thread_title}"))
        ))
        .await;
    let mut ids: Vec<u64> = by_title["query"]["pages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["pageid"].as_u64())
        .collect();
    ids.sort_unstable();
    let mut want = [talk, thread];
    want.sort_unstable();
    assert_eq!(ids, want, "{by_title}");

    // The wiki calls its talk namespaces something else: siteinfo says so, and the site
    // reads the title as a talk page.
    namespace_record(
        &database,
        1,
        &json!({"kind": "namespace", "id": 1, "name": "Diskussion", "aliases": ["D"]}),
    )
    .await;
    namespace_record(
        &database,
        5,
        &json!({"kind": "namespace", "id": 5, "name": "Bibliothek Diskussion"}),
    )
    .await;
    let si = c.api("action=query&meta=siteinfo&siprop=triplespace").await;
    let reported = si["query"]["triplespace"]["namespace_names"]
        .as_array()
        .expect("namespace_names");
    let name_of = |id: i64| reported.iter().find(|n| n["id"] == id).cloned();
    assert_eq!(
        name_of(1),
        Some(json!({"id": 1, "name": "Diskussion", "aliases": ["D"]})),
        "{si}"
    );
    assert_eq!(name_of(5).unwrap()["name"], "Bibliothek Diskussion", "{si}");
    assert_eq!(name_of(4).unwrap()["name"], "Library Base", "{si}");
    assert!(name_of(2).is_none(), "User keeps its canonical name: {si}");

    let mut site = Client {
        router: site_over(&c.router),
        cookie: c.cookie.clone(),
    };
    for path in [
        "/wiki/Bibliothek_Diskussion:Scope",
        "/wiki/Project_talk:Scope",
    ] {
        let page = site.send("GET", path, None, None, &[]).await;
        assert_eq!(page.status, StatusCode::OK, "{path}: {}", page.body);
        let html = page.body.as_str().unwrap_or_default();
        assert!(html.contains("Coverage"), "{path}: {html}");
        assert!(html.contains("Yes, and atlases."), "{path}: {html}");
    }
    // A talk page under the renamed main talk namespace, of a page that is not there:
    // read as a talk page, which says so, not as a document.
    let none = site
        .send("GET", "/wiki/Diskussion:Nowhere", None, None, &[])
        .await;
    let html = none.body.as_str().unwrap_or_default().to_string();
    assert_eq!(none.status, StatusCode::NOT_FOUND, "{html}");
    let english = site
        .send("GET", "/wiki/Talk:Nowhere", None, None, &[])
        .await;
    assert_eq!(english.status, none.status);
    let strip = |h: &str| h.replace("Diskussion:Nowhere", "Talk:Nowhere");
    assert_eq!(
        strip(&html).len(),
        strip(english.body.as_str().unwrap_or_default()).len(),
        "the two names draw the same page"
    );

    // The diff page of the talk page, and of the thread.
    let diff = site
        .send(
            "GET",
            &format!("/wiki/Project_talk:Scope?diff={reply}&oldid={opening}"),
            None,
            None,
            &[],
        )
        .await;
    let html = diff.body.as_str().unwrap_or_default();
    assert_eq!(diff.status, StatusCode::OK, "{html}");
    // The talk page as wikitext (0019 A29), under its own title: the reply as an added,
    // signed line, and nothing of the thread's JSON.
    assert!(
        html.contains("Difference between revisions of &quot;Bibliothek Diskussion:Scope&quot;"),
        "{html}"
    );
    assert!(
        html.contains("<div>:Yes, and atlases. [[User:Alice|Alice]]"),
        "{html}"
    );
    assert!(!html.contains("attributedTo"), "{html}");
    for view in ["text", "rendered"] {
        let other = site
            .send(
                "GET",
                &format!("/wiki/Project_talk:Scope?diff={reply}&oldid={opening}&view={view}"),
                None,
                None,
                &[],
            )
            .await;
        let html = other.body.as_str().unwrap_or_default();
        assert_eq!(other.status, StatusCode::OK, "{view}: {html}");
        // The one view a talk page's diff has, whatever is asked.
        assert!(
            html.contains("<div>:Yes, and atlases. [[User:Alice|Alice]]"),
            "{view}: {html}"
        );
        assert!(!html.contains("attributedTo"), "{view}: {html}");
        assert!(!html.contains("view=rendered"), "{view}: {html}");
    }
    let diff = site
        .send(
            "GET",
            &format!(
                "/wiki/{}?diff={reply}",
                enc(&format!("Thread:{thread_title}")).replace('+', "_")
            ),
            None,
            None,
            &[],
        )
        .await;
    let html = diff.body.as_str().unwrap_or_default();
    assert_eq!(diff.status, StatusCode::OK, "{html}");
    // The thread as its JSON (10 §4.4).
    assert!(
        html.contains("&quot;content&quot;: &quot;Yes, and atlases.&quot;"),
        "{html}"
    );
}

/// A mirrored entity's talk page exists without a local record of the entity, and takes
/// the entity's ID in its namespace's talk namespace: `Item talk:WDQ42` (14 §1.3).
#[tokio::test]
async fn a_mirrored_entitys_talk_page_is_an_item_talk_row() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut c, token, _, database) = signed_in_at("mirrortalk").await;
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    // The shared row of a mirrored entity, as the mirror projection writes it: the empty
    // tenant, a provider-ranged page ID.
    let entity: i64 = (1 << 40) + 42;
    db.execute(
        "INSERT INTO view.entity (tenant, id, type, page_id, cluster_id, canonical_id,
           first_seen, resolved_version, resolved_kind, resolved_size, deleted)
         VALUES ('', 'WDQ42', 'item', $1, NULL, 'WDQ42', now(), 1, 'source', 0, false)",
        &[&entity],
    )
    .await
    .unwrap();
    let r = c
        .rest(
            "POST",
            "/thread",
            Some(json!({"subject": "Is P31 right here?", "target": {"kind": "page", "id": entity}, "text": "It says human.", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let talk = c.rest("GET", &format!("/thread/{thread}"), None).await.body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    // Item talk, as `namespaces.toml` numbers it.
    let item_talk = 121_i32;
    let row = db
        .query_one(
            "SELECT ns, title, content_model FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&TENANT, &i64::try_from(talk).unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), item_talk);
    assert_eq!(row.get::<_, String>(1), "WDQ42");
    assert_eq!(row.get::<_, String>(2), "triplespace-talk");
    // And the API names it so.
    let v = c
        .api(&format!("action=query&prop=info&pageids={talk}"))
        .await;
    assert_eq!(v["query"]["pages"][0]["title"], "Item talk:WDQ42", "{v}");
    assert_eq!(v["query"]["pages"][0]["contentmodel"], "triplespace-talk");
    let listed = c.rest("GET", &format!("/page/{talk}/threads"), None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert!(
        listed.body.to_string().contains("Is P31 right here?"),
        "{}",
        listed.body
    );
}

/// A number no page, revision or log entry of a test's instance has.
const NONE: u64 = 9_999_991;

/// One read as a probe sees it: the status and the whole body, as text.
async fn answer(c: &mut Client, uri: &str) -> (StatusCode, String) {
    let r = c.send("GET", uri, None, None, &[]).await;
    (r.status, r.body.to_string())
}

fn api_uri(query: &str) -> String {
    format!("/w/api.php?{query}&format=json&formatversion=2")
}

/// The markers a body carries, of those it must not.
fn found<'a>(body: &str, markers: &[&'a str]) -> Vec<&'a str> {
    markers
        .iter()
        .copied()
        .filter(|m| body.contains(m))
        .collect()
}

/// A talk page the caller may not read is absent on the talk reads added with 0019 A35,
/// A38 and A39 (0019 §7, §12; 0056 §5; 09 §4.4, §5.3): `action=parse` on it and on a thread
/// homed there, `GET /page/{id}/threads?posts=html`, and `list=logevents&letitle=` answer
/// an anonymous reader and a logged-in outsider exactly as they answer for a page, thread
/// or revision that does not exist, by title and by ID. The talk page is confidential once
/// with its subject (`tstalk`) and once by its own `read` restriction.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_unreadable_talk_page_reads_as_missing_on_the_new_talk_reads() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, at, _) = signed_in("talkabsent").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = enc(&at);

    // (talk title, talk page, thread, thread title, opening revision, markers)
    let mut cases = Vec::new();
    for (name, subject, text, markers) in [
        (
            "Vault",
            "Ledger zq1101",
            "Ballot zq1102.",
            ["zq1101", "zq1102"],
        ),
        (
            "Closed",
            "Minutes zq2201",
            "Quorum zq2202.",
            ["zq2201", "zq2202"],
        ),
    ] {
        let page = new_page(&mut alice, &at, &format!("Project:{name}")).await;
        let r = alice
            .rest(
                "POST",
                "/thread",
                Some(json!({"subject": subject, "target": {"kind": "page", "id": page}, "text": text, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        let thread = r.body["thread"].as_u64().unwrap();
        let title = r.body["title"].as_str().unwrap().to_string();
        let revid = r.body["revid"].as_u64().unwrap();
        let talk = alice
            .rest("GET", &format!("/thread/{thread}"), None)
            .await
            .body["home"]["talk_page_id"]
            .as_u64()
            .unwrap();
        // The subject's restriction takes its talk page with it (09 §4.4), or the talk
        // page carries one of its own.
        let p = if name == "Vault" {
            alice
                .api_post(&format!(
                    "action=protect&title=Project:{name}&protections=read%3Downer&tstalk=1&token={t}"
                ))
                .await
        } else {
            alice
                .api_post(&format!(
                    "action=protect&pageid={talk}&protections=read%3Downer&token={t}"
                ))
                .await
        };
        assert!(p.get("error").is_none(), "{p}");
        cases.push((
            format!("Project_talk:{name}"),
            talk,
            thread,
            title,
            revid,
            markers,
        ));
    }

    for (talk_title, talk, thread, title, revid, markers) in &cases {
        let thread_title = enc(&format!("Thread:{title}"));
        let date = title.split_once('/').expect("a dated thread title").0;
        let no_thread = enc(&format!("Thread:{date}/Nonesuch"));
        let props = "prop=text%7Cwikitext%7Csections%7Crevid%7Cdisplaytitle";
        // Each read of what is there, beside the same read of what is not.
        let probes: Vec<(&str, String, String)> = vec![
            (
                "parse, talk page by title",
                api_uri(&format!("action=parse&page={talk_title}&{props}")),
                api_uri(&format!("action=parse&page=Project_talk:Nonesuch&{props}")),
            ),
            (
                "parse, talk page by ID",
                api_uri(&format!("action=parse&pageid={talk}&{props}")),
                api_uri(&format!("action=parse&pageid={NONE}&{props}")),
            ),
            (
                "parse, thread by title",
                api_uri(&format!("action=parse&page={thread_title}&{props}")),
                api_uri(&format!("action=parse&page={no_thread}&{props}")),
            ),
            (
                "parse, thread by ID",
                api_uri(&format!("action=parse&pageid={thread}&{props}")),
                api_uri(&format!("action=parse&pageid={NONE}&{props}")),
            ),
            (
                "parse, thread by revision",
                api_uri(&format!("action=parse&oldid={revid}&{props}")),
                api_uri(&format!("action=parse&oldid={NONE}&{props}")),
            ),
            (
                "the one-read talk page",
                format!("{REST}/page/{talk}/threads?posts=html"),
                format!("{REST}/page/{NONE}/threads?posts=html"),
            ),
            (
                "the listing with posts",
                format!("{REST}/page/{talk}/threads?posts=1"),
                format!("{REST}/page/{NONE}/threads?posts=1"),
            ),
            (
                "the talk page's log",
                api_uri(&format!(
                    "action=query&list=logevents&letitle={talk_title}&lelimit=50"
                )),
                api_uri("action=query&list=logevents&letitle=Project_talk:Nonesuch&lelimit=50"),
            ),
        ];
        // A refusal may repeat the number it was asked for, and no more than that.
        let asked = |body: &str, id: u64| body.replace(&id.to_string(), "{id}");
        for (who, c) in [("anon", &mut anon), ("Mallory", &mut mallory)] {
            for (what, real, missing) in &probes {
                let (status, body) = answer(c, real).await;
                let (no_status, no_body) = answer(c, missing).await;
                assert_eq!(
                    found(&body, markers),
                    Vec::<&str>::new(),
                    "{what} as {who}: {body}"
                );
                assert_eq!(status, no_status, "{what} as {who}: {body}");
                let body = [*talk, *thread, *revid]
                    .iter()
                    .fold(body, |b, id| asked(&b, *id));
                assert_eq!(body, asked(&no_body, NONE), "{what} as {who}");
            }
        }
        // The owner reads as any group (0016 A37): every one of them answers.
        for (what, real, _) in &probes {
            let (status, body) = answer(&mut alice, real).await;
            assert_eq!(status, StatusCode::OK, "{what} as the owner: {body}");
            let want: &[&str] = if *what == "the talk page's log" {
                // The log names the thread; a post's text is no part of it.
                &markers[..1]
            } else {
                markers
            };
            assert_eq!(found(&body, want), want, "{what} as the owner: {body}");
        }
    }
}

/// What is hidden from a reader on a talk page they may read stays hidden on the talk
/// reads added with 0019 A35, A38 and A39 (0019 §7, §12; 0023 §4; 0056 §2, §5; 09 §4.4,
/// §5.2, §5.3; 16 §6.1): `action=parse` on the talk page and on a thread, `GET
/// /page/{id}/threads?posts=html`, and `list=logevents&letitle=`.
///
/// - A confidential thread listed on the page is absent: no heading, section, anchor, post
///   or log event, and by its own title, ID or revision it reads as one that does not
///   exist.
/// - A post whose text and author are hidden reads `(comment removed)` and `(username
///   removed)`.
/// - A deleted thread leaves the page, the listing and the page's log, as it leaves its
///   history (09 §6.2), for everyone; the event that deleted it stays in the log, for
///   everyone (09 §5.2; 0019 A40).
///
/// The owner still reads all of it.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
async fn the_new_talk_reads_keep_what_a_reader_may_not_see() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (mut alice, at, scope) = signed_in("talkhidden").await;
    let mut mallory = account(&alice.router, "Mallory", "mallory-secret-1234").await;
    let mut zebedee = account(&alice.router, "Zebedee", "zebedee-secret-1234").await;
    let zt = zebedee.csrf().await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let t = enc(&at);

    // A public thread, with a reply whose text and author are hidden afterwards.
    let start = |subject: &str, target: u64, text: &str, also: Value| {
        json!({"subject": subject, "target": {"kind": "page", "id": target}, "text": text,
               "also": also, "token": at})
    };
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(start("Opening hours", scope, "Nine to five.", json!([]))),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let open = r.body["thread"].as_u64().unwrap();
    let opening = r.body["revid"].as_u64().unwrap();
    let talk = alice
        .rest("GET", &format!("/thread/{open}"), None)
        .await
        .body["home"]["talk_page_id"]
        .as_u64()
        .unwrap();
    let r = zebedee
        .rest(
            "POST",
            &format!("/thread/{open}/post"),
            Some(json!({"inReplyTo": opening, "text": "Draft zq2468.", "token": zt})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let draft = r.body["revid"].as_u64().unwrap();
    let h = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={draft}&hide=content%7Cuser&token={t}"
        ))
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true, "{h}");
    assert_eq!(h["revisiondelete"]["items"][0]["userhidden"], true, "{h}");

    // A confidential thread: homed on a confidential page's talk page, listed here.
    let vault = new_page(&mut alice, &at, "Project:Vault").await;
    let p = alice
        .api_post(&format!(
            "action=protect&title=Project:Vault&protections=read%3Downer&tstalk=1&token={t}"
        ))
        .await;
    assert!(p.get("error").is_none(), "{p}");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(start(
                "Board zq9931",
                vault,
                "Ballot zq7310.",
                json!([{"kind": "page", "id": scope}]),
            )),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let hid = r.body["thread"].as_u64().unwrap();
    let hid_title = r.body["title"].as_str().unwrap().to_string();
    let hid_rev = r.body["revid"].as_u64().unwrap();

    // A deleted thread.
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(start("Offer zq5521", scope, "Buy zq6642.", json!([]))),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let gone = r.body["thread"].as_u64().unwrap();
    let gone_title = r.body["title"].as_str().unwrap().to_string();
    let d = alice
        .api_post(&format!(
            "action=delete&title={}&token={t}",
            enc(&format!("Thread:{gone_title}"))
        ))
        .await;
    assert!(d.get("error").is_none(), "{d}");

    let props = "prop=text%7Cwikitext%7Csections%7Crevid%7Cdisplaytitle";
    let parse_talk = [
        api_uri(&format!("action=parse&page=Project_talk:Scope&{props}")),
        api_uri(&format!("action=parse&pageid={talk}&{props}")),
    ];
    let parse_open = api_uri(&format!("action=parse&pageid={open}&{props}"));
    let listings = [
        format!("{REST}/page/{talk}/threads?posts=html"),
        format!("{REST}/page/{talk}/threads?posts=1"),
    ];
    let log = api_uri("action=query&list=logevents&letitle=Project_talk:Scope&lelimit=50");
    // The confidential thread's subject and text, the hidden post's text and author, and
    // the deleted thread's text; and the deleted thread's subject, on what lists threads.
    let never = ["zq9931", "zq7310", "zq2468", "Zebedee", "zq6642"];
    let nor_named = ["zq9931", "zq7310", "zq2468", "Zebedee", "zq6642", "zq5521"];
    let json_of = |body: &str| serde_json::from_str::<Value>(body).expect("JSON");

    for (who, c) in [("anon", &mut anon), ("Mallory", &mut mallory)] {
        // `action=parse` on the talk page: the public thread alone, its hidden post a
        // tombstone.
        for uri in &parse_talk {
            let (status, body) = answer(c, uri).await;
            assert_eq!(status, StatusCode::OK, "{who}: {body}");
            assert_eq!(
                found(&body, &nor_named),
                Vec::<&str>::new(),
                "{who}: {body}"
            );
            let v = json_of(&body);
            let html = v["parse"]["text"].as_str().expect("text");
            assert!(html.contains("Nine to five."), "{who}: {html}");
            assert!(html.contains("(comment removed)"), "{who}: {html}");
            assert!(html.contains("(username removed)"), "{who}: {html}");
            assert_eq!(html.matches("<h2").count(), 1, "{who}: {html}");
            assert_eq!(html.matches("data-thread=").count(), 1, "{who}: {html}");
            assert!(
                !html.contains(&format!("data-thread=\"{hid}\""))
                    && !html.contains(&format!("post-{hid_rev}")),
                "{who}: {html}"
            );
            assert_eq!(
                v["parse"]["sections"].as_array().map(Vec::len),
                Some(1),
                "{who}: {v}"
            );
            let wikitext = v["parse"]["wikitext"].as_str().expect("wikitext");
            assert!(wikitext.contains("(comment removed)"), "{who}: {wikitext}");
            assert!(wikitext.contains("(username removed)"), "{who}: {wikitext}");
        }
        // And on the thread with the hidden post.
        let (status, body) = answer(c, &parse_open).await;
        assert_eq!(status, StatusCode::OK, "{who}: {body}");
        assert_eq!(
            found(&body, &nor_named),
            Vec::<&str>::new(),
            "{who}: {body}"
        );
        assert!(
            body.contains("(comment removed)") && body.contains("(username removed)"),
            "{who}: {body}"
        );

        // The confidential thread by its own title, ID and revision: as one that does not
        // exist (09 §5.3).
        let date = hid_title.split_once('/').expect("a dated thread title").0;
        for (real, missing) in [
            (
                format!("page={}", enc(&format!("Thread:{hid_title}"))),
                format!("page={}", enc(&format!("Thread:{date}/Nonesuch"))),
            ),
            (format!("pageid={hid}"), format!("pageid={NONE}")),
            (format!("oldid={hid_rev}"), format!("oldid={NONE}")),
        ] {
            let (status, body) = answer(c, &api_uri(&format!("action=parse&{real}&{props}"))).await;
            let (no_status, no_body) =
                answer(c, &api_uri(&format!("action=parse&{missing}&{props}"))).await;
            assert_eq!(found(&body, &never), Vec::<&str>::new(), "{who}: {body}");
            assert_eq!(status, no_status, "{who}, {real}: {body}");
            let asked = |b: &str, id: u64| b.replace(&id.to_string(), "{id}");
            assert_eq!(
                asked(&asked(&body, hid), hid_rev),
                asked(&no_body, NONE),
                "{who}, {real}"
            );
        }
        // The deleted thread by its ID: nothing of it is parsed.
        let (_, body) = answer(c, &api_uri(&format!("action=parse&pageid={gone}&{props}"))).await;
        assert!(json_of(&body).get("parse").is_none(), "{who}: {body}");
        assert_eq!(found(&body, &never), Vec::<&str>::new(), "{who}: {body}");

        // The talk page in one read: the public thread alone, as its own read gives it.
        for uri in &listings {
            let (status, body) = answer(c, uri).await;
            assert_eq!(status, StatusCode::OK, "{who}: {body}");
            assert_eq!(
                found(&body, &nor_named),
                Vec::<&str>::new(),
                "{who}: {body}"
            );
            let v = json_of(&body);
            let threads = v["threads"].as_array().expect("threads");
            assert_eq!(threads.len(), 1, "{who}: {v}");
            assert_eq!(threads[0]["id"], open, "{who}: {v}");
            let post = threads[0]["thread"]["posts"]
                .as_array()
                .and_then(|p| p.iter().find(|p| p["id"] == draft))
                .unwrap_or_else(|| panic!("the hidden post keeps its place: {v}"));
            assert_eq!(post["texthidden"], true, "{who}: {post}");
            assert_eq!(post["userhidden"], true, "{who}: {post}");
            assert!(post["content"].is_null(), "{who}: {post}");
            assert!(post.get("html").is_none_or(Value::is_null), "{who}: {post}");
            assert!(post["attributedTo"].is_null(), "{who}: {post}");
        }

        // The talk page's log: the confidential thread's events are absent with it; the
        // public thread's are there.
        let (status, body) = answer(c, &log).await;
        assert_eq!(status, StatusCode::OK, "{who}: {body}");
        assert_eq!(found(&body, &never), Vec::<&str>::new(), "{who}: {body}");
        let v = json_of(&body);
        let events = v["query"]["logevents"].as_array().expect("logevents");
        assert!(
            events
                .iter()
                .any(|e| e["pageid"] == open && e["type"] == "create"),
            "{who}: {v}"
        );
        assert!(events.iter().all(|e| e["pageid"] != hid), "{who}: {v}");
        // A deletion is a public act (09 §5.2; 0019 A40): the deleted thread's other
        // events have left the log with it, and the event that deleted it, which names
        // it, is everyone's to read.
        let of_gone: Vec<&Value> = events.iter().filter(|e| e["pageid"] == gone).collect();
        assert_eq!(of_gone.len(), 1, "{who}: {v}");
        assert_eq!(of_gone[0]["type"], "delete", "{who}: {v}");
        assert_eq!(of_gone[0]["action"], "delete", "{who}: {v}");
        assert!(
            of_gone[0]["title"]
                .as_str()
                .unwrap_or_default()
                .contains("zq5521"),
            "{who}: {v}"
        );
    }

    // The owner reads as any group but the suppression group (0016 A37).
    for uri in &parse_talk {
        let (status, body) = answer(&mut alice, uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let want = ["zq9931", "zq7310", "zq2468", "Zebedee"];
        assert_eq!(found(&body, &want), want, "{body}");
        let html = json_of(&body)["parse"]["text"]
            .as_str()
            .expect("text")
            .to_string();
        assert!(html.contains(&format!("data-thread=\"{hid}\"")), "{html}");
    }
    let (_, body) = answer(&mut alice, &parse_open).await;
    assert_eq!(
        found(&body, &["zq2468", "Zebedee"]),
        ["zq2468", "Zebedee"],
        "{body}"
    );
    let (status, body) = answer(
        &mut alice,
        &api_uri(&format!("action=parse&oldid={hid_rev}&{props}")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("zq7310"), "{body}");
    for uri in &listings {
        let (status, body) = answer(&mut alice, uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // The rendering names each author; without it a post carries the actor's key.
        let want: &[&str] = if uri.ends_with("html") {
            &["zq9931", "zq7310", "zq2468", "Zebedee"]
        } else {
            &["zq9931", "zq7310", "zq2468"]
        };
        assert_eq!(found(&body, want), want, "{body}");
        // A deleted thread leaves its talk page's listing (09 §6.2).
        assert_eq!(
            found(&body, &["zq6642", "zq5521"]),
            Vec::<&str>::new(),
            "{body}"
        );
    }
    let (_, body) = answer(&mut alice, &log).await;
    let v = json_of(&body);
    let events = v["query"]["logevents"].as_array().expect("logevents");
    assert!(
        events
            .iter()
            .any(|e| e["pageid"] == hid && e["type"] == "thread" && e["action"] == "attach"),
        "{v}"
    );
    assert!(body.contains("zq9931"), "{body}");
    // The deleted thread has left the log as it left the history (09 §6.2; 16 §6.1), all
    // but the event that deleted it (0019 A40).
    assert!(
        events
            .iter()
            .all(|e| e["pageid"] != gone || e["type"] == "delete"),
        "{v}"
    );
    assert!(events.iter().any(|e| e["pageid"] == gone), "{v}");
}
