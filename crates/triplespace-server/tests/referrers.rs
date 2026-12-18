//! `GET /entity/{id}/referrers` (0012 §5, A100; 17 §5.3; 03 §4.3): the entities that refer
//! to an entity, with their roles, as composition wrote `view.entity_ref` for real edits.
//! Nothing here writes `view` directly (`docs/testing/gotchas.md`). Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::instance;

const TENANT: &str = "refwiki";
const HOST: &str = "referrers.example";
const BASE: &str = "/w/rest.php/triplespace/v0";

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

async fn instance_at(name: &str) -> (String, std::path::PathBuf) {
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
        owner: Some(1),
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    (database, key_file)
}

async fn app(database: &str, key_file: &std::path::Path) -> App {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    App::new(
        triplespace_db::scratch::pools(database, 4),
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
    .unwrap()
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A caller, signed in once it has a cookie.
struct Session {
    router: Router,
    cookie: Option<String>,
}

impl Session {
    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        body: Option<(&str, String)>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match body {
            Some((ty, b)) => req
                .header(header::CONTENT_TYPE, ty)
                .body(Body::from(b))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(req).await.unwrap();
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
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn api(&mut self, query: &str, form: Option<&str>) -> Value {
        let method = if form.is_some() { "POST" } else { "GET" };
        let uri = format!("/w/api.php?{query}&format=json&formatversion=2");
        let body = form.map(|f| ("application/x-www-form-urlencoded", f.to_string()));
        self.send(method, &uri, body).await.2
    }

    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let body = body.map(|b| ("application/json", b.to_string()));
        let (s, _, v) = self.send(method, &format!("{BASE}{path}"), body).await;
        (s, v)
    }

    async fn login(&mut self) -> String {
        let t = self.api("action=query&meta=tokens&type=login", None).await;
        let t = t["query"]["tokens"]["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
        let cl = self
            .api(
                "action=clientlogin",
                Some(&format!(
                    "username=Owner&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
                    enc(&t)
                )),
            )
            .await;
        assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
        let csrf = self.api("action=query&meta=tokens", None).await;
        csrf["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn edit(&mut self, target: &str, data: &Value, csrf: &str) -> String {
        let v = self
            .api(
                "action=wbeditentity",
                Some(&format!(
                    "{target}&data={}&token={}",
                    enc(&data.to_string()),
                    enc(csrf)
                )),
            )
            .await;
        v["entity"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{v}"))
            .to_string()
    }
}

fn label(text: &str) -> Value {
    json!({"labels": {"en": {"language": "en", "value": text}}})
}

fn item_value(property: &str, id: &str) -> Value {
    json!({"snaktype": "value", "property": property,
           "datavalue": {"value": {"entity-type": "item", "id": id}, "type": "wikibase-entityid"}})
}

/// The IDs and roles of a page of referrers.
fn listed(v: &Value) -> Vec<(String, Vec<String>)> {
    v["referrers"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_string(),
                r["roles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect()
}

// 0012 §5 (A100); 17 §5.3; 03 §4.3: the referrers of an entity are the entities whose
// statements name it, with where; paged; less what the reader may not read; and an edit
// that drops the reference drops the referrer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn referrers_are_listed_with_their_roles_for_their_readers() {
    if admin_config().is_none() {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    }
    let (database, key_file) = instance_at("tsreferrers_test").await;
    let app = app(&database, &key_file).await;
    let router = router_with(app.clone(), triplespace_api_rest::routes());
    let mut owner = Session {
        router: router.clone(),
        cookie: None,
    };
    let mut anon = Session {
        router,
        cookie: None,
    };
    let csrf = owner.login().await;

    let mut property = label("cites");
    property["datatype"] = "wikibase-item".into();
    let p = owner.edit("new=property", &property, &csrf).await;
    let target = owner.edit("new=item", &label("Cited work"), &csrf).await;
    let other = owner.edit("new=item", &label("Another work"), &csrf).await;

    // As a value; in a qualifier; in a reference; and in all three.
    let mut by_value = label("By value");
    by_value["claims"] =
        json!([{"mainsnak": item_value(&p, &target), "type": "statement", "rank": "normal"}]);
    let by_value = owner.edit("new=item", &by_value, &csrf).await;
    let mut by_qualifier = label("By qualifier");
    by_qualifier["claims"] = json!([{"mainsnak": item_value(&p, &other), "type": "statement",
        "rank": "normal", "qualifiers": {p.clone(): [item_value(&p, &target)]}}]);
    let by_qualifier = owner.edit("new=item", &by_qualifier, &csrf).await;
    let mut by_reference = label("By reference");
    by_reference["claims"] = json!([{"mainsnak": item_value(&p, &other), "type": "statement",
        "rank": "normal", "references": [{"snaks": {p.clone(): [item_value(&p, &target)]}}]}]);
    let by_reference = owner.edit("new=item", &by_reference, &csrf).await;

    let (status, v) = anon
        .rest("GET", &format!("/entity/{target}/referrers"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["id"], target.as_str());
    let mut want = vec![
        (by_value.clone(), vec!["mainsnak".to_string()]),
        (by_qualifier.clone(), vec!["qualifier".to_string()]),
        (by_reference.clone(), vec!["reference".to_string()]),
    ];
    want.sort();
    assert_eq!(listed(&v), want, "{v}");
    assert!(v.get("continue").is_none(), "{v}");
    let first = &v["referrers"][0];
    assert_eq!(first["type"], "item");
    assert_eq!(
        first["title"],
        format!("Item:{}", first["id"].as_str().unwrap())
    );

    // The property is referred to by every item that uses it, in every role at once.
    let (_, v) = anon
        .rest("GET", &format!("/entity/{p}/referrers"), None)
        .await;
    let roles: Vec<_> = listed(&v).into_iter().map(|(_, r)| r).collect();
    assert!(
        roles.contains(&vec!["mainsnak".into(), "qualifier".into()]),
        "{v}"
    );
    assert!(
        roles.contains(&vec!["mainsnak".into(), "reference".into()]),
        "{v}"
    );

    // Paged: one at a time, in ID order, `continue` while there are more.
    let mut seen = Vec::new();
    let mut after = String::new();
    loop {
        let path = format!(
            "/entity/{target}/referrers?limit=1&continue={}",
            enc(&after)
        );
        let (_, v) = anon.rest("GET", &path, None).await;
        seen.extend(listed(&v));
        match v["continue"].as_str() {
            Some(c) => after = c.to_string(),
            None => break,
        }
    }
    assert_eq!(seen, want);
    let (status, _) = anon
        .rest(
            "GET",
            &format!("/entity/{target}/referrers?limit=101"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A public answer is tagged with the entity and each referrer it lists (03 §9.6).
    let (_, headers, _) = anon
        .send("GET", &format!("{BASE}/entity/{target}/referrers"), None)
        .await;
    let tags = headers["cache-tag"].to_str().unwrap();
    for id in [&target, &by_value, &by_qualifier, &by_reference] {
        assert!(tags.contains(&format!("entity:{id}")), "{tags}");
    }

    // A referrer under a `read` restriction is listed for those who may read it only.
    let (status, body) = owner
        .rest(
            "PUT",
            &format!("/acl/entity/{by_value}"),
            Some(json!({"restrictions": {"read": {"group": "owner"}}, "reason": "test", "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, v) = anon
        .rest("GET", &format!("/entity/{target}/referrers"), None)
        .await;
    assert!(!listed(&v).iter().any(|(id, _)| *id == by_value), "{v}");
    let (_, v) = owner
        .rest("GET", &format!("/entity/{target}/referrers"), None)
        .await;
    assert!(listed(&v).iter().any(|(id, _)| *id == by_value), "{v}");
    // And the restricted entity itself is not found by those who may not read it.
    let (status, _) = anon
        .rest("GET", &format!("/entity/{by_value}/referrers"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An edit that drops the reference drops the referrer.
    let mut dropped = label("By qualifier");
    dropped["claims"] =
        json!([{"mainsnak": item_value(&p, &other), "type": "statement", "rank": "normal"}]);
    owner
        .edit(&format!("id={by_qualifier}&clear=1"), &dropped, &csrf)
        .await;
    let (_, v) = owner
        .rest("GET", &format!("/entity/{target}/referrers"), None)
        .await;
    let ids: Vec<String> = listed(&v).into_iter().map(|(id, _)| id).collect();
    assert!(!ids.contains(&by_qualifier), "{v}");
    assert!(ids.contains(&by_reference), "{v}");

    // No such entity.
    let (status, v) = anon.rest("GET", "/entity/Q999999/referrers", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
}
