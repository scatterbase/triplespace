//! A local property redirected to a mirrored one (04 §4.10; 0004 §9, A31): its statements are
//! served under the target by every route that serves a statement, a client that still names
//! it writes what it means, and a role bound to it is played by the target. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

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
use triplespace_cli::{instance, role, sync, worker};

mod common;

const DB: &str = "tspropertyredirect_test";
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

/// Runs a bulk job of `lines` on the wiki as its owner.
async fn run_job(database: &str, lines: &[Value]) -> scatter_ingest::BatchOutcome {
    let text: Vec<String> = lines.iter().map(Value::to_string).collect();
    let text = text.join("\n");
    let db = triplespace_cli::common::connect(database).await.unwrap();
    let farm = triplespace_cli::common::farm_of(&db).await.unwrap();
    let owner: String = db
        .query_one(
            "SELECT actor_key FROM view.membership WHERE \"group\" = 'owner' LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let (store, pipeline) = triplespace_cli::common::store(database, &farm).unwrap();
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

fn terms(label: &str) -> Value {
    json!({"en": {"language": "en", "value": label}})
}

fn mirrored_property(id: &str, label: &str, datatype: &str) -> Value {
    json!({"type": "property", "id": id, "datatype": datatype, "lastrevid": 5,
        "modified": "2026-11-22T00:00:00Z", "labels": terms(label), "descriptions": {},
        "aliases": {}, "claims": {}})
}

async fn sync_properties(database: &str) {
    let entities = [
        mirrored_property("P585", "point in time", "string"),
        mirrored_property("P31", "instance of", "wikibase-item"),
        mirrored_property("P1630", "formatter URL", "string"),
    ];
    let dump = std::env::temp_dir().join(format!("tspropertyredirect-{}.json", std::process::id()));
    let lines: Vec<String> = entities.iter().map(Value::to_string).collect();
    std::fs::write(&dump, format!("[\n{}\n]\n", lines.join(",\n"))).unwrap();
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: Some("wikidata".into()),
        tenant: None,
        source: None,
        dump: Some(dump),
        version: Some("one".into()),
        snapshot: false,
        threshold: 10,
        batch: 10,
        rejects: None,
        no_bootstrap: true,
        writers: 1,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: None,
    })
    .await
    .expect("sync");
}

impl Browser {
    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A write with the session's token; the whole answer.
    async fn write(&mut self, action: &str, fields: &[(&str, &str)]) -> Value {
        let mut form = format!("token={}", enc(&self.csrf().await));
        for (k, v) in fields {
            form.extend(["&", k, "=", &enc(v)]);
        }
        self.post_api(&format!("action={action}"), &form).await
    }

    async fn new_entity(&mut self, kind: &str, data: &Value) -> String {
        let data = data.to_string();
        let r = self
            .write("wbeditentity", &[("new", kind), ("data", &data)])
            .await;
        let id = r["entity"]["id"].as_str();
        id.unwrap_or_else(|| panic!("{r}")).to_string()
    }

    async fn claims(&mut self, id: &str) -> Value {
        let v = self.api(&format!("action=wbgetentities&ids={id}")).await;
        v["entities"][id]["claims"].clone()
    }
}

/// The properties `claims` has statements under, with how many.
fn groups(claims: &Value) -> Vec<(String, usize)> {
    let claims = claims.as_object().unwrap_or_else(|| panic!("{claims}"));
    claims
        .iter()
        .map(|(p, group)| {
            let group = group.as_array().unwrap();
            assert!(
                group.iter().all(|s| s["mainsnak"]["property"] == **p),
                "{group:?}"
            );
            (p.clone(), group.len())
        })
        .collect()
}

fn string(property: &str, value: &str) -> Value {
    json!({"snaktype": "value", "property": property,
        "datavalue": {"type": "string", "value": value}})
}

