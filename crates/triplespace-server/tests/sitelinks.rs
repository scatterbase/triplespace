//! Sitelinks at the Action API (06 §4; 0026 §1, §2, §6, §7): `wbsetsitelink`,
//! `wblinktitles` and `wbeditentity` write them, `wbgetentities` and every write find an
//! item by `sites` and `titles`, and a page is on one item, a mirror's items included.
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_wikibase_model::sites::SiteRegistry;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_cli::{instance, sync, worker};

mod common;

const DB: &str = "tssitelinks_test";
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

/// The site's server; `cached` gives it the shared cache, where the test has one.
async fn site(database: &str, key_file: &std::path::Path, cached: bool) -> Router {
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
    if cached && let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") {
        let l1 = triplespace_cache::L1::new(&triplespace_cache::settings::Checked {
            url,
            password: None,
            ca: None,
            timeout: triplespace_cache::settings::DEFAULT_TIMEOUT,
            failures: vec![],
        })
        .unwrap();
        assert!(l1.probe().await, "the test Valkey answers");
        let client = triplespace_cli::common::connect(database).await.unwrap();
        l1.set_epoch(triplespace_cache::epoch::read(&client).await.unwrap());
        assert!(app.set_l1(l1));
    }
    let api = router_with(app, triplespace_api_rest::routes());
    api.clone()
        .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
            triplespace_client::ServiceTransport::new(api),
        )))
}

struct Browser {
    router: Router,
    cookie: Option<String>,
}

struct Got {
    status: StatusCode,
    body: String,
}

impl Browser {
    async fn send(&mut self, method: &str, path: &str, body: Option<(String, Vec<u8>)>) -> Got {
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
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        Got {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&mut self, path: &str) -> Got {
        self.send("GET", path, None).await
    }

    async fn api(&mut self, query: &str) -> Value {
        let g = self
            .get(&format!("/w/api.php?{query}&format=json&formatversion=2"))
            .await;
        assert_eq!(g.status, StatusCode::OK, "{}", g.body);
        serde_json::from_str(&g.body).unwrap_or(Value::Null)
    }

    async fn post_api(&mut self, query: &str, form: &str) -> Value {
        let g = self
            .send(
                "POST",
                &format!("/w/api.php?{query}&format=json&formatversion=2"),
                Some((
                    "application/x-www-form-urlencoded".into(),
                    form.as_bytes().to_vec(),
                )),
            )
            .await;
        serde_json::from_str(&g.body).unwrap_or(Value::Null)
    }

    async fn login(&mut self, name: &str, password: &str) {
        let token =
            self.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
                .as_str()
                .unwrap()
                .to_string();
        let r = self
            .post_api(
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
}

/// A mirrored item with its sitelinks.
fn mirrored(id: &str, links: &Value) -> Value {
    json!({"type": "item", "id": id, "lastrevid": 5, "modified": "2026-11-22T00:00:00Z",
        "labels": {"en": {"language": "en", "value": id}}, "descriptions": {}, "aliases": {},
        "claims": {}, "sitelinks": links})
}

/// Applies what every queue holds (03 §6.2): the items a composition queued.
async fn drain(database: &str) {
    worker::run(worker::WorkerCommand::Run(worker::Run {
        at: worker::At {
            database: database.to_string(),
        },
        workers: 1,
        until_idle: true,
        idle_ms: 10,
    }))
    .await
    .expect("the worker runs until idle");
}

async fn sync_dump(database: &str, entities: &[Value], version: &str) {
    sync_with(database, entities, version, false).await;
}

/// A sync; `keep_stream` has it fill the update stream as it goes (02 §6).
async fn sync_with(database: &str, entities: &[Value], version: &str, keep_stream: bool) {
    let dump =
        std::env::temp_dir().join(format!("tssitelinks-{}-{version}.json", std::process::id()));
    let lines: Vec<String> = entities.iter().map(Value::to_string).collect();
    std::fs::write(&dump, format!("[\n{}\n]\n", lines.join(",\n"))).unwrap();
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: Some("wikidata".into()),
        tenant: None,
        source: None,
        dump: Some(dump),
        version: Some(version.into()),
        snapshot: false,
        threshold: 10,
        batch: 10,
        rejects: None,
        no_bootstrap: true,
        writers: 1,
        no_gap_check: true,
        keep_stream,
        subsidiary: None,
    })
    .await
    .expect("sync");
}

impl Browser {
    /// Registers an account, solving the challenge when one is offered, and logs it in.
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
        let tokens = self
            .api("action=query&meta=tokens&type=createaccount")
            .await;
        let token = tokens["query"]["tokens"]["createaccounttoken"]
            .as_str()
            .unwrap();
        let r = self
            .post_api(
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
        self.login(name, password).await;
    }

    /// A write with the caller's token.
    async fn write(&mut self, action: &str, fields: &[(&str, &str)]) -> Value {
        let csrf = self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
        let mut form = format!("token={}", enc(&csrf));
        for (k, v) in fields {
            form = format!("{form}&{k}={}", enc(v));
        }
        self.post_api(&format!("action={action}"), &form).await
    }

    async fn new_item(&mut self, data: &Value) -> String {
        let r = self
            .write(
                "wbeditentity",
                &[("new", "item"), ("data", &data.to_string())],
            )
            .await;
        r["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{r}"))
            .to_string()
    }

    /// The item `wbgetentities` finds for a page.
    async fn item_at(&mut self, site: &str, title: &str) -> Option<String> {
        let r = self
            .api(&format!(
                "action=wbgetentities&props=info&sites={}&titles={}",
                enc(site),
                enc(title)
            ))
            .await;
        let entities = r["entities"].as_object().unwrap_or_else(|| panic!("{r}"));
        assert_eq!(entities.len(), 1, "{r}");
        let (key, v) = entities.iter().next().unwrap();
        if key == "-1" {
            assert_eq!(v["site"], site, "{r}");
            assert_eq!(v["title"], title, "{r}");
            assert!(v.get("missing").is_some(), "{r}");
            return None;
        }
        Some(v["id"].as_str().unwrap().to_string())
    }
}

impl Browser {
    /// `PATCH /settings` of the wiki, or of the instance.
    async fn set(&mut self, scope: &str, settings: &Value) -> Got {
        let at = format!("/w/rest.php/triplespace/v0/settings?scope={scope}");
        let token = self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
        let now: Value = serde_json::from_str(&self.get(&at).await.body).unwrap();
        let body = json!({"set": settings, "base": now["base"], "token": token}).to_string();
        self.send("PATCH", &at, Some(("application/json".into(), body.into())))
            .await
    }

    async fn sets(&mut self, scope: &str, settings: &Value) {
        let g = self.set(scope, settings).await;
        assert_eq!(g.status, StatusCode::OK, "{settings}: {}", g.body);
    }

    /// The sites an entity is shown to have links to.
    async fn linked(&mut self, id: &str) -> Vec<String> {
        let r = self
            .api(&format!("action=wbgetentities&props=sitelinks&ids={id}"))
            .await;
        let links = r["entities"][id]["sitelinks"].as_object();
        links
            .unwrap_or_else(|| panic!("{r}"))
            .keys()
            .cloned()
            .collect()
    }
}

fn link(site: &str, title: &str) -> Value {
    json!({"site": site, "title": title, "badges": []})
}

/// `action=rollback` of `user`'s edits to an item.
async fn rolled_back(c: &mut Browser, item: &str, user: &str) -> Value {
    let t = c.api("action=query&meta=tokens&type=rollback").await;
    let token = t["query"]["tokens"]["rollbacktoken"]
        .as_str()
        .unwrap_or_else(|| panic!("{t}"))
        .to_string();
    c.post_api(
        "action=rollback",
        &format!(
            "title={}&user={}&token={}",
            enc(&format!("Item:{item}")),
            enc(user),
            enc(&token)
        ),
    )
    .await
}

fn code(r: &Value) -> &str {
    r["error"]["code"].as_str().unwrap_or("")
}

struct Wiki {
    database: String,
    db: tokio_postgres::Client,
    owner: Browser,
    anon: Browser,
}

async fn wiki(name: &str) -> Option<Wiki> {
    wiki_with(name, false).await
}

async fn wiki_with(name: &str, cached: bool) -> Option<Wiki> {
    let Some((database, key_file)) = setup(name).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return None;
    };
    sync_dump(
        &database,
        &[
            mirrored(
                "Q42",
                &json!({"enwiki": link("enwiki", "Douglas Adams"),
                "dewiki": link("dewiki", "Douglas Adams")}),
            ),
            mirrored("Q64", &json!({"enwiki": link("enwiki", "Berlin")})),
        ],
        "one",
    )
    .await;
    let router = site(&database, &key_file, cached).await;
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let anon = Browser {
        router,
        cookie: None,
    };
    Some(Wiki {
        database,
        db,
        owner,
        anon,
    })
}

// 0026 §7; mediawiki-compat §4: an item is found by the pages it has, wherever its link is
// from, and a page nothing has is answered under a negative key.
#[tokio::test]
async fn an_item_is_found_by_its_pages() {
    let Some(mut w) = wiki(DB).await else { return };
    let a = &mut w.anon;
    assert_eq!(
        a.item_at("enwiki", "Douglas Adams").await.as_deref(),
        Some("WDQ42")
    );
    assert_eq!(
        a.item_at("enwiki", "Douglas_Adams").await.as_deref(),
        Some("WDQ42")
    );
    assert_eq!(
        a.item_at("en.wikipedia.org", "/wiki/Berlin")
            .await
            .as_deref(),
        Some("WDQ64")
    );
    assert_eq!(a.item_at("enwiki", "Nowhere").await, None);

    // One site for several titles, several sites for one title, and `ids` beside them.
    let r = a
        .api("action=wbgetentities&props=info&ids=WDQ64&sites=enwiki&titles=Nowhere|Douglas_Adams|Neither")
        .await;
    let keys: Vec<&String> = r["entities"].as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 4, "{r}");
    for k in ["WDQ64", "WDQ42", "-1", "-2"] {
        assert!(r["entities"].get(k).is_some(), "{k}: {r}");
    }
    assert_eq!(r["entities"]["-2"]["title"], "Neither", "{r}");
    let r = a
        .api("action=wbgetentities&props=info&sites=enwiki|dewiki&titles=Douglas_Adams")
        .await;
    assert_eq!(r["entities"].as_object().unwrap().len(), 1, "{r}");
    for (q, c) in [
        ("sites=enwiki|dewiki&titles=A|B|C", "params-illegal"),
        ("sites=enwiki&titles=A|B&normalize=1", "params-illegal"),
        ("sites=nosuchwiki&titles=A", "badvalue"),
        ("sites=enwiki", "param-missing"),
        ("ids=WDQ42&sitefilter=nosuchwiki", "badvalue"),
    ] {
        let r = a.api(&format!("action=wbgetentities&{q}")).await;
        assert_eq!(code(&r), c, "{q}: {r}");
    }

    // `normalize` asks for the title as the site writes it, and says so.
    assert_eq!(a.item_at("enwiki", "berlin").await, None);
    let r = a
        .api("action=wbgetentities&props=info&sites=enwiki&titles=berlin&normalize=1")
        .await;
    assert!(r["entities"].get("WDQ64").is_some(), "{r}");
    assert_eq!(
        r["normalized"]["n"],
        json!({"from": "berlin", "to": "Berlin"}),
        "{r}"
    );

    // Every link is served with its URL, and `sitefilter` keeps the sites it names.
    let r = a
        .api("action=wbgetentities&ids=WDQ42&props=sitelinks/urls&sitefilter=de.wikipedia.org")
        .await;
    assert_eq!(
        r["entities"]["WDQ42"]["sitelinks"],
        json!({"dewiki": {"site": "dewiki", "title": "Douglas Adams", "badges": [],
            "url": "https://de.wikipedia.org/wiki/Douglas_Adams"}}),
        "{r}"
    );
}

