//! A snak written without its property's data type is stored with it (18 §2.5; 0084 A3): Wikibase clients
//! leave `datatype` out of the snaks they send, and Wikibase derives it from the
//! property. Here `external-id` values written through `wbeditentity`, `wbsetclaim`,
//! `wbsetqualifier` and `wbcreateclaim` with no `datatype` are served with one, and
//! the main snaks are indexed in `view.identifier`, which reads the stored data type.
//! Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode as ServerMode, router_with};
use triplespace_cli::{instance, worker};

const DB: &str = "tssnakdatatype_test";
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

async fn setup(name: &str) -> Option<(String, std::path::PathBuf)> {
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
    router_with(app, triplespace_api_rest::routes())
}

struct Browser {
    router: Router,
    cookie: Option<String>,
}

impl Browser {
    async fn send(&mut self, method: &str, path: &str, form: Option<&str>) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match form {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(b.to_string()))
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
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn api(&mut self, query: &str) -> Value {
        let (status, body) = self
            .send(
                "GET",
                &format!("/w/api.php?{query}&format=json&formatversion=2"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str(&body).unwrap_or(Value::Null)
    }

    async fn post_api(&mut self, action: &str, form: &str) -> Value {
        let (_, body) = self
            .send(
                "POST",
                &format!("/w/api.php?action={action}&format=json&formatversion=2"),
                Some(form),
            )
            .await;
        serde_json::from_str(&body).unwrap_or(Value::Null)
    }

    async fn login(&mut self, name: &str, password: &str) {
        let token =
            self.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
                .as_str()
                .unwrap()
                .to_string();
        let r = self
            .post_api(
                "clientlogin",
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

/// Applies what every queue holds (03 §6.2).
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

async fn identifiers(database: &str, entity: &str) -> Vec<String> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client
        .query(
            "SELECT property || '=' || replace(value_key, chr(31), ' ') FROM view.identifier WHERE entity_id = $1 ORDER BY 1",
            &[&entity],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// A value snak as Wikibase clients send it: no `datatype`.
fn bare(property: &str, value: &str) -> Value {
    json!({"snaktype": "value", "property": property,
        "datavalue": {"type": "string", "value": value}})
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_snak_without_a_datatype_takes_its_propertys() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let mut owner = Browser {
        router: site(&database, &key_file).await,
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf = owner.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    let edit = async |owner: &mut Browser, action: &str, form: String| -> Value {
        let r = owner
            .post_api(action, &format!("{form}&token={}", enc(&csrf)))
            .await;
        assert!(r.get("error").is_none(), "{action}: {r}");
        r
    };
    let new_property = async |owner: &mut Browser, label: &str| -> String {
        let data = json!({"datatype": "external-id",
            "labels": {"en": {"language": "en", "value": label}}});
        let r = edit(
            owner,
            "wbeditentity",
            format!("new=property&data={}", enc(&data.to_string())),
        )
        .await;
        r["entity"]["id"].as_str().unwrap().to_string()
    };
    let p = new_property(&mut owner, "FamilySearch ID").await;
    let q = new_property(&mut owner, "Other ID").await;

    // wbeditentity: a new item whose statement's snaks say no data type.
    let data = json!({
        "labels": {"en": {"language": "en", "value": "Someone"}},
        "claims": [{"type": "statement", "rank": "normal", "mainsnak": bare(&p, "KWCB-X1Y"),
            "qualifiers": {q.clone(): [bare(&q, "qualified")]},
            "references": [{"snaks": {q.clone(): [bare(&q, "referenced")]}}]}]
    });
    let r = edit(
        &mut owner,
        "wbeditentity",
        format!("new=item&data={}", enc(&data.to_string())),
    )
    .await;
    let item = r["entity"]["id"].as_str().unwrap().to_string();
    let s = &r["entity"]["claims"][&p][0];
    assert_eq!(s["mainsnak"]["datatype"], "external-id", "{r}");
    assert_eq!(s["qualifiers"][&q][0]["datatype"], "external-id", "{r}");
    assert_eq!(
        s["references"][0]["snaks"][&q][0]["datatype"], "external-id",
        "{r}"
    );

    // wbsetclaim: a second statement, its main snak bare.
    let claim = json!({"id": format!("{item}$5627445f-43cb-ed6d-3adb-760e85bd17ee"),
        "type": "statement", "rank": "normal", "mainsnak": bare(&q, "OTHER-1")});
    edit(
        &mut owner,
        "wbsetclaim",
        format!("claim={}", enc(&claim.to_string())),
    )
    .await;

    // wbsetqualifier: a qualifier on it, bare.
    edit(
        &mut owner,
        "wbsetqualifier",
        format!(
            "claim={}&property={q}&snaktype=value&value={}",
            enc(&format!("{item}$5627445f-43cb-ed6d-3adb-760e85bd17ee")),
            enc("\"qual-2\"")
        ),
    )
    .await;

    // wbcreateclaim: already filled the data type from the property.
    edit(
        &mut owner,
        "wbcreateclaim",
        format!(
            "entity={item}&property={p}&snaktype=value&value={}",
            enc("\"KWCB-X2Z\"")
        ),
    )
    .await;
    drain(&database).await;

    let got = owner.api(&format!("action=wbgetentities&ids={item}")).await;
    let claims = &got["entities"][&item]["claims"];
    for s in claims[&p]
        .as_array()
        .unwrap()
        .iter()
        .chain(claims[&q].as_array().unwrap())
    {
        assert_eq!(s["mainsnak"]["datatype"], "external-id", "{s}");
    }
    assert_eq!(
        claims[&q][0]["qualifiers"][&q][0]["datatype"], "external-id",
        "{got}"
    );
    assert_eq!(
        identifiers(&database, &item).await,
        vec![
            format!("{p}=external-id KWCB-X1Y"),
            format!("{p}=external-id KWCB-X2Z"),
            format!("{q}=external-id OTHER-1"),
        ]
    );
}
