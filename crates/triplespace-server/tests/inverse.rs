//! Statements projected through inverse properties (06 §7; 0116), end to end: an item
//! says a Wikipedia page cites it, and the page's remote entity, which nothing was ever
//! asserted about, lists the item as a work it cites. Between two items the projected
//! statement is in the target's resolved view, follows its source's rank, keeps its ID,
//! fuses with the same statement asserted by hand, and goes when its source goes.
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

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
use triplespace_cli::{instance, role, worker};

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

async fn bind(database: &str, name: &str, properties: &[&str]) {
    role::run(role::RoleCommand::Set(role::Set {
        at: role::At {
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
    bind(&database, "inverse-property", &[&inverse]).await;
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
    bind(&database, "inferred-from", &[&from]).await;
    bind(&database, "inferred-from-statement", &[&from_statement]).await;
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
    bind(&database, "inverse-property", &[&inverse]).await;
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