// 0026 §2, §7: `wbsetsitelink` sets, changes and removes one link, keyed by its host.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn one_link_is_set_changed_and_removed() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let item = o
        .new_item(&json!({"labels": {"en": {"language": "en", "value": "Linked"}}}))
        .await;
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", "enwiki"),
                ("linktitle", "earth_(planet)"),
                ("badges", "WDQ17437796"),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(r["entity"]["id"], item, "{r}");
    assert!(r["entity"]["lastrevid"].is_u64(), "{r}");
    assert_eq!(
        r["entity"]["sitelinks"],
        json!({"enwiki": {"site": "enwiki", "title": "Earth (planet)", "badges": ["WDQ17437796"],
            "url": "https://en.wikipedia.org/wiki/Earth_(planet)"}}),
        "{r}"
    );
    assert_eq!(
        o.item_at("enwiki", "Earth (planet)").await.as_deref(),
        Some(item.as_str())
    );

    // Another page of the host takes the link's place, whatever it is named by, and keeps
    // the badges; the item is named by the page it has.
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("site", "enwiki"),
                ("title", "Earth (planet)"),
                ("linkurl", "https://en.wikipedia.org/wiki/Earth"),
            ],
        )
        .await;
    assert_eq!(r["entity"]["id"], item, "{r}");
    assert_eq!(r["entity"]["sitelinks"]["enwiki"]["title"], "Earth", "{r}");
    assert_eq!(
        r["entity"]["sitelinks"]["enwiki"]["badges"],
        json!(["WDQ17437796"]),
        "{r}"
    );
    assert_eq!(o.item_at("enwiki", "Earth (planet)").await, None);
    // Badges alone.
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linksite", "enwiki"), ("badges", "")],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"]["enwiki"]["badges"],
        json!([]),
        "{r}"
    );
    assert_eq!(r["entity"]["sitelinks"]["enwiki"]["title"], "Earth", "{r}");

    // A host without an alias, by path and by URL; another scheme keeps its URL.
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", "museum.example"),
                ("linktitle", "/object/7?v=2"),
            ],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"]["museum.example"]["url"], "https://museum.example/object/7?v=2",
        "{r}"
    );
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linkurl", "http://museum.example/object/8")],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"],
        json!({"museum.example": {"site": "museum.example", "title": "/object/8", "badges": [],
            "url": "http://museum.example/object/8"}}),
        "{r}"
    );
    let got = o
        .api(&format!("action=wbgetentities&ids={item}&props=sitelinks"))
        .await;
    assert_eq!(
        got["entities"][&item]["sitelinks"]["museum.example"]["url"],
        "http://museum.example/object/8",
        "{got}"
    );
    assert_eq!(
        o.item_at("museum.example", "/object/8").await.as_deref(),
        Some(item.as_str())
    );

    // An echoed entity is no edit.
    let echoed = json!({"sitelinks": got["entities"][&item]["sitelinks"]});
    let before = o
        .api(&format!("action=wbgetentities&ids={item}&props=info"))
        .await;
    let r = o
        .write(
            "wbeditentity",
            &[("id", &item), ("data", &echoed.to_string())],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let after = o
        .api(&format!("action=wbgetentities&ids={item}&props=info"))
        .await;
    assert_eq!(
        before["entities"][&item]["lastrevid"], after["entities"][&item]["lastrevid"],
        "{r}"
    );

    // What is refused.
    for (fields, c) in [
        (
            vec![("linksite", "nosuchwiki"), ("linktitle", "X")],
            "badvalue",
        ),
        (
            vec![("linkurl", "ftp://museum.example/x")],
            "ts-sitelink-scheme",
        ),
        (
            vec![("linksite", "enwiki"), ("linktitle", "A|b")],
            "no-external-page",
        ),
        (
            vec![
                ("linksite", "enwiki"),
                ("linktitle", "X"),
                ("badges", "WDQ64"),
            ],
            "not-badge",
        ),
        (
            vec![("linksite", "dewiki"), ("badges", "WDQ17437796")],
            "no-such-sitelink",
        ),
        (vec![("linktitle", "X")], "missingparam"),
    ] {
        let mut all = vec![("id", item.as_str())];
        all.extend(fields.clone());
        let r = o.write("wbsetsitelink", &all).await;
        assert_eq!(code(&r), c, "{fields:?}: {r}");
    }
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("site", "enwiki"),
                ("title", "Nowhere"),
                ("linksite", "dewiki"),
                ("linktitle", "X"),
            ],
        )
        .await;
    assert_eq!(code(&r), "no-such-entity-link", "{r}");
    let p = o
        .write(
            "wbeditentity",
            &[
                ("new", "property"),
                (
                    "data",
                    r#"{"datatype":"string","labels":{"en":{"language":"en","value":"p"}}}"#,
                ),
            ],
        )
        .await;
    let p = p["entity"]["id"].as_str().unwrap().to_string();
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &p), ("linksite", "enwiki"), ("linktitle", "X")],
        )
        .await;
    assert_eq!(code(&r), "not-item", "{r}");

    // Removed, by its host's name as well; and removing what is not there is no edit.
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linksite", "en.wikipedia.org")],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"],
        json!({"enwiki": {"site": "enwiki", "title": "Earth", "removed": ""}}),
        "{r}"
    );
    assert_eq!(o.item_at("enwiki", "Earth").await, None);
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linksite", "enwiki"), ("linktitle", "")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");

    // The table is what a rebuild derives (01 §5.3).
    common::rebuilds_alike(&w.database, TENANT).await;
}

