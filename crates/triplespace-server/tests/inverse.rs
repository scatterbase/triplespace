//! Statements projected through inverse properties (06 §7; 0116), end to end: an item
//! says a Wikipedia page cites it, and the page's remote entity, which nothing was ever
//! asserted about, lists the item as a work it cites. Between two items the projected
//! statement is in the target's resolved view, follows its source's rank, keeps its ID,
//! fuses with the same statement asserted by hand, and goes when its source goes.
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it. The test that holds a
//! restriction with L1 on needs `TRIPLESPACE_TEST_VALKEY_URL` beside it.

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
use triplespace_cli::{adopt, instance, role, source, worker};

const DB: &str = "tsinverse_test";
const TENANT: &str = "wiki";
const HOST: &str = "wiki.example";
const AUTH: &str = "auth.example";
/// A remote page nothing is ever asserted about.
const PAGE: &str = "remote:wikimedia:enwiki-p84699472";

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
    setup_with(name, false).await
}

/// [`setup`], the tenant adopting the wiki at its own base URL when `adopting`, with the
/// owner the dump's user 7.
async fn setup_with(name: &str, adopting: bool) -> Option<(String, PathBuf)> {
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
        adopt: adopting.then(|| format!("https://{HOST}/")),
        owner: adopting.then_some(7),
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file))
}

async fn site(database: &str, key_file: &std::path::Path) -> Router {
    router_of(app_of(database, key_file).await)
}

