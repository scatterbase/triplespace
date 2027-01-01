//! `wbparsevalue` and `wbformatvalue` (18 §2.3; 0012 A107): Wikidata's captured answers
//! (`docs/samples/wikidata/values.json`) asked again of this server, and what a value says of
//! this wiki's own entities. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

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
use triplespace_cli::{instance, sync};

mod common;

const DB: &str = "tsvalues_test";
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

async fn sync_dump(database: &str, entities: &[Value], version: &str) {
    let dump = std::env::temp_dir().join(format!("tsvalues-{}-{version}.json", std::process::id()));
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
        keep_stream: false,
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
}

fn code(r: &Value) -> &str {
    r["error"]["code"].as_str().unwrap_or("")
}

fn cases() -> Vec<Value> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/samples/wikidata/values.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Texts this server answers otherwise than Wikidata, on purpose (0012 A107). The parsers'
/// own differences stand with their reasons in
/// `crates/scatter-wikibase-model/tests/values_wikidata.rs`.
const OTHERWISE: &[&str] = &[
    // The parsers' own.
    "00:00",
    "1994 (Gregorian)",
    "Sept 1994",
    "1,994",
    "19. century CE",
    "1,23",
    "12,5",
    "1.234,5",
    // Only English month names are read, and in a language that swaps the point and the
    // comma a number that has either is refused.
    "8. Februar 1994",
    "Februar 1994",
    "8 février 1994",
    "1,234.5",
    // An ID is read as every parameter that takes one reads it: blanks around it are nothing,
    // and its number has no upper limit.
    " Q42 ",
    "Q999999999999",
    // Whether Commons has a file is not asked.
    "No such file 9f8e7d.jpg",
    "Example.nope",
    ".jpg",
];

/// An answer without what MediaWiki alone puts in one.
fn comparable(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                // Its text as HTML, where MediaWiki makes links.
                m.remove("html");
                m.values_mut().for_each(walk);
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            // One number is one value, `45` or `45.0`.
            Value::Number(n) => *v = json!(n.as_f64()),
            // A number in a message is wikitext there, and so is an entity's name.
            Value::String(s) => {
                // A language tag is the same in either case; MediaWiki writes `en-GB`.
                if let Some(rest) = s.strip_prefix("<span lang=\"")
                    && let Some((tag, rest)) = rest.split_once('"')
                {
                    *s = format!("<span lang=\"{}\"{rest}", tag.to_ascii_lowercase());
                } else if let Some(n) = s
                    .strip_prefix("{{formatnum:")
                    .and_then(|r| r.strip_suffix("|LOSSLESS}}"))
                {
                    *s = n.to_string();
                } else if let Some((_, name)) = s.strip_prefix("[[").and_then(|r| r.split_once('|'))
                {
                    *s = name.replace("]]", "");
                }
            }
            _ => {}
        }
    }
    walk(&mut v);
    v
}