// 0026 §1, §6 (A11); 06 §4.2, §4.5: a page is on one item, a mirror's items included, and
// where a sync brings a second holder the local link has the page.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_page_is_on_one_item() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let item = o
        .new_item(
            &json!({"labels": {"en": {"language": "en", "value": "First"}},
            "sitelinks": {"frwiki": link("frwiki", "Lune")}}),
        )
        .await;
    let other = o
        .new_item(&json!({"labels": {"en": {"language": "en", "value": "Second"}}}))
        .await;
    // By either module, against a local item and against a mirror's.
    for (title_of, site, title, holder) in [
        ("local", "frwiki", "Lune", item.as_str()),
        ("mirror", "enwiki", "Berlin", "WDQ64"),
    ] {
        let r = o
            .write(
                "wbsetsitelink",
                &[("id", &other), ("linksite", site), ("linktitle", title)],
            )
            .await;
        assert_eq!(code(&r), "sitelink-conflict", "{title_of}: {r}");
        assert_eq!(r["error"]["conflict"]["entity"], holder, "{title_of}: {r}");
        let data = json!({"sitelinks": {site: link(site, title)}});
        let r = o
            .write(
                "wbeditentity",
                &[("id", &other), ("data", &data.to_string())],
            )
            .await;
        assert_eq!(code(&r), "sitelink-conflict", "{title_of}: {r}");
    }
    // The item that stands for the mirror's may have its page: the same thing (0004).
    let r = o
        .write(
            "wbeditentity",
            &[
                ("new", "item"),
                ("ts-sameas", "WDQ64"),
                (
                    "data",
                    &json!({"labels": {"en": {"language": "en", "value": "Berlin here"}},
                "sitelinks": {"enwiki": link("enwiki", "Berlin")}})
                    .to_string(),
                ),
            ],
        )
        .await;
    let berlin = r["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string();
    assert_eq!(
        o.item_at("enwiki", "Berlin").await.as_deref(),
        Some(berlin.as_str())
    );

    // A holder the caller may not read has the page all the same, and is not named.
    let mut alice = Browser {
        router: w.anon.router.clone(),
        cookie: None,
    };
    alice.register("Alice", "alice-secret-1234").await;
    common::write_acl(
        &w.db,
        TENANT,
        &format!("acl:entity:{item}"),
        "nobody-is-in-this",
        "confidential",
        None,
    )
    .await;
    let r = alice
        .write(
            "wbsetsitelink",
            &[
                ("id", &other),
                ("linksite", "frwiki"),
                ("linktitle", "Lune"),
            ],
        )
        .await;
    assert_eq!(code(&r), "sitelink-conflict", "{r}");
    assert!(
        !r.to_string().contains(&format!("\"{item}\""))
            && !r.to_string().contains(&format!("item {item}")),
        "{r}"
    );
    // The owner, who reads everything, is told which it is; nobody else is told of it.
    assert_eq!(
        o.item_at("frwiki", "Lune").await.as_deref(),
        Some(item.as_str())
    );
    assert_eq!(alice.item_at("frwiki", "Lune").await, None);
    assert_eq!(w.anon.item_at("frwiki", "Lune").await, None);
    common::remove_acl(&w.db, TENANT, &format!("acl:entity:{item}")).await;
    assert_eq!(
        w.anon.item_at("frwiki", "Lune").await.as_deref(),
        Some(item.as_str())
    );

    // A mirror's link is replaced here, not removed.
    let r = o
        .write("wbsetsitelink", &[("id", "WDQ42"), ("linksite", "dewiki")])
        .await;
    assert_eq!(code(&r), "ts-foreign-sitelink", "{r}");
    // `wbeditentity` leaves mirrored content as it stands, as it does a statement (18 §2.5).
    let r = o
        .write(
            "wbeditentity",
            &[
                ("id", "WDQ42"),
                ("data", r#"{"sitelinks":[{"site":"dewiki","remove":""}]}"#),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(
        o.item_at("dewiki", "Douglas Adams").await.as_deref(),
        Some("WDQ42")
    );
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("id", "WDQ42"),
                ("linksite", "dewiki"),
                ("linktitle", "DNA"),
            ],
        )
        .await;
    assert_eq!(r["entity"]["sitelinks"]["dewiki"]["title"], "DNA", "{r}");
    assert_eq!(o.item_at("dewiki", "Douglas Adams").await, None);
    assert_eq!(o.item_at("dewiki", "DNA").await.as_deref(), Some("WDQ42"));
    // Taking the local link away shows the mirror's again.
    let r = o
        .write("wbsetsitelink", &[("id", "WDQ42"), ("linksite", "dewiki")])
        .await;
    assert_eq!(
        r["entity"]["sitelinks"]["dewiki"]["title"], "Douglas Adams",
        "{r}"
    );

    // A deleted item has no page.
    let r = o
        .write("delete", &[("title", &format!("Item:{item}"))])
        .await;
    assert!(r.get("delete").is_some(), "{r}");
    assert_eq!(o.item_at("frwiki", "Lune").await, None);
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("id", &other),
                ("linksite", "frwiki"),
                ("linktitle", "Lune"),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");

    // A sync brings an item with the page a local item has: the local one has the page, the
    // other does not show its link, which a report lists, and what the local one already has
    // is no conflict in a later edit.
    sync_dump(
        &w.database,
        &[mirrored("Q405", &json!({"frwiki": link("frwiki", "Lune")}))],
        "two",
    )
    .await;
    assert_eq!(
        o.item_at("frwiki", "Lune").await.as_deref(),
        Some(other.as_str())
    );
    let links = "action=wbgetentities&ids=WDQ405&props=sitelinks";
    let report = "action=query&list=querypage&qppage=SitelinkConflicts";
    // Before the worker has given the wiki a row of the mirror's item, and after.
    for _ in 0..2 {
        let got = o.api(links).await;
        assert_eq!(got["entities"]["WDQ405"]["sitelinks"], json!({}), "{got}");
        let got = w.anon.api(report).await;
        let listed = &got["query"]["querypage"];
        assert_eq!(
            listed["results"],
            json!([{"value": "https://fr.wikipedia.org/wiki/Lune", "ns": 120,
                "title": "Item:WDQ405", "ts-target": format!("Item:{other}")}]),
            "{got}"
        );
        assert_eq!(listed["ts-state"]["measure"], "url", "{got}");
        drain(&w.database).await;
    }
    let page = w.anon.get("/wiki/Special:SitelinkConflicts").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("WDQ405"), "{}", page.body);
    let r = o
        .write(
            "wbsetlabel",
            &[("id", &other), ("language", "fr"), ("value", "Lune")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    // The mirror's item has it when the local one lets go.
    let r = o
        .write("wbsetsitelink", &[("id", &other), ("linksite", "frwiki")])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(o.item_at("frwiki", "Lune").await.as_deref(), Some("WDQ405"));
    for _ in 0..2 {
        let got = o.api(links).await;
        assert_eq!(
            got["entities"]["WDQ405"]["sitelinks"]["frwiki"]["title"], "Lune",
            "{got}"
        );
        let got = w.anon.api(report).await;
        assert_eq!(got["query"]["querypage"]["results"], json!([]), "{got}");
        drain(&w.database).await;
    }
    common::rebuilds_alike(&w.database, TENANT).await;
}

// 0012 A106; mediawiki-compat §4: `wblinktitles` puts two pages on one item.
#[tokio::test]
async fn two_pages_are_put_on_one_item() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let pages = |a: (&'static str, &'static str), b: (&'static str, &'static str)| {
        [
            ("fromsite", a.0),
            ("fromtitle", a.1),
            ("tosite", b.0),
            ("totitle", b.1),
        ]
    };
    // Neither has an item: a new one has both.
    let r = o
        .write(
            "wblinktitles",
            &pages(("enwiki", "Moon"), ("frwiki", "Lune")),
        )
        .await;
    let item = r["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string();
    assert_eq!(r["entity"]["type"], "item", "{r}");
    assert_eq!(
        r["entity"]["sitelinks"].as_object().unwrap().len(),
        2,
        "{r}"
    );
    assert_eq!(
        o.item_at("frwiki", "Lune").await.as_deref(),
        Some(item.as_str())
    );
    // One has: the other joins it, a mirror's item too.
    let r = o
        .write(
            "wblinktitles",
            &pages(("dewiki", "Mond"), ("frwiki", "Lune")),
        )
        .await;
    assert_eq!(r["entity"]["id"], item, "{r}");
    assert_eq!(
        r["entity"]["sitelinks"].as_object().unwrap().len(),
        1,
        "{r}"
    );
    let r = o
        .write(
            "wblinktitles",
            &pages(("enwiki", "Berlin"), ("frwiki", "Berlin")),
        )
        .await;
    assert_eq!(r["entity"]["id"], "WDQ64", "{r}");
    for (p, c) in [
        (pages(("enwiki", "Moon"), ("dewiki", "Mond")), "common-item"),
        (
            pages(("enwiki", "Moon"), ("frwiki", "Berlin")),
            "no-common-item",
        ),
        (
            pages(("enwiki", "Moon"), ("enwiki", "Berlin")),
            "param-illegal",
        ),
        (
            pages(("enwiki", "Moon"), ("frwiki", "Autre")),
            "sitelink-conflict",
        ),
        (
            pages(("nosuchwiki", "Moon"), ("frwiki", "Autre")),
            "badvalue",
        ),
    ] {
        let r = o.write("wblinktitles", &p).await;
        assert_eq!(code(&r), c, "{p:?}: {r}");
    }
    let r = w
        .anon
        .api("action=paraminfo&modules=wblinktitles|wbsetsitelink")
        .await;
    let modules = r["paraminfo"]["modules"].as_array().unwrap();
    assert!(
        modules
            .iter()
            .all(|m| !m["parameters"].as_array().unwrap().is_empty()),
        "{r}"
    );
}

// 06 §4.2; 09 §6.7 (0026 A14): a rollback gives an item no page that another item has now. It
// is refused as an edit that did it is, naming the other to who may read it, and writes
// nothing; once the page is free, or where the link is there already, it goes ahead.
#[tokio::test]
async fn a_rollback_takes_no_page_from_another_item() {
    let Some(mut w) = wiki(DB).await else { return };
    let mut bob = Browser {
        router: w.anon.router.clone(),
        cookie: None,
    };
    bob.register("Bob", "bob-secret-1234").await;
    let o = &mut w.owner;
    let lune = json!({"labels": {"en": {"language": "en", "value": "Moon"}},
        "sitelinks": {"frwiki": link("frwiki", "Lune"), "enwiki": link("enwiki", "Moon")}});
    let first = o.new_item(&lune).await;
    let r = bob
        .write("wbsetsitelink", &[("id", &first), ("linksite", "frwiki")])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let r = bob
        .write(
            "wbsetlabel",
            &[("id", &first), ("language", "en"), ("value", "Bob's")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let second = o
        .new_item(&json!({"sitelinks": {"frwiki": link("frwiki", "Lune")}}))
        .await;

    let r = rolled_back(o, &first, "Bob").await;
    assert_eq!(code(&r), "sitelink-conflict", "{r}");
    assert!(r.to_string().contains(&second), "{r}");
    // One who may not read the other item is not told which it is.
    let mut carol = Browser {
        router: w.anon.router.clone(),
        cookie: None,
    };
    carol.register("Carol", "carol-secret-1234").await;
    let rights = o.api("action=query&meta=tokens&type=userrights").await;
    let rights = rights["query"]["tokens"]["userrightstoken"]
        .as_str()
        .unwrap();
    let r = o
        .post_api(
            "action=userrights",
            &format!("user=Carol&add=sysop&token={}", enc(rights)),
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");
    common::write_acl(
        &w.db,
        TENANT,
        &format!("acl:entity:{second}"),
        "nobody-is-in-this",
        "confidential",
        None,
    )
    .await;
    let r = rolled_back(&mut carol, &first, "Bob").await;
    assert_eq!(code(&r), "sitelink-conflict", "{r}");
    assert!(!r.to_string().contains(&second), "{r}");
    let shown = o
        .api(&format!(
            "action=wbgetentities&ids={first}&props=labels|sitelinks"
        ))
        .await;
    assert_eq!(
        shown["entities"][&first]["labels"]["en"]["value"], "Bob's",
        "nothing is rolled back in part: {shown}"
    );
    assert!(
        shown["entities"][&first]["sitelinks"]
            .get("frwiki")
            .is_none(),
        "{shown}"
    );
    common::remove_acl(&w.db, TENANT, &format!("acl:entity:{second}")).await;
    assert_eq!(
        o.item_at("frwiki", "Lune").await.as_deref(),
        Some(second.as_str())
    );

    let r = o
        .write("wbsetsitelink", &[("id", &second), ("linksite", "frwiki")])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let r = rolled_back(o, &first, "Bob").await;
    assert_eq!(r["rollback"]["records"], 1, "{r}");
    assert_eq!(
        o.item_at("frwiki", "Lune").await.as_deref(),
        Some(first.as_str())
    );
    common::rebuilds_alike(&w.database, TENANT).await;
}

/// Runs a bulk job of `lines` on the wiki as its owner.
async fn run_job(w: &Wiki, lines: &[Value]) -> scatter_ingest::BatchOutcome {
    let text: Vec<String> = lines.iter().map(Value::to_string).collect();
    let text = text.join("\n");
    let farm = triplespace_cli::common::farm_of(&w.db).await.unwrap();
    let owner: String =
        w.db.query_one(
            "SELECT actor_key FROM view.membership WHERE \"group\" = 'owner' LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let (store, pipeline) = triplespace_cli::common::store(&w.database, &farm).unwrap();
    scatter_ingest::run_batch(
        &store,
        &pipeline,
        TENANT,
        scatter_ingest::Attestation::by(&owner),
        &text,
        &scatter_wikibase_changeset::ProviderOrder::default(),
        scatter_providers::Registry::default_registry(),
        triplespace_cli::common::now(),
    )
    .await
    .unwrap()
}

// 06 §4.2; 05 §3.5 (0026 A15): a bulk job asks who has a page as an edit does, of the
// resolved view, a mirror's items included, and of what the job itself has written, which
// is not composed while it runs.
#[tokio::test]
async fn a_bulk_job_takes_no_page_from_another_item() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let held = o
        .new_item(&json!({"sitelinks": {"frwiki": link("frwiki", "Lune")}}))
        .await;
    sync_dump(
        &w.database,
        &[mirrored(
            "Q405",
            &json!({"enwiki": link("enwiki", "Bulk Moon")}),
        )],
        "2026-12-30",
    )
    .await;
    let new = |handle: &str, site: &str, title: &str| {
        json!({"op": "create", "ref": handle, "entity": {"type": "item", "id": handle,
            "labels": {}, "descriptions": {}, "aliases": {}, "claims": {},
            "sitelinks": {site: link(site, title)}}})
    };
    let lines = [
        json!({"job": {"source": "bulk-links", "graph": "local"}}),
        new("$a", "frwiki", "Lune"),
        new("$b", "enwiki", "Bulk Moon"),
        new("$c", "museum.example", "/moon"),
        new("$d", "museum.example", "/moon"),
        json!({"op": "remove", "id": held, "sitelinks": ["frwiki"]}),
        new("$e", "frwiki", "Lune"),
        new("$f", "enwiki", "Bulk Moon"),
        json!({"op": "same-as", "ids": ["$f", "WDQ405"]}),
    ];
    let out = run_job(&w, &lines).await;
    assert_eq!(
        out.rejects.iter().map(|r| r.line).collect::<Vec<_>>(),
        [2, 3, 5],
        "{:?}",
        out.rejects
    );
    assert!(
        out.rejects
            .iter()
            .all(|r| r.reason.contains("sitelink-conflict") && !r.reason.contains(&held)),
        "{:?}",
        out.rejects
    );
    let o = &mut w.owner;
    for (site, title, handle) in [
        ("frwiki", "Lune", "$e"),
        ("museum.example", "/moon", "$c"),
        ("enwiki", "Bulk Moon", "$f"),
    ] {
        assert_eq!(
            o.item_at(site, title).await.as_deref(),
            Some(out.ids[handle].as_str()),
            "{site}:{title}"
        );
    }
}

/// The rows of a report, as an anonymous reader is given them: each item and URL.
async fn report(c: &mut Browser, name: &str) -> Vec<(String, String)> {
    let r = c
        .api(&format!("action=query&list=querypage&qppage={name}"))
        .await;
    let rows = r["query"]["querypage"]["results"].as_array();
    let text = |v: &Value| v.as_str().unwrap().to_string();
    rows.unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|r| (text(&r["title"]), text(&r["value"])))
        .collect()
}

// 06 §4.4; 0026 §3 (A18): the farm's blocklist and the wiki's list with its mode decide
// which hosts an item may link to, and what a reader is shown of the links there are, with
// the shared cache and without it.
#[tokio::test]
async fn the_lists_of_hosts_decide_what_is_linked() {
    lists_decide(false).await;
}

#[tokio::test]
async fn the_lists_of_hosts_hold_over_the_shared_cache() {
    lists_decide(true).await;
}

#[allow(clippy::too_many_lines)]
async fn lists_decide(cached: bool) {
    let Some(mut w) = wiki_with(DB, cached).await else {
        return;
    };
    let owner = &mut w.owner;
    let item = owner
        .new_item(&json!({
            "labels": {"en": {"language": "en", "value": "Skull"}},
            "sitelinks": {
                "frwiki": link("frwiki", "Crâne"),
                "www.museum.example": link("www.museum.example", "/7"),
            },
        }))
        .await;
    assert_eq!(owner.linked(&item).await, ["frwiki", "www.museum.example"]);
    let data = format!("/wiki/Special:EntityData/{item}.json");
    assert!(w.anon.get(&data).await.body.contains("www.museum.example"));

    // An entry is a domain in its key form, and the farm's list is the farm's to set.
    for bad in ["Museum.example", "https://museum.example/", "*.example", ""] {
        let g = owner
            .set("tenant", &json!({"sitelinks.hosts": [bad]}))
            .await;
        assert_eq!(g.status, StatusCode::BAD_REQUEST, "{bad}: {}", g.body);
        assert!(g.body.contains("ts-invalid-setting"), "{bad}: {}", g.body);
    }
    let g = owner
        .set("tenant", &json!({"sitelinks.denied_hosts": ["a.example"]}))
        .await;
    assert!(!g.status.is_success(), "{}", g.body);

    // A blocklist. It covers the hosts beneath its entry, and holds from the next read.
    owner
        .sets("tenant", &json!({"sitelinks.hosts": ["museum.example"]}))
        .await;
    assert_eq!(owner.linked(&item).await, ["frwiki"]);
    assert_eq!(w.anon.linked(&item).await, ["frwiki"]);
    assert!(!w.anon.get(&data).await.body.contains("www.museum.example"));
    assert_eq!(owner.item_at("www.museum.example", "/7").await, None);
    let url = "https://www.museum.example/7";
    let listed = [(format!("Item:{item}"), url.to_string())];
    assert_eq!(report(&mut w.anon, "DeniedSitelinks").await, listed);
    let page = w.anon.get("/wiki/Special:DeniedSitelinks").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(url), "{}", page.body);

    // A new link to such a host is refused, naming the list, and so is a changed one.
    let to = |id: &str, site: &str, title: &str| {
        [
            ("id", id.to_string()),
            ("linksite", site.to_string()),
            ("linktitle", title.to_string()),
        ]
    };
    for (site, title) in [("museum.example", "/8"), ("www.museum.example", "/8")] {
        let fields = to(&item, site, title);
        let fields: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, &**v)).collect();
        let r = owner.write("wbsetsitelink", &fields).await;
        assert_eq!(code(&r), "ts-sitelink-denied", "{r}");
        assert_eq!(r["error"]["denied"]["host"], site, "{r}");
        assert_eq!(r["error"]["denied"]["list"], "sitelinks.hosts", "{r}");
    }
    let r = owner
        .write(
            "wbeditentity",
            &[
                ("new", "item"),
                (
                    "data",
                    &json!({"sitelinks": {"x": {"url": "https://a.museum.example/1"}}}).to_string(),
                ),
            ],
        )
        .await;
    assert!(r.get("error").is_some(), "{r}");

    // An edit of something else keeps the link that is not shown.
    let r = owner
        .write(
            "wbsetlabel",
            &[("id", &item), ("language", "fr"), ("value", "Crâne")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    owner.sets("tenant", &json!({"sitelinks.hosts": []})).await;
    assert_eq!(owner.linked(&item).await, ["frwiki", "www.museum.example"]);
    assert_eq!(report(&mut w.anon, "DeniedSitelinks").await, []);

    // A mirror's links are hidden too, with nothing written for them.
    let wide = json!({"sitelinks.hosts": ["wikipedia.org"]});
    owner.sets("tenant", &wide).await;
    assert_eq!(owner.linked("WDQ42").await, Vec::<String>::new());
    assert_eq!(owner.item_at("enwiki", "Douglas Adams").await, None);
    let own = "SELECT count(*) FROM view.entity WHERE tenant <> '' AND id = 'WDQ42'";
    let rows: i64 = w.db.query_one(own, &[]).await.unwrap().get(0);
    assert_eq!(rows, 0);

    // An allowlist: nothing but what is on it.
    owner
        .sets(
            "tenant",
            &json!({"sitelinks.mode": "deny", "sitelinks.hosts": ["en.wikipedia.org"]}),
        )
        .await;
    assert_eq!(owner.linked("WDQ42").await, ["enwiki"]);
    assert_eq!(owner.linked(&item).await, Vec::<String>::new());
    assert_eq!(report(&mut w.anon, "DeniedSitelinks").await.len(), 2);
    assert_eq!(reported(&mut w.anon).await["mode"], "deny");
    let r = owner
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", "dewiki"),
                ("linktitle", "Schädel"),
            ],
        )
        .await;
    assert_eq!(code(&r), "ts-sitelink-denied", "{r}");

    // The farm's list is over every wiki's, whatever its mode says.
    let farm = json!({"sitelinks.denied_hosts": ["en.wikipedia.org"]});
    owner.sets("instance", &farm).await;
    assert_eq!(owner.linked("WDQ42").await, Vec::<String>::new());
    let r = owner
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", "enwiki"),
                ("linktitle", "Skull"),
            ],
        )
        .await;
    assert_eq!(code(&r), "ts-sitelink-denied", "{r}");
    assert_eq!(
        r["error"]["denied"]["list"], "sitelinks.denied_hosts",
        "{r}"
    );
    owner
        .sets("instance", &json!({"sitelinks.denied_hosts": []}))
        .await;
    assert_eq!(owner.linked("WDQ42").await, ["enwiki"]);

    // An editor takes a link away that is not shown: one by its site, all by a clear.
    let r = owner
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", "www.museum.example"),
                ("linktitle", ""),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(
        report(&mut w.anon, "DeniedSitelinks").await,
        [(
            format!("Item:{item}"),
            "https://fr.wikipedia.org/wiki/Cr%C3%A2ne".to_string()
        )]
    );
    let r = owner
        .write(
            "wbeditentity",
            &[("id", &item), ("clear", "1"), ("data", "{}")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(report(&mut w.anon, "DeniedSitelinks").await, []);
    owner
        .sets(
            "tenant",
            &json!({"sitelinks.mode": "allow", "sitelinks.hosts": []}),
        )
        .await;
    assert_eq!(owner.linked(&item).await, Vec::<String>::new());
    assert_eq!(owner.linked("WDQ42").await, ["dewiki", "enwiki"]);
    common::rebuilds_alike(&w.database, TENANT).await;
}

/// What `siteinfo` says of the wiki's sitelinks (18 §2.2; 0026 §7).
async fn reported(c: &mut Browser) -> Value {
    let r = c.api("action=query&meta=siteinfo&siprop=triplespace").await;
    r["query"]["triplespace"]["sitelinks"].clone()
}

/// The resolved view in the newest of a wiki's dumps: the cursor, and the lines without the
/// dump's own header node.
async fn dumped(
    database: &str,
    dir: &std::path::Path,
) -> (triplespace_rdf::updates::Cursor, BTreeSet<String>) {
    use std::io::Read as _;
    // A dump is named by its second.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.into(),
        replica: None,
        tenant: TENANT.into(),
        dir: dir.to_path_buf(),
        keep: Some(5),
    })
    .await
    .unwrap();
    let of_wiki = std::fs::read_dir(dir.join(TENANT)).unwrap();
    let newest = of_wiki
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("manifest.json").exists())
        .max()
        .expect("a dump");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(newest.join("manifest.json")).unwrap()).unwrap();
    let mut text = String::new();
    let file = std::fs::File::open(newest.join("wikibase-skolem.nt.gz")).unwrap();
    flate2::read::GzDecoder::new(file)
        .read_to_string(&mut text)
        .unwrap();
    let lines = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("<http://wikiba.se/ontology#Dump>"));
    let cursor = manifest["cursor"].as_str().expect("a stamped dump");
    (
        triplespace_rdf::updates::Cursor::parse(cursor).unwrap(),
        lines.map(str::to_string).collect(),
    )
}