/// [`site`] with L1 on, at the database's cache epoch as the server takes it at start
/// (03 §9.4); `None` without a test Valkey.
async fn site_with_l1(database: &str, key_file: &std::path::Path) -> Option<Router> {
    let url = std::env::var("TRIPLESPACE_TEST_VALKEY_URL").ok()?;
    let l1 = triplespace_cache::L1::new(&triplespace_cache::settings::Checked {
        url,
        password: None,
        ca: None,
        timeout: triplespace_cache::settings::DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap();
    assert!(l1.probe().await, "the test Valkey answers");
    let db = triplespace_cli::common::connect(database).await.unwrap();
    l1.set_epoch(triplespace_cache::epoch::read(&db).await.unwrap());
    let app = app_of(database, key_file).await;
    assert!(app.set_l1(l1));
    Some(router_of(app))
}

async fn app_of(database: &str, key_file: &std::path::Path) -> App {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    App::new(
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
    .unwrap()
}

fn router_of(app: App) -> Router {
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

    /// A REST route under `/w/rest.php/triplespace/v0`, with a JSON body when given.
    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let g = self
            .send(
                method,
                &format!("/w/rest.php/triplespace/v0{path}"),
                body.map(|b| ("application/json".into(), b.to_string().into_bytes())),
            )
            .await;
        (
            g.status,
            serde_json::from_str(&g.body).unwrap_or(Value::Null),
        )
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

/// Applies what every queue holds (03 §6.2): the targets a composition queued.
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

async fn bind(database: &str, key_file: &std::path::Path, name: &str, properties: &[&str]) {
    role::run(role::RoleCommand::Set(role::Set {
        at: role::At {
            key_file: key_file.to_path_buf(),
            database: database.to_string(),
            tenant: TENANT.into(),
        },
        role: name.into(),
        properties: properties.iter().map(ToString::to_string).collect(),
        reason: "test".into(),
    }))
    .await
    .expect("the role is bound");
}

async fn count(database: &str, sql: &str) -> i64 {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query_one(sql, &[]).await.unwrap().get(0)
}

fn entity_value(kind: &str, id: &str) -> String {
    json!({"entity-type": kind, "id": id}).to_string()
}

// 0116 §1, §2, §3, §4, §5, §6.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_statement_projects_its_inverse_onto_the_entity_it_names() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf = owner.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    let new = async |owner: &mut Browser, kind: &str, data: Value| -> String {
        let r = owner
            .post_api(
                "action=wbeditentity",
                &format!(
                    "new={kind}&data={}&token={}",
                    enc(&data.to_string()),
                    enc(&csrf)
                ),
            )
            .await;
        r["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{r}"))
            .to_string()
    };
    let property = |label: &str, datatype: &str| json!({"labels": {"en": {"language": "en", "value": label}}, "datatype": datatype});
    let item = |label: &str| json!({"labels": {"en": {"language": "en", "value": label}}});
    let cited_by = new(
        &mut owner,
        "property",
        property("cited by wiki page", "wikibase-remote"),
    )
    .await;
    let cites = new(
        &mut owner,
        "property",
        property("cites work", "wikibase-item"),
    )
    .await;
    let has_part = new(
        &mut owner,
        "property",
        property("has part", "wikibase-item"),
    )
    .await;
    let part_of = new(&mut owner, "property", property("part of", "wikibase-item")).await;
    let inverse = new(
        &mut owner,
        "property",
        property("inverse property", "wikibase-property"),
    )
    .await;
    let from = new(
        &mut owner,
        "property",
        property("inferred from", "wikibase-item"),
    )
    .await;
    let from_statement = new(
        &mut owner,
        "property",
        property("inferred from statement", "string"),
    )
    .await;
    let series = new(&mut owner, "property", property("series ordinal", "string")).await;
    let work = new(&mut owner, "item", item("A newspaper clipping")).await;
    let whole = new(&mut owner, "item", item("A scrapbook")).await;
    let part = new(&mut owner, "item", item("A page of the scrapbook")).await;

    let claim = async |owner: &mut Browser, entity: &str, p: &str, value: String| -> Value {
        let r = owner
            .post_api(
                "action=wbcreateclaim",
                &format!(
                    "entity={}&property={p}&snaktype=value&value={}&token={}",
                    enc(entity),
                    enc(&value),
                    enc(&csrf)
                ),
            )
            .await;
        assert_eq!(r["success"], 1, "{r}");
        r["claim"].clone()
    };
    let page_claims = async |owner: &mut Browser| -> Value {
        owner
            .api(&format!("action=wbgetentities&ids={}", enc(PAGE)))
            .await["entities"][PAGE]["claims"]
            .clone()
    };
    // The statement is written first, with the pairs declared and no role bound: it
    // projects nothing.
    let source = claim(&mut owner, &work, &cited_by, entity_value("remote", PAGE)).await;
    claim(
        &mut owner,
        &cited_by,
        &inverse,
        entity_value("property", &cites),
    )
    .await;
    claim(
        &mut owner,
        &part_of,
        &inverse,
        entity_value("property", &has_part),
    )
    .await;
    drain(&database).await;
    assert!(
        page_claims(&mut owner)
            .await
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "the role is the switch (0116 §1)"
    );
    // 0116 §5 rule 3: binding the role reaches the statements already written.
    bind(&database, &key_file, "inverse-property", &[&inverse]).await;
    drain(&database).await;
    let unreferenced = page_claims(&mut owner).await;
    assert_eq!(
        unreferenced[&cites][0]["mainsnak"]["datavalue"]["value"]["id"], work,
        "{unreferenced}"
    );
    assert!(
        unreferenced[&cites][0]["references"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "no role, no added reference (0116 §3): {unreferenced}"
    );
    // And so does binding the roles the added reference is built from.
    bind(&database, &key_file, "inferred-from", &[&from]).await;
    bind(
        &database,
        &key_file,
        "inferred-from-statement",
        &[&from_statement],
    )
    .await;
    drain(&database).await;

    // 0116 §2 rule 7: the remote page was never written about; the item's statement makes
    // it present, with the inverse statement on it.
    let got = owner
        .api(&format!("action=wbgetentities&ids={}", enc(PAGE)))
        .await;
    let page = &got["entities"][PAGE];
    assert_eq!(page["type"], "remote", "{got}");
    let projected = &page["claims"][&cites];
    assert_eq!(projected.as_array().map(Vec::len), Some(1), "{got}");
    let projected = &projected[0];
    // 0116 §3: the subject is the value, the value the subject, the ID the target's own.
    assert_eq!(
        projected["mainsnak"]["datavalue"]["value"]["id"], work,
        "{projected}"
    );
    assert_eq!(projected["mainsnak"]["datatype"], "wikibase-item");
    assert_eq!(projected["rank"], "normal");
    assert!(
        projected["id"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{PAGE}$")),
        "{projected}"
    );
    // The added reference names the source entity and the source statement.
    let reference = &projected["references"][0]["snaks"];
    assert_eq!(
        reference[&from][0]["datavalue"]["value"]["id"], work,
        "{projected}"
    );
    assert_eq!(
        reference[&from_statement][0]["datavalue"]["value"], source["id"],
        "{projected}"
    );
    // The page bundle, which the site's `Remote:` page reads, carries it too.
    let bundle = owner
        .get(&format!("/w/rest.php/triplespace/v0/entity/{PAGE}/page"))
        .await;
    assert_eq!(bundle.status, StatusCode::OK, "{}", bundle.body);
    let bundle: Value = serde_json::from_str(&bundle.body).unwrap();
    assert_eq!(
        bundle["entity"]["claims"][&cites][0]["mainsnak"]["datavalue"]["value"]["id"], work,
        "{bundle}"
    );
    // The site's `Remote:` page shows the statement.
    let html = owner
        .get(&format!("/wiki/Remote:{}", &PAGE["remote:".len()..]))
        .await;
    assert_eq!(html.status, StatusCode::OK, "{}", html.body);
    assert!(html.body.contains("cites work"), "the property's label");
    assert!(
        html.body.contains("A newspaper clipping"),
        "the value's label"
    );
    // 0116 §7 rule 2: the provenance response names the source in a `derived` entry.
    let about = &bundle["provenance"]["statements"][projected["id"].as_str().unwrap()];
    assert_eq!(
        about["derived"],
        json!([{"kind": "inverse", "entity": work, "statement": source["id"], "property": cited_by}]),
        "{bundle}"
    );
    assert_eq!(about["graphs"], json!([]), "{bundle}");
    // The source's own page is as it was written.
    let got = owner.api(&format!("action=wbgetentities&ids={work}")).await;
    assert!(got["entities"][&work]["claims"][&cites].is_null(), "{got}");

    // 0116 §3, §4: between two items. The source's qualifiers and rank are carried.
    let asserted = owner
        .post_api(
            "action=wbsetclaim",
            &format!(
                "claim={}&token={}",
                enc(&json!({
                    "id": format!("{whole}$11111111-1111-4111-8111-111111111111"),
                    "type": "statement",
                    "rank": "deprecated",
                    "mainsnak": {"snaktype": "value", "property": has_part,
                        "datavalue": {"type": "wikibase-entityid",
                            "value": {"entity-type": "item", "id": part}}},
                    "qualifiers": {&series: [{"snaktype": "value", "property": series,
                        "datavalue": {"type": "string", "value": "3"}}]},
                })
                .to_string()),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(asserted["success"], 1, "{asserted}");
    drain(&database).await;
    let read = async |owner: &mut Browser, id: &str| -> Value {
        owner.api(&format!("action=wbgetentities&ids={id}")).await["entities"][id].clone()
    };
    let on_part = read(&mut owner, &part).await;
    let list = on_part["claims"][&part_of]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(list.len(), 1, "{on_part}");
    assert_eq!(list[0]["mainsnak"]["datavalue"]["value"]["id"], whole);
    assert_eq!(
        list[0]["rank"], "deprecated",
        "the source's rank: {on_part}"
    );
    assert_eq!(
        list[0]["qualifiers"][&series][0]["datavalue"]["value"], "3",
        "the source's qualifiers: {on_part}"
    );
    let projected_id = list[0]["id"].as_str().unwrap().to_string();
    assert!(
        projected_id.starts_with(&format!("{part}$")),
        "{projected_id}"
    );
    // 0116 §3: a change to the source's rank changes it in place, under the same ID.
    let mut again = asserted["claim"].clone();
    again["rank"] = json!("normal");
    let changed = owner
        .post_api(
            "action=wbsetclaim",
            &format!("claim={}&token={}", enc(&again.to_string()), enc(&csrf)),
        )
        .await;
    assert_eq!(changed["success"], 1, "{changed}");
    drain(&database).await;
    let on_part = read(&mut owner, &part).await;
    assert_eq!(on_part["claims"][&part_of][0]["id"], projected_id.as_str());
    assert_eq!(
        on_part["claims"][&part_of][0]["rank"], "normal",
        "{on_part}"
    );
    // 0116 §7 rule 3: a write to a projected statement goes to its source. A change of
    // value and a removal are refused, naming the source statement.
    let refused = owner
        .post_api(
            "action=wbsetclaimvalue",
            &format!(
                "claim={}&snaktype=value&value={}&token={}",
                enc(&projected_id),
                enc(&entity_value("item", &work)),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "ts-derived-statement",
        "{refused}"
    );
    assert_eq!(
        refused["error"]["derived"],
        json!({"kind": "inverse", "entity": whole, "statement": asserted["claim"]["id"],
            "property": has_part}),
        "{refused}"
    );
    let refused = owner
        .post_api(
            "action=wbremoveclaims",
            &format!("claim={}&token={}", enc(&projected_id), enc(&csrf)),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "ts-derived-statement",
        "{refused}"
    );
    // A change of rank alone is a correction, and is taken.
    let mut ranked = on_part["claims"][&part_of][0].clone();
    for rank in ["preferred", "normal"] {
        ranked["rank"] = json!(rank);
        let set = owner
            .post_api(
                "action=wbsetclaim",
                &format!("claim={}&token={}", enc(&ranked.to_string()), enc(&csrf)),
            )
            .await;
        assert_eq!(set["success"], 1, "{set}");
        let on_part = read(&mut owner, &part).await;
        assert_eq!(
            on_part["claims"][&part_of].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(on_part["claims"][&part_of][0]["id"], projected_id.as_str());
        assert_eq!(on_part["claims"][&part_of][0]["rank"], rank, "{on_part}");
    }
    // An entity no graph holds: an edit that echoes its projected statement writes
    // nothing, and one that changes it is refused.
    let mut echo = page_claims(&mut owner).await;
    let echoed = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "id={}&data={}&token={}",
                enc(PAGE),
                enc(&json!({"claims": echo}).to_string()),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(echoed["success"], 1, "{echoed}");
    assert_eq!(
        count(
            &database,
            "SELECT count(*) FROM view.entity WHERE id LIKE 'remote:%'"
        )
        .await,
        0,
        "the echo asserted nothing"
    );
    echo[&cites][0]["mainsnak"]["datavalue"]["value"] = json!({"entity-type": "item", "id": whole});
    let refused = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "id={}&data={}&token={}",
                enc(PAGE),
                enc(&json!({"claims": echo}).to_string()),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "ts-derived-statement",
        "{refused}"
    );
    // What is projected onto an entity projects nothing back (0116 §5 rule 5).
    let on_whole = read(&mut owner, &whole).await;
    assert_eq!(
        on_whole["claims"][&has_part].as_array().map(Vec::len),
        Some(1)
    );
    assert!(on_whole["claims"][&part_of].is_null(), "{on_whole}");

    // 0116 §4 rule 2: asserting the same statement by hand fuses, under the asserted ID
    // and with the references of both.
    let by_hand = owner
        .post_api(
            "action=wbsetclaim",
            &format!(
                "claim={}&token={}",
                enc(&json!({
                    "id": format!("{part}$22222222-2222-4222-8222-222222222222"),
                    "type": "statement",
                    "rank": "normal",
                    "mainsnak": {"snaktype": "value", "property": part_of,
                        "datavalue": {"type": "wikibase-entityid",
                            "value": {"entity-type": "item", "id": whole}}},
                    "qualifiers": {&series: [{"snaktype": "value", "property": series,
                        "datavalue": {"type": "string", "value": "3"}}]},
                })
                .to_string()),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(by_hand["success"], 1, "{by_hand}");
    drain(&database).await;
    let on_part = read(&mut owner, &part).await;
    let list = on_part["claims"][&part_of]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(list.len(), 1, "fused, not doubled: {on_part}");
    assert_eq!(list[0]["id"], by_hand["claim"]["id"]);
    assert!(
        !list[0]["references"][0]["snaks"][&from].is_null(),
        "the projected reference is kept: {on_part}"
    );
    // A fused statement's `derived` entry stands beside the graph that asserts it.
    let bundle = owner
        .get(&format!("/w/rest.php/triplespace/v0/entity/{part}/page"))
        .await;
    let bundle: Value = serde_json::from_str(&bundle.body).unwrap();
    let about = &bundle["provenance"]["statements"][by_hand["claim"]["id"].as_str().unwrap()];
    assert_eq!(about["graphs"], json!(["local"]), "{bundle}");
    assert_eq!(about["derived"][0]["entity"], whole, "{bundle}");
    assert_eq!(
        about["derived"][0]["statement"], asserted["claim"]["id"],
        "{bundle}"
    );
    // Both ends asserted: the whole now carries its own statement fused with the one the
    // part's projects, once.
    let on_whole = read(&mut owner, &whole).await;
    assert_eq!(
        on_whole["claims"][&has_part].as_array().map(Vec::len),
        Some(1),
        "{on_whole}"
    );

    // 0116 §3: the projected statement goes with its source; the asserted one stays.
    let remove = async |owner: &mut Browser, id: &str| {
        let r = owner
            .post_api(
                "action=wbremoveclaims",
                &format!("claim={}&token={}", enc(id), enc(&csrf)),
            )
            .await;
        assert_eq!(r["success"], 1, "{r}");
    };
    remove(&mut owner, asserted["claim"]["id"].as_str().unwrap()).await;
    drain(&database).await;
    let on_part = read(&mut owner, &part).await;
    let list = on_part["claims"][&part_of]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(list.len(), 1, "{on_part}");
    assert!(
        list[0]["references"].is_null() || list[0]["references"] == json!([]),
        "{on_part}"
    );
    let on_whole = read(&mut owner, &whole).await;
    assert_eq!(
        on_whole["claims"][&has_part][0]["mainsnak"]["datavalue"]["value"]["id"], part,
        "projected from the part's own statement: {on_whole}"
    );
    remove(&mut owner, source["id"].as_str().unwrap()).await;
    drain(&database).await;
    let got = owner
        .api(&format!("action=wbgetentities&ids={}", enc(PAGE)))
        .await;
    assert!(
        got["entities"][PAGE]["claims"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "{got}"
    );
    // 0116 §6: the rows are the source's, replaced with it.
    assert_eq!(
        count(
            &database,
            "SELECT count(*) FROM view.projected_statement WHERE target_id LIKE 'remote:%'"
        )
        .await,
        0
    );
    assert_eq!(
        count(&database, "SELECT count(*) FROM view.projected_statement").await,
        1,
        "the part's statement, projected onto the whole"
    );

    // 0116 §5 rule 3: a declaration that goes takes what it projected with it, and one
    // that comes back brings it back; so does the role's binding.
    let declarations = owner
        .api(&format!("action=wbgetentities&ids={part_of}"))
        .await["entities"][&part_of]["claims"][&inverse]
        .clone();
    remove(&mut owner, declarations[0]["id"].as_str().unwrap()).await;
    drain(&database).await;
    let rows = "SELECT count(*) FROM view.projected_statement";
    assert_eq!(count(&database, rows).await, 0);
    let on_whole = read(&mut owner, &whole).await;
    assert!(on_whole["claims"][&has_part].is_null(), "{on_whole}");
    // Declared from the other end this time: one statement is enough (0116 §1).
    claim(
        &mut owner,
        &has_part,
        &inverse,
        entity_value("property", &part_of),
    )
    .await;
    drain(&database).await;
    assert_eq!(count(&database, rows).await, 1);
    role::run(role::RoleCommand::Unset(role::Unset {
        at: role::At {
            key_file: key_file.clone(),
            database: database.clone(),
            tenant: TENANT.into(),
        },
        role: "inverse-property".into(),
        reason: "test".into(),
    }))
    .await
    .expect("the role is unbound");
    drain(&database).await;
    assert_eq!(count(&database, rows).await, 0);
    assert_eq!(
        count(&database, "SELECT count(*) FROM view.projection_rule").await,
        0
    );
    bind(&database, &key_file, "inverse-property", &[&inverse]).await;
    drain(&database).await;
    assert_eq!(count(&database, rows).await, 1);
    let on_whole = read(&mut owner, &whole).await;
    assert_eq!(
        on_whole["claims"][&has_part][0]["mainsnak"]["datavalue"]["value"]["id"], part,
        "{on_whole}"
    );

    // 0116 §2 rule 6: a deleted entity projects nothing from the moment it is deleted,
    // and projects again once it is restored.
    let deleted = owner
        .post_api(
            "action=delete",
            &format!("title=Item:{part}&reason=test&token={}", enc(&csrf)),
        )
        .await;
    assert!(deleted["error"].is_null(), "{deleted}");
    // At once, in the deletion's own transaction, before any worker runs (0116 A6).
    assert_eq!(
        count(&database, rows).await,
        0,
        "withdrawn before the worker runs"
    );
    let on_whole = read(&mut owner, &whole).await;
    assert!(
        on_whole["claims"][&has_part].is_null(),
        "before the worker runs: {on_whole}"
    );
    drain(&database).await;
    assert_eq!(count(&database, rows).await, 0, "withdrawn with its source");
    let on_whole = read(&mut owner, &whole).await;
    assert!(on_whole["claims"][&has_part].is_null(), "{on_whole}");
    // Restoring is the deletion group's to do.
    let rights = owner.api("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
        ["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    let granted = owner
        .post_api(
            "action=userrights",
            &format!("user=Owner&add=sysop&token={}", enc(&rights)),
        )
        .await;
    assert!(granted["error"].is_null(), "{granted}");
    let restored = owner
        .post_api(
            "action=undelete",
            &format!("title=Item:{part}&reason=test&token={}", enc(&csrf)),
        )
        .await;
    assert!(restored["error"].is_null(), "{restored}");
    drain(&database).await;
    assert_eq!(count(&database, rows).await, 1, "projected again");
}

/// The owner, logged in, and its CSRF token.
async fn owner_of(site: &Router) -> (Browser, String) {
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf = owner.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    (owner, csrf)
}

async fn new_entity(who: &mut Browser, csrf: &str, kind: &str, data: Value) -> String {
    let r = who
        .post_api(
            "action=wbeditentity",
            &format!(
                "new={kind}&data={}&token={}",
                enc(&data.to_string()),
                enc(csrf)
            ),
        )
        .await;
    r["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string()
}

async fn new_property(who: &mut Browser, csrf: &str, label: &str, datatype: &str) -> String {
    let data = json!({"labels": {"en": {"language": "en", "value": label}}, "datatype": datatype});
    new_entity(who, csrf, "property", data).await
}

async fn new_item(who: &mut Browser, csrf: &str, label: &str) -> String {
    let data = json!({"labels": {"en": {"language": "en", "value": label}}});
    new_entity(who, csrf, "item", data).await
}

async fn new_claim(who: &mut Browser, csrf: &str, entity: &str, p: &str, value: String) {
    let r = who
        .post_api(
            "action=wbcreateclaim",
            &format!(
                "entity={}&property={p}&snaktype=value&value={}&token={}",
                enc(entity),
                enc(&value),
                enc(csrf)
            ),
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
}

/// *part of* and *has part*, declared inverses of each other's direction (*part of*
/// names *has part*), with the role bound: a *part of* statement projects *has part*.
async fn part_of_and_has_part(
    database: &str,
    key_file: &std::path::Path,
    who: &mut Browser,
    csrf: &str,
) -> (String, String) {
    let part_of = new_property(who, csrf, "part of", "wikibase-item").await;
    let has_part = new_property(who, csrf, "has part", "wikibase-item").await;
    let inverse = new_property(who, csrf, "inverse property", "wikibase-property").await;
    new_claim(
        who,
        csrf,
        &part_of,
        &inverse,
        entity_value("property", &has_part),
    )
    .await;
    bind(database, key_file, "inverse-property", &[&inverse]).await;
    drain(database).await;
    (part_of, has_part)
}

/// The values of `entity`'s `property` statements as `who` reads them; empty where the
/// entity or the statements are not there for them.
async fn values(who: &mut Browser, entity: &str, property: &str) -> Vec<String> {
    let got = who
        .api(&format!("action=wbgetentities&ids={}", enc(entity)))
        .await;
    got["entities"][entity]["claims"][property]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|s| s["mainsnak"]["datavalue"]["value"]["id"].as_str())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// 0116 §2 rule 6 (A6): a `read` restriction put on a source after it is composed
// withdraws what it projects, and lifting it brings that back, whichever ACL encloses
// the source: its own, a set's it is a member of, or its namespace's.
#[tokio::test]
async fn a_read_restriction_on_the_source_withdraws_what_it_projects_until_it_is_lifted() {
    let Some((database, key_file)) = setup("tsinverse_acl_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    withdraws_until_lifted(&database, &key_file, site).await;
}

// 0126 §2 (A49); 0116 §2 rule 6 (A6); 03 §9.6: and the same with L1 on, which kept the
// target's body, with the projected statement in it, under the generation it was read
// at: the restriction moves the target's as it moves the source's.
#[tokio::test]
async fn a_read_restriction_on_the_source_withdraws_what_l1_keeps_of_its_targets() {
    let Some((database, key_file)) = setup("tsinverse_acl_l1_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let Some(site) = site_with_l1(&database, &key_file).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    withdraws_until_lifted(&database, &key_file, site).await;
}

#[allow(clippy::too_many_lines)]
async fn withdraws_until_lifted(database: &str, key_file: &std::path::Path, site: Router) {
    let (mut owner, csrf) = owner_of(&site).await;
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    let (part_of, has_part) = part_of_and_has_part(database, key_file, &mut owner, &csrf).await;
    let whole = new_item(&mut owner, &csrf, "A scrapbook").await;
    let part = new_item(&mut owner, &csrf, "A page of the scrapbook").await;
    new_claim(
        &mut owner,
        &csrf,
        &part,
        &part_of,
        entity_value("item", &whole),
    )
    .await;
    drain(database).await;
    // The owner joins the group the restrictions name: an ACL's writer may not lock
    // itself out (09).
    let rights = owner.api("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
        ["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    let granted = owner
        .post_api(
            "action=userrights",
            &format!("user=Owner&add=sysop&token={}", enc(&rights)),
        )
        .await;
    assert!(granted["error"].is_null(), "{granted}");

    let rows = "SELECT count(*) FROM view.projected_statement";
    let queue = "SELECT count(*) FROM ops.projection_work WHERE projection = 'entity'";
    let restriction = json!({"read": {"group": "sysop"}});
    // What both readers see on the target, and the rows, while the source is public and
    // while it is not. The owner may read the source throughout, and still is not told
    // the projected statement: the target's readers are not all the source's.
    let shown = async |owner: &mut Browser, reader: &mut Browser, what: &str| {
        assert_eq!(count(database, rows).await, 1, "{what}: the row");
        for who in [&mut *owner, &mut *reader] {
            assert_eq!(
                values(who, &whole, &has_part).await,
                std::slice::from_ref(&part),
                "{what}"
            );
        }
        assert_eq!(
            values(reader, &part, &part_of).await,
            std::slice::from_ref(&whole),
            "{what}"
        );
    };
    let withdrawn = async |owner: &mut Browser, reader: &mut Browser, what: &str| {
        assert_eq!(count(database, rows).await, 0, "{what}: the row");
        for who in [&mut *owner, &mut *reader] {
            assert!(values(who, &whole, &has_part).await.is_empty(), "{what}");
        }
        assert!(
            values(reader, &part, &part_of).await.is_empty(),
            "{what}: the source is hidden from the reader"
        );
        assert_eq!(
            values(owner, &part, &part_of).await,
            std::slice::from_ref(&whole),
            "{what}: the source is as it was for those who may read it"
        );
    };
    // The rows go in the transaction that applies a restriction, before any worker has
    // composed anything, so no read falls between the two (0116 A6); and what caches keep
    // of the target goes with them (0126 A49). An entity's restriction and a set's queue
    // the target's tag and that of the page it is filed under. A namespace's queues the
    // tenant's, which every answer carries, and no target's.
    let tags = |id: &str| {
        let id = id.to_string();
        async move {
            let db = triplespace_cli::common::connect(database).await.unwrap();
            let page: i64 = db
                .query_one(
                    "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2",
                    &[&TENANT, &id],
                )
                .await
                .unwrap()
                .get(0);
            [format!("entity:{id}"), format!("page:{page}")]
        }
    };
    let target = tags(&whole).await;
    let mark = async || count(database, "SELECT coalesce(max(id), 0) FROM ops.purge").await;
    let at_once = async |reader: &mut Browser, since: i64, wide: bool, what: &str| {
        assert_eq!(
            count(database, rows).await,
            0,
            "{what}: the row, before the worker runs"
        );
        assert!(
            values(reader, &whole, &has_part).await.is_empty(),
            "{what}: before the worker runs"
        );
        let db = triplespace_cli::common::connect(database).await.unwrap();
        let queued: Vec<String> = db
            .query(
                "SELECT tag FROM ops.purge WHERE tenant = $1 AND id > $2",
                &[&TENANT, &since],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        for tag in &target {
            assert_eq!(
                queued.contains(tag),
                !wide,
                "{what}: {tag} of the target among {queued:?}"
            );
        }
        if wide {
            assert!(
                queued.contains(&format!("tenant:{TENANT}")),
                "{what}: the tenant's tag among {queued:?}"
            );
        }
    };
    shown(&mut owner, &mut reader, "before any restriction").await;

    // The entity's own ACL.
    let since = mark().await;
    let (status, body) = owner
        .rest(
            "PUT",
            &format!("/acl/entity/{part}"),
            Some(json!({"restrictions": restriction, "reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        count(database, queue).await > 0,
        "the ACL queued the entity's composition"
    );
    at_once(&mut reader, since, false, "the entity restricted").await;
    drain(database).await;
    withdrawn(&mut owner, &mut reader, "the entity restricted").await;
    let (status, body) = owner
        .rest(
            "DELETE",
            &format!("/acl/entity/{part}"),
            Some(json!({"reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain(database).await;
    shown(&mut owner, &mut reader, "the entity's restriction lifted").await;

    // A set's ACL: its members as they are once it is written, and as they were before
    // it is changed.
    let since = mark().await;
    let (status, body) = owner
        .rest(
            "POST",
            "/acl/set",
            Some(json!({
                "name": "Private papers",
                "restrictions": restriction,
                "members": [{"kind": "entity", "id": part}],
                "reason": "test",
                "token": csrf,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let set = body["id"].as_u64().expect("a set ID");
    at_once(&mut reader, since, false, "a member of a restricted set").await;
    drain(database).await;
    withdrawn(&mut owner, &mut reader, "a member of a restricted set").await;
    let (status, body) = owner
        .rest(
            "DELETE",
            &format!("/acl/set/{set}/members/entity/{part}"),
            Some(json!({"token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain(database).await;
    shown(&mut owner, &mut reader, "taken out of the set").await;
    let since = mark().await;
    let (status, body) = owner
        .rest(
            "POST",
            &format!("/acl/set/{set}/members"),
            Some(json!({"kind": "entity", "id": part, "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    at_once(&mut reader, since, false, "added to the set").await;
    drain(database).await;
    withdrawn(&mut owner, &mut reader, "added to the set").await;
    let (status, body) = owner
        .rest(
            "DELETE",
            &format!("/acl/set/{set}"),
            Some(json!({"reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain(database).await;
    shown(&mut owner, &mut reader, "the set retired").await;

    // A namespace's ACL, the items' (120): every entity that projects a statement.
    let since = mark().await;
    let (status, body) = owner
        .rest(
            "PUT",
            "/acl/namespace/120",
            Some(json!({"restrictions": restriction, "reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    at_once(&mut reader, since, true, "the namespace restricted").await;
    drain(database).await;
    withdrawn(&mut owner, &mut reader, "the namespace restricted").await;
    let (status, body) = owner
        .rest(
            "DELETE",
            "/acl/namespace/120",
            Some(json!({"reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain(database).await;
    shown(
        &mut owner,
        &mut reader,
        "the namespace's restriction lifted",
    )
    .await;
}

/// A page of a MediaWiki XML export holding one revision of an entity, by user 7.
fn dump_page(title: &str, ns: u32, page: u32, model: &str, body: &Value) -> String {
    let text = body
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<page><title>{title}</title><ns>{ns}</ns><id>{page}</id><revision><id>{page}</id>\
         <timestamp>2026-01-01T00:00:00Z</timestamp>\
         <contributor><username>Owner</username><id>7</id></contributor>\
         <model>{model}</model><format>application/json</format>\
         <text xml:space=\"preserve\">{text}</text></revision></page>\n"
    )
}

/// An export of `pages`, written to `path`.
fn write_dump(path: &std::path::Path, pages: &[String]) {
    std::fs::write(
        path,
        format!(
            "<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\" version=\"0.11\" \
             xml:lang=\"en\">\n<siteinfo><sitename>Wiki</sitename><namespaces>\
             <namespace key=\"120\" case=\"first-letter\">Item</namespace>\
             <namespace key=\"122\" case=\"first-letter\">Property</namespace>\
             </namespaces></siteinfo>\n{}</mediawiki>\n",
            pages.concat()
        ),
    )
    .unwrap();
}

async fn adopt_dump(database: &str, dump: PathBuf, version: &str) {
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.to_string(),
        tenant: TENANT.into(),
        dump,
        source: format!("https://{HOST}/"),
        version: Some(version.into()),
        frozen: true,
        current_only: false,
        counters: None,
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 200,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await
    .expect("adopt");
}

// 0116 §5 (A5): a bulk load onto a tenant that projects statements. The adoption writes
// its entities as blocks; the block path keeps the entities that neither project a
// statement nor carry one, and the ones that do are composed with what they project.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_bulk_load_projects_its_statements_and_keeps_the_rest_of_its_block() {
    const WHOLES: u32 = 3;
    const PARTS: u32 = 17;
    const PLAIN: u32 = 10;
    let Some((database, key_file)) = setup_with("tsinverse_block_test", true).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let dir = key_file.parent().unwrap().to_path_buf();
    let snak = |p: &str, datatype: &str, value: Value, kind: &str| {
        json!({"snaktype": "value", "property": p, "datatype": datatype,
            "datavalue": {"value": value, "type": kind}})
    };
    let entity = |kind: &str, id: &str| json!({"entity-type": kind, "numeric-id": id[1..].parse::<u32>().unwrap(), "id": id});
    let statement = |id: String, mainsnak: Value| json!({"mainsnak": mainsnak, "type": "statement", "rank": "normal", "id": id});
    // P1 a string; P2 *part of*, which declares P3 *has part* its inverse through P4.
    let properties: Vec<String> = [
        ("P1", "string", "note"),
        ("P2", "wikibase-item", "part of"),
        ("P3", "wikibase-item", "has part"),
        ("P4", "wikibase-property", "inverse property"),
    ]
    .iter()
    .zip(1u32..)
    .map(|((id, datatype, label), page)| {
        let claims = if *id == "P2" {
            json!({"P4": [statement(
                "P2$00000000-0000-4000-8000-000000000001".into(),
                snak("P4", "wikibase-property", entity("property", "P3"), "wikibase-entityid"),
            )]})
        } else {
            json!({})
        };
        dump_page(
            &format!("Property:{id}"),
            122,
            page,
            "wikibase-property",
            &json!({"type": "property", "id": id, "datatype": datatype,
                "labels": {"en": {"language": "en", "value": label}}, "claims": claims}),
        )
    })
    .collect();
    // The wholes Q1..Q3, named by the parts and saying nothing themselves; the parts,
    // each *part of* one whole; and the plain items, which neither project nor carry.
    let whole_of = |n: u32| format!("Q{}", (n % WHOLES) + 1);
    let items: Vec<String> = (1..=WHOLES + PARTS + PLAIN)
        .map(|n| {
            let id = format!("Q{n}");
            let mut claims = json!({"P1": [statement(
                format!("{id}$00000000-0000-4000-8000-{n:012}"),
                snak("P1", "string", json!(format!("item {n}")), "string"),
            )]});
            if n > WHOLES && n <= WHOLES + PARTS {
                claims["P2"] = json!([statement(
                    format!("{id}$00000000-0000-4000-9000-{n:012}"),
                    snak(
                        "P2",
                        "wikibase-item",
                        entity("item", &whole_of(n)),
                        "wikibase-entityid"
                    ),
                )]);
            }
            dump_page(
                &format!("Item:{id}"),
                120,
                100 + n,
                "wikibase-item",
                &json!({"type": "item", "id": id,
                    "labels": {"en": {"language": "en", "value": format!("Item {n}")}},
                    "claims": claims}),
            )
        })
        .collect();

    // The properties come first, so that the role is bound when the items are loaded.
    write_dump(&dir.join("properties.xml"), &properties);
    adopt_dump(&database, dir.join("properties.xml"), "properties").await;
    bind(&database, &key_file, "inverse-property", &["P4"]).await;
    drain(&database).await;
    assert!(
        count(&database, "SELECT count(*) FROM view.projection_rule").await > 0,
        "the rules are there before the load"
    );
    write_dump(&dir.join("items.xml"), &[properties, items].concat());
    adopt_dump(&database, dir.join("items.xml"), "items").await;
    drain(&database).await;

    let site = site(&database, &key_file).await;
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    assert_eq!(
        count(&database, "SELECT count(*) FROM view.projected_statement").await,
        i64::from(PARTS),
        "one row for each part's statement"
    );
    assert_eq!(
        count(
            &database,
            "SELECT count(*) FROM view.entity WHERE id LIKE 'Q%'"
        )
        .await,
        i64::from(WHOLES + PARTS + PLAIN),
        "every item of the block is composed"
    );
    for w in 1..=WHOLES {
        let whole = format!("Q{w}");
        let mut expected: Vec<String> = (WHOLES + 1..=WHOLES + PARTS)
            .filter(|n| whole_of(*n) == whole)
            .map(|n| format!("Q{n}"))
            .collect();
        expected.sort();
        let mut got = values(&mut reader, &whole, "P3").await;
        got.sort();
        assert_eq!(got, expected, "{whole} has its parts");
    }
    // A part and a plain item are as the dump has them, with nothing projected on them.
    let part = format!("Q{}", WHOLES + 1);
    assert_eq!(
        values(&mut reader, &part, "P2").await,
        [whole_of(WHOLES + 1)]
    );
    assert!(values(&mut reader, &part, "P3").await.is_empty());
    let plain = format!("Q{}", WHOLES + PARTS + 1);
    let got = reader
        .api(&format!("action=wbgetentities&ids={plain}"))
        .await;
    let got = &got["entities"][&plain];
    assert_eq!(
        got["labels"]["en"]["value"],
        format!("Item {}", WHOLES + PARTS + 1),
        "{got}"
    );
    assert_eq!(
        got["claims"].as_object().map(serde_json::Map::len),
        Some(1),
        "{got}"
    );
}

// 0116 §5 (A5): a target queued by each of its sources. The worker that claims one of a
// key's queued items claims every other waiting item for the key with it, however few
// it asked for, so the key is composed once (03 §6.2).
#[tokio::test]
async fn a_key_queued_by_each_of_its_sources_is_claimed_whole() {
    use scatter_projection::Backend as _;
    const PARTS: usize = 5;
    let Some((database, key_file)) = setup("tsinverse_queue_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let (mut owner, csrf) = owner_of(&site).await;
    let (part_of, has_part) = part_of_and_has_part(&database, &key_file, &mut owner, &csrf).await;
    let whole = new_item(&mut owner, &csrf, "A scrapbook").await;
    let mut parts = Vec::new();
    for n in 1..=PARTS {
        let part = new_item(&mut owner, &csrf, &format!("Page {n} of the scrapbook")).await;
        new_claim(
            &mut owner,
            &csrf,
            &part,
            &part_of,
            entity_value("item", &whole),
        )
        .await;
        parts.push(part);
    }
    parts.sort();
    // Each part's statement queued the whole's composition, and no worker has run.
    let waiting = format!(
        "SELECT count(*) FROM ops.projection_work
          WHERE projection = 'entity' AND tenant = '{TENANT}' AND key = '{whole}'"
    );
    assert_eq!(
        count(&database, &waiting).await,
        i64::try_from(PARTS).unwrap(),
        "once for each source"
    );

    // A worker that asks for one item is leased all of the key's.
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, _pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = store.begin().await.unwrap();
    let leased = store
        .claim(&mut cx, "entity", TENANT, 1, 5)
        .await
        .expect("the claim");
    store.rollback(cx).await.unwrap();
    assert_eq!(leased.len(), PARTS, "{leased:?}");
    assert!(leased.iter().all(|q| q.work.key == whole), "{leased:?}");
    let mut ids: Vec<u64> = leased.iter().map(|q| q.id).collect();
    ids.dedup();
    assert_eq!(ids.len(), PARTS, "each item once, oldest first: {leased:?}");
    assert!(ids.is_sorted(), "{leased:?}");

    // Applied, the queue is empty and the whole has each part once.
    drain(&database).await;
    assert_eq!(count(&database, &waiting).await, 0);
    let mut got = values(&mut owner, &whole, &has_part).await;
    got.sort();
    assert_eq!(got, parts);
}

// 0126 §2 (A13); 03 §9.10: erasing the source composes the entity its statement was
// projected onto in the erasure's unit of work, so no read after the erasure answers
// finds the inverse statement, with no worker run in between.
#[tokio::test]
async fn an_erased_source_takes_what_it_projected_when_the_erasure_answers() {
    let Some((database, key_file)) = setup("tsinverse_erase_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let (mut owner, csrf) = owner_of(&site).await;
    let (part_of, has_part) = part_of_and_has_part(&database, &key_file, &mut owner, &csrf).await;
    let whole = new_item(&mut owner, &csrf, "An album").await;
    let part = new_item(&mut owner, &csrf, "A leaf of the album").await;
    let value = entity_value("item", &whole);
    new_claim(&mut owner, &csrf, &part, &part_of, value).await;
    drain(&database).await;
    assert_eq!(
        values(&mut owner, &whole, &has_part).await,
        std::slice::from_ref(&part)
    );
    assert_eq!(
        count(&database, &composed(&whole, &part)).await,
        1,
        "the composed row names the part"
    );

    let actor: String = triplespace_cli::common::connect(&database)
        .await
        .unwrap()
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Owner'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (ingest, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&ingest).await.unwrap();
    triplespace_api_ingest::erasure::erase_subject(
        &ingest,
        &pipeline,
        &mut cx,
        TENANT,
        &triplespace_api_ingest::erasure::Subject::Entity(
            scatter_wikibase_model::id::EntityId::parse(&part).unwrap(),
        ),
        &triplespace_api_ingest::erasure::Asked {
            parts: None,
            reason: "privacy".into(),
            authority: "ticket:9150".into(),
            comment: None,
            actor: &actor,
            now: 9_150,
        },
    )
    .await
    .expect("the part is erased");
    scatter_projection::Backend::commit(&ingest, cx)
        .await
        .unwrap();

    // No worker has run since the erasure.
    let rows = format!(
        "SELECT count(*) FROM view.projected_statement WHERE source_id = '{part}' OR target_id = '{whole}'"
    );
    assert_eq!(count(&database, &rows).await, 0);
    assert_eq!(
        count(&database, &composed(&whole, &part)).await,
        0,
        "the composed row has lost it"
    );
    assert!(values(&mut owner, &whole, &has_part).await.is_empty());
}

// 0126 §2 (A23); 03 §9.10: an erasure that takes two sources of one target composes
// the target after the last of them, so its row keeps neither's statement; and the
// other member of the target's cluster, which holds its fused body, is bumped, tagged
// and named for the update stream with it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_erasure_reaches_the_partners_of_what_its_sources_projected_onto() {
    let Some((database, key_file)) = setup("tsinverse_partner_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    // A source the tenant can name, with no API to fetch from: the album is the same
    // thing as an item of it, so the two are one cluster.
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: source::At {
                key_file: key_file.clone(),
                database: database.clone(),
                tenant: TENANT.into(),
            },
            name: "oc".into(),
            reason: "the test".into(),
        },
        label: "OC".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: "https://oc.example/entity/{upstream_id}".into(),
        api: None,
        entity_data: None,
        revision_ids: true,
        licence: Some("CC0-1.0".into()),
        namespace: None,
        namespace_aliases: Vec::new(),
    }))
    .await
    .expect("the source is declared");
    let site = site(&database, &key_file).await;
    let (mut owner, csrf) = owner_of(&site).await;
    let (part_of, has_part) = part_of_and_has_part(&database, &key_file, &mut owner, &csrf).await;
    let album = json!({"labels": {"en": {"language": "en", "value": "An album"}}}).to_string();
    let made = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=item&data={}&ts-sameas=oc:Q9&token={}",
                enc(&album),
                enc(&csrf)
            ),
        )
        .await;
    let whole = made["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{made}"))
        .to_string();
    let first = new_item(&mut owner, &csrf, "A leaf of the album").await;
    let second = new_item(&mut owner, &csrf, "Another leaf of it").await;
    for part in [&first, &second] {
        let value = entity_value("item", &whole);
        new_claim(&mut owner, &csrf, part, &part_of, value).await;
    }
    drain(&database).await;
    let mut parts = values(&mut owner, &whole, &has_part).await;
    parts.sort();
    let mut both = vec![first.clone(), second.clone()];
    both.sort();
    assert_eq!(parts, both);

    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let partner: String = db
        .query_one(
            "SELECT entity_id FROM view.cluster_member
              WHERE tenant = $1 AND entity_id <> $2 AND cluster_id =
                    (SELECT cluster_id FROM view.cluster_member
                      WHERE tenant = $1 AND entity_id = $2)",
            &[&TENANT, &whole],
        )
        .await
        .expect("the album has a partner")
        .get(0);
    // Each leaf's newest record is the change set that says what it is part of.
    let mut partition = 0;
    let mut offsets = Vec::new();
    for part in [&first, &second] {
        let at = db
            .query_one(
                "SELECT partition, \"offset\" FROM view.activity
                  WHERE tenant = $1 AND target_id = $2 ORDER BY \"offset\" DESC LIMIT 1",
                &[&TENANT, part],
            )
            .await
            .unwrap();
        partition = scatter_log_postgres::ids::partition_from_db(at.get(0));
        offsets.push(u64::try_from(at.get::<_, i64>(1)).unwrap());
    }
    let actor: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Owner'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let tagged = format!(
        "SELECT count(*) FROM ops.purge WHERE tenant = '{TENANT}' AND tag = 'entity:{partner}'"
    );
    let before = count(&database, &tagged).await;

    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (ingest, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&ingest).await.unwrap();
    let erased = triplespace_api_ingest::erasure::erase(
        &ingest,
        &pipeline,
        &mut cx,
        TENANT,
        partition,
        &triplespace_projections::erasure::Erase {
            targets: triplespace_projections::erasure::Targets::Offsets(offsets),
            parts: Some(vec!["content".into()]),
            reason: "privacy".into(),
            authority: "ticket:9151".into(),
            stood: Vec::new(),
        },
        None,
        &actor,
        9_151,
    )
    .await
    .expect("the two change sets are erased");
    scatter_projection::Backend::commit(&ingest, cx)
        .await
        .unwrap();

    // No worker has run since the erasure.
    for part in [&first, &second] {
        assert_eq!(
            count(&database, &composed(&whole, part)).await,
            0,
            "the album's row has lost {part}"
        );
    }
    assert!(values(&mut owner, &whole, &has_part).await.is_empty());
    let recomposed = &erased.rederived.recomposed;
    assert!(recomposed.contains(&whole), "{recomposed:?}");
    assert!(
        recomposed.contains(&partner),
        "the album's partner {partner} is named for the stream: {recomposed:?}"
    );
    assert!(
        count(&database, &tagged).await > before,
        "and its tag is queued"
    );
}

/// Counts the composed rows of `id` whose body names `other`.
fn composed(id: &str, other: &str) -> String {
    format!(
        "SELECT count(*) FROM view.entity WHERE id = '{id}' \
         AND encode(resolved, 'escape') LIKE '%\"{other}\"%'"
    )
}
