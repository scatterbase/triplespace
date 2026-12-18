//! `Special:CreateManyEntities` (0104 §11; 21 §6.6): a table pasted or uploaded, its rows
//! checked against the properties' data types in a preview, then created as one batch,
//! each row's new ID reported; the batch's job on `Special:Jobs`. And what the table's
//! text names beyond new items (0106 §2, §4, §5, §8): the item a row adds to, properties
//! to create first, other rows, and references. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.
//!
//! 0104 §11; 0106 §2; 0106 §8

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
use triplespace_cli::instance;

const DB: &str = "tscreateentities_test";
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
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file))
}

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query(sql, &[]).await.unwrap()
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
    /// The response's `Cache-Tag` and `ETag`.
    tags: (String, String),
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
        let named = |name: &str| {
            let v = r.headers().get(name).and_then(|v| v.to_str().ok());
            v.unwrap_or_default().to_string()
        };
        let tags = (named("cache-tag"), named("etag"));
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
            tags,
        }
    }

    async fn get(&mut self, path: &str) -> Got {
        self.send("GET", path, None).await
    }

    async fn api(&mut self, query: &str) -> Value {
        let g = self
            .get(&format!("/w/api.php?{query}&format=json&formatversion=2"))
            .await;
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

    async fn post_form(&mut self, path: &str, fields: &[(&str, &str)]) -> Got {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.send(
            "POST",
            path,
            Some((
                "application/x-www-form-urlencoded".into(),
                body.into_bytes(),
            )),
        )
        .await
    }

    /// A multipart post: the fields, then a file as `file`.
    async fn post_multipart(
        &mut self,
        path: &str,
        fields: &[(&str, &str)],
        file: Option<&[u8]>,
    ) -> Got {
        const B: &str = "----triplespace-create-test";
        let mut body = Vec::new();
        for (k, v) in fields {
            body.extend_from_slice(
                format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                    .as_bytes(),
            );
        }
        if let Some(f) = file {
            body.extend_from_slice(
                format!("--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"items.csv\"\r\nContent-Type: text/csv\r\n\r\n")
                    .as_bytes(),
            );
            body.extend_from_slice(f);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{B}--\r\n").as_bytes());
        self.send(
            "POST",
            path,
            Some((format!("multipart/form-data; boundary={B}"), body)),
        )
        .await
    }

    fn field(body: &str, name: &str) -> String {
        let marker = format!("name=\"{name}\" value=\"");
        let at = body
            .find(&marker)
            .unwrap_or_else(|| panic!("no field {name} in {body}"));
        body[at + marker.len()..]
            .split('"')
            .next()
            .unwrap_or_default()
            .to_string()
    }

    /// Posts the confirmation a preview shows, with every field its form carries: the
    /// plans, the batch, and the table, which the run saves first (0106 A9).
    async fn confirm(&mut self, preview: &str) -> Got {
        self.post_hidden(preview, "ts-createentities__confirm")
            .await
    }

    /// Posts the form of class `class` on a page of `Special:CreateManyEntities`, with
    /// its hidden fields.
    async fn post_hidden(&mut self, preview: &str, class: &str) -> Got {
        let at = preview
            .find(class)
            .unwrap_or_else(|| panic!("no form {class} in {preview}"));
        let form = preview[at..].split("</form>").next().unwrap_or_default();
        let mut fields: Vec<(String, String)> = Vec::new();
        for input in form.split("<input type=\"hidden\" name=\"").skip(1) {
            let (name, rest) = input.split_once("\" value=\"").expect("a value");
            let value = rest.split('"').next().unwrap_or_default();
            let value = value
                .replace("&quot;", "\"")
                .replace("&#34;", "\"")
                .replace("&#39;", "'")
                .replace("&#x27;", "'")
                .replace("&#x2f;", "/")
                .replace("&#47;", "/")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            fields.push((name.to_string(), value));
        }
        let fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.post_form("/wiki/Special:CreateManyEntities", &fields)
            .await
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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_table_becomes_items_under_one_batch() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;

    // A reader is asked to log in; the owner sees the form.
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    let asked = reader.get("/wiki/Special:CreateManyEntities").await;
    assert_eq!(asked.status, StatusCode::OK);
    assert!(asked.body.contains("Log in to create"), "{}", asked.body);
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    assert_eq!(form.status, StatusCode::OK, "{}", form.body);
    // The page's earlier name is sent on to it (0104 A5).
    let moved = owner.get("/wiki/Special:CreateEntities/Table:X").await;
    assert_eq!(moved.status, StatusCode::MOVED_PERMANENTLY);
    assert!(form.body.contains("name=\"rows\""), "{}", form.body);
    // A file is read on a page of its own (0106 A9), which this one links to.
    assert!(!form.body.contains("type=\"file\""), "{}", form.body);
    assert!(
        form.body
            .contains("href=\"/wiki/Special:CreateEntitiesFromFile\""),
        "{}",
        form.body
    );
    let token = Browser::field(&form.body, "token");

    // Two properties to fill: an item one and a quantity.
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let p_kind = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=property&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"instance of"}},"datatype":"wikibase-item"}"#),
                enc(&csrf)
            ),
        )
        .await;
    let p_kind = p_kind["entity"]["id"]
        .as_str()
        .expect("a property")
        .to_string();
    let p_pop = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=property&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"population"}},"datatype":"quantity"}"#),
                enc(&csrf)
            ),
        )
        .await;
    let p_pop = p_pop["entity"]["id"]
        .as_str()
        .expect("a property")
        .to_string();
    let city = owner
        .post_api(
            "action=wbeditentity",
            &format!(
                "new=item&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"city"}}}"#),
                enc(&csrf)
            ),
        )
        .await;
    let city = city["entity"]["id"].as_str().expect("an item").to_string();

    // The preview: a CSV with a bad row, a column nobody knows and a shared statement.
    let csv = format!(
        "label,description:de,aliases,{p_pop},notes\nPortland,\"Stadt in Oregon, USA\",PDX|Rose City,650000,x\n,,,twelve,\nSalem,Hauptstadt von Oregon,,175000,\n"
    );
    let preview = owner
        .post_multipart(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", ""),
                ("shared", &format!("{p_kind}:{city}")),
                ("batch", "cities 2026"),
            ],
            Some(csv.as_bytes()),
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
    let html = &preview.body;
    assert!(
        html.contains("2 items will be created, 0 added to and 1 row left out"),
        "{html}"
    );
    assert!(html.contains("population"), "{html}");
    assert!(html.contains("not a column name this page knows"), "{html}");
    assert!(html.contains("is not a value of type"), "{html}");
    assert!(
        html.contains("Portland") && html.contains("Salem"),
        "{html}"
    );
    assert!(html.contains("2 statements"), "{html}");
    assert!(html.contains("name=\"wpPlans\""), "{html}");
    let batch = Browser::field(html, "batch");
    assert_eq!(batch, "cities 2026");

    // The creation: two items, one batch job, the report naming each ID.
    let report = owner.confirm(html).await;
    assert_eq!(report.status, StatusCode::OK, "{}", report.body);
    let html = &report.body;
    assert!(
        html.contains("2 items created, 0 added to, 0 not written."),
        "{html}"
    );
    assert!(html.contains("The run is job "), "{html}");
    let rows = query(
        &database,
        "SELECT job_id, mode, status, batch FROM view.job WHERE tenant = 'wiki' AND mode = 'batch'",
    )
    .await;
    assert_eq!(rows.len(), 1, "one batch job");
    let job: i64 = rows[0].get(0);
    // The page closes its batch when the run ends (0104 A11).
    assert_eq!(rows[0].get::<_, String>(2), "closed");
    // And the run left a Table page (0106 A9), under a made-up name: it lists the two
    // items, and keeps the row that was not written.
    assert!(
        html.contains("1 row is still staged in the table"),
        "{html}"
    );
    let at = html.find("Table:Drafts/Owner/").expect("the table's title");
    let title = html[at..]
        .split(['<', '"'])
        .next()
        .unwrap_or_default()
        .to_string();
    let stored = owner
        .api(&format!(
            "action=query&prop=revisions&titles={}&rvprop=content&rvslots=main",
            enc(&title)
        ))
        .await;
    let stored: Value = serde_json::from_str(
        stored["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"]
            .as_str()
            .unwrap_or_default(),
    )
    .expect("the table is JSON");
    assert_eq!(
        stored["rows"]["ids"].as_array().map(Vec::len),
        Some(2),
        "{stored}"
    );
    assert!(
        html.contains(&format!("href=\"/wiki/Special:Jobs/{job}\"")),
        "{html}"
    );
    let written = query(
        &database,
        &format!("SELECT count(*) FROM view.activity WHERE tenant = 'wiki' AND job_id = {job} AND kind = 'edit'"),
    )
    .await;
    assert_eq!(written[0].get::<_, i64>(0), 2);
    let items = query(
        &database,
        "SELECT t.text FROM view.term t WHERE t.tenant = 'wiki' AND t.kind = 1 AND t.lang = 'en'
           AND t.entity_id LIKE 'Q%'",
    )
    .await;
    // Sorted here, not by the database: its collation differs between hosts.
    let mut labels: Vec<String> = items.iter().map(|r| r.get(0)).collect();
    labels.sort();
    assert_eq!(labels, ["Portland", "Salem", "city"]);
    let found = owner
        .api("action=wbsearchentities&search=Portland&language=en&type=item")
        .await;
    let id = found["search"][0]["id"]
        .as_str()
        .expect("Portland found")
        .to_string();
    let e = owner
        .api(&format!(
            "action=wbgetentities&ids={id}&props=claims|aliases|descriptions"
        ))
        .await;
    let e = &e["entities"][&id];
    assert_eq!(e["descriptions"]["de"]["value"], "Stadt in Oregon, USA");
    assert_eq!(e["aliases"]["en"].as_array().unwrap().len(), 2);
    assert_eq!(
        e["claims"][&p_pop][0]["mainsnak"]["datavalue"]["value"]["amount"],
        "+650000"
    );
    assert_eq!(
        e["claims"][&p_kind][0]["mainsnak"]["datavalue"]["value"]["id"],
        city
    );
}