// 06 §4.4; 02 §6.4; 0026 §3 (A18): a dump and the stream say the same under the lists. The
// wiki's own is applied to the deltas every wiki shares, a change of it begins the stream
// again, and a change of the farm's is told in the stream.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_update_stream_follows_the_lists() {
    use triplespace_rdf::updates;
    let Some(mut w) = wiki(DB).await else { return };
    let dumps = std::env::temp_dir().join(format!("tssitelinks-dumps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    let o = &mut w.owner;
    o.sets("tenant", &json!({"updates.enabled": true})).await;
    updates::reconcile(&w.db).await.unwrap();
    drain(&w.database).await;
    let head = async |db: &tokio_postgres::Client| {
        updates::head(db, TENANT)
            .await
            .unwrap()
            .map(|h| h.cursor.epoch)
    };
    let first = head(&w.db).await.expect("the stream is served");
    let german = json!({"sitelinks.hosts": ["de.wikipedia.org"]});
    o.sets("tenant", &german).await;
    assert_eq!(
        head(&w.db).await,
        None,
        "not served until it is filled again"
    );
    drain(&w.database).await;
    // A later epoch has a higher number (0032 A29).
    let second = head(&w.db).await.expect("filled again");
    assert!(second > first, "{second} after {first}");

    let (from, mut store) = dumped(&w.database, &dumps).await;
    let says = |store: &BTreeSet<String>, text: &str| store.iter().any(|l| l.contains(text));
    assert!(says(
        &store,
        "<https://en.wikipedia.org/wiki/Douglas_Adams>"
    ));
    assert!(!says(&store, "de.wikipedia.org"));
    assert!(!says(&store, "ontology#sitelinks>"));

    // A sync moves one link, adds others and brings an item; the wiki writes one of its own;
    // then the farm refuses a host, which both the mirror's items and the wiki's link to.
    sync_with(
        &w.database,
        &[
            mirrored(
                "Q42",
                &json!({"enwiki": link("enwiki", "Douglas Adams"),
                    "frwiki": link("frwiki", "Douglas Adams"),
                    "dewiki": link("dewiki", "DNA")}),
            ),
            mirrored(
                "Q64",
                &json!({"enwiki": {"site": "enwiki", "title": "Berlin", "badges": ["Q17437796"]},
                    "dewiki": {"site": "dewiki", "title": "Berlin", "badges": ["Q17437796"]}}),
            ),
            mirrored("Q405", &json!({"dewiki": link("dewiki", "Mond")})),
        ],
        "two",
        true,
    )
    .await;
    let own = o
        .new_item(&json!({"sitelinks": {"frwiki": link("frwiki", "Lune"),
            "enwiki": link("enwiki", "Moon")}}))
        .await;
    drain(&w.database).await;
    let farm = json!({"sitelinks.denied_hosts": ["fr.wikipedia.org"]});
    o.sets("instance", &farm).await;
    drain(&w.database).await;
    assert_eq!(
        head(&w.db).await,
        Some(second),
        "the farm's list begins no epoch"
    );

    let base = format!("https://{HOST}/");
    let events = updates::events(&w.db, TENANT, &base, &["resolved".into()], from.seq, 1000)
        .await
        .unwrap();
    for (_, delta) in events.iter().flat_map(|e| &e.parts) {
        for l in &delta.deleted {
            store.remove(l);
        }
        store.extend(delta.inserted.iter().cloned());
    }
    let (_, want) = dumped(&w.database, &dumps).await;
    let missing: Vec<_> = want.difference(&store).collect();
    let extra: Vec<_> = store.difference(&want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:#?}; extra {extra:#?}"
    );
    assert!(says(&want, "<https://en.wikipedia.org/wiki/Moon>"), "{own}");
    assert!(!says(&want, "de.wikipedia.org") && !says(&want, "fr.wikipedia.org"));
    let _ = std::fs::remove_dir_all(&dumps);
}

// 06 §4.3; 0026 §2 (A20, A21): a wiki's own site aliases name pages of other wikis by site
// ID and title, in what is asked and what is answered, and nothing is stored under them.
#[tokio::test]
async fn a_wikis_own_aliases_name_its_links() {
    aliases_name(false).await;
}

#[tokio::test]
async fn a_wikis_own_aliases_hold_over_the_shared_cache() {
    aliases_name(true).await;
}

#[allow(clippy::too_many_lines)]
async fn aliases_name(cached: bool) {
    let Some(mut w) = wiki_with(DB, cached).await else {
        return;
    };
    let o = &mut w.owner;
    let item = o
        .new_item(&json!({"sitelinks": {
            "foo.example": link("foo.example", "/wiki/Caf%C3%A9_bar"),
            "frwiki": link("frwiki", "Lune"),
        }}))
        .await;
    assert_eq!(o.linked(&item).await, ["foo.example", "frwiki"]);

    // What is no alias is refused, and so is one that takes a shipped alias's place.
    for bad in [
        json!("foowiki"),
        json!([{"id": "foowiki"}]),
        json!([{"id": "foowiki", "host": "https://foo.example/"}]),
        json!([{"id": "foo.wiki", "host": "foo.example"}]),
        json!([{"id": "foowiki", "host": "foo.example", "path": "/wiki/"}]),
        json!([{"id": "foowiki", "host": "en.wikipedia.org"}]),
        json!([{"id": "enwiki", "host": "foo.example"}]),
        json!([{"id": "foowiki", "host": "foo.example"}, {"id": "foo2", "host": "foo.example"}]),
    ] {
        let g = o.set("tenant", &json!({"sitelinks.aliases": bad})).await;
        assert_eq!(g.status, StatusCode::BAD_REQUEST, "{bad}: {}", g.body);
        assert!(g.body.contains("ts-invalid-setting"), "{bad}: {}", g.body);
    }

    let shipped = SiteRegistry::default_registry().sites().len();
    let before = json!({"schemes": ["https", "http"], "mode": "allow", "alias_count": shipped});
    assert_eq!(reported(&mut w.anon).await, before);

    // A link there already is under the alias from the next read, and is found by it.
    let own = json!([{"id": "foowiki", "host": "foo.example", "language": "fr"}]);
    o.sets("tenant", &json!({"sitelinks.aliases": own})).await;
    assert_eq!(reported(&mut w.anon).await["alias_count"], shipped + 1);
    let url = "https://foo.example/wiki/Caf%C3%A9_bar";
    for c in [&mut w.owner, &mut w.anon] {
        assert_eq!(c.linked(&item).await, ["foowiki", "frwiki"]);
        for (site, title) in [
            ("foowiki", "Café bar"),
            ("foo.example", "/wiki/Café_bar"),
            ("foo.example", "Café bar"),
        ] {
            let at = c.item_at(site, title).await;
            assert_eq!(at.as_deref(), Some(&*item), "{site}:{title}");
        }
        let r = c
            .api(&format!(
                "action=wbgetentities&ids={item}&props=sitelinks&sitefilter=foowiki"
            ))
            .await;
        assert_eq!(
            r["entities"][&item]["sitelinks"],
            json!({"foowiki": {"site": "foowiki", "title": "Café bar", "badges": [], "url": url}}),
            "{r}"
        );
        let rdf = c.get(&format!("/wiki/Special:EntityData/{item}.nt")).await;
        for line in [
            format!("<{url}> <http://schema.org/name> \"Café bar\"@fr ."),
            format!("<{url}> <http://schema.org/inLanguage> \"fr\" ."),
        ] {
            assert!(rdf.body.contains(&line), "{line}: {}", rdf.body);
        }
        let page = c.get(&format!("/wiki/Item:{item}?tab=sitelinks")).await;
        for text in [url, "Domain:foo.example", ">Café bar<"] {
            assert!(page.body.contains(text), "{text}: {}", page.body);
        }
    }

    // Writes name pages by the alias, and answer with it.
    let o = &mut w.owner;
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linksite", "foowiki"), ("linktitle", "thé")],
        )
        .await;
    assert_eq!(r["entity"]["sitelinks"]["foowiki"]["title"], "Thé", "{r}");
    let r = o
        .write(
            "wbeditentity",
            &[
                ("new", "item"),
                (
                    "data",
                    &json!({"sitelinks": [{"site": "foowiki", "title": "Thé"}]}).to_string(),
                ),
            ],
        )
        .await;
    assert_eq!(code(&r), "sitelink-conflict", "{r}");
    assert_eq!(r["error"]["conflict"]["site"], "foowiki", "{r}");
    assert_eq!(r["error"]["conflict"]["entity"], item, "{r}");
    let r = o
        .write(
            "wblinktitles",
            &[
                ("fromsite", "foowiki"),
                ("fromtitle", "Eau"),
                ("tosite", "enwiki"),
                ("totitle", "Water"),
            ],
        )
        .await;
    let water = r["entity"]["id"].as_str().expect("an item").to_string();
    assert_eq!(r["entity"]["sitelinks"]["foowiki"]["title"], "Eau", "{r}");

    // What was read can be sent back whole, and changes nothing.
    let r = o.api(&format!("action=wbgetentities&ids={water}")).await;
    let was = r["entities"][&water].clone();
    let r = o
        .write(
            "wbeditentity",
            &[("id", &water), ("data", &was.to_string())],
        )
        .await;
    assert_eq!(r["entity"]["lastrevid"], was["lastrevid"], "{r}");

    // A bulk job names sites by the alias too.
    let create = |handle: &str, links: Value| {
        json!({"op": "create", "ref": handle, "entity": {"type": "item", "id": handle,
            "labels": {}, "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": links}})
    };
    let out = run_job(
        &w,
        &[
            json!({"job": {"source": "alias-links", "graph": "local"}}),
            create("$a", json!({"foowiki": link("foowiki", "Pain")})),
            create("$b", json!({"foowiki": link("foowiki", "Eau")})),
            create(
                "$c",
                json!({"foowiki": link("foowiki", "Un"),
                       "foo.example": link("foo.example", "/wiki/Deux")}),
            ),
            json!({"op": "remove", "id": item, "sitelinks": ["foowiki"]}),
        ],
    )
    .await;
    let rejected: Vec<_> = out.rejects.iter().map(|r| r.line).collect();
    assert_eq!(rejected, [3, 4], "{:?}", out.rejects);
    let o = &mut w.owner;
    assert_eq!(o.linked(&item).await, ["frwiki"]);
    let bread = o.item_at("foowiki", "Pain").await;
    assert_eq!(bread.as_ref(), Some(&out.ids["$a"].to_string()));

    // A mirror's link under its upstream's name for the site is read by the alias. Sent back
    // as it was read it stays the mirror's, and another page of the site takes its place.
    let theirs = json!({"foo_fr": {"site": "foo_fr", "title": "Lune", "badges": [],
        "url": "https://foo.example/wiki/Lune"}});
    sync_dump(&w.database, &[mirrored("Q405", &theirs)], "2026-12-30").await;
    let o = &mut w.owner;
    assert_eq!(o.linked("WDQ405").await, ["foowiki"]);
    let r = o
        .api("action=wbgetentities&ids=WDQ405&props=sitelinks")
        .await;
    let links = json!({"sitelinks": r["entities"]["WDQ405"]["sitelinks"],
        "labels": {"fr": {"language": "fr", "value": "Lune"}}});
    let r = o
        .write(
            "wbeditentity",
            &[("id", "WDQ405"), ("data", &links.to_string())],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let of_it = "SELECT graph, title FROM view.sitelink
                  WHERE entity_id = 'WDQ405' AND tenant <> '' ORDER BY title";
    let rows = async |db: &tokio_postgres::Client| -> Vec<(String, String)> {
        let rows = db.query(of_it, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    assert_eq!(
        rows(&w.db).await,
        [("mirror/wikidata".into(), "Lune".into())]
    );
    let r = o
        .write(
            "wbsetsitelink",
            &[
                ("id", "WDQ405"),
                ("linksite", "foowiki"),
                ("linktitle", "Satellite"),
            ],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"]["foowiki"]["title"], "Satellite",
        "{r}"
    );
    let r = o
        .api("action=wbgetentities&ids=WDQ405&props=sitelinks")
        .await;
    assert_eq!(
        r["entities"]["WDQ405"]["sitelinks"]["foowiki"]["title"], "Satellite",
        "{r}"
    );

    // The lists of hosts go by the host, and the refusal says the site as it is called.
    o.sets("tenant", &json!({"sitelinks.hosts": ["foo.example"]}))
        .await;
    assert_eq!(o.linked(&water).await, ["enwiki"]);
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", &item), ("linksite", "foowiki"), ("linktitle", "Sel")],
        )
        .await;
    assert_eq!(code(&r), "ts-sitelink-denied", "{r}");
    assert_eq!(r["error"]["denied"]["site"], "foowiki", "{r}");
    o.sets("tenant", &json!({"sitelinks.hosts": []})).await;

    // Another name for the host, or none, is a reading of the same links.
    let other = json!([{"id": "my-foo", "host": "foo.example"}]);
    o.sets("tenant", &json!({"sitelinks.aliases": other})).await;
    assert_eq!(o.linked(&water).await, ["enwiki", "my-foo"]);
    o.sets("tenant", &json!({"sitelinks.aliases": []})).await;
    assert_eq!(o.linked(&water).await, ["enwiki", "foo.example"]);
    assert_eq!(
        o.item_at("foo.example", "/wiki/Eau").await.as_ref(),
        Some(&water)
    );
    let stored: i64 =
        w.db.query_one(
            "SELECT count(*) FROM view.sitelink
              WHERE host = 'foo.example' AND site_id IS NULL AND entity_id <> 'WDQ405'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 2);
    drain(&w.database).await;
    common::rebuilds_alike(&w.database, TENANT).await;
}

// 06 §4.3; 02 §6.4; 0026 §2 (A21): a dump and the stream say the same under a wiki's own
// aliases, of its own items and of a mirror's, whose deltas every wiki shares.
#[tokio::test]
async fn the_update_stream_follows_the_aliases() {
    use triplespace_rdf::updates;
    let Some(mut w) = wiki(DB).await else { return };
    let dumps = std::env::temp_dir().join(format!("tssitelinks-aliases-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    let o = &mut w.owner;
    o.sets("tenant", &json!({"updates.enabled": true})).await;
    updates::reconcile(&w.db).await.unwrap();
    drain(&w.database).await;
    let own = json!([{"id": "foowiki", "host": "foo.example", "language": "fr"}]);
    o.sets("tenant", &json!({"sitelinks.aliases": own})).await;
    let head = updates::head(&w.db, TENANT).await.unwrap();
    assert!(head.is_none(), "not served until it is filled again");
    drain(&w.database).await;

    let theirs = |title: &str| {
        let url = format!("https://foo.example/wiki/{title}");
        json!({"foo_fr": {"site": "foo_fr", "title": title, "badges": [], "url": url}})
    };
    let sync = async |items: &[Value], version: &str| {
        sync_with(&w.database, items, version, true).await;
        drain(&w.database).await;
    };
    sync(
        &[
            mirrored("Q405", &theirs("Lune")),
            mirrored("Q406", &theirs("Mars")),
        ],
        "two",
    )
    .await;
    assert_eq!(o.linked("WDQ405").await, ["foowiki"]);
    let (from, mut store) = dumped(&w.database, &dumps).await;
    let named = |title: &str| {
        format!("<https://foo.example/wiki/{title}> <http://schema.org/name> \"{title}\"@fr .")
    };
    assert!(store.contains(&named("Lune")) && store.contains(&named("Mars")));

    sync(
        &[
            mirrored("Q405", &theirs("Lunes")),
            mirrored("Q406", &json!({})),
        ],
        "three",
    )
    .await;
    o.new_item(&json!({"sitelinks": {"foowiki": link("foowiki", "Terre")}}))
        .await;
    drain(&w.database).await;
    let base = format!("https://{HOST}/");
    let events = updates::events(&w.db, TENANT, &base, &["resolved".into()], from.seq, 1000)
        .await
        .unwrap();
    for (_, delta) in events.iter().flat_map(|e| &e.parts) {
        for l in &delta.deleted {
            assert!(store.remove(l), "deleted and never said: {l}");
        }
        store.extend(delta.inserted.iter().cloned());
    }
    let (_, want) = dumped(&w.database, &dumps).await;
    let missing: Vec<_> = want.difference(&store).collect();
    let extra: Vec<_> = store.difference(&want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:#?}; extra {extra:#?}"
    );
    assert!(want.contains(&named("Lunes")) && want.contains(&named("Terre")));
    assert!(!want.contains(&named("Lune")) && !want.contains(&named("Mars")));
    let _ = std::fs::remove_dir_all(&dumps);
}

const REST: &str = "/w/rest.php/triplespace/v0";

impl Browser {
    /// A REST request, with the caller's token where it has a body.
    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let body = match body {
            None => None,
            Some(mut b) => {
                let t = self.api("action=query&meta=tokens").await;
                b["token"] = t["query"]["tokens"]["csrftoken"].clone();
                Some(("application/json".to_string(), b.to_string().into_bytes()))
            }
        };
        let g = self.send(method, &format!("{REST}{path}"), body).await;
        let v = serde_json::from_str(&g.body).unwrap_or(Value::Null);
        (g.status.as_u16(), v)
    }

    /// Every link `GET /sitelinks` lists, as the item and the URL, page by page.
    async fn links_to(&mut self, query: &str, limit: usize) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut from = String::new();
        loop {
            let at = format!("/sitelinks?{query}&limit={limit}&continue={}", enc(&from));
            let (status, v) = self.rest("GET", &at, None).await;
            assert_eq!(status, 200, "{at}: {v}");
            let rows = v["links"].as_array().unwrap();
            assert!(rows.len() <= limit, "{at}: {v}");
            out.extend(rows.iter().map(|r| {
                let url = r["sitelink"]["url"].as_str().unwrap();
                (r["id"].as_str().unwrap().to_string(), url.to_string())
            }));
            let Some(next) = v["continue"].as_str() else {
                return out;
            };
            assert_ne!(next, from, "{at}: {v}");
            from = next.to_string();
        }
    }
}

// 0026 §7 (A22); 18 §3.2: an item's link to a host is read, put and deleted by the host or
// by an alias for it, and the refusals are the Action API's under HTTP's statuses.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn one_link_is_read_put_and_deleted_over_rest() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let item = o
        .new_item(&json!({"labels": {"en": {"language": "en", "value": "Linked"}}}))
        .await;
    let at = format!("/entity/{item}/sitelinks/enwiki");
    let by_host = format!("/entity/{item}/sitelinks/en.wikipedia.org");
    let (status, v) = o.rest("GET", &at, None).await;
    assert_eq!((status, &v["code"]), (404, &json!("no-such-sitelink")));

    let put = json!({"title": "earth_(planet)", "badges": ["WDQ17437796"], "summary": "A page"});
    let (status, v) = o.rest("PUT", &at, Some(put)).await;
    let earth = json!({"host": "en.wikipedia.org", "site": "enwiki", "title": "Earth (planet)",
        "url": "https://en.wikipedia.org/wiki/Earth_(planet)", "badges": ["WDQ17437796"]});
    assert_eq!(status, 201, "{v}");
    assert_eq!(v["sitelink"], earth, "{v}");
    let first = v["lastrevid"].as_u64().unwrap();
    for path in [&at, &by_host] {
        let (status, v) = w.anon.rest("GET", path, None).await;
        assert_eq!(status, 200, "{v}");
        assert_eq!(v, json!({"id": item, "sitelink": earth}));
    }

    // A link is replaced whole, its badges too.
    let url = "https://en.wikipedia.org/wiki/Earth";
    let (status, v) = o.rest("PUT", &by_host, Some(json!({"url": url}))).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["sitelink"]["title"], "Earth", "{v}");
    assert_eq!(v["sitelink"]["badges"], json!([]), "{v}");

    // What is refused, and how.
    let missing = "/entity/Q999999/sitelinks/enwiki".to_string();
    let unknown = format!("/entity/{item}/sitelinks/nosuchwiki");
    for (method, path, body, status, code) in [
        ("PUT", &at, json!({}), 400, "badbody"),
        (
            "PUT",
            &at,
            json!({"title": "A", "badge": []}),
            400,
            "badbody",
        ),
        (
            "PUT",
            &at,
            json!({"url": "https://de.wikipedia.org/wiki/Erde"}),
            400,
            "inconsistent-site",
        ),
        (
            "PUT",
            &at,
            json!({"url": "ftp://en.wikipedia.org/a"}),
            400,
            "ts-sitelink-scheme",
        ),
        (
            "PUT",
            &at,
            json!({"title": "A", "badges": ["WDQ64"]}),
            400,
            "not-badge",
        ),
        (
            "PUT",
            &unknown,
            json!({"title": "A"}),
            400,
            "not-recognized-site",
        ),
        (
            "PUT",
            &missing,
            json!({"title": "A"}),
            404,
            "entity-not-found",
        ),
        (
            "PUT",
            &at,
            json!({"title": "Moon", "baserevid": first}),
            409,
            "editconflict",
        ),
        (
            "PUT",
            &at,
            json!({"title": "Berlin"}),
            409,
            "sitelink-conflict",
        ),
        ("DELETE", &missing, json!({}), 404, "entity-not-found"),
    ] {
        let (got, v) = o.rest(method, path, Some(body.clone())).await;
        assert_eq!(
            (got, v["code"].as_str()),
            (status, Some(code)),
            "{method} {path} {body}: {v}"
        );
        if code == "sitelink-conflict" {
            assert!(v["conflict"].to_string().contains("WDQ64"), "{v}");
        }
    }
    // A write without the token is none.
    let sent = Some((
        "application/json".to_string(),
        br#"{"title": "A"}"#.to_vec(),
    ));
    let g = o.send("PUT", &format!("{REST}{at}"), sent).await;
    assert_eq!(g.status, StatusCode::FORBIDDEN, "{}", g.body);
    assert_eq!(
        o.rest("GET", &at, None).await.1["sitelink"]["title"],
        "Earth"
    );

    let (status, v) = o
        .rest("DELETE", &at, Some(json!({"summary": "Gone"})))
        .await;
    assert_eq!((status, &v["sitelink"]), (200, &Value::Null), "{v}");
    assert!(v["lastrevid"].as_u64().unwrap() > first, "{v}");
    let (status, v) = o.rest("DELETE", &at, Some(json!({}))).await;
    assert_eq!((status, &v["code"]), (404, &json!("no-such-sitelink")));

    // A mirror's link gives way to the tenant's own, comes back when that is removed, and
    // is not itself removed.
    let mirrored = "/entity/WDQ42/sitelinks/enwiki";
    let (status, v) = o
        .rest("PUT", mirrored, Some(json!({"title": "Douglas"})))
        .await;
    assert_eq!(
        (status, &v["sitelink"]["title"]),
        (200, &json!("Douglas")),
        "{v}"
    );
    let (status, v) = o.rest("DELETE", mirrored, Some(json!({}))).await;
    assert_eq!(
        (status, &v["sitelink"]["title"]),
        (200, &json!("Douglas Adams")),
        "{v}"
    );
    let (status, v) = o.rest("DELETE", mirrored, Some(json!({}))).await;
    assert_eq!(
        (status, &v["code"]),
        (409, &json!("ts-foreign-sitelink")),
        "{v}"
    );
}