// 04 §4.6, §4.10; 18 §2.5 (0004 §6, §9, A31)
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_retired_propertys_statements_are_its_targets_everywhere() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    };
    sync_properties(&database).await;
    let router = site(&database, &key_file, true).await;
    let mut anon = Browser {
        router: router.clone(),
        cookie: None,
    };
    let mut owner = Browser {
        router,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let day = json!({"labels": terms("day"), "datatype": "string"});
    let old_id = owner.new_entity("property", &day).await;
    let url = json!({"labels": terms("link pattern"), "datatype": "string"});
    let pattern = owner.new_entity("property", &url).await;
    let claim = json!({"type": "statement", "rank": "normal", "mainsnak": string(&old_id, "1999"),
        "qualifiers": {old_id.as_str(): [string(&old_id, "circa")]},
        "references": [{"snaks": {old_id.as_str(): [string(&old_id, "a source")]}}]});
    let item = owner
        .new_entity(
            "item",
            &json!({"labels": terms("Thing"), "claims": [claim]}),
        )
        .await;
    role::run(role::RoleCommand::Set(role::Set {
        at: role::At {
            key_file: key_file.clone(),
            database: database.clone(),
            tenant: TENANT.into(),
        },
        role: "formatter-url".into(),
        properties: vec![pattern.clone()],
        reason: "test".into(),
    }))
    .await
    .expect("the role is bound");
    drain(&database).await;
    // Read, and so kept by the shared cache, as it was.
    let old = anon.claims(&item).await;
    assert_eq!(groups(&old), [(old_id.clone(), 1)], "{old}");

    // A property of another data type is no target.
    let redirect = |from: &str, to: &str| json!({"op": "redirect", "from": from, "to": to});
    let job = json!({"job": {"source": "redirects", "graph": "local"}});
    let out = run_job(&database, &[job.clone(), redirect(&old_id, "WDP31")]).await;
    assert!(
        format!("{out:?}").contains("one property has one data type"),
        "{out:?}"
    );
    let lines = [
        job,
        redirect(&old_id, "WDP585"),
        redirect(&pattern, "WDP1630"),
    ];
    run_job(&database, &lines).await;
    drain(&database).await;

    // `wbgetentities`: main snak, qualifier and reference.
    let now = anon.claims(&item).await;
    assert_eq!(groups(&now), [("WDP585".to_string(), 1)], "{now}");
    let s = &now["WDP585"][0];
    assert_eq!(s["id"], old[&old_id][0]["id"], "{now}");
    assert_eq!(
        s["qualifiers"]["WDP585"][0]["datavalue"]["value"], "circa",
        "{now}"
    );
    assert_eq!(
        s["references"][0]["snaks"]["WDP585"][0]["datavalue"]["value"], "a source",
        "{now}"
    );
    assert!(!now.to_string().contains(&format!("\"{old_id}\"")), "{now}");
    assert_ne!(
        s["mainsnak"]["hash"], old[&old_id][0]["mainsnak"]["hash"],
        "a hash of what is served"
    );
    // `wbgetclaims` by either property.
    for property in [old_id.as_str(), "WDP585"] {
        let v = anon
            .api(&format!(
                "action=wbgetclaims&entity={item}&property={property}"
            ))
            .await;
        assert_eq!(
            groups(&v["claims"]),
            [("WDP585".to_string(), 1)],
            "{property}: {v}"
        );
    }
    // The RDF, the page's bundle and the page.
    let page = anon
        .get(&format!("/wiki/Special:EntityData/{item}.nt"))
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(
        page.body
            .contains("<http://www.wikidata.org/prop/direct/P585>"),
        "{}",
        page.body
    );
    assert!(
        !page.body.contains(&format!("/prop/direct/{old_id}>")),
        "{}",
        page.body
    );
    let page = anon
        .get(&format!("/w/rest.php/triplespace/v0/entity/{item}/page"))
        .await;
    assert!(page.body.contains("\"WDP585\""), "{}", page.body);
    assert!(
        !page.body.contains(&format!("\"{old_id}\"")),
        "{}",
        page.body
    );
    let page = anon.get(&format!("/wiki/Item:{item}")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("point in time"), "{}", page.body);
    assert!(
        !page.body.contains(&format!("Property:{old_id}\"")),
        "{}",
        page.body
    );
    // The property itself is a redirect.
    let v = anon
        .api(&format!("action=wbgetentities&ids={old_id}"))
        .await;
    assert_eq!(
        v["entities"]["WDP585"]["redirects"],
        json!({"from": old_id, "to": "WDP585"}),
        "{v}"
    );
    // The role it was bound to is played by what it stands for.
    let v = anon
        .api("action=query&meta=siteinfo&siprop=triplespace")
        .await;
    let roles = v.pointer("/query/triplespace/roles/formatter-url");
    assert_eq!(roles, Some(&json!(["WDP1630"])), "{v}");

    // A client that read the statement before sends it back: nothing is changed by the
    // property's name, and the one statement takes the new rank.
    let mut stale = old[&old_id][0].clone();
    let r = owner
        .write("wbsetclaim", &[("claim", &stale.to_string())])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(anon.claims(&item).await, now, "an echo writes nothing");
    stale["rank"] = json!("preferred");
    let data = json!({"claims": [stale]}).to_string();
    let r = owner
        .write("wbeditentity", &[("id", &item), ("data", &data)])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let v = anon.claims(&item).await;
    assert_eq!(groups(&v), [("WDP585".to_string(), 1)], "{v}");
    assert_eq!(v["WDP585"][0]["rank"], "preferred", "{v}");
    // One that still names the property writes a statement of its target, in every place.
    let r = owner
        .write(
            "wbcreateclaim",
            &[
                ("entity", &item),
                ("property", &old_id),
                ("snaktype", "value"),
                ("value", "\"2001\""),
            ],
        )
        .await;
    assert_eq!(r["claim"]["mainsnak"]["property"], "WDP585", "{r}");
    assert_eq!(r["claim"]["mainsnak"]["datatype"], "string", "{r}");
    let guid = r["claim"]["id"].as_str().unwrap().to_string();
    let r = owner
        .write(
            "wbsetqualifier",
            &[
                ("claim", &guid),
                ("property", &old_id),
                ("snaktype", "value"),
                ("value", "\"about\""),
            ],
        )
        .await;
    assert!(r["claim"]["qualifiers"]["WDP585"].is_array(), "{r}");
    let snaks = json!({old_id.as_str(): [string(&old_id, "a book")]}).to_string();
    let r = owner
        .write("wbsetreference", &[("statement", &guid), ("snaks", &snaks)])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let v = anon.claims(&item).await;
    assert_eq!(groups(&v), [("WDP585".to_string(), 2)], "{v}");
    assert!(!v.to_string().contains(&format!("\"{old_id}\"")), "{v}");

    // What the log holds of the statement as first made is what was written.
    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let served: i64 = db
        .query_one(
            "SELECT count(*) FROM view.entity_ref WHERE source_id = $1 AND target_id = $2",
            &[&item, &old_id],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(served, 0);
    let page = anon.get(&format!("/wiki/Item:{item}?action=history")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    drain(&database).await;
    common::rebuilds_alike(&database, TENANT).await;
}