// 18 §2.3
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn the_answers_are_wikidatas() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("skipping: no TRIPLESPACE_TEST_DATABASE_URL");
        return;
    };
    // The entities the capture asks about, under the IDs this wiki has them by.
    sync_dump(&database, &mirrored(), "1").await;
    let mut b = Browser {
        router: site(&database, &key_file).await,
        cookie: None,
    };
    let here = |s: &str| {
        let s = s.replace("\"Q42\"", "\"WDQ42\"").replace("/Q42", "/WDQ42");
        let s = s.replace("[[Q42", "[[WDQ42");
        ["P569", "P214"]
            .iter()
            .fold(s, |s, p| s.replace(p, &format!("WD{p}")))
    };
    // An item's page is in a namespace here, and in the main one there.
    let linked = |s: &str| {
        ["\"WDQ42", "/WDQ42", "[[WDQ42", "[[Q2000000000"]
            .iter()
            .fold(here(s), |s, link| {
                let (open, id) = link.split_at(link.find(['W', 'Q']).unwrap());
                s.replace(link, &format!("{open}Item:{id}"))
            })
    };
    let (mut checked, mut unused) = (0, OTHERWISE.to_vec());
    let mut wrong = Vec::new();
    for case in cases() {
        let request = case["request"].as_object().unwrap();
        let of = |k: &str| request.get(k).and_then(Value::as_str).unwrap_or("");
        let format = of("action") == "wbformatvalue";
        // What is not the same here: a unit's faults, an item by a number and no ID or with a
        // number too large for Wikidata, a property this wiki lacks, the label of a form's
        // language, and English forms in another language.
        if of("options").contains("\"Q11573\"")
            || of("options").contains("example.org/Q1")
            || of("datavalue").contains("numeric-id")
            || of("datavalue").contains("Q999999999999")
            || of("datavalue").contains("P31")
            || of("property") == "Q42"
            || (format && of("options").contains("lang"))
        {
            continue;
        }
        let form: Vec<String> = request
            .iter()
            .map(|(k, v)| {
                let v = v.as_str().unwrap();
                let v = if k == "values" { v.into() } else { here(v) };
                format!("{k}={}", enc(&v))
            })
            .collect();
        let version = if of("formatversion").is_empty() {
            "&formatversion=2"
        } else {
            ""
        };
        let g = b
            .send(
                "POST",
                &format!("/w/api.php?format=json{version}"),
                Some((
                    "application/x-www-form-urlencoded".into(),
                    form.join("&").into_bytes(),
                )),
            )
            .await;
        checked += 1;
        let ours = comparable(serde_json::from_str(&g.body).unwrap_or(Value::Null));
        let mut theirs = case["response"].clone();
        if let Some(r) = theirs["result"].as_str() {
            theirs["result"] = json!(linked(r));
        }
        let theirs = comparable(theirs);
        let none = Vec::new();
        let rows = |v: &Value| v["results"].as_array().unwrap_or(&none).clone();
        let (mut differ, mut otherwise) = (Vec::new(), false);
        if rows(&ours).len() != rows(&theirs).len() {
            differ.push(format!("{ours}\n   not {theirs}"));
        }
        for (o, t) in rows(&ours).iter().zip(&rows(&theirs)) {
            let raw = t["raw"].as_str().unwrap();
            // The wiki has no item 42 of its own, and no limit to a string's length.
            let own = (raw == "Q42" && of("validate") == "1") || raw.starts_with("xxxxx");
            otherwise |= own;
            if o == t || own {
                continue;
            }
            if OTHERWISE.contains(&raw) {
                otherwise = true;
                unused.retain(|u| *u != raw);
            } else {
                differ.push(format!("{o}\n   not {t}"));
            }
        }
        if ours["result"] != theirs["result"] {
            differ.push(format!("{} not {}", ours["result"], theirs["result"]));
        }
        // The first fault found, which another reading changes.
        let first = |v: &Value| (v["error"]["code"].clone(), v["error"]["info"].clone());
        if !otherwise && first(&ours) != first(&theirs) {
            differ.push(format!("{} not {}", ours["error"], theirs["error"]));
        }
        if !differ.is_empty() {
            wrong.push(format!("{}\n  {}", case["request"], differ.join("\n  ")));
        }
    }
    assert!(checked > 130, "only {checked} cases");
    assert!(
        wrong.is_empty(),
        "{} of {checked}\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(unused.is_empty(), "answered as Wikidata does: {unused:?}");
}

/// A statement with a string value.
fn formatter(id: &str, property: &str, url: &str, rank: &str) -> Value {
    json!({"id": id, "type": "statement", "rank": rank, "mainsnak": {"snaktype": "value",
        "property": property, "datatype": "string",
        "datavalue": {"type": "string", "value": url}}})
}