// 0026 §7 (A22); 18 §3.2: the links to a host, and with `parents` to those beneath it, in
// pages, as the caller may read them; and the item that has a page.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_links_to_a_host_are_listed() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let mut items = Vec::new();
    for links in [
        json!({"enwiki": link("enwiki", "Earth"), "frwiki": link("frwiki", "Terre")}),
        json!({"museum.example": link("museum.example", "/1")}),
        json!({"a.museum.example": link("a.museum.example", "/2")}),
        json!({"notmuseum.example": link("notmuseum.example", "/3")}),
    ] {
        items.push(o.new_item(&json!({"sitelinks": links})).await);
    }
    let row = |id: &str, url: &str| (id.to_string(), url.to_string());
    let en = |title: &str| format!("https://en.wikipedia.org/wiki/{title}");

    // A mirror's items and the tenant's, each link once, whatever the page's size; an
    // edited mirrored item is the tenant's.
    let set = [
        ("id", "WDQ42"),
        ("linksite", "itwiki"),
        ("linktitle", "Adams"),
    ];
    assert_eq!(o.write("wbsetsitelink", &set).await["success"], 1);
    let mut english = vec![
        row(&items[0], &en("Earth")),
        row("WDQ42", &en("Douglas_Adams")),
        row("WDQ64", &en("Berlin")),
    ];
    for limit in [1, 2, 100] {
        assert_eq!(
            w.anon.links_to("host=enwiki", limit).await,
            english,
            "{limit}"
        );
        // `de`, `en`, `fr`, `it`: in the order of the hosts written backwards.
        let all = w.anon.links_to("host=wikipedia.org&parents=1", limit).await;
        assert_eq!(all.len(), 6, "{limit}: {all:?}");
        assert!(
            all.iter().filter(|r| r.1.contains("//en.")).eq(&english),
            "{all:?}"
        );
    }
    assert_eq!(w.anon.links_to("host=wikipedia.org", 10).await, []);
    // The hosts beneath a host are not those whose names merely end as it does.
    let museum = [
        row(&items[1], "https://museum.example/1"),
        row(&items[2], "https://a.museum.example/2"),
    ];
    assert_eq!(
        w.anon.links_to("host=museum.example", 10).await,
        museum[..1]
    );
    assert_eq!(
        w.anon.links_to("host=museum.example&parents=1", 1).await,
        museum
    );
    let (_, v) = w
        .anon
        .rest("GET", "/sitelinks?host=museum.example", None)
        .await;
    assert_eq!(
        v,
        json!({"host": "museum.example", "links": [{"id": items[1], "type": "item",
            "title": format!("Item:{}", items[1]), "sitelink": {"host": "museum.example",
            "site": "museum.example", "title": "/1", "url": "https://museum.example/1",
            "badges": []}}]})
    );
    for (q, code) in [
        ("", "param-missing"),
        ("?host=nosuchwiki", "not-recognized-site"),
        ("?host=enwiki&limit=0", "bad-parameter"),
        ("?host=enwiki&parents=2", "bad-parameter"),
        ("?host=enwiki&continue=Q1", "bad-parameter"),
        ("/resolve", "param-missing"),
        ("/resolve?url=nowhere", "param-illegal"),
    ] {
        let (status, v) = w.anon.rest("GET", &format!("/sitelinks{q}"), None).await;
        assert_eq!((status, &v["code"]), (400, &json!(code)), "{q}: {v}");
    }

    // The item that has a page, whichever of the two schemes it is asked by.
    for url in [
        "https://en.wikipedia.org/wiki/Berlin",
        "http://EN.wikipedia.org:80/wiki/Berlin",
    ] {
        let at = format!("/sitelinks/resolve?url={}", enc(url));
        let (status, v) = w.anon.rest("GET", &at, None).await;
        assert_eq!((status, &v["id"]), (200, &json!("WDQ64")), "{url}: {v}");
        assert_eq!(v["title"], "Item:WDQ64", "{v}");
    }
    let earth = format!("/sitelinks/resolve?url={}", enc(&en("Earth")));
    let nowhere = format!("/sitelinks/resolve?url={}", enc(&en("Nowhere")));
    assert_eq!(w.anon.rest("GET", &earth, None).await.1["id"], items[0]);
    let (status, v) = w.anon.rest("GET", &nowhere, None).await;
    assert_eq!((status, &v["code"]), (404, &json!("unresolved")), "{v}");

    // An item the caller may not read is in neither, and its link is not there.
    let hide = json!({"restrictions": {"read": {"group": "owner"}}, "reason": "test"});
    let (status, v) = w
        .owner
        .rest(
            "PUT",
            &format!("/acl/entity/{}", items[0]),
            Some(hide.clone()),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(w.owner.links_to("host=enwiki", 1).await, english);
    let hidden = english.remove(0);
    assert_eq!(w.anon.links_to("host=enwiki", 1).await, english);
    assert_eq!(w.anon.rest("GET", &earth, None).await.0, 404);
    assert_eq!(w.owner.rest("GET", &earth, None).await.0, 200);
    let one = format!("/entity/{}/sitelinks/enwiki", items[0]);
    let (status, v) = w.anon.rest("GET", &one, None).await;
    assert_eq!(
        (status, &v["code"]),
        (404, &json!("entity-not-found")),
        "{v}"
    );

    // A mirror's link to a page the tenant's item has is not the mirror's any more, and a
    // page of the list goes on past one that is left out.
    sync_dump(
        &w.database,
        &[mirrored(
            "Q65",
            &json!({"museum.example": link("museum.example", "/1")}),
        )],
        "two",
    )
    .await;
    assert_eq!(
        w.anon.links_to("host=museum.example&parents=1", 1).await,
        museum
    );

    // The wiki's own alias names its host and the links to it; a host its list refuses has
    // none.
    w.owner
        .sets(
            "tenant",
            &json!({"sitelinks.aliases": [
            {"id": "museumwiki", "host": "museum.example", "path": "/$1"}]}),
        )
        .await;
    let (_, v) = w.anon.rest("GET", "/sitelinks?host=museumwiki", None).await;
    assert_eq!(v["links"][0]["sitelink"]["site"], "museumwiki", "{v}");
    assert_eq!(v["links"][0]["sitelink"]["title"], "1", "{v}");
    let named = format!("/entity/{}/sitelinks/museumwiki", items[1]);
    let (status, v) = w.anon.rest("GET", &named, None).await;
    assert_eq!((status, &v["sitelink"]["title"]), (200, &json!("1")), "{v}");
    w.owner
        .sets("tenant", &json!({"sitelinks.hosts": ["a.museum.example"]}))
        .await;
    assert_eq!(
        w.anon.links_to("host=museum.example&parents=1", 1).await,
        museum[..1]
    );
    assert_eq!(w.anon.links_to("host=a.museum.example", 1).await, []);
    let refused = enc("https://a.museum.example/2");
    let at = format!("/sitelinks/resolve?url={refused}");
    assert_eq!(w.anon.rest("GET", &at, None).await.0, 404);
    let put = Some(json!({"title": "/4"}));
    let (status, v) = w
        .owner
        .rest(
            "PUT",
            &format!("/entity/{}/sitelinks/a.museum.example", items[1]),
            put,
        )
        .await;
    assert_eq!(
        (status, &v["code"]),
        (403, &json!("ts-sitelink-denied")),
        "{v}"
    );
    assert!(v.get("denied").is_some(), "{v}");

    // A private wiki says nothing of its links or its aliases to an outsider.
    let (status, v) = w
        .owner
        .rest("PUT", &format!("/acl/tenant/{TENANT}"), Some(hide))
        .await;
    assert_eq!(status, 200, "{v}");
    for at in [
        "/sitelinks?host=museumwiki",
        "/sitelinks?host=nosuchwiki",
        &earth,
    ] {
        assert_eq!(w.anon.rest("GET", at, None).await.0, 403, "{at}");
    }
    assert_eq!(w.owner.links_to("host=enwiki", 5).await[0], hidden);
}

