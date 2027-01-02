//! An ID merged into another is answered as a redirect to it (04 §4.1, §4.12; 0004 A30): by
//! `wbgetentities`, `Special:EntityData`, the REST entity routes and the site, with its own
//! history left where it is, and no write to it, or erasure of it, reaching the entity it was
//! merged into. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::fmt::Write as _;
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
use triplespace_cli::{adopt, instance};

const DB: &str = "tsmerged_test";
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
        adopt: Some(format!("https://{HOST}/")),
        owner: Some(7),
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
    headers: axum::http::HeaderMap,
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
        let headers = r.headers().clone();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        Got {
            status,
            headers,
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

const REST: &str = "/w/rest.php/triplespace/v0";

/// A page of a dump, with its revisions' texts, oldest first.
fn page(id: u64, title: &str, ns: u32, model: &str, texts: &[Value]) -> String {
    let mut revisions = String::new();
    for (n, text) in (0..).zip(texts) {
        writeln!(
            revisions,
            "<revision><id>{}</id><timestamp>2026-09-2{n}T14:02:11Z</timestamp>\
             <contributor><username>Owner</username><id>7</id></contributor>\
             <model>{model}</model><format>application/json</format>\
             <text xml:space=\"preserve\">{text}</text></revision>",
            100 * id + n
        )
        .unwrap();
    }
    format!("<page><title>{title}</title><ns>{ns}</ns><id>{id}</id>\n{revisions}</page>\n")
}

fn item(id: &str, label: &str, claims: &Value) -> Value {
    json!({"type": "item", "id": id, "labels": {"en": {"language": "en", "value": label}},
        "descriptions": {}, "aliases": {}, "claims": claims, "sitelinks": {}})
}

/// The statement `P1`: an item.
fn names(subject: &str, value: &str) -> Value {
    json!({"P1": [{"id": format!("{subject}$00000000-0000-4000-8000-000000000001"), "type": "statement",
        "rank": "normal", "mainsnak": {"snaktype": "value", "property": "P1", "datatype": "wikibase-item",
        "datavalue": {"type": "wikibase-entityid",
            "value": {"entity-type": "item", "id": value, "numeric-id": value[1..].parse::<u64>().unwrap()}}}}]})
}

fn redirect(from: &str, to: &str) -> Value {
    json!({"entity": from, "redirect": to})
}

/// Adopts a wiki where Q2 was merged into Q1 and Q3 into Q2; where Q5 was merged into Q6;
/// where Q7 and Q8 are redirects to each other; and where a statement of Q4 still names Q2.
async fn adopt_merges(database: &str) {
    let none = json!({});
    let wiki = [
        page(
            11,
            "Property:P1",
            122,
            "wikibase-property",
            &[
                json!({"type": "property", "id": "P1", "datatype": "wikibase-item",
                "labels": {"en": {"language": "en", "value": "part of"}},
                "descriptions": {}, "aliases": {}, "claims": {}}),
            ],
        ),
        page(
            21,
            "Item:Q1",
            120,
            "wikibase-item",
            &[item("Q1", "Kept", &none)],
        ),
        page(
            22,
            "Item:Q2",
            120,
            "wikibase-item",
            &[item("Q2", "Merged away", &none), redirect("Q2", "Q1")],
        ),
        page(
            23,
            "Item:Q3",
            120,
            "wikibase-item",
            &[item("Q3", "Merged twice", &none), redirect("Q3", "Q2")],
        ),
        page(
            24,
            "Item:Q4",
            120,
            "wikibase-item",
            &[item("Q4", "Whole", &names("Q4", "Q2"))],
        ),
        page(25, "Item:Q5", 120, "wikibase-item", &[redirect("Q5", "Q6")]),
        page(
            26,
            "Item:Q6",
            120,
            "wikibase-item",
            &[item("Q6", "Private thing", &none)],
        ),
        page(27, "Item:Q7", 120, "wikibase-item", &[redirect("Q7", "Q8")]),
        page(28, "Item:Q8", 120, "wikibase-item", &[redirect("Q8", "Q7")]),
    ]
    .concat();
    let dump = std::env::temp_dir().join(format!("tsmerged-{}.xml", std::process::id()));
    std::fs::write(
        &dump,
        format!(
            "<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\" version=\"0.11\" xml:lang=\"en\">\n\
             <siteinfo><sitename>Wiki</sitename><dbname>wiki</dbname><base>https://{HOST}/wiki/Main_Page</base>\
             <namespaces><namespace key=\"0\" case=\"first-letter\"/><namespace key=\"120\" case=\"first-letter\">Item</namespace>\
             <namespace key=\"122\" case=\"first-letter\">Property</namespace></namespaces></siteinfo>\n{wiki}</mediawiki>\n"
        ),
    )
    .unwrap();
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.to_string(),
        tenant: TENANT.into(),
        dump: dump.clone(),
        source: format!("https://{HOST}/"),
        version: Some("test".into()),
        frozen: true,
        current_only: false,
        counters: Some("item=8,property=1".into()),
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
    let _ = std::fs::remove_file(&dump);
}

impl Browser {
    fn of(router: &Router) -> Self {
        Self {
            router: router.clone(),
            cookie: None,
        }
    }

    async fn rest(&mut self, path: &str) -> (StatusCode, Value, String) {
        let g = self.get(&format!("{REST}{path}")).await;
        let tags = g.headers.get("cache-tag");
        let tags = tags.map_or("", |t| t.to_str().unwrap()).to_string();
        (
            g.status,
            serde_json::from_str(&g.body).unwrap_or(Value::Null),
            tags,
        )
    }

    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn send_json(&mut self, method: &str, path: &str, body: &Value) -> Got {
        let body = (
            "application/json".to_string(),
            body.to_string().into_bytes(),
        );
        self.send(method, &format!("{REST}{path}"), Some(body))
            .await
    }
}

// 04 §4.1, §4.12 (0004 §1, A30)
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_merged_id_is_answered_as_a_redirect_to_its_target() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    };
    adopt_merges(&database).await;
    let router = site(&database, &key_file).await;
    let mut anon = Browser::of(&router);

    // 0004 §1 (A33). `wbgetentities`: the target, keyed by the ID asked for, with `redirects`
    // beside it, straight and through a chain.
    for from in ["Q2", "Q3"] {
        let v = anon.api(&format!("action=wbgetentities&ids={from}")).await;
        let found = &v["entities"][from];
        assert_eq!(found["id"], "Q1", "{v}");
        assert_eq!(found["labels"]["en"]["value"], "Kept", "{v}");
        assert_eq!(found["redirects"], json!({"from": from, "to": "Q1"}), "{v}");
        assert!(v["entities"].get("Q1").is_none(), "{v}");
        // `redirects=no`: as a deleted entity is.
        let v = anon
            .api(&format!("action=wbgetentities&ids={from}&redirects=no"))
            .await;
        assert_eq!(
            v["entities"][from],
            json!({"id": from, "missing": ""}),
            "{v}"
        );
    }
    let v = anon.api("action=wbgetentities&ids=Q1&redirects=no").await;
    assert_eq!(v["entities"]["Q1"]["labels"]["en"]["value"], "Kept", "{v}");
    assert!(v["entities"]["Q1"].get("redirects").is_none(), "{v}");
    let v = anon
        .api("action=wbgetentities&ids=Q1&redirects=maybe")
        .await;
    assert_eq!(v["error"]["code"], "badvalue", "{v}");
    // The answer changes with each ID on the way, so it is tagged with all of them.
    let g = anon
        .get("/w/api.php?action=wbgetentities&ids=Q3&format=json")
        .await;
    let tags = g.headers["cache-tag"].to_str().unwrap();
    for id in ["Q1", "Q2", "Q3"] {
        assert!(tags.contains(&format!("entity:{id}")), "{id}: {tags}");
    }
    // Redirects that lead to each other lead to no entity.
    let v = anon.api("action=wbgetentities&ids=Q7|Q8").await;
    assert!(v["entities"]["Q7"].get("missing").is_some(), "{v}");
    assert!(v["entities"]["Q8"].get("missing").is_some(), "{v}");

    // `Special:EntityData`, in JSON and in RDF, which says what the ID asked for is.
    let g = anon.get("/wiki/Special:EntityData/Q2.json").await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let v: Value = serde_json::from_str(&g.body).unwrap();
    assert_eq!(v["entities"]["Q1"]["redirects"]["from"], "Q2", "{v}");
    let tags = g.headers["cache-tag"].to_str().unwrap();
    assert!(
        tags.contains("entity:Q1") && tags.contains("entity:Q2"),
        "{tags}"
    );
    let same = format!(
        "<https://{HOST}/entity/Q2> <http://www.w3.org/2002/07/owl#sameAs> <https://{HOST}/entity/Q1> ."
    );
    // The same of an entity whose statement still names the merged one.
    for id in ["Q2", "Q4"] {
        let g = anon.get(&format!("/wiki/Special:EntityData/{id}.nt")).await;
        assert_eq!(g.status, StatusCode::OK, "{}", g.body);
        assert!(g.body.contains(&same), "{id}: {}", g.body);
        assert!(g.body.contains("\"Kept\"@en"), "{id}: {}", g.body);
    }

    // The page bundle and the provenance are the target's; the labels' answer is under the
    // ID asked, with the target's label.
    let (status, v, tags) = anon.rest("/entity/Q3/page").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["id"], "Q1", "{v}");
    assert_eq!(v["redirects"], json!({"from": "Q3", "to": "Q1"}), "{v}");
    for id in ["Q1", "Q2", "Q3"] {
        assert!(tags.contains(&format!("entity:{id}")), "{id}: {tags}");
    }
    let (status, v, _) = anon.rest("/entity/Q2/provenance").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, v, _) = anon.rest("/labels?ids=Q2&language=en").await;
    assert!(v["labels"]["Q2"].to_string().contains("Kept"), "{v}");

    // 04 §4.12 (0004 A34). Searched for, it finds the target, by the ID that was typed; and
    // the search box and the resolver go there.
    for (typed, from) in [("Q2", "Q2"), ("q3", "Q3"), ("Merged%20twice%20(Q3)", "Q3")] {
        let path =
            format!("/w/api.php?action=wbsearchentities&search={typed}&language=en&format=json");
        let g = anon.get(&path).await;
        let v: Value = serde_json::from_str(&g.body).unwrap();
        assert_eq!(v["search"].as_array().unwrap().len(), 1, "{v}");
        let hit = &v["search"][0];
        assert_eq!(hit["id"], "Q1", "{v}");
        assert_eq!(hit["title"], "Item:Q1", "{v}");
        assert_eq!(hit["label"], "Kept", "{v}");
        assert_eq!(
            hit["match"],
            json!({"type": "entityId", "text": from}),
            "{v}"
        );
        assert_eq!(hit["aliases"], json!([from]), "{v}");
        let tags = g.headers["cache-tag"].to_str().unwrap();
        for id in ["Q1", "Q2", from] {
            assert!(tags.contains(&format!("entity:{id}")), "{id}: {tags}");
        }
    }
    let goes = json!({"kind": "entity", "id": "Q1", "title": "Item:Q1"});
    let (_, v, tags) = anon.rest("/suggest?q=Q3").await;
    assert_eq!(v["goto"], goes, "{v}");
    assert!(tags.contains("entity:Q2"), "{tags}");
    let (status, v, tags) = anon.rest("/resolve?q=Q3").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["id"], "Q1", "{v}");
    assert!(tags.contains("entity:Q2"), "{tags}");
    // Not as another type, and not where the redirects lead to no entity.
    for query in ["search=Q2&type=property", "search=Q7&type=item"] {
        let v = anon
            .api(&format!("action=wbsearchentities&language=en&{query}"))
            .await;
        assert_eq!(v["search"], json!([]), "{query}: {v}");
    }

    // What is the ID's own stays there: its history, and what still names it.
    let (status, own, _) = anon.rest("/entity/Q2/history").await;
    assert_eq!(status, StatusCode::OK, "{own}");
    let rows = own["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "its item and its redirect: {own}");
    let (status, v, _) = anon.rest("/entity/Q2/referrers").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.to_string().contains("\"Q4\""), "{v}");

    // The site sends its page to the target's, and shows its own history.
    let g = anon.get("/wiki/Item:Q3").await;
    assert_eq!(g.status, StatusCode::FOUND, "{}", g.body);
    assert_eq!(g.headers[header::LOCATION], "/wiki/Item:Q1");
    let g = anon.get("/wiki/Item:Q2?action=history").await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert_eq!(
        g.body.matches("class=\"ts-change ").count(),
        2,
        "{}",
        g.body
    );
    let g = anon.get("/wiki/Item:Q2?oldid=2200").await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert!(g.body.contains("Merged away"), "{}", g.body);

    let g = anon.get("/wiki/Item:Q2?oldid=2201").await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    assert!(
        g.body
            .contains("Revision 2201 makes this page a redirect to Item:Q1."),
        "{}",
        g.body
    );
    let g = anon.get("/wiki/Item:Q2?diff=2201").await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);

    // `action=query`: its page is there still, and is a redirect; `redirects` follows it.
    let v = anon
        .api("action=query&prop=info%7Crevisions&titles=Item:Q3&rvprop=ids%7Ccontent&rvslots=main")
        .await;
    let found = &v["query"]["pages"][0];
    assert_eq!(found["title"], "Item:Q3", "{v}");
    assert_eq!(found["pageid"], 23, "{v}");
    assert_eq!(found["redirect"], true, "{v}");
    assert_eq!(found["lastrevid"], 2301, "{v}");
    assert_eq!(
        found["revisions"][0]["slots"]["main"]["content"], r#"{"entity":"Q3","redirect":"Q2"}"#,
        "{v}"
    );
    let v = anon
        .api("action=query&prop=info&titles=Item:Q3&redirects=1")
        .await;
    assert_eq!(
        v["query"]["redirects"],
        json!([{"from": "Item:Q3", "to": "Item:Q1"}]),
        "{v}"
    );
    assert_eq!(v["query"]["pages"][0]["title"], "Item:Q1", "{v}");
    // By its page ID it is the same page (04 §4.1).
    for more in ["", "&redirects=1"] {
        let by = |what: &str| format!("action=query&prop=info%7Crevisions&{what}{more}");
        let named = anon.api(&by("titles=Item:Q3")).await;
        assert_eq!(anon.api(&by("pageids=23")).await, named);
    }
    let v = anon.api("action=compare&fromrev=2200&torev=2201").await;
    assert_eq!(v["compare"]["totitle"], "Item:Q2", "{v}");
    let v = anon.api("action=compare&fromrev=2200&toid=22").await;
    assert_eq!(v["compare"]["totitle"], "Item:Q2", "{v}");
    assert_eq!(v["compare"]["torevid"], 2201, "{v}");

    // A write to a merged ID is refused, and says which entity to use; so is a read of its
    // statements alone, as Wikibase has it.
    let v = anon.api("action=wbgetclaims&entity=Q2").await;
    assert_eq!(v["error"]["code"], "unresolved-redirect", "{v}");
    let mut owner = Browser::of(&router);
    owner.login("Owner", "owner-secret-1234").await;
    let token = owner.csrf().await;
    let v = owner
        .post_api(
            "action=wbsetlabel",
            &format!("id=Q3&language=en&value=Changed&token={}", enc(&token)),
        )
        .await;
    assert_eq!(v["error"]["code"], "unresolved-redirect", "{v}");
    assert_eq!(
        v["error"]["redirects"],
        json!({"from": "Q3", "to": "Q1"}),
        "{v}"
    );
    let g = owner
        .send_json(
            "PUT",
            "/entity/Q2/sitelinks/museum.example",
            &json!({"url": "https://museum.example/x", "token": token}),
        )
        .await;
    assert!(
        g.status.is_client_error() && g.body.contains("unresolved-redirect"),
        "{} {}",
        g.status,
        g.body
    );
    let v = anon.api("action=wbgetentities&ids=Q1").await;
    assert_eq!(v["entities"]["Q1"]["labels"]["en"]["value"], "Kept", "{v}");

    // A page ID given as a member of a set is the merged entity's, as an entity's is.
    let g = owner
        .send_json(
            "POST",
            "/acl/set",
            &json!({"name": "Merged", "restrictions": {"edit": {"group": "owner"}},
                "members": [{"kind": "page", "id": 23}], "reason": "Kept", "token": token}),
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let v: Value = serde_json::from_str(&g.body).unwrap();
    let members = v["acl"]["members"].to_string();
    assert!(members.contains("Q3"), "{members}");

    // An ID merged into an entity the caller may not read is missing, and names nothing.
    let g = owner
        .send_json(
            "PUT",
            "/acl/entity/Q6",
            &json!({"restrictions": {"read": {"group": "owner"}}, "reason": "Private", "token": token}),
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    for path in [
        "/w/api.php?action=wbgetentities&ids=Q5&format=json".to_string(),
        "/wiki/Special:EntityData/Q5.json".into(),
        "/wiki/Item:Q5".into(),
        format!("{REST}/entity/Q5/page"),
        format!("{REST}/labels?ids=Q5&language=en"),
        "/w/api.php?action=wbgetclaims&entity=Q5&format=json".into(),
        "/w/api.php?action=query&prop=info&titles=Item:Q5&redirects=1&format=json".into(),
        "/w/api.php?action=wbsearchentities&search=Q5&language=en&format=json".into(),
        format!("{REST}/suggest?q=Q5"),
        format!("{REST}/resolve?q=Q5"),
    ] {
        let g = anon.get(&path).await;
        let tags = g.headers.get("cache-tag");
        let said = format!("{} {tags:?}", g.body);
        assert!(
            !said.contains("Q6") && !said.contains("Private thing"),
            "{path}: {said}"
        );
        assert_ne!(g.status, StatusCode::FOUND, "{path}");
    }
    let v = owner
        .api("action=wbsearchentities&search=Q5&language=en")
        .await;
    assert_eq!(v["search"][0]["id"], "Q6", "{v}");
    // Its own page is there, a redirect that does not say where it leads, by its page ID as
    // by its title.
    for more in ["", "&redirects=1"] {
        let by = |what: &str| format!("action=query&prop=info&{what}{more}");
        let v = anon.api(&by("pageids=25")).await;
        assert_eq!(v["query"]["pages"][0]["redirect"], true, "{v}");
        assert!(!v.to_string().contains("Q6"), "{v}");
        assert_eq!(anon.api(&by("titles=Item:Q5")).await, v);
    }
    let v = owner.api("action=wbgetentities&ids=Q5").await;
    assert_eq!(
        v["entities"]["Q5"]["redirects"],
        json!({"from": "Q5", "to": "Q6"}),
        "{v}"
    );
    // The target's restriction is said of the entry that shows it.
    assert!(v["ts-visibility"]["Q5"].is_object(), "{v}");

    // And one that is restricted itself is missing, though its target is public.
    let g = owner
        .send_json(
            "PUT",
            "/acl/entity/Q3",
            &json!({"restrictions": {"read": {"group": "owner"}}, "reason": "Private", "token": token}),
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let v = anon.api("action=wbgetentities&ids=Q3").await;
    assert!(v["entities"]["Q3"].get("missing").is_some(), "{v}");
    let v = anon.api("action=query&prop=info&pageids=23").await;
    assert_eq!(
        v["query"]["pages"],
        json!([{"pageid": 23, "missing": true}]),
        "{v}"
    );
    let (status, _, _) = anon.rest("/entity/Q3/page").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let v = anon
        .api("action=wbsearchentities&search=Q3&language=en")
        .await;
    assert_eq!(v["search"], json!([]), "{v}");
    let (status, _, _) = anon.rest("/entity/Q3/history").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // So is one that leads through a restricted one.
    for (id, groups) in [
        ("Q3", json!({"edit": {"group": "owner"}})),
        ("Q2", json!({"read": {"group": "owner"}})),
    ] {
        let g = owner
            .send_json(
                "PUT",
                &format!("/acl/entity/{id}"),
                &json!({"restrictions": groups, "reason": "Swap", "token": token}),
            )
            .await;
        assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    }
    let v = anon.api("action=wbgetentities&ids=Q3").await;
    assert!(v["entities"]["Q3"].get("missing").is_some(), "{v}");
    let (status, _, _) = anon.rest("/entity/Q3/page").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let v = anon
        .api("action=wbsearchentities&search=Q3&language=en")
        .await;
    assert_eq!(v["search"], json!([]), "{v}");
    let (status, _, _) = anon.rest("/entity/Q3/history").await;
    assert_eq!(status, StatusCode::OK);

    // Erasing a merged ID erases its own records, and leaves the entity it was merged into.
    let g = owner
        .send_json(
            "POST",
            "/entity/Q2/erase",
            &json!({"reason": "privacy", "authority": "ticket:7", "token": token}),
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let v: Value = serde_json::from_str(&g.body).unwrap();
    assert_eq!(v["erased"]["entity"], "Q2", "{v}");
    let v = owner.api("action=wbgetentities&ids=Q1|Q2").await;
    assert_eq!(v["entities"]["Q1"]["labels"]["en"]["value"], "Kept", "{v}");
    assert!(v["entities"]["Q2"].get("missing").is_some(), "{v}");
    let v = owner.api("action=query&prop=info&pageids=22").await;
    assert_eq!(v["query"]["pages"][0]["missing"], true, "{v}");
}