/// Wikidata's Q42, its unit of length and the capture's two properties.
fn mirrored() -> Vec<Value> {
    let entity = |id: &str, labels: &[(&str, &str)], datatype: Option<&str>| {
        let labels: serde_json::Map<String, Value> = labels
            .iter()
            .map(|(l, v)| ((*l).to_string(), json!({"language": l, "value": v})))
            .collect();
        let mut e = json!({"type": "item", "id": id, "lastrevid": 5,
            "modified": "2026-11-22T00:00:00Z", "labels": labels, "descriptions": {},
            "aliases": {}, "claims": {}});
        match datatype {
            Some(d) => {
                e["type"] = json!("property");
                e["datatype"] = json!(d);
            }
            None => e["sitelinks"] = json!({}),
        }
        e
    };
    let mut viaf = entity("P214", &[("en", "VIAF cluster ID")], Some("external-id"));
    viaf["claims"] = json!({"P1630": [
        formatter("P214$00000000-0000-4000-8000-000000000001", "P1630", "https://old.example/$1", "deprecated"),
        formatter("P214$00000000-0000-4000-8000-000000000002", "P1630", "https://viaf.org/en/viaf/$1", "normal"),
        formatter("P214$00000000-0000-4000-8000-000000000003", "P1630", "https://other.example/$1", "normal"),
    ]});
    vec![
        entity(
            "Q42",
            &[("en", "Douglas Adams"), ("ru", "Дуглас Адамс")],
            None,
        ),
        entity("Q11573", &[("en", "metre"), ("de", "Meter")], None),
        entity("P569", &[("en", "date of birth")], Some("time")),
        entity("P1630", &[("en", "formatter URL")], Some("string")),
        viaf,
    ]
}

/// The first problem of the only result of a `wbparsevalue`, or `valid`.
fn verdict(r: &Value) -> String {
    let one = &r["results"][0];
    if one["valid"] == true {
        return "valid".into();
    }
    one["validation-errors"][0]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_string()
}