/// Creates an entity through the API and returns its ID.
async fn make(owner: &mut Browser, csrf: &str, kind: &str, data: &str) -> String {
    let r = owner
        .post_api(
            "action=wbeditentity",
            &format!("new={kind}&data={}&token={}", enc(data), enc(csrf)),
        )
        .await;
    r["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no entity: {r}"))
        .to_string()
}

// 0106 §5, A12: a row whose identifier cell an earlier row holds adds to that row's item,
// and a later table's row whose identifier an item holds adds to the item; `GET
// /identifiers` names the items holding each value.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn rows_match_by_identifier() {
    let Some((database, key_file)) = setup("tscreateentities_keys_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let prop = |label: &str, dt: &str| {
        format!(r#"{{"labels":{{"en":{{"language":"en","value":"{label}"}}}},"datatype":"{dt}"}}"#)
    };
    let p_fs = make(
        &mut owner,
        &csrf,
        "property",
        &prop("FamilySearch collection ID", "external-id"),
    )
    .await;
    let p_url = make(&mut owner, &csrf, "property", &prop("reference URL", "url")).await;

    // The same collection on two lines: one item, a reference from each.
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    let token = Browser::field(&form.body, "token");
    let table = format!(
        "label,{p_fs},{p_fs}/ref:{p_url}\n\
         Ireland Land Records,1804886,https://example.org/a\n\
         Ireland Land Records,1804886,https://example.org/b\n\
         Ireland Deeds,2000,https://example.org/c\n"
    );
    let preview = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", &table),
                ("batch", "slice"),
            ],
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
    let html = &preview.body;
    assert!(html.contains("matches row 1"), "{html}");
    assert!(html.contains("row:1,Ireland Land Records"), "{html}");
    assert!(
        html.contains("2 items will be created, 1 added to"),
        "{html}"
    );
    // The grid's check: the `id` column the match adds is first, and the columns after it
    // keep their own labels and types (21 §6.7).
    let checked = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpFormat", "json"),
                ("rows", &table),
                ("batch", "slice"),
            ],
        )
        .await;
    let checked: Value = serde_json::from_str(&checked.body).expect("the check as JSON");
    let kinds: Vec<&str> = checked["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|c| c["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(kinds, ["id", "label", "property", "reference"], "{checked}");
    assert_eq!(
        checked["columns"][2]["label"], "FamilySearch collection ID",
        "{checked}"
    );
    assert_eq!(checked["columns"][2]["datatype"], "external-id");
    assert_eq!(checked["columns"][3]["datatype"], "url");
    let report = owner.confirm(html).await;
    assert_eq!(report.status, StatusCode::OK, "{}", report.body);
    assert!(
        report
            .body
            .contains("2 items created, 1 added to, 0 not written."),
        "{}",
        report.body
    );

    let held = owner
        .get(&format!(
            "/w/rest.php/triplespace/v0/identifiers?property={p_fs}&value=1804886&value=2000&value=9"
        ))
        .await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    let held: Value = serde_json::from_str(&held.body).expect("JSON");
    let found = held["found"].as_object().expect("found");
    assert_eq!(found.len(), 2, "{held}");
    let land = found["1804886"][0].as_str().expect("one item").to_string();
    assert_eq!(found["1804886"].as_array().map(Vec::len), Some(1), "{held}");
    assert_ne!(found["2000"][0].as_str(), Some(land.as_str()));
    // Every value has its key, held or not; an unbound property's values are their own
    // (0106 A15).
    assert_eq!(
        held["keys"],
        json!({"1804886": "1804886", "2000": "2000", "9": "9"}),
        "{held}"
    );
    let e = owner
        .api(&format!("action=wbgetentities&ids={land}&props=claims"))
        .await;
    let claims = &e["entities"][&land]["claims"][&p_fs];
    assert_eq!(claims.as_array().map(Vec::len), Some(1), "{e}");
    assert_eq!(
        claims[0]["references"].as_array().map(Vec::len),
        Some(2),
        "{e}"
    );

    // A later table: the row holding the same identifier adds to the item.
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    let token = Browser::field(&form.body, "token");
    let table = format!(
        "label,{p_fs},{p_fs}/ref:{p_url}\n\
         Ireland Land Records,1804886,https://example.org/d\n"
    );
    let preview = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", &table),
                ("batch", "slice 2"),
            ],
        )
        .await;
    let html = &preview.body;
    assert!(html.contains(&format!("matches {land}")), "{html}");
    let report = owner.confirm(html).await;
    assert!(report.body.contains("1 added to"), "{}", report.body);
    let e = owner
        .api(&format!("action=wbgetentities&ids={land}&props=claims"))
        .await;
    assert_eq!(
        e["entities"][&land]["claims"][&p_fs][0]["references"]
            .as_array()
            .map(Vec::len),
        Some(3),
        "{e}"
    );
}

