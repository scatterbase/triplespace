//! Batches (0104 §1, §2, §3, §5, §6, §7, §9; 16 §2.2; 05 §3.3; 19 §3.10): writes that name
//! a batch value are grouped under one job, keyed by the value's hash bound to the
//! operator, so the same value under two accounts is two batches; a rejected batch
//! refuses further writes and tells its owner; a batch is closed and reopened; a job is
//! reverted record by record under the runner, skipping what changed since, and
//! reverting it again writes nothing. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous
//! without it.
//!
//! 0104 §1, §2, §3, §5, §6, §7, §9

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_api_ingest::jobs;
use triplespace_cli::{instance, settings};

const DB: &str = "tsbatches_test";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
const AUTH: &str = "auth.example";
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

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// An instance with one tenant and its owner; registration made cheap for Alice.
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
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    for (key, value) in [("challenge.bits", "8"), ("challenge.max_bits", "10")] {
        settings::run(settings::Settings::Set(settings::Set {
            at: settings::Where {
                key_file: key_file.clone(),
                database: database.clone(),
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
    Some((database, key_file))
}

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query(sql, &[]).await.unwrap()
}

async fn app(database: &str, key_file: &std::path::Path) -> (App, Router) {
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
    let router = router_with(app.clone(), triplespace_api_rest::routes());
    (app, router)
}

/// A client of the tenant's API and site: one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

struct Got {
    status: StatusCode,
    body: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Client {
    async fn send(&mut self, method: &str, path: &str, body: Option<(&str, Vec<u8>)>) -> Got {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match body {
            Some((ct, b)) => req
                .header(header::CONTENT_TYPE, ct)
                .body(Body::from(b))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let r = self.router.clone().oneshot(req).await.unwrap();
        let status = r.status();
        for sc in r.headers().get_all(header::SET_COOKIE) {
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
            {
                self.cookie = (!v.is_empty()).then(|| v.to_string());
            }
        }
        let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
        Got { status, body }
    }

    async fn api(&mut self, query: &str) -> Value {
        self.send(
            "GET",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            None,
        )
        .await
        .json()
    }

    async fn post(&mut self, query: &str, form: &str) -> Value {
        self.send(
            "POST",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            Some((
                "application/x-www-form-urlencoded",
                form.as_bytes().to_vec(),
            )),
        )
        .await
        .json()
    }

    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> Got {
        let body = body.map(|b| ("application/json", b.to_string().into_bytes()));
        self.send(method, &format!("{REST}{path}"), body).await
    }

    async fn token(&mut self, kind: &str) -> String {
        self.api(&format!("action=query&meta=tokens&type={kind}"))
            .await["query"]["tokens"][format!("{kind}token")]
        .as_str()
        .unwrap()
        .to_string()
    }

    async fn login(&mut self, name: &str, password: &str) {
        let token = self.token("login").await;
        let r = self
            .post(
                "action=clientlogin",
                &format!(
                    "username={}&password={}&logintoken={}&loginreturnurl=https://{HOST}/",
                    enc(name),
                    enc(password),
                    enc(&token)
                ),
            )
            .await;
        assert_eq!(r["clientlogin"]["status"], "PASS", "{r}");
    }

    /// Registers and logs in.
    async fn register(&mut self, name: &str, password: &str) {
        let v = self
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
        let token = self.token("createaccount").await;
        let r = self
            .post(
                "action=createaccount",
                &format!(
                    "username={}&password={}&retype={}&createtoken={}&createreturnurl=https://{HOST}/{challenge}",
                    enc(name),
                    enc(password),
                    enc(password),
                    enc(&token)
                ),
            )
            .await;
        assert_eq!(r["createaccount"]["status"], "PASS", "{r}");
        self.login(name, password).await;
    }

    /// `wbeditentity` with a batch value; the entity ID and the batch job.
    async fn edit_entity(&mut self, id: Option<&str>, data: &str, batch: &str) -> Value {
        let csrf = self.token("csrf").await;
        let subject = match id {
            Some(id) => format!("id={id}"),
            None => "new=item".to_string(),
        };
        self.post(
            "action=wbeditentity",
            &format!(
                "{subject}&data={}&token={}&batch={}",
                enc(data),
                enc(&csrf),
                enc(batch)
            ),
        )
        .await
    }

    /// `action=edit` with a batch value.
    async fn edit_page(&mut self, title: &str, text: &str, batch: &str) -> Value {
        let csrf = self.token("csrf").await;
        self.post(
            "action=edit",
            &format!(
                "title={}&text={}&token={}{}",
                enc(title),
                enc(text),
                enc(&csrf),
                if batch.is_empty() {
                    String::new()
                } else {
                    format!("&batch={}", enc(batch))
                }
            ),
        )
        .await
    }
}

async fn run_runner(app: &App) -> jobs::Ran {
    jobs::run_once(
        app.store(),
        app.pipeline(),
        &jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited")
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn batches_are_keyed_rejected_closed_and_reverted() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, api) = app(&database, &key_file).await;
    let site =
        api.clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(api.clone()),
            )));
    let mut owner = Client {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let mut alice = Client {
        router: site.clone(),
        cookie: None,
    };
    alice.register("Alice", "alice-secret-1234").await;

    // The first write naming a value opens the batch; the next ones join it (0104 §1).
    let created = owner
        .edit_entity(
            None,
            r#"{"labels":{"en":{"language":"en","value":"Six"}}}"#,
            "run-2026-11-08",
        )
        .await;
    assert_eq!(created["error"], Value::Null, "{created}");
    let q = created["entity"]["id"].as_str().unwrap().to_string();
    let j1 = created["batch"].as_u64().expect("the batch's job");
    let described = owner
        .edit_entity(
            Some(&q),
            r#"{"descriptions":{"en":{"language":"en","value":"a number"}}}"#,
            "run-2026-11-08",
        )
        .await;
    assert_eq!(described["batch"], j1, "{described}");
    let page = owner
        .edit_page("Project:Thing", "one", "run-2026-11-08")
        .await;
    assert_eq!(page["batch"], j1, "{page}");
    let page = owner
        .edit_page("Project:Thing", "two", "run-2026-11-08")
        .await;
    assert_eq!(page["batch"], j1, "{page}");
    let rows = query(
        &database,
        &format!("SELECT count(*) FROM view.activity WHERE tenant = 'wiki' AND job_id = {j1} AND kind = 'edit'"),
    )
    .await;
    assert_eq!(rows[0].get::<_, i64>(0), 4, "every write carries the job");
    let job = query(
        &database,
        &format!("SELECT mode, status, batch, params->>'operator' FROM view.job WHERE tenant = 'wiki' AND job_id = {j1}"),
    )
    .await;
    assert_eq!(job[0].get::<_, String>(0), "batch");
    assert_eq!(job[0].get::<_, String>(1), "running");
    let hash: String = job[0].get(2);
    assert_eq!(hash.len(), 32, "the hash, never the value: {hash}");
    let operator: String = job[0].get(3);
    assert_eq!(
        hash,
        triplespace_api_ingest::batch::hash("wiki", &operator, "run-2026-11-08")
    );

    // The same value under another operator is another batch (0104 §1).
    let theirs = alice
        .edit_page("Project:Alice", "hers", "run-2026-11-08")
        .await;
    assert_eq!(theirs["error"], Value::Null, "{theirs}");
    let j2 = theirs["batch"].as_u64().unwrap();
    assert_ne!(j2, j1);

    // The job's page shows the hash and the operator, not the value (0104 §6, §9).
    let shown = owner.rest("GET", &format!("/jobs/{j1}"), None).await.json();
    assert_eq!(shown["mode"], "batch", "{shown}");
    assert_eq!(shown["batch"], hash);
    // 0128 §1, A9; 09 §9.9: the operator is an actor as the reader may see them, and the
    // parameters do not hold their key beside it.
    assert_eq!(shown["operator"]["key"], operator, "{shown}");
    assert!(shown["operator"]["name"].is_string(), "{shown}");
    assert_eq!(shown["params"], json!({"batch": hash}), "{shown}");
    assert!(!shown.to_string().contains("run-2026-11-08"));
    let html = owner
        .send("GET", &format!("/wiki/Special:Jobs/{j1}"), None)
        .await
        .text();
    assert!(html.contains(&hash), "{html}");
    assert!(!html.contains("run-2026-11-08"));
    assert!(
        html.contains("name=\"wpAction\" value=\"close\""),
        "the owner may close it: {html}"
    );
    assert!(
        html.contains("name=\"wpAction\" value=\"reject\""),
        "and reject it: {html}"
    );

    // A job's row has a public form (0118 A5; 09 §9.5): everyone reads its status and its
    // actor, and its parameters and rejects go to its actor and to `ts-viewrejects`.
    assert!(shown["params"].is_object(), "the owner's own job: {shown}");
    assert!(shown["rejects"].is_array(), "{shown}");
    assert!(shown.get("withheld").is_none(), "{shown}");
    let mut anon = Client {
        router: site.clone(),
        cookie: None,
    };
    for who in [&mut alice, &mut anon] {
        let theirs = who.rest("GET", &format!("/jobs/{j1}"), None).await.json();
        assert_eq!(theirs["status"], shown["status"], "{theirs}");
        assert_eq!(theirs["actor"], shown["actor"], "{theirs}");
        assert_eq!(theirs["batch"], hash, "{theirs}");
        assert!(theirs["params"].is_null(), "{theirs}");
        assert!(theirs.get("rejects").is_none(), "{theirs}");
        assert_eq!(
            theirs["withheld"],
            json!(["params", "error", "rejects"]),
            "{theirs}"
        );
        let listed = who.rest("GET", "/jobs", None).await.json();
        let row = listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == j1)
            .unwrap_or_else(|| panic!("{listed}"))
            .clone();
        assert!(row["params"].is_null(), "{row}");
        assert_eq!(row["actor"], shown["actor"], "{row}");
    }
    let hers = alice.rest("GET", &format!("/jobs/{j2}"), None).await.json();
    assert!(hers["params"].is_object(), "her own job: {hers}");
    assert!(hers.get("withheld").is_none(), "{hers}");
    let listed = owner.rest("GET", "/jobs", None).await.json();
    assert!(
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["params"].is_object() && j.get("withheld").is_none()),
        "a holder of ts-viewrejects reads every job whole: {listed}"
    );

    // Alice cannot reject; the owner rejects Alice's batch, and her next write under it is
    // refused in the write path (0104 §2, §5).
    let csrf_a = alice.token("csrf").await;
    let refused = alice
        .rest(
            "POST",
            &format!("/jobs/{j2}/reject"),
            Some(json!({"reason": "no", "token": csrf_a})),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
    let csrf = owner.token("csrf").await;
    let rejected = owner
        .rest(
            "POST",
            &format!("/jobs/{j2}/reject"),
            Some(json!({"reason": "unsourced additions", "token": csrf})),
        )
        .await;
    assert_eq!(rejected.status, StatusCode::OK, "{}", rejected.text());
    assert_eq!(rejected.json()["status"], "rejected");
    let blocked = alice
        .edit_page("Project:Alice", "more", "run-2026-11-08")
        .await;
    assert_eq!(blocked["error"]["code"], "ts-batch-rejected", "{blocked}");
    assert_eq!(blocked["error"]["job"], j2);
    let another = alice.edit_page("Project:Alice", "more", "run-2").await;
    assert_eq!(another["error"], Value::Null, "{another}");
    assert_ne!(another["batch"], j2);
    let shown = owner.rest("GET", &format!("/jobs/{j2}"), None).await.json();
    assert_eq!(shown["status"], "rejected");
    assert_eq!(shown["reason"], "unsourced additions");
    // Alice is told (16 §5.2).
    app.catch_up_async().await.expect("addressing");
    let inbox = alice
        .api("action=query&meta=notifications&notprop=list&notlimit=50")
        .await;
    let item = inbox["query"]["notifications"]["list"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .find(|i| i["ts-reason"] == "job")
        .unwrap_or_else(|| panic!("a job notification in {inbox}"));
    assert_eq!(item["ts-job"], j2);
    let page = alice
        .send("GET", "/wiki/Special:Notifications", None)
        .await
        .text();
    assert!(page.contains("was rejected by"), "{page}");

    // Closing: the owner closes their batch; the next write under the value opens a new
    // one (0104 §1).
    let csrf = owner.token("csrf").await;
    let closed = owner
        .rest(
            "POST",
            &format!("/jobs/{j1}/close"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.text());
    let reopened = owner
        .edit_page("Project:Other", "x", "run-2026-11-08")
        .await;
    let j4 = reopened["batch"].as_u64().unwrap();
    assert_ne!(j4, j1);
    let csrf = owner.token("csrf").await;
    let twice = owner
        .rest(
            "POST",
            &format!("/jobs/{j1}/close"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(twice.status, StatusCode::CONFLICT);

    // A change since the batch: the page edited outside it. The revert then restores
    // the entity (its description removed, then the entity deleted as the inverse of
    // its creation) and leaves the page as it is, listing it (0104 §3).
    let later = owner.edit_page("Project:Thing", "three", "").await;
    assert_eq!(later["error"], Value::Null, "{later}");
    assert_eq!(later["batch"], Value::Null);
    let csrf = owner.token("csrf").await;
    let revert = owner
        .rest(
            "POST",
            &format!("/jobs/{j1}/revert"),
            Some(json!({"reason": "test data", "token": csrf})),
        )
        .await;
    assert_eq!(revert.status, StatusCode::OK, "{}", revert.text());
    let r = revert.json()["job"].as_u64().expect("the revert job");
    assert_eq!(revert.json()["status"], "queued");
    let ran = run_runner(&app).await;
    assert_eq!(ran.job_id, r);
    assert_eq!(ran.error, None, "{ran:?}");
    let reverted = owner.rest("GET", &format!("/jobs/{r}"), None).await.json();
    assert_eq!(reverted["status"], "finished", "{reverted}");
    assert_eq!(reverted["mode"], "revert");
    assert_eq!(reverted["counts"]["reverts"], j1);
    assert_eq!(reverted["counts"]["reverted"], 2, "{reverted}");
    let skipped = reverted["counts"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2, "both page records: {skipped:?}");
    assert!(
        skipped
            .iter()
            .all(|s| s["reason"] == "changed since the job")
    );
    let original = owner.rest("GET", &format!("/jobs/{j1}"), None).await.json();
    assert_eq!(original["status"], "reverted");
    assert_eq!(original["reverted_by"], r);
    let entity = query(
        &database,
        &format!("SELECT deleted FROM view.entity WHERE tenant = 'wiki' AND id = '{q}'"),
    )
    .await;
    assert!(entity[0].get::<_, bool>(0), "the created entity is deleted");
    // The edit the revert took back is marked reverted in the views; the page records it
    // skipped are not (0104 §3; 09 §6.7).
    let taken_back = query(
        &database,
        "SELECT target_id FROM view.activity WHERE tenant = 'wiki' AND 'mw-reverted' = ANY(tags)",
    )
    .await;
    assert_eq!(taken_back.len(), 1, "one reverted row");
    assert_eq!(taken_back[0].get::<_, String>(0), q);
    let text = query(
        &database,
        "SELECT r.state FROM view.page p JOIN view.entity_revision r ON r.tenant = p.tenant AND r.entity_id = p.page_id::text WHERE p.tenant = 'wiki' AND p.ns = 4 AND p.title = 'Thing' ORDER BY r.\"offset\" DESC LIMIT 1",
    )
    .await;
    assert_eq!(
        String::from_utf8_lossy(&text[0].get::<_, Vec<u8>>(0)),
        "three",
        "the later edit is kept"
    );
    let html = owner
        .send("GET", &format!("/wiki/Special:Jobs/{r}"), None)
        .await
        .text();
    assert!(html.contains("Left as it was"), "{html}");
    assert!(html.contains("changed since the job"), "{html}");

    // Reverting again writes nothing: every key's newest record is the revert's own, or
    // the later edit's.
    let csrf = owner.token("csrf").await;
    let again = owner
        .rest(
            "POST",
            &format!("/jobs/{j1}/revert"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let r2 = again.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!(ran.job_id, r2);
    let second = owner.rest("GET", &format!("/jobs/{r2}"), None).await.json();
    assert_eq!(second["counts"]["reverted"], 0, "{second}");
    assert_eq!(second["counts"]["other"], Value::Null);

    // Rejecting with a revert in one step: Alice's second batch, through the site's form.
    let j3 = another["batch"].as_u64().unwrap();
    let page = owner
        .send("GET", &format!("/wiki/Special:Jobs/{j3}"), None)
        .await
        .text();
    let token = {
        let marker = "name=\"wpEditToken\" value=\"";
        let at = page.find(marker).expect("a token in the form");
        page[at + marker.len()..]
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    let posted = owner
        .send(
            "POST",
            &format!("/wiki/Special:Jobs/{j3}"),
            Some((
                "application/x-www-form-urlencoded",
                format!(
                    "wpEditToken={}&wpAction=reject&wpReason={}&wpRevert=1",
                    enc(&token),
                    enc("test data")
                )
                .into_bytes(),
            )),
        )
        .await;
    assert_eq!(posted.status, StatusCode::SEE_OTHER, "{}", posted.text());
    let to = posted
        .json()
        .as_str()
        .map(str::to_string)
        .unwrap_or_default();
    let _ = to;
    let rejected = owner.rest("GET", &format!("/jobs/{j3}"), None).await.json();
    assert_eq!(rejected["status"], "rejected", "{rejected}");
    let r3 = rejected["revert"]
        .as_u64()
        .expect("the revert the rejection started");
    let ran = run_runner(&app).await;
    assert_eq!(ran.job_id, r3);
    let done = owner.rest("GET", &format!("/jobs/{r3}"), None).await.json();
    assert_eq!(done["counts"]["reverted"], 1, "{done}");
}

// 0104 §3 (A14, A15); 05 §3.3: a revert hides a batch's post, whatever was posted after
// it, and deletes a thread the batch began; where the person reverting may not hide
// posts, the post is listed and left.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_revert_hides_a_batchs_posts() {
    let Some((database, key_file)) = setup("tsbatches_posts_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, api) = app(&database, &key_file).await;
    let client = |router: &Router| Client {
        router: router.clone(),
        cookie: None,
    };
    let mut owner = client(&api);
    owner.login("Owner", "owner-secret-1234").await;
    let mut alice = client(&api);
    alice.register("Alice", "alice-secret-1234").await;
    let mut carol = client(&api);
    carol.register("Carol", "carol-secret-1234").await;

    // A page, and a thread on it that the owner began outside any batch.
    let page = owner.edit_page("Project:Talked", "about", "").await;
    let page_id = page["edit"]["pageid"].as_u64().expect("the page");
    let csrf = owner.token("csrf").await;
    let began = owner
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"subject": "A question", "target": {"kind": "page", "id": page_id},
                        "text": "Why?", "token": csrf}),
            ),
        )
        .await;
    assert_eq!(began.status, StatusCode::CREATED, "{}", began.text());
    let thread = began.json()["thread"].as_u64().unwrap();
    let opening = began.json()["revid"].as_u64().unwrap();

    // Alice's batch: a reply in the owner's thread, and a thread of her own.
    let csrf = alice.token("csrf").await;
    let reply = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(
                json!({"inReplyTo": opening, "text": "Buy my thing", "token": csrf,
                        "batch": "spam-1"}),
            ),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let spam = reply.json()["revid"].as_u64().unwrap();
    let j = reply.json()["batch"].as_u64().expect("the batch's job");
    let hers = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"subject": "Buy more", "target": {"kind": "page", "id": page_id},
                        "text": "Really", "token": csrf, "batch": "spam-1"}),
            ),
        )
        .await;
    assert_eq!(hers.status, StatusCode::CREATED, "{}", hers.text());
    assert_eq!(hers.json()["batch"], j);
    let her_thread = hers.json()["thread"].as_u64().unwrap();
    // The owner answers after her, outside the batch: a newer record under the thread.
    let csrf = owner.token("csrf").await;
    let answer = owner
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": spam, "text": "No.", "token": csrf})),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let answered = answer.json()["revid"].as_u64().unwrap();

    // Alice closes her batch, so that it may be reverted.
    let csrf = alice.token("csrf").await;
    let closed = alice
        .rest(
            "POST",
            &format!("/jobs/{j}/close"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.text());
    let csrf = owner.token("csrf").await;

    // Carol may revert jobs and may not hide posts: the post is listed and left, and so
    // is the thread, which she may not delete.
    let made = owner
        .rest(
            "PUT",
            "/group/reverters",
            Some(json!({"permissions": ["ts-revertjob"], "token": csrf})),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let rights = owner.token("userrights").await;
    let added = owner
        .post(
            "action=userrights",
            &format!("user=Carol&add=reverters&token={}", enc(&rights)),
        )
        .await;
    assert_eq!(added["error"], Value::Null, "{added}");
    let csrf = carol.token("csrf").await;
    let revert = carol
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(revert.status, StatusCode::OK, "{}", revert.text());
    let r1 = revert.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!((ran.job_id, ran.error.clone()), (r1, None), "{ran:?}");
    let done = owner.rest("GET", &format!("/jobs/{r1}"), None).await.json();
    assert_eq!(done["counts"]["reverted"], 0, "{done}");
    let skipped = done["counts"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert!(
        skipped
            .iter()
            .any(|s| s["reason"] == "hiding a post needs the \"deleterevision\" right"),
        "{skipped:?}"
    );
    let post_of = |thread: &Value, revid: u64| -> Value {
        thread["posts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == revid)
            .cloned()
            .unwrap_or_default()
    };
    let seen = owner
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .json();
    assert_eq!(post_of(&seen, spam)["texthidden"], Value::Null, "{seen}");

    // The owner may: the post's text is hidden, the answer after it stands, and the
    // thread the batch began is deleted.
    let csrf = owner.token("csrf").await;
    let revert = owner
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"reason": "spam", "token": csrf})),
        )
        .await;
    assert_eq!(revert.status, StatusCode::OK, "{}", revert.text());
    let r2 = revert.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!((ran.job_id, ran.error.clone()), (r2, None), "{ran:?}");
    let done = owner.rest("GET", &format!("/jobs/{r2}"), None).await.json();
    assert_eq!(done["counts"]["reverted"], 2, "{done}");
    assert_eq!(done["counts"]["skipped"], json!([]), "{done}");
    let mut anon = client(&api);
    let seen = anon
        .rest("GET", &format!("/thread/{thread}"), None)
        .await
        .json();
    assert_eq!(post_of(&seen, spam)["texthidden"], true, "{seen}");
    assert!(post_of(&seen, spam)["content"].is_null(), "{seen}");
    assert_eq!(
        post_of(&seen, answered)["texthidden"],
        Value::Null,
        "{seen}"
    );
    assert_eq!(
        anon.rest("GET", &format!("/thread/{her_thread}"), None)
            .await
            .status,
        StatusCode::GONE,
        "the thread the batch began is deleted"
    );

    // Again: the post is hidden already, and nothing is written.
    let csrf = owner.token("csrf").await;
    let again = owner
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"token": csrf})),
        )
        .await;
    let r3 = again.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!(ran.job_id, r3);
    let third = owner.rest("GET", &format!("/jobs/{r3}"), None).await.json();
    assert_eq!(third["counts"]["reverted"], 0, "{third}");
    assert!(
        third["counts"]["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["reason"] == "the post is already hidden"),
        "{third}"
    );
    assert!(
        third["counts"]["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["reason"] == "already deleted"),
        "{third}"
    );
}

// 0104 §3 (A18); 05 §3.3: a revert moves a page back where the title it left is free,
// undeletes what the batch deleted, and puts back the content model a record changed
// with the text; a move whose old title has been taken is listed and left.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_revert_takes_back_moves_deletions_and_model_changes() {
    let Some((database, key_file)) = setup("tsbatches_inverses_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, api) = app(&database, &key_file).await;
    let mut owner = Client {
        router: api.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;

    // Four pages made outside any batch.
    for (title, text) in [
        ("Project:Moved", "here"),
        ("Project:Doomed", "kept"),
        ("Project:Modelled", "plain"),
        ("Project:Stuck", "first"),
    ] {
        let made = owner.edit_page(title, text, "").await;
        assert_eq!(made["error"], Value::Null, "{made}");
    }
    let id_of = |info: &Value| -> Option<u64> { info["query"]["pages"][0]["pageid"].as_u64() };
    let info = |title: &str| format!("action=query&prop=info&formatversion=2&titles={title}");
    let moved_id = id_of(&owner.api(&info("Project:Moved")).await).expect("the page");
    let doomed_id = id_of(&owner.api(&info("Project:Doomed")).await).expect("the page");
    let stuck_id = id_of(&owner.api(&info("Project:Stuck")).await).expect("the page");

    // The batch: a move that leaves a redirect, a deletion, a content-model change, and a
    // move that leaves none.
    let csrf = owner.token("csrf").await;
    let moved = owner
        .post(
            "action=move",
            &format!(
                "from=Project:Moved&to=Project:Elsewhere&batch=tidy&token={}",
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(moved["error"], Value::Null, "{moved}");
    let j = moved["batch"].as_u64().expect("the batch's job");
    let deleted = owner
        .post(
            "action=delete",
            &format!("title=Project:Doomed&batch=tidy&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(deleted["error"], Value::Null, "{deleted}");
    let modelled = owner
        .post(
            "action=edit",
            &format!(
                "title=Project:Modelled&text={}&contentmodel=json&batch=tidy&token={}",
                enc(r#"{"a": 1}"#),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(modelled["error"], Value::Null, "{modelled}");
    let stuck = owner
        .post(
            "action=move",
            &format!(
                "from=Project:Stuck&to=Project:Unstuck&noredirect=1&batch=tidy&token={}",
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(stuck["error"], Value::Null, "{stuck}");
    // Outside the batch, a new page takes the title the second move left, and the first
    // moved page is edited: an edit does not hold a move back.
    let taken = owner.edit_page("Project:Stuck", "second", "").await;
    assert_eq!(taken["error"], Value::Null, "{taken}");
    let edited = owner.edit_page("Project:Elsewhere", "here still", "").await;
    assert_eq!(edited["error"], Value::Null, "{edited}");

    let closed = owner
        .rest(
            "POST",
            &format!("/jobs/{j}/close"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.text());

    // Carol may revert jobs and move pages, and holds neither `undelete` nor `delete`:
    // the deletion is listed and left. The move she takes back, displacing the redirect
    // it left with `delete-redirect`, which every user holds (A19).
    let mut carol = Client {
        router: api.clone(),
        cookie: None,
    };
    carol.register("Carol", "carol-secret-1234").await;
    let made = owner
        .rest(
            "PUT",
            "/group/reverters",
            Some(json!({"permissions": ["ts-revertjob", "move"], "token": csrf})),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text());
    let rights = owner.token("userrights").await;
    let added = owner
        .post(
            "action=userrights",
            &format!("user=Carol&add=reverters&token={}", enc(&rights)),
        )
        .await;
    assert_eq!(added["error"], Value::Null, "{added}");
    let hers = carol.token("csrf").await;
    let revert = carol
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"token": hers})),
        )
        .await;
    assert_eq!(revert.status, StatusCode::OK, "{}", revert.text());
    let r0 = revert.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!((ran.job_id, ran.error.clone()), (r0, None), "{ran:?}");
    let done = owner.rest("GET", &format!("/jobs/{r0}"), None).await.json();
    // The redirect, the move and the model change.
    assert_eq!(done["counts"]["reverted"], 3, "{done}");
    assert!(
        done["counts"]["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["reason"] == "undeleting needs the \"undelete\" right"),
        "{done}"
    );
    let still = carol.api(&info("Project:Doomed")).await;
    assert_eq!(still["query"]["pages"][0]["missing"], true, "{still}");

    // The owner may. Carol's revert took the rest back already.
    let revert = owner
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(revert.status, StatusCode::OK, "{}", revert.text());
    let r = revert.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!((ran.job_id, ran.error.clone()), (r, None), "{ran:?}");
    let done = owner.rest("GET", &format!("/jobs/{r}"), None).await.json();
    // The deletion; the second move stays.
    assert_eq!(done["counts"]["reverted"], 1, "{done}");
    let skipped = done["counts"]["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|s| s["reason"] == "the title it was moved from is taken"),
        "{skipped:?}"
    );

    // The page is back under its title, and the redirect the move left is deleted.
    let back = owner.api(&info("Project:Moved")).await;
    assert_eq!(id_of(&back), Some(moved_id), "{back}");
    let gone = owner.api(&info("Project:Elsewhere")).await;
    assert_eq!(gone["query"]["pages"][0]["missing"], true, "{gone}");
    // The deleted page is readable again, to anyone.
    let mut anon = Client {
        router: api.clone(),
        cookie: None,
    };
    let restored = anon.api(&info("Project:Doomed")).await;
    assert_eq!(id_of(&restored), Some(doomed_id), "{restored}");
    // The model and the text are what they were.
    let plain = owner
        .api("action=query&prop=revisions&rvprop=content|contentmodel&rvslots=main&formatversion=2&titles=Project:Modelled")
        .await;
    let slot = &plain["query"]["pages"][0]["revisions"][0]["slots"]["main"];
    assert_eq!(slot["contentmodel"], "wikitext", "{plain}");
    assert_eq!(slot["content"], "plain", "{plain}");
    // The edit made after the move is kept under the old title.
    let kept = owner
        .api("action=query&prop=revisions&rvprop=content&rvslots=main&formatversion=2&titles=Project:Moved")
        .await;
    assert_eq!(
        kept["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"], "here still",
        "{kept}"
    );
    // The move that could not be taken back stands.
    let unstuck = owner.api(&info("Project:Unstuck")).await;
    assert_eq!(id_of(&unstuck), Some(stuck_id), "{unstuck}");

    // 10 §2.5: outside a revert too, `delete-redirect` is what moving a page back over
    // its own redirect needs.
    let away = carol
        .post(
            "action=move",
            &format!("from=Project:Moved&to=Project:Away&token={}", enc(&hers)),
        )
        .await;
    assert_eq!(away["error"], Value::Null, "{away}");
    let home = carol
        .post(
            "action=move",
            &format!("from=Project:Away&to=Project:Moved&token={}", enc(&hers)),
        )
        .await;
    assert_eq!(home["move"]["moveoverredirect"], true, "{home}");

    // Reverting again writes nothing.
    let again = owner
        .rest(
            "POST",
            &format!("/jobs/{j}/revert"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let r2 = again.json()["job"].as_u64().unwrap();
    let ran = run_runner(&app).await;
    assert_eq!((ran.job_id, ran.error.clone()), (r2, None), "{ran:?}");
    let second = owner.rest("GET", &format!("/jobs/{r2}"), None).await.json();
    assert_eq!(second["counts"]["reverted"], 0, "{second}");
}

// 0104 §1 (A14, A16); 16 §2.2: a keyed batch that has taken no write for
// `batches.idle_close` is closed as its submitter would close it, a write counts from
// when it was made, and a period of zero waives the close.
#[tokio::test]
async fn an_idle_batch_closes_itself() {
    let Some((database, key_file)) = setup("tsbatches_idle_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (app, api) = app(&database, &key_file).await;
    let mut owner = Client {
        router: api.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let hour: u64 = 3_600_000_000;
    let sweep = |at: u64| {
        let app = app.clone();
        async move {
            let client = app.pool().get().await.expect("a connection");
            triplespace_api_ingest::batch::close_idle(app.store(), app.pipeline(), &**client, at)
                .await
                .expect("the sweep")
        }
    };
    let now = triplespace_api_ingest::tenant_requests::now_micros;

    let first = owner.edit_page("Project:One", "x", "run-1").await;
    let j = first["batch"].as_u64().expect("the batch's job");
    // Under the default, 24 hours: 23 hours on it stands, 25 hours on it is closed.
    assert_eq!(sweep(now() + 23 * hour).await, 0);
    let shown = owner.rest("GET", &format!("/jobs/{j}"), None).await.json();
    assert_eq!(shown["status"], "running", "{shown}");
    assert_eq!(sweep(now() + 25 * hour).await, 1);
    let shown = owner.rest("GET", &format!("/jobs/{j}"), None).await.json();
    assert_eq!(shown["status"], "closed", "{shown}");
    // Closed once: a second sweep finds nothing, and the value opens a new batch.
    assert_eq!(sweep(now() + 25 * hour).await, 0);
    let second = owner.edit_page("Project:Two", "x", "run-1").await;
    let j2 = second["batch"].as_u64().unwrap();
    assert_ne!(j2, j);

    // The tenant's own period: one hour.
    let token = owner.token("csrf").await;
    let base = owner.rest("GET", "/settings", None).await.json()["base"].clone();
    let set = owner
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"batches.idle_close": "PT1H"}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    assert_eq!(sweep(now() + hour / 2).await, 0);
    assert_eq!(sweep(now() + 2 * hour).await, 1);

    // Zero waives the close.
    let third = owner.edit_page("Project:Three", "x", "run-1").await;
    let j3 = third["batch"].as_u64().unwrap();
    let token = owner.token("csrf").await;
    let base = owner.rest("GET", "/settings", None).await.json()["base"].clone();
    let set = owner
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"batches.idle_close": "PT0S"}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    assert_eq!(sweep(now() + 1000 * hour).await, 0);
    let shown = owner.rest("GET", &format!("/jobs/{j3}"), None).await.json();
    assert_eq!(shown["status"], "running", "{shown}");
}