// 18 §2.3; 0012 §4
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn a_value_is_about_this_wikis_entities() {
    let Some((database, key_file)) = setup("tsvalues_own_test").await else {
        eprintln!("skipping: no TRIPLESPACE_TEST_DATABASE_URL");
        return;
    };
    sync_dump(&database, &mirrored(), "2").await;
    let mut b = Browser {
        router: site(&database, &key_file).await,
        cookie: None,
    };
    b.register("Alice", "alice-secret-1234").await;
    let item = b
        .new_item(&json!({"labels": {
            "en": {"language": "en", "value": "Tea & <biscuits>"},
            "de": {"language": "de", "value": "Tee"}}}))
        .await;

    let parse = |fields: &str| format!("action=wbparsevalue&{fields}");
    // A property gives its data type, a mirrored one too; an item is no property, and
    // neither is an ID nothing has.
    let r = b
        .api(&parse(
            "property=WDP569&values=8 Feb 1994"
                .replace(' ', "%20")
                .as_str(),
        ))
        .await;
    assert_eq!(
        r["results"][0]["value"]["time"], "+1994-02-08T00:00:00Z",
        "{r}"
    );
    for not_one in ["WDQ42", "P999999", "nonsense"] {
        let r = b.api(&parse(&format!("property={not_one}&values=x"))).await;
        assert_eq!(code(&r), "param-illegal", "{not_one}: {r}");
        assert_eq!(r["error"]["info"], "Invalid Property ID.", "{r}");
    }

    // An item of the wiki's own is there or not; one of another site that is not held here
    // may well be there.
    for (id, said) in [
        (item.as_str(), "valid"),
        ("Q999999", "no-such-entity"),
        ("WDQ42", "valid"),
        ("WDQ999999", "valid"),
        ("WDP569", "bad-entity-type"),
    ] {
        let r = b
            .api(&parse(&format!(
                "datatype=wikibase-item&validate=1&values={id}"
            )))
            .await;
        assert_eq!(verdict(&r), said, "{id}: {r}");
        assert_eq!(r["results"][0]["value"]["id"], id, "{r}");
    }
    // An answer about an entity is tagged with it, there or not, and one about none is not kept.
    for (query, tagged) in [
        ("datatype=wikibase-item&validate=1&values=Q999999", true),
        ("datatype=time&validate=1&values=1994", false),
    ] {
        let r = b
            .router
            .clone()
            .oneshot(
                Request::get(format!("/w/api.php?format=json&{}", parse(query)))
                    .header(header::HOST, HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let of = |name: &str| {
            r.headers()
                .get(name)
                .map_or("", |v| v.to_str().unwrap())
                .to_string()
        };
        assert_eq!(
            of("cache-tag").contains("entity:Q999999"),
            tagged,
            "{query}"
        );
        assert_eq!(of("cache-control").contains("public"), tagged, "{query}");
    }
    // A keyed entity by its key alone.
    for text in ["example.org", "domain:example.org"] {
        let r = b
            .api(&parse(&format!(
                "datatype=wikibase-domain&values={}",
                enc(text)
            )))
            .await;
        assert_eq!(
            r["results"][0]["value"],
            json!({"entity-type": "domain", "id": "domain:example.org"}),
            "{r}"
        );
    }
    // A unit is an entity by its IRI, of this wiki or of a site it mirrors.
    for (unit, said) in [
        ("http://www.wikidata.org/entity/Q11573".to_string(), "valid"),
        (format!("https://{HOST}/entity/{item}"), "valid"),
        ("http://example.org/Q1".into(), "not-allowed"),
        ("Q11573".into(), "not-allowed"),
    ] {
        let r = b
            .api(&parse(&format!(
                "datatype=quantity&validate=1&values=12&options={}",
                enc(&json!({"unit": unit}).to_string())
            )))
            .await;
        assert_eq!(verdict(&r), said, "{unit}: {r}");
        assert_eq!(r["results"][0]["value"]["unit"], unit.as_str(), "{r}");
    }
    // A value may hold a bar, where the list is separated by U+001F.
    let r = b.api(&parse("datatype=string&values=%1Fa%7Cb%1Fc")).await;
    assert_eq!(r["results"][0]["value"], "a|b", "{r}");
    assert_eq!(r["results"][1]["value"], "c", "{r}");

    let entity = json!({"type": "wikibase-entityid", "value": {"entity-type": "item", "id": item}});
    let metres = json!({"type": "quantity", "value": {"amount": "+12.5",
        "unit": "http://www.wikidata.org/entity/Q11573"}});
    let text = json!({"type": "monolingualtext", "value": {"text": "a <b>", "language": "de"}});
    let unnamed = json!({"type": "monolingualtext", "value": {"text": "a", "language": "x<y"}});
    let viaf = json!({"type": "string", "value": "113230702"});
    for (value, generate, more, want) in [
        (&entity, "text/plain", "", "Tea & <biscuits>".to_string()),
        (&entity, "text/plain", "&uselang=de", "Tee".into()),
        (
            &entity,
            "text/plain",
            "&uselang=en&options=%7B%22lang%22%3A%22de-at%22%7D",
            "Tee".into(),
        ),
        (
            &entity,
            "text/html",
            "",
            format!(
                "<a title=\"Item:{item}\" href=\"/wiki/Item:{item}\">Tea &amp; &lt;biscuits&gt;</a>"
            ),
        ),
        (
            &entity,
            "text/x-wiki",
            "",
            format!("[[Item:{item}|Tea &#38; &#60;biscuits&#62;]]"),
        ),
        (&metres, "text/plain", "", "12.5 metre".into()),
        (&metres, "text/plain", "&uselang=de", "12.5 Meter".into()),
        (
            &text,
            "text/html",
            "",
            "<span lang=\"de\" class=\"wb-monolingualtext-value\">a &lt;b&gt;</span> \
             <span class=\"wb-monolingualtext-language-name\" dir=\"auto\">(German)</span>"
                .into(),
        ),
        // A language's name is English whatever the language asked for, and its code where it
        // has none (0012 A114).
        (
            &text,
            "text/html",
            "&uselang=de",
            "<span lang=\"de\" class=\"wb-monolingualtext-value\">a &lt;b&gt;</span> \
             <span class=\"wb-monolingualtext-language-name\" dir=\"auto\">(German)</span>"
                .into(),
        ),
        (
            &unnamed,
            "text/html",
            "",
            "<span lang=\"x&lt;y\" class=\"wb-monolingualtext-value\">a</span> \
             <span class=\"wb-monolingualtext-language-name\" dir=\"auto\">(x&lt;y)</span>"
                .into(),
        ),
        // An identifier is linked through its property, and is its text without one.
        (
            &viaf,
            "text/x-wiki",
            "&property=WDP214",
            "[https://viaf.org/en/viaf/113230702 113230702]".into(),
        ),
        (
            &viaf,
            "text/html",
            "&datatype=external-id",
            "113230702".into(),
        ),
    ] {
        let r = b
            .api(&format!(
                "action=wbformatvalue&generate={}&datavalue={}{more}",
                enc(generate),
                enc(&value.to_string())
            ))
            .await;
        assert_eq!(r["result"], want, "{value} as {generate}{more}: {r}");
    }
}

// 06 §1.2, §1.3, §1.4; 0003 §7 (A28, A29); 0012 §5 (A112): an external identifier links by
// its property's formatter URL, in `wbformatvalue`, on the entity's page, its old revisions
// and its diffs; a formatter URL of a property not everyone may read is told to no one else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn an_external_id_links_by_its_propertys_formatter() {
    let Some((database, key_file)) = setup("tsvalues_formatter_test").await else {
        eprintln!("skipping: no TRIPLESPACE_TEST_DATABASE_URL");
        return;
    };
    sync_dump(&database, &mirrored(), "3").await;
    let router = site(&database, &key_file).await;
    let mut owner = Browser {
        router: router.clone(),
        cookie: None,
    };
    owner.login("Owner", "owner-secret-1234").await;
    let mut anyone = Browser {
        router,
        cookie: None,
    };
    let mut ids = Vec::new();
    for (label, datatype) in [("formatter", "string"), ("ISNI", "external-id")] {
        let data = json!({"labels": {"en": {"language": "en", "value": label}},
            "datatype": datatype});
        let r = owner
            .write(
                "wbeditentity",
                &[("new", "property"), ("data", &data.to_string())],
            )
            .await;
        ids.push(
            r["entity"]["id"]
                .as_str()
                .unwrap_or_else(|| panic!("{r}"))
                .to_string(),
        );
    }
    let (holder, isni) = (ids[0].clone(), ids[1].clone());
    let bind = |property: &str| {
        triplespace_cli::role::run(triplespace_cli::role::RoleCommand::Set(
            triplespace_cli::role::Set {
                at: triplespace_cli::role::At {
                    key_file: key_file.clone(),
                    database: database.clone(),
                    tenant: TENANT.into(),
                },
                role: "formatter-url".into(),
                properties: vec![property.into()],
                reason: "test".into(),
            },
        ))
    };
    assert!(
        bind(&isni).await.is_err(),
        "an identifier holds no formatter URL"
    );
    bind(&holder).await.expect("the role is bound");
    let si = anyone
        .api("action=query&meta=siteinfo&siprop=triplespace")
        .await;
    assert_eq!(
        si["query"]["triplespace"]["roles"]["formatter-url"],
        json!([holder, "WDP1630"]),
        "{si}"
    );

    let claim = |p: &str, datatype: &str, v: &str| {
        json!({"type": "statement", "rank": "normal", "mainsnak": {"snaktype": "value",
            "property": p, "datatype": datatype, "datavalue": {"type": "string", "value": v}}})
    };
    // An old revision draws its statements and not its identifiers, so one is a qualifier.
    let mut qualified = claim(&holder, "string", "a name");
    qualified["qualifiers"] =
        json!({isni.as_str(): [claim(&isni, "external-id", "0000 0001/2")["mainsnak"]]});
    let item = owner
        .new_item(
            &json!({"labels": {"en": {"language": "en", "value": "Someone"}},
            "claims": {
                holder.as_str(): [qualified],
                isni.as_str(): [claim(&isni, "external-id", "0000 0001/2")],
                "WDP214": [claim("WDP214", "external-id", "113230702")]}}),
        )
        .await;
    let linked = |href: &str, text: &str| {
        format!(
            "<a href=\"{href}\" class=\"ts-mono external\" rel=\"nofollow ugc noopener\" dir=\"ltr\">{text}</a>"
        )
    };
    let plain = "<span class=\"ts-mono\" dir=\"ltr\">0000 0001/2</span>";
    let viaf = linked("https://viaf.org/en/viaf/113230702", "113230702");
    let tab = format!("/wiki/Item:{item}?tab=identifiers");
    let page = anyone.get(&tab).await.body;
    assert!(
        page.contains(&viaf),
        "the mirrored property's formatter: {page}"
    );
    assert!(page.contains(plain), "no formatter yet: {page}");

    // Giving the property one changes the next answer.
    let value = json!({"type": "string", "value": "0000 0001/2"}).to_string();
    let format = format!(
        "action=wbformatvalue&generate=text/html&property={isni}&datavalue={}",
        enc(&value)
    );
    assert_eq!(anyone.api(&format).await["result"], "0000 0001/2");
    let r = owner
        .write(
            "wbcreateclaim",
            &[
                ("entity", &isni),
                ("property", &holder),
                ("snaktype", "value"),
                ("value", "\"https://isni.example/?a=1&id=$1\""),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(
        anyone.api(&format).await["result"],
        "<a class=\"wb-external-id external\" href=\"https://isni.example/?a=1&amp;id=0000%200001/2\" \
         rel=\"nofollow\">0000 0001/2</a>"
    );
    let labels = format!(
        "/w/rest.php/triplespace/v0/labels?ids={isni}&language=en&formatters={isni}%7CWDP214%7C{item}%7CP999999"
    );
    let all: Value = serde_json::from_str(&anyone.get(&labels).await.body).unwrap();
    assert_eq!(
        all["formatters"],
        json!({isni.as_str(): "https://isni.example/?a=1&id=$1",
            "WDP214": "https://viaf.org/en/viaf/$1"}),
        "{all}"
    );
    let isni_link = linked(
        "https://isni.example/?a=1&amp;id=0000%200001/2",
        "0000 0001/2",
    );
    let page = anyone.get(&tab).await.body;
    assert!(page.contains(&isni_link) && page.contains(&viaf), "{page}");

    // The first revision, and the diff of a second one.
    let newest = format!("action=query&prop=revisions&rvprop=ids&titles=Item:{item}");
    let revid = |r: Value| r["query"]["pages"][0]["revisions"][0]["revid"].to_string();
    let first = revid(owner.api(&newest).await);
    let r = owner
        .write(
            "wbcreateclaim",
            &[
                ("entity", &item),
                ("property", &isni),
                ("snaktype", "value"),
                ("value", "\"7\""),
            ],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let second = revid(owner.api(&newest).await);
    let old = anyone
        .get(&format!("/wiki/Item:{item}?oldid={first}"))
        .await
        .body;
    assert!(old.contains(&isni_link), "{old}");
    let diff = anyone
        .get(&format!("/wiki/Item:{item}?oldid={first}&diff={second}"))
        .await
        .body;
    let seven = linked("https://isni.example/?a=1&amp;id=7", "7");
    assert!(diff.contains(&seven), "{diff}");

    // A property only some may read says nothing of its formatter to the rest.
    let r = owner
        .write(
            "protect",
            &[
                ("title", &format!("Property:{isni}")),
                ("protections", "read=owner"),
            ],
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let some: Value = serde_json::from_str(&anyone.get(&labels).await.body).unwrap();
    assert_eq!(
        some["formatters"],
        json!({"WDP214": "https://viaf.org/en/viaf/$1"}),
        "{some}"
    );
    let hidden = anyone.api(&format).await;
    let said = hidden["result"].as_str().unwrap();
    assert!(
        said.contains("not found") && !said.contains("isni.example"),
        "{hidden}"
    );
    assert_eq!(
        owner.api(&format).await["result"],
        "<a class=\"wb-external-id external\" href=\"https://isni.example/?a=1&amp;id=0000%200001/2\" \
         rel=\"nofollow\">0000 0001/2</a>",
        "who may read the property has its link"
    );
    assert!(!anyone.get(&tab).await.body.contains("isni.example"));
}