// 0106 §2, §4, §5, §8: the text names the item a row adds to, a property to create first,
// another row, and a statement's own reference; the preview fills in what it finds.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_text_names_ids_new_properties_references_and_rows() {
    let Some((database, key_file)) = setup("tscreateentities_text_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    assert!(form.body.contains("name=\"reference\""), "{}", form.body);
    let token = Browser::field(&form.body, "token");
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let prop = |label: &str, dt: &str| {
        format!(r#"{{"labels":{{"en":{{"language":"en","value":"{label}"}}}},"datatype":"{dt}"}}"#)
    };
    let p_kind = make(
        &mut owner,
        &csrf,
        "property",
        &prop("instance of", "wikibase-item"),
    )
    .await;
    let p_date = make(&mut owner, &csrf, "property", &prop("published", "time")).await;
    let p_url = make(&mut owner, &csrf, "property", &prop("reference URL", "url")).await;
    let p_pub = make(
        &mut owner,
        &csrf,
        "property",
        &prop("publisher", "wikibase-item"),
    )
    .await;
    let paper = make(
        &mut owner,
        &csrf,
        "item",
        r#"{"labels":{"en":{"language":"en","value":"paper"}}}"#,
    )
    .await;
    let acme = make(
        &mut owner,
        &csrf,
        "item",
        r#"{"labels":{"en":{"language":"en","value":"Acme Press"}},"descriptions":{"en":{"language":"en","value":"a publisher"}}}"#,
    )
    .await;

    // Row 1 names row 2, which is Acme Press as it stands; row 3 gives the item another
    // label; row 4 names a row that will not be written. A new property has no data type.
    let table = format!(
        "label,description,{p_date},{p_date}/ref:{p_url},{p_pub},new:Founded,source\n\
         Paper A,a paper,1969,https://example.org/own,row:2,,https://example.org/a\n\
         Acme Press,a publisher,,,,1901,https://example.org/b\n\
         Paper B,another paper,1970,,row:4,,\n\
         ,,,,,,\n"
    );
    let shared = format!("{p_kind}:{paper}");
    let reference = format!("{p_url}:{{source}}");
    let fields = |rows: &str| {
        vec![
            ("token", token.clone()),
            ("wpStep", "preview".to_string()),
            ("rows", rows.to_string()),
            ("shared", shared.clone()),
            ("reference", reference.clone()),
            ("batch", "papers".to_string()),
        ]
    };
    let (router, cookie) = (owner.router.clone(), owner.cookie.clone());
    let post = |f: Vec<(&'static str, String)>| {
        let mut browser = Browser {
            router: router.clone(),
            cookie: cookie.clone(),
        };
        async move {
            let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
            browser
                .post_form("/wiki/Special:CreateManyEntities", &f)
                .await
        }
    };
    let first = post(fields(&table)).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let html = &first.body;
    // The data type is proposed and written into the header, the match into `id`; nothing
    // can be confirmed until the rows are checked again.
    assert!(html.contains("new:Founded@time"), "{html}");
    assert!(html.contains(&format!("matches {acme}")), "{html}");
    assert!(
        html.contains(&format!("{acme},Acme Press,a publisher")),
        "{html}"
    );
    assert!(
        html.contains("which is not a row that will be written"),
        "{html}"
    );
    assert!(
        !html.contains(">Create 1 item, add to 1, skip 1<"),
        "{html}"
    );

    // Checked again as the preview wrote it, with a term that differs on a third item.
    let table = format!(
        "id,label,description,{p_date},{p_date}/ref:{p_url},{p_pub},new:Founded@time,source\n\
         ,Paper A,a paper,1969,https://example.org/own,row:2,,https://example.org/a\n\
         {acme},Acme Press,a publisher,,,,1901,https://example.org/b\n\
         {paper},Papers,,,,,,\n\
         skip,Paper C,skipped,,,,,\n"
    );
    let second = post(fields(&table)).await;
    let html = &second.body;
    assert!(
        html.contains("1 item will be created, 1 added to and 2 rows left out"),
        "{html}"
    );
    assert!(html.contains("term conflict (1)"), "{html}");
    assert!(html.contains("skipped"), "{html}");
    assert!(html.contains("Create 1 item, add to 1, skip 2"), "{html}");

    let report = owner.confirm(html).await;
    let html = &report.body;
    assert!(
        html.contains("1 item created, 1 added to, 0 not written."),
        "{html}"
    );
    assert!(html.contains("Property “Founded” created as "), "{html}");
    let jobs = query(
        &database,
        "SELECT job_id FROM view.job WHERE tenant = 'wiki' AND mode = 'batch'",
    )
    .await;
    assert_eq!(jobs.len(), 1, "the property and both rows are one job");

    // The new property, and the publisher with what the row added under its reference.
    let founded = owner
        .api("action=wbsearchentities&search=Founded&language=en&type=property")
        .await;
    let founded = founded["search"][0]["id"]
        .as_str()
        .expect("Founded")
        .to_string();
    let e = owner
        .api(&format!("action=wbgetentities&ids={acme}|{founded}"))
        .await;
    assert_eq!(e["entities"][&founded]["datatype"], "time");
    let a = &e["entities"][&acme];
    assert_eq!(
        a["claims"][&founded][0]["mainsnak"]["datavalue"]["value"]["time"],
        "+1901-00-00T00:00:00Z"
    );
    assert_eq!(
        a["claims"][&p_kind][0]["references"][0]["snaks"][&p_url][0]["datavalue"]["value"],
        "https://example.org/b"
    );
    // The paper names the publisher's item; its date carries its own reference only.
    let found = owner
        .api("action=wbsearchentities&search=Paper%20A&language=en&type=item")
        .await;
    let id = found["search"][0]["id"]
        .as_str()
        .expect("Paper A")
        .to_string();
    let e = owner.api(&format!("action=wbgetentities&ids={id}")).await;
    let e = &e["entities"][&id];
    assert_eq!(
        e["claims"][&p_pub][0]["mainsnak"]["datavalue"]["value"]["id"],
        acme
    );
    let refs = e["claims"][&p_date][0]["references"].as_array().unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(
        refs[0]["snaks"][&p_url][0]["datavalue"]["value"],
        "https://example.org/own"
    );
    assert_eq!(
        e["claims"][&p_kind][0]["references"][0]["snaks"][&p_url][0]["datavalue"]["value"],
        "https://example.org/a"
    );

    // Run again, the paper matches itself and nothing is left to add.
    let again = post(fields(&table)).await;
    assert!(
        again.body.contains("0 items will be created, 2 added to"),
        "{}",
        again.body
    );
    let report = owner.confirm(&again.body).await;
    assert!(
        report
            .body
            .contains("already holds everything the row gives"),
        "{}",
        report.body
    );
}

