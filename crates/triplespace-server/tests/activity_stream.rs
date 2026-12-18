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

async fn setup() -> Option<(String, PathBuf)> {
    setup_in(DB).await
}

/// A fresh instance in the database `name`, one per test.
async fn setup_in(name: &str) -> Option<(String, PathBuf)> {
    admin_config()?;
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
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
        self.send(
            method,
            uri,
            form.map(|f| ("application/x-www-form-urlencoded", f.to_string())),
        )
        .await
    }

    /// A REST call with a JSON body.
    async fn rest(&mut self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        self.send(
            method,
            &format!("{REST}{path}"),
            Some(("application/json", body.to_string())),
        )
        .await
    }

    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        body: Option<(&str, String)>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match body {
            Some((content_type, b)) => req
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(b))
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

impl Stream {
    /// The events up to and including the first whose data holds `marker`.
    async fn until(&mut self, marker: &str) -> Vec<Sse> {
        let mut events = Vec::new();
        loop {
            let e = self.next().await;
            let last = e.data.contains(marker);
            events.push(e);
            if last {
                return events;
            }
        }
    }

    /// [`Self::until`], and whatever follows until the stream is quiet: partitions are
    /// sent in no promised order, so a row written before the marked one may come after.
    async fn through(&mut self, marker: &str) -> Vec<Sse> {
        let mut events = self.until(marker).await;
        while !self.is_quiet().await {
            events.push(self.next().await);
        }
        events
    }
}

/// Opens a stream as the holder of `cookie`, or anonymously, and reads its `ready` event.
async fn subscribe(
    router: &Router,
    cookie: Option<&str>,
    uri: &str,
    last: Option<&str>,
) -> (Stream, Sse) {
    let mut req = Request::builder()
        .uri(format!("{REST}{uri}"))
        .header(header::HOST, HOST);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={c}"));
    }
    if let Some(id) = last {
        req = req.header("last-event-id", id);
    }
    let r = router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{uri}");
    let mut stream = Stream {
        body: r.into_body(),
        buffer: String::new(),
    };
    let ready = stream.next().await;
    assert_eq!(ready.event, "ready", "{ready:?}");
    (stream, ready)
}

