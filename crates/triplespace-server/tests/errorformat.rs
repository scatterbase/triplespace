//! `errorformat` (18 §2.6; 0012 §4, A108): what a failed request, a warning and an answer with
//! an error beside its results say in each of the six formats, held to what Wikidata answers.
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
use triplespace_cli::instance;

mod common;

const DB: &str = "tserrorformat_test";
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

impl Browser {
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
}

/// Asks, and gives the answer with its `MediaWiki-API-Error`.
async fn ask(b: &mut Browser, query: &str) -> (Value, Option<String>) {
    let g = b.get(&format!("/w/api.php?{query}&format=json")).await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.body);
    let code = g
        .headers
        .get("MediaWiki-API-Error")
        .map(|v| v.to_str().unwrap().to_owned());
    (serde_json::from_str(&g.body).unwrap(), code)
}

fn said(answer: &Value) -> String {
    answer["errors"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

// 18 §2.6: every format, the parameters' names in both format versions, the module an error or
// a warning is about, and the wiki's own texts, which an outsider of a private wiki never gets.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn errors_and_warnings_are_said_as_asked() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    };
    let router = site(&database, &key_file).await;
    let browser = || Browser {
        router: router.clone(),
        cookie: None,
    };
    let mut anon = browser();
    let v2 = |q: &str| format!("{q}&formatversion=2");

    // A failed request, in each format.
    let missing = v2("action=wbsearchentities&language=en");
    let text = "The \"search\" parameter must be set.";
    let (bc, code) = ask(&mut anon, &missing).await;
    assert_eq!(code.as_deref(), Some("missingparam"));
    assert_eq!(bc["error"]["code"], "missingparam", "{bc}");
    assert_eq!(bc["error"]["info"], text);
    assert!(
        bc["error"]["docref"].is_string() && bc["error"].get("*").is_none(),
        "{bc}"
    );
    let entry = |extra: Value| {
        let mut e = json!({"code": "missingparam", "module": "wbsearchentities"});
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!([e])
    };
    for (format, extra) in [
        ("plaintext", json!({"text": text})),
        ("wikitext", json!({"text": text})),
        ("html", json!({"html": text.replace('"', "&quot;")})),
        (
            "raw",
            json!({"key": "paramvalidator-missingparam", "params": [{"plaintext": "search"}]}),
        ),
        ("none", json!({})),
    ] {
        let (r, code) = ask(&mut anon, &format!("{missing}&errorformat={format}")).await;
        assert_eq!(r["errors"], entry(extra), "{format}: {r}");
        assert!(r.get("error").is_none() && r["docref"].is_string(), "{r}");
        assert_eq!(code.as_deref(), Some("missingparam"), "{format}");
    }
    let (v1, _) = ask(
        &mut anon,
        "action=wbsearchentities&language=en&errorformat=plaintext",
    )
    .await;
    assert_eq!(v1["errors"], entry(json!({"*": text})), "{v1}");
    assert!(v1["*"].is_string() && v1.get("docref").is_none(), "{v1}");

    // Wikibase's own errors are `main`'s, and what `bc` merges into the error is `data`.
    let (r, _) = ask(
        &mut anon,
        &v2("action=wbgetclaims&claim=bad&errorformat=raw"),
    )
    .await;
    assert_eq!(r["errors"][0]["key"], "wikibase-api-invalid-guid", "{r}");
    assert_eq!(r["errors"][0]["module"], "main");
    let many = vec!["Q1"; 51].join("|");
    let (r, _) = ask(
        &mut anon,
        &v2(&format!("action=wbgetentities&ids={many}&errorformat=none")),
    )
    .await;
    assert_eq!(r["errors"][0]["code"], "toomanyvalues", "{r}");
    assert_eq!(r["errors"][0]["data"]["limit"], 50, "{r}");

    // A module of a query is named by its path, and the request as a whole is `main`.
    for (query, module, code) in [
        (
            "action=query&list=recentchanges&rclimit=x",
            "query+recentchanges",
            "badinteger",
        ),
        ("action=bogus", "main", "badvalue"),
        ("action=query&formatversion=9", "main", "badvalue"),
        ("action=parse&page=Nowhere", "parse", "missingtitle"),
    ] {
        let (r, header) = ask(&mut anon, &format!("{query}&errorformat=none")).await;
        assert_eq!(
            r["errors"],
            json!([{"code": code, "module": module}]),
            "{query}: {r}"
        );
        assert_eq!(header.as_deref(), Some(code));
    }

    // What MediaWiki has a message for says that message, whether or not its key says it is
    // the API's (0012 A115).
    let names = |names: &[&str]| {
        let list: Vec<Value> = names.iter().map(|n| json!({"plaintext": n})).collect();
        json!([{"list": list, "type": "text"}, {"num": names.len()}])
    };
    for (query, code, key, params) in [
        (
            "action=parse&page=%5B%5D",
            "invalidtitle",
            "apierror-invalidtitle",
            json!([{"plaintext": "[]"}]),
        ),
        (
            "action=query&list=backlinks",
            "missingparam",
            "apierror-missingparam-one-of",
            names(&["bltitle", "blpageid"]),
        ),
        (
            "action=query&list=backlinks&bltitle=A&blpageid=1",
            "invalidparammix",
            "apierror-invalidparammix",
            names(&["bltitle", "blpageid"]),
        ),
        (
            "action=query&list=watchlist",
            "notloggedin",
            "watchlistanontext",
            json!([]),
        ),
        (
            "action=query&list=recentchanges&rcshow=bot%7C!bot",
            "show",
            "apierror-show",
            json!([]),
        ),
        // Wikibase's, as Wikimedia Commons answers them, but that a text of ours has a
        // parameter where it says more (0012 A116).
        (
            "action=wbgetclaims",
            "param-missing",
            "wikibase-api-param-missing",
            json!([]),
        ),
        (
            "action=wbgetentities",
            "param-missing",
            "wikibase-api-illegal-ids-or-sites-titles-selector",
            json!([]),
        ),
        (
            "action=wbformatvalue&datavalue=x",
            "baddatavalue",
            "wikibase-api-baddatavalue",
            json!([{"plaintext": "Failed to decode datavalue"}]),
        ),
        (
            "action=wbformatvalue&datavalue=%7B%22type%22:%22time%22,%22value%22:%22x%22%7D",
            "param-illegal",
            "wikibase-api-param-illegal",
            json!([]),
        ),
        (
            "action=wbparsevalue&datatype=string&values=x&options=x",
            "malformed-options",
            "wikibase-api-malformed-options",
            json!([{"plaintext": "Malformed options parameter"}]),
        ),
        // Wikibase has no message for it, and answers its English text as the key.
        (
            "action=wbgetentities&sites=enwiki%7Cdewiki&titles=A%7CB%7CC",
            "params-illegal",
            "ts-apierror-sites-and-titles-uneven",
            json!([]),
        ),
        // Triplespace's own (0012 A117): with a parameter of its own, with what is wrong in
        // English as one, and under a key that is an interface message's too.
        (
            "action=query&list=recentchanges&rcstart=2026-01-01T00:00:00Z&rcend=2026-01-02T00:00:00Z",
            "badvalue",
            "ts-apierror-start-before-end",
            json!([{"plaintext": "rc"}]),
        ),
        (
            "action=parse&page=Item:Q1",
            "ts-entity-page",
            "ts-apierror-entity-page",
            json!([]),
        ),
    ] {
        let (r, header) = ask(&mut anon, &v2(&format!("{query}&errorformat=raw"))).await;
        let e = &r["errors"][0];
        assert_eq!(
            (&e["code"], &e["key"], &e["params"]),
            (&json!(code), &json!(key), &params),
            "{query}: {r}"
        );
        assert_eq!(header.as_deref(), Some(code));
    }
    let (r, _) = ask(&mut anon, &v2("action=query&errorformat=bogus")).await;
    assert_eq!(r["error"]["code"], "badvalue", "{r}");

    // Warnings: by module in `bc`, a list elsewhere.
    let warned = "action=query&list=bogus&meta=siteinfo&siprop=general|nothing";
    let list = "Unrecognized value for parameter \"list\": bogus.";
    let siprop = "Unrecognized value for parameter \"siprop\": nothing.";
    let (r, code) = ask(&mut anon, &v2(warned)).await;
    assert_eq!(code, None);
    assert_eq!(
        r["warnings"],
        json!({"query": {"warnings": list}, "siteinfo": {"warnings": siprop}})
    );
    let (r, _) = ask(&mut anon, warned).await;
    assert_eq!(r["warnings"]["query"], json!({"*": list}), "{r}");
    let (r, _) = ask(&mut anon, &v2(&format!("{warned}&errorformat=plaintext"))).await;
    assert_eq!(
        r["warnings"],
        json!([
            {"code": "unrecognizedvalues", "text": list, "data": {"values": ["bogus"]}, "module": "query"},
            {"code": "unrecognizedvalues", "text": siprop, "data": {"values": ["nothing"]}, "module": "query+siteinfo"},
        ])
    );

    // An error beside the results: the request did not fail.
    let values = v2("action=wbparsevalue&datatype=time&values=x|1994");
    let (r, code) = ask(&mut anon, &values).await;
    assert_eq!(code, None);
    assert_eq!(
        r["error"],
        json!({"code": "wikibase-parse-error-time", "info": "The time value is malformed."})
    );
    let (r, code) = ask(&mut anon, &format!("{values}&errorformat=raw")).await;
    assert_eq!(code, None);
    assert_eq!(
        r["errors"],
        json!([{
            "code": "wikibase-parse-error-time",
            "key": "wikibase-parse-error-time",
            "params": [],
            "module": "main",
        }])
    );
    assert_eq!(r["results"].as_array().unwrap().len(), 2, "{r}");
    assert!(r.get("docref").is_none() && r.get("error").is_none(), "{r}");

    // The wiki's own texts, in the language asked for, where they are asked for.
    let mut owner = browser();
    owner.login("Owner", "owner-secret-1234").await;
    for (title, text) in [
        (
            "Interface:Paramvalidator-missingparam",
            "Say <b>$1</b>, please.",
        ),
        ("Interface:Paramvalidator-missingparam/de", "$1 fehlt."),
    ] {
        let r = owner
            .write("edit", &[("title", title), ("text", text)])
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
    }
    let plain = format!("{missing}&errorformat=plaintext");
    let local = format!("{plain}&errorsuselocal=1");
    for (query, want) in [
        (plain.clone(), text),
        (format!("{plain}&errorlang=de"), text),
        (local.clone(), "Say <b>search</b>, please."),
        (format!("{local}&errorlang=de"), "search fehlt."),
        (format!("{local}&uselang=de"), "search fehlt."),
        (
            format!("{local}&uselang=de&errorlang=content"),
            "Say <b>search</b>, please.",
        ),
        // No text of the wiki's in that language: the build's.
        (format!("{local}&errorlang=fr"), text),
    ] {
        let (r, _) = ask(&mut anon, &query).await;
        assert_eq!(said(&r), want, "{query}");
    }
    let (r, _) = ask(
        &mut anon,
        &format!("{missing}&errorformat=html&errorsuselocal=1"),
    )
    .await;
    assert_eq!(
        r["errors"][0]["html"], "Say &lt;b&gt;search&lt;/b&gt;, please.",
        "{r}"
    );
    let (r, _) = ask(&mut anon, &format!("{missing}&errorsuselocal=1")).await;
    assert_eq!(
        r["error"]["info"], text,
        "`bc` is always in the build's English"
    );

    // A warning in the wiki's own words is not kept where a purge cannot reach it.
    let g = anon
        .get(&format!(
            "/w/api.php?{warned}&errorformat=plaintext&errorsuselocal=1&format=json"
        ))
        .await;
    let kept = g.headers[header::CACHE_CONTROL].to_str().unwrap();
    assert!(kept.contains("private"), "{kept}");

    // A write's refusal and what it says of a write that changed nothing.
    let r = anon
        .post_api("action=edit&errorformat=raw", "title=X&text=y&token=bad")
        .await;
    assert_eq!(r["errors"][0]["key"], "apierror-badtoken", "{r}");
    assert_eq!(r["errors"][0]["module"], "edit");
    let again = owner
        .write(
            "edit",
            &[
                ("title", "Interface:Paramvalidator-missingparam/de"),
                ("text", "$1 fehlt."),
                ("errorformat", "none"),
            ],
        )
        .await;
    assert_eq!(
        again["warnings"],
        json!([{"code": "unchanged", "module": "edit"}]),
        "{again}"
    );

    // An outsider of a private wiki is given the build's texts, and a reader the wiki's.
    let bogus = v2("action=bogus&errorformat=plaintext&errorsuselocal=1");
    let r = owner
        .write(
            "edit",
            &[
                ("title", "Interface:Paramvalidator-badvalue-enumnotmulti"),
                ("text", "Ours: $2"),
            ],
        )
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    assert_eq!(said(&ask(&mut anon, &bogus).await.0), "Ours: bogus");
    let token = owner.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_owned();
    let made = owner
        .send(
            "PUT",
            &format!("/w/rest.php/triplespace/v0/acl/tenant/{TENANT}"),
            Some((
                "application/json".into(),
                json!({"restrictions": {"read": {"group": "owner"}}, "reason": "Private", "token": token})
                    .to_string()
                    .into_bytes(),
            )),
        )
        .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert_eq!(
        said(&ask(&mut anon, &bogus).await.0),
        "Unrecognized value for parameter \"action\": bogus."
    );
    assert_eq!(said(&ask(&mut owner, &bogus).await.0), "Ours: bogus");
}