// 0045 §3, §5; 0106 §9: a Table page's definition is held to its schema when saved and
// stored canonically; the page is drawn as its grid; a table being prepared is kept as a
// draft whose staged rows an import turns into listed rows.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_table_is_validated_drawn_and_kept_as_a_draft() {
    let Some((database, key_file)) = setup("tscreateentities_draft_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let p_kind = make(
        &mut owner,
        &csrf,
        "property",
        r#"{"labels":{"en":{"language":"en","value":"instance of"}},"datatype":"wikibase-item"}"#,
    )
    .await;
    let p_url = make(
        &mut owner,
        &csrf,
        "property",
        r#"{"labels":{"en":{"language":"en","value":"reference URL"}},"datatype":"url"}"#,
    )
    .await;
    let journal = make(
        &mut owner,
        &csrf,
        "item",
        r#"{"labels":{"en":{"language":"en","value":"journal"}}}"#,
    )
    .await;
    let nature = make(
        &mut owner,
        &csrf,
        "item",
        &format!(
            r#"{{"labels":{{"en":{{"language":"en","value":"Nature"}}}},"claims":[{{"mainsnak":{{"snaktype":"value","property":"{p_kind}","datavalue":{{"type":"wikibase-entityid","value":{{"entity-type":"item","id":"{journal}"}}}}}},"type":"statement","rank":"normal"}}]}}"#
        ),
    )
    .await;

    // A definition that is not one is refused, each problem with its place.
    let edit = |text: String| {
        format!(
            "title=Table:Journals&text={}&token={}",
            enc(&text),
            enc(&csrf)
        )
    };
    let refused = owner
        .post_api(
            "action=edit",
            &edit(r#"{"version": 1, "rows": {"ids": ["5"]}, "columns": []}"#.to_string()),
        )
        .await;
    assert_eq!(refused["error"]["code"], "ts-invalid-table", "{refused}");
    let info = refused["error"]["info"].as_str().unwrap_or_default();
    assert!(
        info.contains("rows.ids[0]") && info.contains("columns"),
        "{info}"
    );
    // One that is, is stored canonically: tenant-relative IDs in their stored form, one
    // row to a line.
    let saved = owner
        .post_api(
            "action=edit",
            &edit(format!(
                r#"{{"columns": [{{"language": "en", "field": "label"}}, {{"field": "statements", "property": "{p_kind}"}}], "rows": {{"ids": ["qqq{}", "Q999"]}}, "version": 1}}"#,
                &nature[1..]
            )),
        )
        .await;
    assert_eq!(saved["edit"]["result"], "Success", "{saved}");
    let stored = owner
        .api("action=query&prop=revisions&titles=Table:Journals&rvprop=content&rvslots=main")
        .await;
    let stored = stored["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        stored.contains(&format!(
            "    \"ids\": [\n      \"{nature}\",\n      \"Q999\"\n    ]"
        )),
        "{stored}"
    );

    // The page is its grid: the entity's label, its best value by its label, and a row
    // for the entity that is not there.
    let page = owner.get("/wiki/Table:Journals").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("ts-table__grid"), "{}", page.body);
    assert!(page.body.contains(">Nature<"), "{}", page.body);
    assert!(page.body.contains(">journal</a>"), "{}", page.body);
    assert!(page.body.contains("instance of"), "{}", page.body);
    assert!(
        page.body.contains("There is no such entity."),
        "{}",
        page.body
    );
    // For a viewer who may edit, the page carries what the grid's editor starts from
    // (0045 §6): the row's revision, and its one best value as a cell to edit.
    assert!(page.body.contains("id=\"ts-sheet-data\""), "{}", page.body);
    assert!(page.body.contains("\"page\":\"table\""), "{}", page.body);
    assert!(
        page.body.contains(&format!("\"text\":\"{journal}\"")),
        "{}",
        page.body
    );
    assert!(page.body.contains("\"guid\":\""), "{}", page.body);
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    let read = reader.get("/wiki/Table:Journals").await;
    assert!(read.body.contains("ts-table__grid") && !read.body.contains("ts-sheet-data"));

    // 0057 §8, `region=row/{id}`: one row of the grid as the page draws it, with links
    // as full URLs, the page's own `Cache-Tag`, so purging the page purges its rows,
    // and the `ETag` of the page's whole fragment, which is read from the same things.
    let part = "/w/index.php?title=Table:Journals&action=render";
    let row = reader.get(&format!("{part}&region=row/{nature}")).await;
    assert_eq!(row.status, StatusCode::OK, "{}", row.body);
    assert!(row.body.starts_with("<tr>") && row.body.ends_with("</tr>"));
    assert_eq!(row.body.matches("<tr").count(), 1, "{}", row.body);
    assert!(row.body.contains(">Nature<") && row.body.contains(">journal</a>"));
    let on_page = row.body.replace(&format!("https://{HOST}/"), "/");
    assert!(read.body.contains(&on_page), "the page draws the same row");
    let whole = reader.get(part).await;
    assert!(whole.body.contains(&row.body), "{}", whole.body);
    assert!(!read.tags.0.is_empty() && !whole.tags.1.is_empty());
    assert_eq!(row.tags.0, read.tags.0);
    assert_eq!(row.tags, whole.tags);
    // The ID is matched without regard to case; a row for an entity that is not there
    // is the page's too.
    let lower = reader
        .get(&format!("{part}&region=row/{}", nature.to_lowercase()))
        .await;
    assert_eq!(lower.body, row.body);
    let gone = reader.get(&format!("{part}&region=row/Q999")).await;
    assert_eq!(gone.status, StatusCode::OK);
    assert!(gone.body.contains("There is no such entity."));
    // A row the table does not list, a region that is no row, a row of an old revision
    // and a row of a page that is no table are unknown regions.
    let plain = format!("title=Help:Rows&text=A+page.&token={}", enc(&csrf));
    let made = owner.post_api("action=edit", &plain).await;
    assert_eq!(made["edit"]["result"], "Success", "{made}");
    for bad in [
        format!("{part}&region=row/Q424242"),
        format!("{part}&region=row/"),
        format!("{part}&region=terms"),
        format!("{part}&region=row/{nature}&oldid=1"),
        format!("/w/index.php?title=Help:Rows&action=render&region=row/{nature}"),
    ] {
        let r = reader.get(&bad).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
        assert!(r.body.contains("badregion"), "{bad}");
    }
    // A table that does not exist answers as its page does, with nothing in it.
    let none = reader
        .get("/w/index.php?title=Table:Nowhere&action=render&region=row/Q1")
        .await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert!(none.body.is_empty(), "{}", none.body);

    // A table being prepared is saved as a draft under the editor's name.
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    let token = Browser::field(&form.body, "token");
    let table = format!(
        "label,description,{p_kind},source,notes\n\
         Science,a journal,{journal},https://example.org/s,x\n\
         Nature,,row:1,https://example.org/n,\n\
         ,,nonsense,,\n"
    );
    let reference = format!("{p_url}:{{source}}");
    let saved = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpSave", "1"),
                ("rows", &table),
                ("shared", ""),
                ("reference", &reference),
                ("batch", ""),
                ("draftname", "journals"),
            ],
        )
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER, "{}", saved.body);
    let draft = "Table:Drafts/Owner/journals";
    // The draft's page shows its staged rows, and the way back.
    let page = owner.get(&format!("/wiki/{draft}")).await;
    assert!(page.body.contains("3 staged rows"), "{}", page.body);
    assert!(
        page.body.contains(&format!(
            "href=\"/wiki/Special:CreateManyEntities/{draft}\""
        )),
        "{}",
        page.body
    );
    // Opened again, the form holds the table as text, without the column nothing reads.
    let opened = owner
        .get(&format!("/wiki/Special:CreateManyEntities/{draft}"))
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert!(
        opened
            .body
            .contains(&format!("id,label,description,{p_kind},source\n")),
        "{}",
        opened.body
    );
    assert!(
        opened.body.contains(",Nature,,row:1,https://example.org/n"),
        "{}",
        opened.body
    );
    assert!(
        opened.body.contains(&format!("{p_url}:{{source}}")),
        "{}",
        opened.body
    );
    assert_eq!(Browser::field(&opened.body, "draft"), draft);

    // Checked and imported from the draft: the first row is created, the second matched
    // by hand to the existing item, the third cannot be written and stays staged.
    let rows = format!(
        "id,label,description,{p_kind},source\n\
         ,Science,a journal,{journal},https://example.org/s\n\
         {nature},Nature,,row:1,https://example.org/n\n\
         ,Third,,nonsense,\n"
    );
    let preview = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", &rows),
                ("shared", ""),
                ("reference", &reference),
                ("batch", "journals"),
                ("draft", draft),
            ],
        )
        .await;
    // The same check, as the grid asks for it (21 §6.7): each row's status as JSON.
    let checked = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpFormat", "json"),
                ("rows", &rows),
                ("shared", ""),
                ("reference", &reference),
                ("batch", "journals"),
                ("draft", draft),
            ],
        )
        .await;
    let checked: Value = serde_json::from_str(&checked.body).expect("the check as JSON");
    assert_eq!(checked["confirm"], "Create 1 item, add to 1, skip 1");
    assert_eq!(checked["rows"][0]["kind"], "new");
    assert_eq!(checked["rows"][1]["kind"], "matches");
    assert_eq!(checked["rows"][2]["kind"], "invalid");
    assert_eq!(checked["columns"][3]["datatype"], "wikibase-item");
    assert_eq!(checked["columns"][3]["label"], "instance of");
    assert_eq!(checked["labels"][&journal], "journal");
    let html = &preview.body;
    assert!(html.contains("Create 1 item, add to 1, skip 1"), "{html}");
    let report = owner.confirm(html).await;
    let html = &report.body;
    assert!(
        html.contains("1 item created, 1 added to, 0 not written."),
        "{html}"
    );
    assert!(
        html.contains("1 row is still staged in the table"),
        "{html}"
    );

    // The draft now lists the two items and keeps the row that was not written.
    let stored = owner
        .api(&format!(
            "action=query&prop=revisions&titles={draft}&rvprop=content&rvslots=main"
        ))
        .await;
    let stored: Value = serde_json::from_str(
        stored["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"]
            .as_str()
            .unwrap_or_default(),
    )
    .expect("the draft is JSON");
    let ids = stored["rows"]["ids"].as_array().expect("ids");
    assert_eq!(ids.len(), 2, "{stored}");
    assert!(ids.contains(&Value::String(nature.clone())), "{stored}");
    let staged = stored["staged"]["rows"].as_array().expect("staged rows");
    assert_eq!(staged.len(), 1, "{stored}");
    assert_eq!(staged[0]["cells"][0], "Third");
    // Nature's statement names the item the first row became.
    let science = ids
        .iter()
        .filter_map(Value::as_str)
        .find(|id| *id != nature)
        .unwrap()
        .to_string();
    let e = owner
        .api(&format!("action=wbgetentities&ids={nature}"))
        .await;
    let kinds = e["entities"][&nature]["claims"][&p_kind]
        .as_array()
        .unwrap();
    assert!(
        kinds
            .iter()
            .any(|c| c["mainsnak"]["datavalue"]["value"]["id"] == science.as_str()),
        "{kinds:?}"
    );
    // And the page draws both as rows, with the row left staged below them.
    let page = owner.get(&format!("/wiki/{draft}")).await;
    assert!(
        page.body.contains(">Science<") && page.body.contains(">Nature<"),
        "{}",
        page.body
    );
    assert!(page.body.contains("1 staged row"), "{}", page.body);
}