const FEATURED: &str = "WDQ17437796";
const GOOD: &str = "WDQ17437798";

/// The title and badges of an item's link to the English Wikipedia, as it is shown.
async fn badged(c: &mut Browser, item: &str) -> (String, Vec<String>) {
    let r = c
        .api(&format!("action=wbgetentities&props=sitelinks&ids={item}"))
        .await;
    let link = &r["entities"][item]["sitelinks"]["enwiki"];
    let badges = link["badges"].as_array().unwrap_or_else(|| panic!("{r}"));
    (
        link["title"].as_str().unwrap().to_string(),
        badges
            .iter()
            .map(|b| b.as_str().unwrap().to_string())
            .collect(),
    )
}

// 0026 §4 (A23); 06 §4.5: an item's link shows the badges of every graph that links its page.
// The wiki's own are all an edit stores: a mirror's come and go with the mirror, and are not
// taken away here.
#[tokio::test]
async fn badges_are_merged_across_graphs() {
    badges_merge(false).await;
}

#[tokio::test]
async fn badges_are_merged_over_the_shared_cache() {
    badges_merge(true).await;
}

#[allow(clippy::too_many_lines)]
async fn badges_merge(cached: bool) {
    let name = if cached {
        "tssitelinks_badges_cached"
    } else {
        "tssitelinks_badges"
    };
    let Some(mut w) = wiki_with(name, cached).await else {
        return;
    };
    let mars = |title: &str, badges: &[&str]| {
        mirrored(
            "Q111",
            &json!({"enwiki": {"site": "enwiki", "title": title,
                "badges": badges.iter().map(|b| b.trim_start_matches("WD")).collect::<Vec<_>>()}}),
        )
    };
    sync_dump(
        &w.database,
        &[
            mars("Mars", &[GOOD]),
            mirrored("Q17437798", &json!({})),
            mirrored("Q17437796", &json!({})),
        ],
        "two",
    )
    .await;
    let o = &mut w.owner;
    let id = "WDQ111";
    let is = |title: &str, badges: &[&str]| {
        let badges: Vec<String> = badges.iter().map(ToString::to_string).collect();
        (title.to_string(), badges)
    };
    let set = |badges: &'static str| [("id", id), ("linksite", "enwiki"), ("badges", badges)];
    assert_eq!(badged(o, id).await, is("Mars", &[GOOD]));

    // The mirror's badge is not taken away, whatever is put in its place.
    for badges in ["", FEATURED] {
        let r = o.write("wbsetsitelink", &set(badges)).await;
        assert_eq!(code(&r), "ts-foreign-sitelink", "{r}");
        assert_eq!(
            r["error"]["foreign"],
            json!({"graph": "mirror/wikidata", "entity": id, "host": "en.wikipedia.org",
                "badges": [GOOD]}),
            "{r}"
        );
    }
    // One of the wiki's own joins it, on the page, in the data and in the RDF.
    let both = "WDQ17437796|WDQ17437798";
    let r = o.write("wbsetsitelink", &set(both)).await;
    assert_eq!(
        r["entity"]["sitelinks"]["enwiki"]["badges"],
        json!([FEATURED, GOOD]),
        "{r}"
    );
    let first = r["entity"]["lastrevid"].as_u64().unwrap();
    assert_eq!(badged(o, id).await, is("Mars", &[FEATURED, GOOD]));
    let nt = o.get(&format!("/wiki/Special:EntityData/{id}.nt")).await;
    let drawn = |badge: &str| {
        let badge = badge.trim_start_matches("WD");
        nt.body
            .lines()
            .filter(|l| l.contains("ontology#badge>") && l.contains(&format!("/{badge}> .")))
            .count()
    };
    assert_eq!((drawn(FEATURED), drawn(GOOD)), (1, 1), "{}", nt.body);
    // What was there already is no edit, nor is an entity sent back as it was read before
    // the mirror gave the badge.
    for data in [
        json!({"enwiki": {"site": "enwiki", "title": "Mars", "badges": [GOOD, FEATURED]}}),
        json!({"enwiki": {"site": "enwiki", "title": "Mars", "badges": [FEATURED]}}),
    ] {
        let data = json!({"sitelinks": data}).to_string();
        let r = o
            .write("wbeditentity", &[("id", id), ("data", &data)])
            .await;
        assert_eq!(r["entity"]["lastrevid"], first, "{r}");
        assert_eq!(
            r["entity"]["sitelinks"]["enwiki"]["badges"],
            json!([FEATURED, GOOD]),
            "{r}"
        );
    }

    // The mirror's badge goes when the mirror lets it go: no copy of it was stored.
    sync_dump(&w.database, &[mars("Mars", &[])], "three").await;
    drain(&w.database).await;
    assert_eq!(badged(o, id).await, is("Mars", &[FEATURED]));
    // And joins the link again, where the wiki's own can go by either module.
    sync_dump(&w.database, &[mars("Mars", &[GOOD])], "four").await;
    drain(&w.database).await;
    assert_eq!(badged(o, id).await, is("Mars", &[FEATURED, GOOD]));
    let data = json!({"sitelinks": [{"site": "enwiki", "title": "Mars", "badges": []}]});
    let r = o
        .write("wbeditentity", &[("id", id), ("data", &data.to_string())])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(badged(o, id).await, is("Mars", &[GOOD]));

    // A badge is of a page: another page has none of the mirror's.
    let at = format!("/entity/{id}/sitelinks/enwiki");
    let put = |title: &str, badges: Value| {
        let mut b = json!({"title": title});
        if !badges.is_null() {
            b["badges"] = badges;
        }
        Some(b)
    };
    let (status, v) = o.rest("PUT", &at, put("Mars (planet)", json!([]))).await;
    assert_eq!((status, &v["sitelink"]["badges"]), (200, &json!([])), "{v}");
    // A `PUT` that says none cannot be met on the mirror's page, and one that says nothing of
    // them gives the link none of the wiki's own, however often it is sent.
    let (status, v) = o.rest("PUT", &at, put("Mars", json!([]))).await;
    assert_eq!(
        (status, &v["code"]),
        (409, &json!("ts-foreign-sitelink")),
        "{v}"
    );
    for _ in 0..2 {
        let (status, v) = o.rest("PUT", &at, put("Mars", Value::Null)).await;
        assert_eq!(
            (status, &v["sitelink"]["badges"]),
            (200, &json!([GOOD])),
            "{v}"
        );
    }

    // An item of the wiki's own that is the same thing as the mirror's badge is that badge.
    let r = o
        .write(
            "wbeditentity",
            &[
                ("new", "item"),
                ("ts-sameas", GOOD),
                (
                    "data",
                    r#"{"labels":{"en":{"language":"en","value":"Good article here"}}}"#,
                ),
            ],
        )
        .await;
    let ours = r["entity"]["id"].as_str().unwrap_or_else(|| panic!("{r}"));
    o.sets(
        "tenant",
        &json!({"badges.local": [{"item": ours, "source": "stored"}]}),
    )
    .await;
    let r = o
        .write(
            "wbsetsitelink",
            &[("id", id), ("linksite", "enwiki"), ("badges", ours)],
        )
        .await;
    assert_eq!(
        r["entity"]["sitelinks"]["enwiki"]["badges"],
        json!([ours]),
        "{r}"
    );
    drain(&w.database).await;
    assert_eq!(badged(o, id).await, is("Mars", &[ours]));
    common::rebuilds_alike(&w.database, TENANT).await;
}