/// Lowers the tenant's registration challenge, as `tools/acl_check.sh` does; what is
/// under test here is not proof-of-work.
async fn cheap_challenge(database: &str, key_file: &std::path::Path) {
    use triplespace_cli::settings;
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

/// Logs `name` in on `c`.
async fn login(c: &mut Client, name: &str, password: &str) {
    let tokens = c.get("action=query&meta=tokens&type=login").await;
    let token = tokens["query"]["tokens"]["logintoken"].as_str().unwrap();
    let cl = c
        .post(
            "action=clientlogin",
            &format!(
                "username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(name),
                enc(password),
                enc(token)
            ),
        )
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
}

/// Registers an account, solving the challenge when one is offered, and logs it in.
async fn account(router: &Router, name: &str, password: &str) -> Client {
    let mut a = Client {
        router: router.clone(),
        cookie: None,
    };
    let v = a
        .get("action=query&meta=authmanagerinfo&amirequestsfor=create&amimergerequestfields=1")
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
    let tokens = a.get("action=query&meta=tokens&type=createaccount").await;
    let token = tokens["query"]["tokens"]["createaccounttoken"]
        .as_str()
        .unwrap();
    let r = a
        .post(
            "action=createaccount",
            &format!(
                "username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
                enc(name),
                enc(password),
                enc(password),
                enc(token)
            ),
        )
        .await;
    assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
    login(&mut a, name, password).await;
    a
}

/// A wiki for the confidentiality tests: its owner, in the group `board`; Mallory, an
/// account outside it; a public page `Project:Minutes` and item `Hidden Gem`, which the
/// tests make confidential to `board`, and a page `Project:Open` that stays public.
struct Wiki {
    router: Router,
    owner: Client,
    mallory: Client,
    /// The owner's CSRF token, URL-encoded.
    token: String,
    /// The page ID of `Project:Minutes`.
    minutes: u64,
    /// The item `Hidden Gem`.
    gem: String,
    /// The revisions of the two that the owner has written.
    revisions: Vec<u64>,
}

impl Wiki {
    async fn new(name: &str) -> Option<Self> {
        let (database, key_file) = setup_in(name).await?;
        cheap_challenge(&database, &key_file).await;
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
        let router = router_with(app, triplespace_api_rest::routes());
        let mut owner = Client {
            router: router.clone(),
            cookie: None,
        };
        login(&mut owner, "Librarybase", "owner-secret-1234").await;
        let mallory = account(&router, "Mallory", "mallory-secret-1234").await;
        let csrf = owner.get("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
        let (status, r) = owner
            .rest(
                "PUT",
                "/group/board",
                &json!({"permissions": [], "token": csrf}),
            )
            .await;
        assert!(status.is_success(), "{status} {r}");
        let rights = owner.get("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
            ["userrightstoken"]
            .as_str()
            .unwrap()
            .to_string();
        let r = owner
            .post(
                "action=userrights",
                &format!("user=Librarybase&add=board&token={}", enc(&rights)),
            )
            .await;
        assert!(r.get("error").is_none(), "{r}");
        let mut wiki = Self {
            router,
            owner,
            mallory,
            token: enc(&csrf),
            minutes: 0,
            gem: String::new(),
            revisions: Vec::new(),
        };
        wiki.minutes = wiki
            .edit("Project:Minutes", "Public for now.", "Opening the minutes")
            .await;
        wiki.edit("Project:Open", "Public text.", "Opening the open page")
            .await;
        wiki.gem = wiki.label("new=item", "Hidden Gem").await;
        Some(wiki)
    }

    /// The owner writes a page; its page ID. A revision of `Project:Minutes` is noted.
    async fn edit(&mut self, title: &str, text: &str, summary: &str) -> u64 {
        let r = self
            .owner
            .post(
                "action=edit",
                &format!(
                    "title={}&text={}&summary={}&token={}",
                    enc(title),
                    enc(text),
                    enc(summary),
                    self.token
                ),
            )
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
        if title == "Project:Minutes" {
            self.revisions.push(r["edit"]["newrevid"].as_u64().unwrap());
        }
        r["edit"]["pageid"].as_u64().unwrap()
    }

    /// The owner labels an item, `Hidden Gem` or a new one; its ID.
    async fn label(&mut self, target: &str, text: &str) -> String {
        let data = json!({"labels": {"en": {"language": "en", "value": text}}});
        let r = self
            .owner
            .post(
                "action=wbeditentity",
                &format!(
                    "{target}&data={}&token={}",
                    enc(&data.to_string()),
                    self.token
                ),
            )
            .await;
        assert_eq!(r["success"], 1, "{r}");
        self.revisions
            .push(r["entity"]["lastrevid"].as_u64().unwrap());
        r["entity"]["id"].as_str().unwrap().to_string()
    }

    /// The owner makes `Project:Minutes` and `Hidden Gem` confidential to `board`.
    async fn restrict(&mut self) {
        let p = self
            .owner
            .post(
                "action=protect",
                &format!(
                    "title=Project:Minutes&protections=read%3Dboard&token={}",
                    self.token
                ),
            )
            .await;
        assert!(p.get("error").is_none(), "{p}");
        let token: String = url::form_urlencoded::parse(format!("t={}", self.token).as_bytes())
            .next()
            .unwrap()
            .1
            .into_owned();
        let (status, r) = self
            .owner
            .rest(
                "PUT",
                &format!("/acl/entity/{}", self.gem),
                &json!({"restrictions": {"read": {"group": "board"}}, "token": token}),
            )
            .await;
        assert!(status.is_success(), "{status} {r}");
        // The restriction holds on a plain read before any stream is asked.
        for who in [None, self.mallory.cookie.clone()] {
            let mut c = Client {
                router: self.router.clone(),
                cookie: who,
            };
            let info = c.get("action=query&prop=info&titles=Project:Minutes").await;
            assert_eq!(info["query"]["pages"][0]["missing"], true, "{info}");
        }
    }

    /// Whether an event tells of the confidential page or entity: by the target's ID,
    /// page ID, title or label, by a revision ID, or by any text of theirs anywhere in
    /// the row (a summary, a log event's parameters).
    fn names_the_confidential(&self, event: &Sse) -> bool {
        let row: Value = serde_json::from_str(&event.data).unwrap();
        let target = &row["target"];
        let page = self.minutes.to_string();
        (target["kind"] == "page" && target["id"] == page.as_str())
            || target["page_id"] == self.minutes
            || target["id"] == self.gem.as_str()
            || target["member"] == self.gem.as_str()
            || row["revid"]
                .as_u64()
                .is_some_and(|r| self.revisions.contains(&r))
            || ["Minutes", "minutes", "Hidden Gem", "Geheim", "swordfish"]
                .iter()
                .any(|s| event.data.contains(s))
    }
}

// 09 §5.3; 09 §5.8 case 2 (0056 §5, §15); 16 §4.4: the stream's events are activity rows
// redacted as any response is, so a reader outside the group gets no row of a
// confidential page or entity, live or on resuming, and the group gets them all.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_stream_sends_no_row_of_a_confidential_target_to_a_reader_outside_its_group() {
    let Some(mut wiki) = Wiki::new("tsactivitystream_confidential_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = wiki.router.clone();
    let owner = wiki.owner.cookie.clone();
    let mallory = wiki.mallory.cookie.clone();
    assert!(owner.is_some() && mallory.is_some());
    // Where a stream that resumes from before the restriction starts: the page and the
    // item were public then, and their rows were anyone's to read.
    let (mut early, _) = subscribe(&router, None, "/activity/stream", None).await;
    wiki.edit("Project:Minutes", "Still public.", "Minutes while public")
        .await;
    wiki.edit("Project:Open", "Public text, again.", "sentinel-zero")
        .await;
    let seen = early.until("sentinel-zero").await;
    assert!(
        seen.iter().any(|e| wiki.names_the_confidential(e)),
        "a public page's row is sent to anyone: {seen:?}"
    );
    let before = seen[0].id.clone();
    drop(early);

    wiki.restrict().await;

    // Streams opened after the restriction: anonymous, an account outside the group, and
    // the owner, who is in it.
    let (mut anon, _) = subscribe(&router, None, "/activity/stream", None).await;
    let (mut outsider, _) = subscribe(&router, mallory.as_deref(), "/activity/stream", None).await;
    let (mut member, _) = subscribe(&router, owner.as_deref(), "/activity/stream", None).await;
    // A stream of the confidential target alone is the stream of a missing one.
    let of_page = format!("/activity/stream?target=page:{}", wiki.minutes);
    let of_item = format!("/activity/stream?target=entity:{}", wiki.gem);
    let (mut anon_page, _) = subscribe(&router, None, &of_page, None).await;
    let (mut outsider_item, _) = subscribe(&router, mallory.as_deref(), &of_item, None).await;
    let (mut member_page, _) = subscribe(&router, owner.as_deref(), &of_page, None).await;

    wiki.edit(
        "Project:Minutes",
        "Hush. The password is swordfish.",
        "swordfish in the summary",
    )
    .await;
    let gem = wiki.gem.clone();
    wiki.label(&format!("id={gem}"), "Geheim").await;
    wiki.edit("Project:Open", "Public text, changed.", "sentinel-one")
        .await;

    // The group gets the three rows.
    let rows = member.through("sentinel-one").await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    let sent = |key: &str, value: &str| {
        rows.iter().find(|e| {
            let row: Value = serde_json::from_str(&e.data).unwrap();
            row["target"][key] == value
        })
    };
    assert!(sent("title", "Project:Minutes").is_some(), "{rows:?}");
    assert!(sent("id", &gem).is_some(), "{rows:?}");
    let open = sent("title", "Project:Open").expect("the public page's row");
    assert!(member_page.next().await.data.contains("swordfish"));

    // A reader outside it gets the public page's row alone, the same row the group got.
    for (who, stream) in [("anonymous", &mut anon), ("Mallory", &mut outsider)] {
        let got = stream.through("sentinel-one").await;
        assert!(
            !got.iter().any(|e| wiki.names_the_confidential(e)),
            "{who} is sent a confidential target's row: {got:?}"
        );
        assert_eq!(got.len(), 1, "{who}: {got:?}");
        assert_eq!(got[0].data, open.data, "{who}");
    }
    assert!(
        anon_page.is_quiet().await,
        "the page's own stream is silent"
    );
    assert!(
        outsider_item.is_quiet().await,
        "the item's own stream is silent"
    );

    // Resuming from before the restriction is a new subscription: it replays what the
    // reader may read now, so the rows the page and the item had while public, the event
    // that restricted them and the rows since are all left out (09 §5.3: lists show rows
    // whose target the principal may read and no others).
    for (who, cookie) in [("anonymous", None), ("Mallory", mallory.as_deref())] {
        for uri in [
            "/activity/stream".to_string(),
            format!("/activity/stream?from={}", enc(&before)),
        ] {
            let last = (!uri.contains("from=")).then_some(before.as_str());
            let (mut replay, ready) = subscribe(&router, cookie, &uri, last).await;
            assert_eq!(ready.id, before, "it opens where it resumes");
            let got = replay.through("sentinel-one").await;
            assert!(
                !got.iter().any(|e| wiki.names_the_confidential(e)),
                "{who} is replayed a confidential target's row from {uri}: {got:?}"
            );
            assert!(
                got.iter().any(|e| e.data.contains("sentinel-zero")),
                "{who} is replayed the public rows: {got:?}"
            );
        }
    }
    // The group is replayed them.
    let (mut replay, _) =
        subscribe(&router, owner.as_deref(), "/activity/stream", Some(&before)).await;
    let got = replay.through("sentinel-one").await;
    let confidential = got
        .iter()
        .filter(|e| wiki.names_the_confidential(e))
        .count();
    assert!(confidential >= 4, "{got:?}");
}

// 09 §5.3; 09 §5.8 case 2 (0056 §5, §15): a stream opened while a page was public sends
// no row of it once it is confidential, neither the event that restricted it nor an edit
// after. 16 §4.4 fixes what the caller may read at the moment it subscribed, which is
// about the caller's groups; it does not make an open stream a way around a restriction.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_opened_before_a_restriction_sends_no_row_of_the_target_after_it() {
    let Some(mut wiki) = Wiki::new("tsactivitystream_restricted_later_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = wiki.router.clone();
    let owner = wiki.owner.cookie.clone();
    let mallory = wiki.mallory.cookie.clone();
    let (mut anon, _) = subscribe(&router, None, "/activity/stream", None).await;
    let (mut outsider, _) = subscribe(&router, mallory.as_deref(), "/activity/stream", None).await;
    let (mut member, _) = subscribe(&router, owner.as_deref(), "/activity/stream", None).await;
    // The streams are live and the page is public: its row reaches everyone.
    wiki.edit("Project:Minutes", "Still public.", "sentinel-zero")
        .await;
    for stream in [&mut anon, &mut outsider, &mut member] {
        assert_eq!(stream.until("sentinel-zero").await.len(), 1);
    }

    wiki.restrict().await;
    wiki.edit(
        "Project:Minutes",
        "Hush. The password is swordfish.",
        "swordfish in the summary",
    )
    .await;
    let gem = wiki.gem.clone();
    wiki.label(&format!("id={gem}"), "Geheim").await;
    wiki.edit("Project:Open", "Public text, changed.", "sentinel-one")
        .await;

    let rows = member.through("sentinel-one").await;
    assert!(
        rows.iter()
            .filter(|e| wiki.names_the_confidential(e))
            .count()
            >= 2,
        "the group is sent the rows: {rows:?}"
    );
    for (who, stream) in [("anonymous", &mut anon), ("Mallory", &mut outsider)] {
        let got = stream.through("sentinel-one").await;
        assert!(
            !got.iter().any(|e| wiki.names_the_confidential(e)),
            "{who}'s open stream is sent a confidential target's row: {got:?}"
        );
        assert_eq!(got.len(), 1, "{who}: {got:?}");
    }
}

// 09 §5.3; 16 §4.4 (0020 A25): a stream opened by a member of the group is sent the
// confidential target's rows only while its caller is one. Once the caller has left the
// group, the stream it already holds is sent no further row of the target.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_sends_no_row_of_a_confidential_target_once_its_caller_has_left_the_group() {
    let Some(mut wiki) = Wiki::new("tsactivitystream_left_group_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let router = wiki.router.clone();
    let mallory = wiki.mallory.cookie.clone();
    let membership = async |wiki: &mut Wiki, change: &str| {
        let rights = wiki
            .owner
            .get("action=query&meta=tokens&type=userrights")
            .await["query"]["tokens"]["userrightstoken"]
            .as_str()
            .unwrap()
            .to_string();
        let r = wiki
            .owner
            .post(
                "action=userrights",
                &format!("user=Mallory&{change}=board&token={}", enc(&rights)),
            )
            .await;
        assert!(r.get("error").is_none(), "{r}");
    };
    wiki.restrict().await;
    membership(&mut wiki, "add").await;
    let (mut stream, _) = subscribe(&router, mallory.as_deref(), "/activity/stream", None).await;

    // A member: the confidential page's row is hers to read.
    wiki.edit("Project:Minutes", "For the board.", "sentinel-member")
        .await;
    let got = stream.through("sentinel-member").await;
    assert!(
        got.iter().any(|e| wiki.names_the_confidential(e)),
        "{got:?}"
    );

    // No longer one: the same stream is sent the public row and nothing of the page.
    membership(&mut wiki, "remove").await;
    wiki.edit(
        "Project:Minutes",
        "Hush. The password is swordfish.",
        "swordfish in the summary",
    )
    .await;
    wiki.edit("Project:Open", "Public text, changed.", "sentinel-left")
        .await;
    let got = stream.through("sentinel-left").await;
    assert!(
        !got.iter().any(|e| wiki.names_the_confidential(e)),
        "a stream held from before its caller left the group is sent the row: {got:?}"
    );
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