/// A Table page's definition, as it is stored.
async fn stored_table(owner: &mut Browser, title: &str) -> Value {
    let v = owner
        .api(&format!(
            "action=query&prop=revisions&titles={title}&rvprop=content&rvslots=main"
        ))
        .await;
    serde_json::from_str(
        v["query"]["pages"][0]["revisions"][0]["slots"]["main"]["content"]
            .as_str()
            .unwrap_or_default(),
    )
    .expect("the table is JSON")
}

/// The text of the form's table, as the page wrote it into its text box.
fn table_in(body: &str) -> String {
    textarea_in(body, "rows")
}

/// The text of the form's text box `name`, unescaped.
fn textarea_in(body: &str, name: &str) -> String {
    let at = body
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no text box {name}"));
    let rest = &body[at..];
    let from = rest.find('>').expect("the box's start") + 1;
    rest[from..]
        .split("</textarea>")
        .next()
        .unwrap_or_default()
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&amp;", "&")
}

// 0106 §7, A9: a file and QuickStatements commands are each read on a page of their own,
// which opens the table in `Special:CreateManyEntities`; the commands become items there.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_file_and_quickstatements_open_as_the_table() {
    let Some((database, key_file)) = setup("tscreateentities_file_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    for page in ["CreateEntitiesFromFile", "QuickStatements"] {
        let asked = reader.get(&format!("/wiki/Special:{page}")).await;
        assert_eq!(asked.status, StatusCode::OK);
        assert!(asked.body.contains("Log in to create"), "{}", asked.body);
    }
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let p_kind = make(
        &mut owner,
        &csrf,
        "property",
        r#"{"labels":{"en":{"language":"en","value":"instance of"}},"datatype":"wikibase-item"}"#,
    )
    .await;
    let p_url = make(
        &mut owner,
        &csrf,
        "property",
        r#"{"labels":{"en":{"language":"en","value":"reference URL"}},"datatype":"url"}"#,
    )
    .await;
    let city = make(
        &mut owner,
        &csrf,
        "item",
        r#"{"labels":{"en":{"language":"en","value":"city"}}}"#,
    )
    .await;

    // The file page: a CSV opens as the table, unchecked, in the form of the other page.
    let page = owner.get("/wiki/Special:CreateEntitiesFromFile").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("type=\"file\""), "{}", page.body);
    let csv = format!("label,{p_kind}\nPortland,{city}\n");
    let opened = owner
        .post_multipart(
            "/wiki/Special:CreateEntitiesFromFile",
            &[],
            Some(csv.as_bytes()),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert!(
        opened
            .body
            .contains("action=\"/wiki/Special:CreateManyEntities\""),
        "{}",
        opened.body
    );
    assert!(
        opened.body.contains("The table below was read for you"),
        "{}",
        opened.body
    );
    assert_eq!(table_in(&opened.body), csv);
    // No file, and nothing happens.
    let none = owner
        .post_multipart("/wiki/Special:CreateEntitiesFromFile", &[], None)
        .await;
    assert!(none.body.contains("Choose a file first."), "{}", none.body);

    // 21 §6.8; 0106 A13: a draft's columns are a mapping even with rows waiting in it, and
    // a file then opens as a new table, leaving those rows where they are.
    let token = Browser::field(&opened.body, "token");
    let saved = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpSave", "1"),
                ("rows", &format!("label,{p_kind}\nWaiting,{city}\n")),
                ("shared", &format!("{p_kind}:{city}")),
                ("reference", &format!("{p_url}:https://example.org/monthly")),
                ("draftname", "monthly"),
            ],
        )
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER, "{}", saved.body);
    let draft = "Table:Drafts/Owner/monthly";
    let page = owner
        .get(&format!("/wiki/Special:CreateEntitiesFromFile/{draft}"))
        .await;
    assert!(
        page.body.contains("has 1 rows waiting to be written"),
        "{}",
        page.body
    );
    let opened = owner
        .post_multipart(
            &format!("/wiki/Special:CreateEntitiesFromFile/{draft}"),
            &[],
            Some(format!("label,{p_kind}\nSalem,{city}\n").as_bytes()),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert!(
        !opened
            .body
            .contains(&format!("name=\"draft\" value=\"{draft}\"")),
        "a new table, not the draft: {}",
        opened.body
    );
    // The new table takes the draft's statements on every item and reference on every
    // statement, as it does with JavaScript (0106 A13).
    assert_eq!(
        textarea_in(&opened.body, "shared").trim(),
        format!("{p_kind}:{city}")
    );
    assert_eq!(
        textarea_in(&opened.body, "reference").trim(),
        format!("{p_url}:https://example.org/monthly")
    );
    let kept = stored_table(&mut owner, draft).await;
    assert_eq!(kept["staged"]["rows"][0]["cells"][0], "Waiting");

    // A file of QuickStatements commands is read as that page reads them.
    let commands = format!(
        "CREATE\nLAST|Len|\"Salem\"\nLAST|Den|\"capital of Oregon\"\nLAST|{p_kind}|{city}|S{}|\"https://example.org/salem\"\n{city}|Aen|\"town\"\n",
        &p_url[1..]
    );
    let from_file = owner
        .post_multipart(
            "/wiki/Special:CreateEntitiesFromFile",
            &[],
            Some(commands.as_bytes()),
        )
        .await;
    let expected = format!(
        "id,label,description,{p_kind},{p_kind}/ref:{p_url},aliases\n,Salem,capital of Oregon,{city},https://example.org/salem,\n{city},,,,,town\n"
    );
    assert_eq!(table_in(&from_file.body), expected, "{}", from_file.body);

    // The commands' own page: what the table cannot hold is refused by line.
    let page = owner.get("/wiki/Special:QuickStatements").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("name=\"commands\""), "{}", page.body);
    let refused = owner
        .post_form(
            "/wiki/Special:QuickStatements",
            &[("commands", &format!("-{city}|{p_kind}|{city}\n"))],
        )
        .await;
    assert!(refused.body.contains("Line 1 ("), "{}", refused.body);
    assert!(
        refused.body.contains("It removes something"),
        "{}",
        refused.body
    );
    assert!(
        refused
            .body
            .contains("action=\"/wiki/Special:QuickStatements\""),
        "{}",
        refused.body
    );

    // Read, checked and written: an item made, and an alias added to one that exists.
    let opened = owner
        .post_form("/wiki/Special:QuickStatements", &[("commands", &commands)])
        .await;
    assert_eq!(table_in(&opened.body), expected, "{}", opened.body);
    let token = Browser::field(&opened.body, "token");
    let preview = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", &expected),
                ("batch", "from commands"),
            ],
        )
        .await;
    assert!(
        preview.body.contains("Create 1 item, add to 1, skip 0"),
        "{}",
        preview.body
    );
    let report = owner.confirm(&preview.body).await;
    assert!(
        report
            .body
            .contains("1 item created, 1 added to, 0 not written."),
        "{}",
        report.body
    );
    let e = owner
        .api(&format!("action=wbgetentities&ids={city}&props=aliases"))
        .await;
    assert_eq!(e["entities"][&city]["aliases"]["en"][0]["value"], "town");
    let found = owner
        .api("action=wbsearchentities&search=Salem&language=en&type=item")
        .await;
    let id = found["search"][0]["id"]
        .as_str()
        .expect("Salem")
        .to_string();
    let e = owner.api(&format!("action=wbgetentities&ids={id}")).await;
    assert_eq!(
        e["entities"][&id]["claims"][&p_kind][0]["references"][0]["snaks"][&p_url][0]["datavalue"]
            ["value"],
        "https://example.org/salem"
    );
}