impl Browser {
    /// Writes a page of the wiki, and answers its ID.
    async fn page(&mut self, title: &str, text: &str) -> u64 {
        let r = self
            .write("edit", &[("title", title), ("text", text)])
            .await;
        r["edit"]["pageid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{r}"))
    }

    /// The title and URL an entity's link to the wiki itself is given, from its JSON.
    async fn own_page(&mut self, id: &str) -> Option<(String, String)> {
        let r = self
            .api(&format!(
                "action=wbgetentities&props=sitelinks/urls&ids={id}"
            ))
            .await;
        let l = &r["entities"][id]["sitelinks"][HOST];
        Some((
            l["title"].as_str()?.to_string(),
            l["url"].as_str()?.to_string(),
        ))
    }
}

/// The URL of a page here, whose project namespace has the wiki's name.
fn own_url(title: &str) -> String {
    let title = title.replace("Project:", "wiki:");
    format!("https://{HOST}/wiki/{title}")
}

/// The entity's link to the wiki itself, as the newest record of it stores it.
async fn stored_url(w: &Wiki, item: &str) -> Vec<String> {
    let sql = "SELECT url_key FROM view.sitelink WHERE tenant = $1 AND entity_id = $2 ORDER BY 1";
    let rows = w.db.query(sql, &[&TENANT, &item]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// 06 §4.6; 0038 §6 (A20): a link to a page here is stored by the page's address, whatever it
// is written by, and is read with the title the page has; it follows a move, goes while the
// page is deleted or hidden, and comes back with it.
#[tokio::test]
async fn a_link_to_the_wikis_own_page_follows_it() {
    own_page_follows(false).await;
}

#[tokio::test]
async fn a_link_to_the_wikis_own_page_follows_it_over_the_shared_cache() {
    own_page_follows(true).await;
}

#[allow(clippy::too_many_lines)]
async fn own_page_follows(cached: bool) {
    let name = if cached { "tssitelinksownc_test" } else { DB };
    let Some(mut w) = wiki_with(name, cached).await else {
        return;
    };
    let page = w.owner.page("Project:Foo bar", "text").await;
    let other = w.owner.page("Project:Other", "text").await;
    let address = format!("https://{HOST}/page/{page}");
    let item = w.owner.new_item(&json!({})).await;

    // Every way to name the page stores its address.
    let index = format!("https://{HOST}/w/index.php?title=Project:Foo_bar");
    let urls = [
        own_url("Project:Foo_bar#a"),
        format!("https://{HOST}/wiki/Project:Foo_bar"),
        index,
        address.clone(),
    ];
    for url in &urls {
        let r = w
            .owner
            .write("wbsetsitelink", &[("id", &item), ("linkurl", url)])
            .await;
        assert_eq!(r["success"], 1, "{url}: {r}");
        let l = &r["entity"]["sitelinks"][HOST];
        assert_eq!(l["url"], own_url("Project:Foo_bar"), "{url}: {r}");
        let stored = stored_url(&w, &item).await;
        assert!(
            stored.len() == 1 && stored[0].ends_with(&format!("{HOST}/page/{page}")),
            "{url}: {stored:?}"
        );
    }
    let r = w
        .owner
        .write(
            "wbsetsitelink",
            &[
                ("id", &item),
                ("linksite", HOST),
                ("linktitle", "project:foo bar"),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let (title, url) = w.anon.own_page(&item).await.expect("the link");
    assert_eq!(url, own_url("Project:Foo_bar"));
    for (site, title) in [(HOST, title.as_str()), (HOST, "Project:Foo bar")] {
        let found = w.anon.item_at(site, title).await;
        assert_eq!(found.as_deref(), Some(item.as_str()), "{site} {title}");
    }

    // The address goes to the page.
    let (status, to) = w.anon.follow(&format!("/page/{page}")).await;
    assert_eq!((status, to.as_str()), (302, "/wiki/wiki:Foo_bar"));
    for none in ["/page/999999", "/page/x"] {
        assert_eq!(w.anon.follow(none).await.0, 404, "{none}");
    }

    // The page is on one item, by either name; what is sent back as read changes nothing.
    let second = w.owner.new_item(&json!({})).await;
    for url in &urls {
        let r = w
            .owner
            .write("wbsetsitelink", &[("id", &second), ("linkurl", url)])
            .await;
        assert_eq!(code(&r), "sitelink-conflict", "{url}: {r}");
        assert!(r.to_string().contains(&item), "{url}: {r}");
    }
    let read = w
        .owner
        .api(&format!("action=wbgetentities&ids={item}"))
        .await;
    let before = read["entities"][&item]["lastrevid"].clone();
    let data = json!({"sitelinks": read["entities"][&item]["sitelinks"]}).to_string();
    let r = w
        .owner
        .write("wbeditentity", &[("id", &item), ("data", &data)])
        .await;
    assert_eq!(r["entity"]["lastrevid"], before, "{r}");

    // What is no page to link to is refused alike.
    for (url, named) in [
        (own_url("Project:Nowhere"), "wiki:Nowhere"),
        (own_url("Project_talk:Foo_bar"), "alk:Foo bar"),
        (own_url(&format!("Item:{item}")), ""),
        (format!("https://{HOST}/page/999999"), "999999"),
        (format!("https://{HOST}/"), ""),
    ] {
        let r = w
            .owner
            .write("wbsetsitelink", &[("id", &second), ("linkurl", &url)])
            .await;
        assert_eq!(code(&r), "ts-sitelink-no-page", "{url}: {r}");
        assert!(r["error"]["info"].as_str().unwrap().contains(named), "{r}");
    }

    let at = format!("/entity/{second}/sitelinks/{HOST}");
    let body = json!({"url": own_url("Project:Nowhere")});
    let (status, v) = w.owner.rest("PUT", &at, Some(body)).await;
    assert_eq!(
        (status, &v["code"]),
        (400, &json!("ts-sitelink-no-page")),
        "{v}"
    );

    // A move: no record of the item is written, and every answer has the new title. The
    // former title is a redirect, which still names the page.
    let moves = [("from", "Project:Foo bar"), ("to", "Project:Baz")];
    let r = w.owner.write("move", &moves).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    let (_, url) = w.anon.own_page(&item).await.expect("the link");
    assert_eq!(url, own_url("Project:Baz"));
    for title in ["Project:Baz", "Project:Foo bar"] {
        let found = w.anon.item_at(HOST, title).await;
        assert_eq!(found.as_deref(), Some(item.as_str()), "{title}");
    }
    let now = w
        .anon
        .api(&format!("action=wbgetentities&ids={item}"))
        .await;
    assert_eq!(now["entities"][&item]["lastrevid"], before, "{now}");
    let (_, to) = w.anon.follow(&format!("/page/{page}")).await;
    assert_eq!(to, "/wiki/wiki:Baz");
    let listed = w.anon.links_to(&format!("host={HOST}"), 5).await;
    assert_eq!(listed, [(item.clone(), own_url("Project:Baz"))]);

    // Deleted, it is shown to nobody, and is there again with the page.
    let r = w.owner.write("delete", &[("title", "Project:Baz")]).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    assert_eq!(w.anon.own_page(&item).await, None);
    assert_eq!(w.anon.follow(&format!("/page/{page}")).await.0, 404);
    assert!(w.anon.links_to(&format!("host={HOST}"), 5).await.is_empty());
    assert_eq!(w.anon.item_at(HOST, "Project:Baz").await, None);
    let r = w.owner.write("undelete", &[("title", "Project:Baz")]).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    assert_eq!(w.anon.own_page(&item).await.unwrap().1, url);

    // Restricted, likewise; and it can be linked by nobody.
    let board = json!({"restrictions": {"read": {"group": "owner"}}});
    let (status, v) = w
        .owner
        .rest("PUT", &format!("/acl/page/{page}"), Some(board.clone()))
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(w.anon.own_page(&item).await, None);
    assert_eq!(w.anon.follow(&format!("/page/{page}")).await.0, 404);
    let (status, v) = w
        .owner
        .rest("PUT", &format!("/acl/page/{other}"), Some(board))
        .await;
    assert_eq!(status, 200, "{v}");
    let url = own_url("Project:Other");
    let r = w
        .owner
        .write("wbsetsitelink", &[("id", &second), ("linkurl", &url)])
        .await;
    assert_eq!(code(&r), "ts-sitelink-no-page", "{r}");
    common::rebuilds_alike(&w.database, TENANT).await;
}

impl Browser {
    /// The status of a page, and where it sends the reader.
    async fn follow(&mut self, path: &str) -> (u16, String) {
        let req = Request::builder()
            .uri(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let r = self.router.clone().oneshot(req).await.unwrap();
        let to = r.headers().get(header::LOCATION);
        let to = to.map_or("", |v| v.to_str().unwrap()).to_string();
        (r.status().as_u16(), to)
    }
}

// 06 §4.5, §4.6 (0038 A20): a bulk job's links are stored and refused as an edit's are, the
// wiki's own alias names its pages, and a mirror's link to a page here loses it to the
// wiki's own item, which it names by its title.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_bulk_job_and_a_mirror_link_the_wikis_own_pages() {
    let Some(mut w) = wiki(DB).await else { return };
    let ids = [
        w.owner.page("Project:One", "text").await,
        w.owner.page("Project:Two", "text").await,
    ];
    let create = |handle: &str, url: &str| {
        let links = json!({HOST: {"site": HOST, "title": "", "badges": [], "url": url}});
        json!({"op": "create", "ref": handle, "entity": {"type": "item", "id": handle,
            "labels": {}, "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": links}})
    };
    let out = run_job(
        &w,
        &[
            json!({"job": {"source": "own-pages", "graph": "local"}}),
            create("$a", &own_url("Project:One")),
            create("$b", &own_url("Project:Nowhere")),
            create("$c", &format!("https://{HOST}/page/{}", ids[0])),
        ],
    )
    .await;
    let rejected: Vec<_> = out
        .rejects
        .iter()
        .map(|r| (r.line, r.reason.as_str()))
        .collect();
    assert_eq!(rejected.len(), 2, "{rejected:?}");
    assert!(rejected[0].0 == 3 && rejected[0].1.ends_with("(ts-sitelink-no-page)"));
    assert!(rejected[1].0 == 4 && rejected[1].1.contains("sitelink-conflict"));
    let one = out.ids["$a"].to_string();
    let stored = stored_url(&w, &one).await;
    assert!(
        stored[0].ends_with(&format!("/page/{}", ids[0])),
        "{stored:?}"
    );

    // Under the wiki's own alias for its host.
    let own = json!([{"id": "homewiki", "host": HOST}]);
    w.owner
        .sets("tenant", &json!({"sitelinks.aliases": own}))
        .await;
    let r = w
        .owner
        .api(&format!("action=wbgetentities&ids={one}&props=sitelinks"))
        .await;
    let l = &r["entities"][&one]["sitelinks"]["homewiki"];
    assert_eq!(l["title"], "wiki:One", "{r}");
    let two = w
        .owner
        .new_item(&json!({"sitelinks": {"homewiki": link("homewiki", "Project:Two")}}))
        .await;
    let found = w.anon.item_at("homewiki", "Project:Two").await;
    assert_eq!(found.as_ref(), Some(&two));

    // A mirror names both pages and a third, and loses the two.
    let theirs = |title: &str| {
        json!({"my_wiki": {"site": "my_wiki", "title": title, "badges": [],
            "url": own_url(title)}})
    };
    sync_dump(
        &w.database,
        &[
            mirrored("Q405", &theirs("Project:One")),
            mirrored("Q406", &theirs("Project:Three")),
        ],
        "mirror",
    )
    .await;
    drain(&w.database).await;
    assert_eq!(w.anon.linked("WDQ405").await, [""; 0]);
    assert_eq!(w.anon.linked("WDQ406").await, ["homewiki"]);
    let found = w.anon.item_at("homewiki", "Project:One").await;
    assert_eq!(found.as_ref(), Some(&one));
    let lost = |id: &str, title: &str| [(format!("Item:{id}"), own_url(title))];
    let listed = report(&mut w.anon, "SitelinkConflicts").await;
    assert_eq!(listed, lost("WDQ405", "Project:One"));

    // The page moves away: the mirror's item has the title nothing holds, and loses the one
    // that the page has now.
    let moved = [
        ("from", "Project:One"),
        ("to", "Project:Three"),
        ("noredirect", "1"),
    ];
    let r = w.owner.write("move", &moved).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    drain(&w.database).await;
    assert_eq!(w.anon.linked("WDQ405").await, ["homewiki"]);
    assert_eq!(w.anon.linked("WDQ406").await, [""; 0]);
    let listed = report(&mut w.anon, "SitelinkConflicts").await;
    assert_eq!(listed, lost("WDQ406", "Project:Three"));
    // A rebuild queues the mirror's items again, as an edit does.
    let before = common::views(&w.database, TENANT).await;
    common::rebuild(&w.database).await;
    drain(&w.database).await;
    common::alike(&before, &common::views(&w.database, TENANT).await);
}

// 06 §4.5, §4.6 (0026 A19, A25): a sync that brings a mirror's link to a page of the wiki's
// own, which the wiki's item names by its address, has the worker give the wiki its own row of
// the mirror's item, so that the link is not read from what every wiki shares; and another
// wiki is given none. The report lists it under the URL the mirror has, a redirect's among
// them, and not one to a page that not everyone may read.
#[tokio::test]
async fn a_mirrors_link_to_the_wikis_own_page_gives_way() {
    gives_way(false).await;
}

#[tokio::test]
async fn a_mirrors_link_to_the_wikis_own_page_gives_way_over_the_shared_cache() {
    gives_way(true).await;
}

async fn gives_way(cached: bool) {
    let name = if cached { "tssitelinkswayc_test" } else { DB };
    let Some(mut w) = wiki_with(name, cached).await else {
        return;
    };
    let mut items = Vec::new();
    let mut pages = Vec::new();
    for title in ["Project:Café one", "Project:Kept"] {
        pages.push(w.owner.page(title, "text").await);
        let links = json!({HOST: link(HOST, title)});
        items.push(w.owner.new_item(&json!({"sitelinks": links})).await);
    }
    w.owner
        .page("Project:Former", "#REDIRECT [[Project:Café one]]")
        .await;
    let board = json!({"restrictions": {"read": {"group": "owner"}}});
    let at = format!("/acl/page/{}", pages[1]);
    let (status, v) = w.owner.rest("PUT", &at, Some(board)).await;
    assert_eq!(status, 200, "{v}");
    let urls = [
        ("Q501", format!("https://{HOST}/wiki/wiki:Caf%C3%A9_one")),
        ("Q502", own_url("Project:Former")),
        ("Q503", own_url("Project:Kept")),
        ("Q504", own_url("Project:Nowhere")),
    ];
    let theirs = |(id, url): &(&str, String)| {
        let site = json!({"my_wiki": {"site": "my_wiki", "title": "Theirs", "badges": [],
            "url": url}});
        mirrored(id, &site)
    };
    let entities: Vec<Value> = urls.iter().map(theirs).collect();
    sync_dump(&w.database, &entities, &format!("way-{cached}")).await;
    drain(&w.database).await;
    for (id, shown) in [
        ("WDQ501", false),
        ("WDQ502", false),
        ("WDQ503", true),
        ("WDQ504", true),
    ] {
        assert_eq!(!w.anon.linked(id).await.is_empty(), shown, "{id}");
        let rows =
            w.db.query(
                "SELECT tenant FROM view.entity WHERE id = $1 ORDER BY 1",
                &[&id],
            )
            .await
            .unwrap();
        let rows: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        let expected: &[&str] = if shown { &[""] } else { &["", TENANT] };
        assert_eq!(rows, expected, "{id}");
    }
    let listed = report(&mut w.anon, "SitelinkConflicts").await;
    assert_eq!(
        listed,
        [
            ("Item:WDQ501".to_string(), urls[0].1.clone()),
            ("Item:WDQ502".to_string(), urls[1].1.clone()),
        ]
    );
    let got = w
        .anon
        .api("action=query&list=querypage&qppage=SitelinkConflicts")
        .await;
    for row in got["query"]["querypage"]["results"].as_array().unwrap() {
        assert_eq!(row["ts-target"], format!("Item:{}", items[0]), "{got}");
    }

    // The mirror lets its link go, or the wiki does: the wiki needs no row of its own.
    sync_dump(
        &w.database,
        &[mirrored("Q501", &json!({}))],
        &format!("way-gone-{cached}"),
    )
    .await;
    drain(&w.database).await;
    let listed = report(&mut w.anon, "SitelinkConflicts").await;
    assert_eq!(listed, [("Item:WDQ502".to_string(), urls[1].1.clone())]);
    let r = w
        .owner
        .write("wbsetsitelink", &[("id", &items[0]), ("linksite", HOST)])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    drain(&w.database).await;
    assert!(!w.anon.linked("WDQ502").await.is_empty());
    let listed = report(&mut w.anon, "SitelinkConflicts").await;
    assert!(listed.is_empty(), "{listed:?}");
}

// 18 §3.5; 06 §4.5: the lookup by a URL goes past an item its caller may not read to one that
// has the page too, as the lookup by a site and a title does.
#[tokio::test]
async fn a_page_is_resolved_to_an_item_its_reader_may_read() {
    let Some(mut w) = wiki(DB).await else { return };
    let lune = json!({"frwiki": link("frwiki", "Lune")});
    let item = w.owner.new_item(&json!({"sitelinks": lune})).await;
    let board = json!({"restrictions": {"read": {"group": "owner"}}});
    let at = format!("/acl/entity/{item}");
    let (status, v) = w.owner.rest("PUT", &at, Some(board)).await;
    assert_eq!(status, 200, "{v}");
    let at = format!(
        "/sitelinks/resolve?url={}",
        enc("https://fr.wikipedia.org/wiki/Lune")
    );
    assert_eq!(w.anon.rest("GET", &at, None).await.0, 404);
    sync_dump(&w.database, &[mirrored("Q405", &lune)], "resolve").await;
    drain(&w.database).await;
    for (c, found) in [(&mut w.owner, item.as_str()), (&mut w.anon, "WDQ405")] {
        let (status, v) = c.rest("GET", &at, None).await;
        assert_eq!((status, v["id"].as_str()), (200, Some(found)), "{v}");
        let named = c.item_at("frwiki", "Lune").await;
        assert_eq!(named.as_deref(), Some(found));
    }
}

// 06 §4.6 (0026 A26): on a wiki with an alias for its own host, an entity sent back as it was
// read leaves a mirror's link to the wiki as it is, whatever form its title has there, and
// whether or not the page is here. Named as another page, the link is the wiki's own.
#[tokio::test]
async fn a_mirrors_link_sent_back_stays_the_mirrors() {
    let Some(mut w) = wiki(DB).await else { return };
    let page = w.owner.page("Project:One", "text").await;
    let own = json!([{"id": "homewiki", "host": HOST}]);
    w.owner
        .sets("tenant", &json!({"sitelinks.aliases": own}))
        .await;
    // Under another case than a title is read into.
    let theirs = [
        ("Q601", format!("https://{HOST}/wiki/project:one")),
        ("Q602", format!("https://{HOST}/wiki/project:nowhere")),
        ("Q603", own_url("Project:Nowhere")),
    ];
    let entities: Vec<Value> = theirs
        .iter()
        .map(|(id, url)| {
            let site = json!({HOST: {"site": HOST, "title": "x", "badges": [], "url": url}});
            mirrored(id, &site)
        })
        .collect();
    sync_dump(&w.database, &entities, "echo").await;
    drain(&w.database).await;
    for (id, url) in &theirs {
        let id = format!("WD{id}");
        let read = w
            .owner
            .api(&format!("action=wbgetentities&props=sitelinks&ids={id}"))
            .await;
        let links = read["entities"][&id]["sitelinks"].clone();
        assert_eq!(links["homewiki"]["url"], *url, "{read}");
        // As it was read, and by the two that name the page alone.
        let mut bare = links.clone();
        bare["homewiki"].as_object_mut().unwrap().remove("url");
        for sent in [links.clone(), bare, json!([{"url": url}])] {
            let data = json!({"sitelinks": sent}).to_string();
            let r = w
                .owner
                .write("wbeditentity", &[("id", &id), ("data", &data)])
                .await;
            assert_eq!(r["success"], 1, "{data}: {r}");
            let own = "SELECT count(*) FROM view.sitelink WHERE tenant = $1 AND entity_id = $2
                        AND graph = 'local'";
            let own: i64 = w.db.query_one(own, &[&TENANT, &id]).await.unwrap().get(0);
            assert_eq!(own, 0, "{data}: {r}");
        }
    }
    let data = json!({"sitelinks": [{"site": "homewiki", "title": "Project:One"}]}).to_string();
    let r = w
        .owner
        .write("wbeditentity", &[("id", "WDQ602"), ("data", &data)])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let stored = stored_url(&w, "WDQ602").await;
    let address = format!("/page/{page}");
    assert!(stored.iter().any(|u| u.ends_with(&address)), "{stored:?}");
}

// 0026 §7 (A13, A27); 18 §3.5: badges changed alone on a link that no reader is shown, its
// page being deleted or its host refused, leave it where it is, and the answer says so: the
// link as it is stored, and not that it was removed.
#[tokio::test]
async fn a_link_that_is_not_shown_is_not_said_to_be_removed() {
    let Some(mut w) = wiki(DB).await else { return };
    let o = &mut w.owner;
    let page = o.page("Project:Going", "text").await;
    let links = json!({HOST: link(HOST, "Project:Going"), "enwiki": link("enwiki", "Earth")});
    let item = o.new_item(&json!({"sitelinks": links})).await;
    let r = o.write("delete", &[("title", "Project:Going")]).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    o.sets("tenant", &json!({"sitelinks.hosts": ["wikipedia.org"]}))
        .await;
    assert!(o.linked(&item).await.is_empty());
    for (site, url) in [
        (HOST, format!("https://{HOST}/page/{page}")),
        ("enwiki", "https://en.wikipedia.org/wiki/Earth".to_string()),
    ] {
        let badge = "WDQ17437796";
        let r = o
            .write(
                "wbsetsitelink",
                &[("id", &item), ("linksite", site), ("badges", badge)],
            )
            .await;
        let told = &r["entity"]["sitelinks"][site];
        assert!(told.get("removed").is_none(), "{site}: {r}");
        assert_eq!(told["badges"], json!([badge]), "{site}: {r}");
        assert_eq!(told["url"], url, "{site}: {r}");
    }
    // The same by the other route, and what is removed is still said to be.
    let at = format!("/entity/{item}/sitelinks/enwiki");
    let (status, v) = o.rest("PUT", &at, Some(json!({"title": "Earth"}))).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["sitelink"]["title"], "Earth", "{v}");
    for site in [HOST, "enwiki"] {
        let r = o
            .write("wbsetsitelink", &[("id", &item), ("linksite", site)])
            .await;
        let told = &r["entity"]["sitelinks"][site];
        assert!(told.get("removed").is_some(), "{site}: {r}");
    }
    assert!(stored_url(&w, &item).await.is_empty());
}

// 02 §5.5, §6.4; 0038 §6, §11 (A20, A21): in a dump, the entity's own RDF and the stream a page's
// node is its address, with its title and URL, and the stream follows a move and a deletion.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_wikis_own_pages_are_named_by_address_in_rdf() {
    use triplespace_rdf::updates;
    let Some(mut w) = wiki(DB).await else { return };
    let dumps = std::env::temp_dir().join(format!("tssitelinks-own-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    let o = &mut w.owner;
    o.sets("tenant", &json!({"updates.enabled": true})).await;
    updates::reconcile(&w.db).await.unwrap();
    drain(&w.database).await;
    let ids = [
        o.page("Project:One", "text").await,
        o.page("Project:Two", "text").await,
    ];
    let mut items = Vec::new();
    for title in ["Project:One", "Project:Two"] {
        let links = json!({"sitelinks": {HOST: link(HOST, title)}});
        items.push(o.new_item(&links).await);
    }
    drain(&w.database).await;
    let (from, mut store) = dumped(&w.database, &dumps).await;
    let says = |page: u64, url: &str| {
        format!(
            "<https://{HOST}/page/{page}> <http://schema.org/url> <{}> .",
            own_url(url)
        )
    };
    let node = format!("<https://{HOST}/page/{}>", ids[0]);
    assert!(store.contains(&says(ids[0], "Project:One")), "{store:#?}");
    assert!(store.contains(&format!(
        "{node} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://schema.org/WebPage> ."
    )));
    assert!(
        store
            .iter()
            .any(|l| l.starts_with(&node) && l.contains("\"wiki:One\""))
    );
    let doc = o
        .get(&format!("/wiki/Special:EntityData/{}.nt", items[0]))
        .await;
    assert!(
        doc.body.contains(&says(ids[0], "Project:One")),
        "{}",
        doc.body
    );

    let moved = [("from", "Project:One"), ("to", "Project:Uno")];
    let r = o.write("move", &moved).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    let r = o.write("delete", &[("title", "Project:Two")]).await;
    assert_eq!(r["error"], Value::Null, "{r}");
    drain(&w.database).await;
    let base = format!("https://{HOST}/");
    let events = updates::events(&w.db, TENANT, &base, &["resolved".into()], from.seq, 1000)
        .await
        .unwrap();
    for event in &events {
        // What is hidden leaves by patterns (02 §6.3).
        for pattern in event.retracted.iter().flat_map(|(_, p)| p) {
            let gone: Vec<String> = match pattern.strip_prefix("?s ") {
                Some(rest) => {
                    let tail = format!(" {}", rest.strip_suffix(" ?s ?p ?o .").unwrap());
                    let found = store.iter().filter_map(|l| l.strip_suffix(&tail));
                    found.map(str::to_string).collect()
                }
                None => vec![pattern.strip_suffix(" ?p ?o .").unwrap().to_string()],
            };
            store.retain(|l| !gone.iter().any(|s| l.starts_with(&format!("{s} "))));
        }
        for (_, delta) in &event.parts {
            for l in &delta.deleted {
                store.remove(l);
            }
            store.extend(delta.inserted.iter().cloned());
        }
    }
    let (_, want) = dumped(&w.database, &dumps).await;
    let missing: Vec<_> = want.difference(&store).collect();
    let extra: Vec<_> = store.difference(&want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:#?}; extra {extra:#?}"
    );
    assert!(want.contains(&says(ids[0], "Project:Uno")));
    assert!(
        !want
            .iter()
            .any(|l| l.contains(&format!("/page/{}>", ids[1])))
    );
    let _ = std::fs::remove_dir_all(&dumps);
}