// 0106 §9, A2, A11: a table is kept under a title of its own, a draft moved there with
// its history; and a table larger than one run is written a run at a time, each run
// after the first reading the saved table, under one batch that is closed at the end.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_table_is_kept_under_its_own_title_and_written_a_run_at_a_time() {
    let Some((database, key_file)) = setup("tscreateentities_runs_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let site = site(&database, &key_file).await;
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let csrf =
        owner.api("action=query&meta=tokens&type=csrf").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
    let p_kind = make(
        &mut owner,
        &csrf,
        "property",
        r#"{"labels":{"en":{"language":"en","value":"part of"}},"datatype":"wikibase-item"}"#,
    )
    .await;
    let form = owner.get("/wiki/Special:CreateManyEntities").await;
    assert!(form.body.contains("name=\"keep\""), "{}", form.body);
    let token = Browser::field(&form.body, "token");

    // 502 rows: one that cannot be written, and the last one naming the first and
    // holding the only value of a property the table declares.
    let rows: Vec<String> = (1..=502)
        .map(|i| {
            let (kind, founded) = match i {
                7 => ("nonsense", ""),
                502 => ("row:1", "1901"),
                _ => ("", ""),
            };
            format!("Run item {i},{kind},{founded}\n")
        })
        .collect();
    let table = format!("label,{p_kind},new:Founded@time\n{}", rows.concat());
    let preview = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("rows", &table),
                ("batch", "runs"),
                ("draftname", "Table:Run items"),
                ("keep", "1"),
            ],
        )
        .await;
    assert!(
        preview.body.contains("Create 501 items, add to 0, skip 1"),
        "{}",
        preview.body
    );
    assert!(
        preview.body.contains("One run writes 500 rows."),
        "{}",
        preview.body
    );

    // The first run: 500 rows, the table kept under its own title, the batch still open.
    let first = owner.confirm(&preview.body).await;
    let html = &first.body;
    assert!(
        html.contains("500 items created, 0 added to, 0 not written."),
        "{html}"
    );
    assert!(html.contains("href=\"/wiki/Table:Run_items\""), "{html}");
    assert!(
        html.contains("1 row is still to be written, in the next run."),
        "{html}"
    );
    let job = |database: String| async move {
        let rows = query(
            &database,
            "SELECT status FROM view.job WHERE tenant = 'wiki' AND mode = 'batch'",
        )
        .await;
        assert_eq!(rows.len(), 1, "one batch job");
        rows[0].get::<_, String>(0)
    };
    assert_eq!(job(database.clone()).await, "running");
    let kept = stored_table(&mut owner, "Table:Run_items").await;
    assert_eq!(kept["rows"]["ids"].as_array().map(Vec::len), Some(500));
    let staged = kept["staged"]["rows"].as_array().expect("staged rows");
    assert_eq!(staged.len(), 2, "{staged:?}");
    // The row with a problem stays with its reason; the property is a column of its own.
    assert!(staged[0]["refused"].as_str().is_some(), "{staged:?}");
    assert!(
        staged[1].get("refused").is_none_or(Value::is_null),
        "{staged:?}"
    );
    let founded = kept["columns"][2]["property"]
        .as_str()
        .expect("the created property")
        .to_string();

    // The next run reads the saved table: the last row, naming the first row's item.
    let second = owner.post_hidden(html, "ts-createentities__continue").await;
    let html = &second.body;
    assert!(
        html.contains("1 item created, 0 added to, 0 not written."),
        "{html}"
    );
    assert!(!html.contains("ts-createentities__continue"), "{html}");
    assert_eq!(job(database.clone()).await, "closed");
    let kept = stored_table(&mut owner, "Table:Run_items").await;
    let ids = kept["rows"]["ids"].as_array().expect("ids").clone();
    assert_eq!(ids.len(), 501);
    assert_eq!(kept["staged"]["rows"].as_array().map(Vec::len), Some(1));
    let found = owner
        .api("action=wbsearchentities&search=Run%20item%20502&language=en&type=item")
        .await;
    let last = found["search"][0]["id"]
        .as_str()
        .expect("the last row")
        .to_string();
    let e = owner.api(&format!("action=wbgetentities&ids={last}")).await;
    let claims = &e["entities"][&last]["claims"];
    assert!(
        ids.contains(&claims[&p_kind][0]["mainsnak"]["datavalue"]["value"]["id"]),
        "{claims}"
    );
    assert_eq!(
        claims[&founded][0]["mainsnak"]["datavalue"]["value"]["time"],
        "+1901-00-00T00:00:00Z"
    );

    // A draft already saved is moved to a title of its own, with its history.
    let saved = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpSave", "1"),
                ("rows", "label\nKept later\n"),
                ("draftname", "later"),
            ],
        )
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER, "{}", saved.body);
    let open = owner
        .get("/wiki/Special:CreateManyEntities/Table:Drafts/Owner/later")
        .await;
    // The draft's own name is offered, to keep it under.
    assert!(
        open.body.contains("name=\"draftname\" value=\"later\""),
        "{}",
        open.body
    );
    let moved = owner
        .post_form(
            "/wiki/Special:CreateManyEntities",
            &[
                ("token", &token),
                ("wpStep", "preview"),
                ("wpSave", "1"),
                ("draft", "Table:Drafts/Owner/later"),
                ("rows", "label\nKept later\n"),
                ("draftname", "Kept later"),
                ("keep", "1"),
            ],
        )
        .await;
    assert_eq!(moved.status, StatusCode::SEE_OTHER, "{}", moved.body);
    let kept = stored_table(&mut owner, "Table:Kept_later").await;
    assert_eq!(kept["staged"]["rows"][0]["cells"][0], "Kept later");
    let history = owner
        .api("action=query&prop=revisions&titles=Table:Kept_later&rvprop=ids&rvlimit=10")
        .await;
    let revisions = history["query"]["pages"][0]["revisions"]
        .as_array()
        .map_or(0, Vec::len);
    assert!(revisions >= 2, "{history}");
    // A table of its own is not asked for a name again.
    let open = owner
        .get("/wiki/Special:CreateManyEntities/Table:Kept_later")
        .await;
    assert!(!open.body.contains("name=\"keep\""), "{}", open.body);
}
