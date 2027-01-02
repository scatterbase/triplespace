//! `wbmergeitems` and `wbcreateredirect` (18 §2.5; 04 §4.10; 0084 A4): two items made one as
//! Wikibase makes them, what a mirror says staying where the mirror has it, and an ID made to
//! stand for another, which a rollback takes back. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.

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
use triplespace_cli::{instance, status, sync};

mod common;

const DB: &str = "tsmerge_test";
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

async fn connect(database: &str) -> tokio_postgres::Client {
    let config: Config = database.parse().unwrap();
    let (db, connection) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    db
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
    /// Where a redirect goes, or nothing.
    location: String,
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
        let location = r.headers().get(header::LOCATION);
        let location = location.map_or("", |l| l.to_str().unwrap()).to_string();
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
            location,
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
    let dump = std::env::temp_dir().join(format!("tsmerge-{}-{version}.json", std::process::id()));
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

/// `action=rollback` of `user`'s edits to an item.
async fn rolled_back(c: &mut Browser, item: &str, user: &str) -> Value {
    let t = c.api("action=query&meta=tokens&type=rollback").await;
    let token = t["query"]["tokens"]["rollbacktoken"]
        .as_str()
        .unwrap_or_else(|| panic!("{t}"))
        .to_string();
    let space = if item.contains('P') {
        "Property"
    } else {
        "Item"
    };
    let title = format!("{space}:{item}");
    c.post_api(
        "action=rollback",
        &format!(
            "title={}&user={}&token={}",
            enc(&title),
            enc(user),
            enc(&token)
        ),
    )
    .await
}

fn code(r: &Value) -> &str {
    r["error"]["code"].as_str().unwrap_or("")
}

/// A mirrored item.
fn mirrored(id: &str, label: &str, links: &Value) -> Value {
    json!({"type": "item", "id": id, "lastrevid": 5, "modified": "2026-11-22T00:00:00Z",
        "labels": {"en": {"language": "en", "value": label}}, "descriptions": {}, "aliases": {},
        "claims": {}, "sitelinks": links})
}

fn link(site: &str, title: &str) -> Value {
    json!({"site": site, "title": title, "badges": []})
}

fn term(language: &str, value: &str) -> Value {
    json!({"language": language, "value": value})
}

/// A statement of a string, with a reference to each of `refs`.
fn said(property: &str, value: &str, refs: &[&str]) -> Value {
    let snak = |v: &str| {
        json!({"snaktype": "value", "property": property, "datatype": "string",
            "datavalue": {"type": "string", "value": v}})
    };
    let refs: Vec<Value> = refs
        .iter()
        .map(|r| json!({"snaks": {property: [snak(r)]}, "snaks-order": [property]}))
        .collect();
    json!({"type": "statement", "rank": "normal", "mainsnak": snak(value), "references": refs})
}

/// A statement that names an item.
fn naming(property: &str, id: &str) -> Value {
    json!({"type": "statement", "rank": "normal", "mainsnak": {"snaktype": "value",
        "property": property, "datatype": "wikibase-item",
        "datavalue": {"type": "wikibase-entityid", "value": {"entity-type": "item", "id": id}}}})
}

struct Wiki {
    database: String,
    db: tokio_postgres::Client,
    owner: Browser,
    bob: Browser,
}

/// A wiki with Wikidata's Q42, Q43 and Q64, its owner and Bob, a registered account.
async fn wiki(name: &str) -> Option<Wiki> {
    let Some((database, key_file)) = setup(name).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return None;
    };
    let adams = json!({"enwiki": link("enwiki", "Douglas Adams")});
    sync_dump(
        &database,
        &[
            mirrored("Q42", "Douglas Adams", &adams),
            mirrored("Q43", "D. Adams", &json!({})),
            mirrored("Q64", "Berlin", &json!({})),
        ],
        "one",
    )
    .await;
    let router = site(&database, &key_file).await;
    let (db, conn) = database
        .parse::<Config>()
        .unwrap()
        .connect(NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let browser = || Browser {
        router: router.clone(),
        cookie: None,
    };
    let (mut owner, mut bob) = (browser(), browser());
    owner.login("Owner", "owner-secret-1234").await;
    bob.register("Bob", "bob-secret-1234").await;
    Some(Wiki {
        database,
        db,
        owner,
        bob,
    })
}

impl Browser {
    async fn entity(&mut self, id: &str) -> Value {
        let v = self.api(&format!("action=wbgetentities&ids={id}")).await;
        let entities = v["entities"].as_object().unwrap_or_else(|| panic!("{v}"));
        entities.values().next().unwrap().clone()
    }

    /// What an ID is answered as an alias of.
    async fn alias(&mut self, id: &str) -> Option<String> {
        let found = self.entity(id).await;
        found["redirects"]["to"].as_str().map(str::to_owned)
    }

    /// The page that has an ID, as `prop=info` tells it.
    async fn page(&mut self, id: u64) -> Value {
        let v = self
            .api(&format!("action=query&prop=info&pageids={id}"))
            .await;
        v["query"]["pages"][0].clone()
    }

    async fn merged(&mut self, from: &str, to: &str, ignore: &str) -> Value {
        let mut fields = vec![("fromid", from), ("toid", to)];
        if !ignore.is_empty() {
            fields.push(("ignoreconflicts", ignore));
        }
        self.write("wbmergeitems", &fields).await
    }

    async fn redirected(&mut self, from: &str, to: &str) -> Value {
        self.write("wbcreateredirect", &[("from", from), ("to", to)])
            .await
    }

    async fn property(&mut self, datatype: &str) -> String {
        let data = json!({"labels": {"en": term("en", datatype)}, "datatype": datatype});
        let fields = [("new", "property"), ("data", &data.to_string())];
        let r = self.write("wbeditentity", &fields).await;
        r["entity"]["id"].as_str().unwrap().to_string()
    }
}

/// The values of a property's statements, each with how many references it has.
fn values(entity: &Value, property: &str) -> Vec<(String, usize)> {
    let claims = entity["claims"][property].as_array().cloned();
    let mut out: Vec<(String, usize)> = claims
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let value = c["mainsnak"]["datavalue"]["value"].as_str().unwrap();
            let refs = c["references"].as_array().map_or(0, Vec::len);
            (value.to_owned(), refs)
        })
        .collect();
    out.sort();
    out
}

// 0084 §2 (A4); 18 §2.5: two local items are merged as Wikibase merges them, and a rollback
// of each takes the merge back.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn two_local_items_are_merged_as_wikibase_merges_them() {
    let Some(mut made) = wiki(DB).await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let p = owner.property("string").await;
    let from = json!({
        "labels": {"en": term("en", "Moon"), "fr": term("fr", "Lune")},
        "descriptions": {"en": term("en", "a satellite")},
        "aliases": {"en": [term("en", "Luna")]},
        "sitelinks": {"frwiki": link("frwiki", "Lune"), "enwiki": link("enwiki", "Moon")},
        "claims": [said(&p, "same", &["one", "two"]), said(&p, "only here", &[])]});
    let to = json!({
        "labels": {"en": term("en", "The Moon")},
        "sitelinks": {"enwiki": link("enwiki", "Moon (disambiguation)")},
        "claims": [said(&p, "same", &["one"])]});
    let (from, to) = (owner.new_item(&from).await, owner.new_item(&to).await);
    let t = owner.api("action=query&meta=tokens&type=watch").await;
    let token = t["query"]["tokens"]["watchtoken"].as_str().unwrap();
    let form = format!("titles=Item:{from}&token={}", enc(token));
    let r = owner.post_api("action=watch", &form).await;
    assert!(r.get("error").is_none(), "{r}");

    // A page each of one site is left conflict, and nothing is written.
    let r = bob.merged(&from, &to, "description").await;
    assert_eq!(code(&r), "failed-modify", "{r}");
    assert_eq!(
        r["error"]["extradata"],
        json!(["Conflicting sitelinks for enwiki."])
    );
    assert_eq!(owner.alias(&from).await, None);
    assert_eq!(
        values(&owner.entity(&to).await, &p),
        [("same".to_string(), 1)]
    );

    // Ignored, the link stays on the source, which is no redirect then.
    let r = bob.merged(&from, &to, "sitelink").await;
    assert_eq!(
        (&r["success"], &r["redirected"]),
        (&json!(1), &json!(0)),
        "{r}"
    );
    let (left, joined) = (owner.entity(&from).await, owner.entity(&to).await);
    assert_eq!(
        r["from"],
        json!({"id": from, "type": "item", "lastrevid": left["lastrevid"]})
    );
    assert_eq!(
        r["to"],
        json!({"id": to, "type": "item", "lastrevid": joined["lastrevid"]})
    );
    assert_eq!(left["sitelinks"]["enwiki"]["title"], "Moon");
    assert!(left["sitelinks"].get("frwiki").is_none(), "{left}");
    assert_eq!(
        (&left["labels"], &left["claims"]),
        (&json!({}), &json!({})),
        "{left}"
    );
    assert_eq!(joined["labels"]["en"]["value"], "The Moon");
    assert_eq!(joined["labels"]["fr"]["value"], "Lune");
    let aliases = [term("en", "Moon"), term("en", "Luna")];
    assert_eq!(joined["aliases"]["en"], json!(aliases), "{joined}");
    assert_eq!(joined["descriptions"]["en"]["value"], "a satellite");
    assert_eq!(
        joined["sitelinks"]["enwiki"]["title"],
        "Moon (disambiguation)"
    );
    assert_eq!(joined["sitelinks"]["frwiki"]["title"], "Lune");
    let both = [("only here".to_string(), 0), ("same".to_string(), 2)];
    assert_eq!(values(&joined, &p), both, "{joined}");
    for claim in joined["claims"][&p].as_array().unwrap() {
        let guid = claim["id"].as_str().unwrap();
        assert!(guid.starts_with(&format!("{to}$")), "{guid}");
    }

    // With its last link gone the source is empty, and the merge makes it left redirect.
    let r = bob
        .write("wbsetsitelink", &[("id", &from), ("linksite", "enwiki")])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let r = bob.merged(&from, &to, "").await;
    assert_eq!(r["redirected"], 1, "{r}");
    assert_eq!(owner.alias(&from).await.as_deref(), Some(to.as_str()));
    // A merge of left redirect is refused, either way round.
    for (from, to) in [(&from, &to), (&to, &from)] {
        let r = bob.merged(from, to, "").await;
        assert_eq!(code(&r), "cant-load-entity-content", "{r}");
    }

    // 16 §4.3: the source's watcher sees what is done to the target, and history says what
    // was done.
    let r = bob
        .write(
            "wbsetlabel",
            &[("id", &to), ("language", "de"), ("value", "Mond")],
        )
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let seen = owner
        .api("action=query&list=watchlist&wlprop=title|comment&wllimit=50")
        .await;
    let rows = seen["query"]["watchlist"].as_array().unwrap();
    assert_eq!(rows[0]["title"], format!("Item:{to}"), "{seen}");
    let of = |id: &str| {
        format!("action=query&prop=revisions&rvprop=comment&rvlimit=50&titles=Item:{id}")
    };
    let history = owner.api(&of(&to)).await.to_string();
    assert!(
        history.contains(&format!("/* wbmergeitems-from:0||{from} */")),
        "{history}"
    );
}

// 04 §4.10; 0084 §2 (A4): what made an ID an alias is undone as any edit is, and the log
// folds to the same state when it is read again.
#[tokio::test]
async fn a_rollback_takes_a_merge_back() {
    let Some(mut made) = wiki("tsmergeundo_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let p = owner.property("string").await;
    let from = json!({"labels": {"en": term("en", "Moon")},
        "sitelinks": {"enwiki": link("enwiki", "Moon")}, "claims": [said(&p, "a", &["one"])]});
    let from = owner.new_item(&from).await;
    let to = owner
        .new_item(&json!({"labels": {"en": term("en", "The Moon")}}))
        .await;
    let (was_from, was_to) = (owner.entity(&from).await, owner.entity(&to).await);
    let page = was_from["pageid"].as_u64().unwrap();
    let whole = owner.page(page).await;
    assert!(whole.get("redirect").is_none(), "{whole}");
    let r = bob.merged(&from, &to, "").await;
    assert_eq!(r["redirected"], 1, "{r}");
    assert_eq!(
        values(&owner.entity(&from).await, &p),
        [("a".to_string(), 1)]
    );
    // Its page keeps its ID, and is a redirect (04 §4.1).
    let merged = owner.page(page).await;
    assert_eq!(
        (&merged["title"], &merged["redirect"]),
        (&whole["title"], &json!(true)),
        "{merged}"
    );

    // The target first: the page the source had is the target's until then.
    let r = rolled_back(owner, &from, "Bob").await;
    assert_eq!(code(&r), "sitelink-conflict", "{r}");
    for id in [&to, &from] {
        let r = rolled_back(owner, id, "Bob").await;
        assert!(r.get("error").is_none(), "{r}");
    }
    let same = |now: &Value, was: &Value| {
        for part in ["id", "labels", "aliases", "sitelinks", "claims"] {
            assert_eq!(now[part], was[part], "{part}: {now}");
        }
    };
    assert_eq!(owner.alias(&from).await, None);
    assert!(owner.page(page).await.get("redirect").is_none());
    same(&owner.entity(&from).await, &was_from);
    same(&owner.entity(&to).await, &was_to);

    // Merged again, and back to the redirect by a rollback of what put it back.
    let r = bob.merged(&from, &to, "").await;
    assert_eq!(r["redirected"], 1, "{r}");
    let before = (owner.entity(&from).await, owner.entity(&to).await);
    status::rebuild(status::Rebuild {
        database: made.database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("rebuild");
    assert_eq!((owner.entity(&from).await, owner.entity(&to).await), before);
    assert_eq!(owner.alias(&from).await.as_deref(), Some(to.as_str()));
    let rebuilt = owner.page(page).await;
    assert_eq!(rebuilt["redirect"], true, "{rebuilt}");

    // 03 §4.4: a redirect an older server wrote is given its page ID by the migration.
    let db = connect(&made.database).await;
    db.batch_execute("UPDATE view.retired SET page_id = NULL")
        .await
        .unwrap();
    assert_eq!(owner.page(page).await["missing"], true);
    db.batch_execute("DELETE FROM ops.migration WHERE name = '0116_merged_page'")
        .await
        .unwrap();
    drop(db);
    let mut db = connect(&made.database).await;
    triplespace_db::migrator().apply(&mut db).await.unwrap();
    assert_eq!(owner.page(page).await, rebuilt);
}

// 0084 §2 (A4): what cannot be merged is refused with Wikibase's codes, and written nowhere.
#[tokio::test]
async fn what_cannot_be_merged_is_refused() {
    let Some(mut made) = wiki("tsmergerefused_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let (p, q) = (
        owner.property("string").await,
        owner.property("wikibase-item").await,
    );
    let described = |d: &str| json!({"descriptions": {"en": term("en", d)}});
    let one = owner.new_item(&described("one")).await;
    let two = owner.new_item(&described("two")).await;
    let links = owner.new_item(&json!({"claims": [naming(&q, &one)]})).await;
    let hidden = owner.new_item(&described("one")).await;
    common::write_acl(
        &made.db,
        TENANT,
        &format!("acl:entity:{hidden}"),
        "nobody-is-in-this",
        "confidential",
        None,
    )
    .await;
    for (from, to, ignore, expected) in [
        ("Q 1", two.as_str(), "", "invalid-entity-id"),
        ("Q999", &two, "", "no-such-entity"),
        (&one, "Q999", "", "no-such-entity"),
        (&hidden, &two, "", "no-such-entity"),
        (&one, &hidden, "", "no-such-entity"),
        (&p, &two, "", "not-item"),
        (&one, &p, "", "not-item"),
        (&one, &one, "", "cant-merge-self"),
        (&one, &two, "", "failed-modify"),
        (&one, &two, "sitelink|statement", "failed-modify"),
        (&one, &links, "", "failed-modify"),
        (&links, &one, "description", "failed-modify"),
        (&one, &two, "label", "unrecognizedvalues"),
    ] {
        let r = bob.merged(from, to, ignore).await;
        assert_eq!(code(&r), expected, "{from} into {to}: {r}");
    }
    let r = bob.merged(&one, &links, "").await;
    assert!(r["error"]["info"].as_str().unwrap().contains(&q), "{r}");
    for id in [&one, &two, &links] {
        assert_eq!(bob.alias(id).await, None);
    }
    // A description that is ignored stays, and with it the source.
    let r = bob.merged(&one, &two, "description").await;
    assert_eq!(r["redirected"], 0, "{r}");
    assert_eq!(
        owner.entity(&one).await["descriptions"]["en"]["value"],
        "one"
    );
    assert!(r["warnings"]["wbmergeitems"].is_object(), "{r}");
    // A statement that names the other is moved where the caller says so.
    let r = bob.merged(&links, &one, "statement").await;
    assert_eq!(r["redirected"], 1, "{r}");
    assert!(owner.entity(&one).await["claims"][&q].is_array());
    // Without a session nobody merges.
    bob.cookie = None;
    let r = bob.merged(&one, &two, "description").await;
    assert!(r.get("error").is_some(), "{r}");
}

// 0084 §2 (A4); 04 §4.3, §4.10: two items of one mirror make a redirect and move what the
// wiki has added, and two items of two namespaces are linked as the same thing.
#[tokio::test]
async fn mirrored_items_are_redirected_or_linked() {
    let Some(mut made) = wiki("tsmergemirror_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let p = owner.property("string").await;
    let claim = json!({"claims": [said(&p, "ours", &[])]}).to_string();
    let r = owner
        .write("wbeditentity", &[("id", "WDQ43"), ("data", &claim)])
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let r = bob.merged("WDQ43", "WDQ42", "").await;
    assert_eq!(r["redirected"], 1, "{r}");
    assert_eq!(owner.alias("WDQ43").await.as_deref(), Some("WDQ42"));
    // Searched for by its ID it finds the other, though the mirror holds it still (0004 A34).
    let v = owner
        .api("action=wbsearchentities&search=WDQ43&language=en")
        .await;
    assert_eq!(v["search"][0]["id"], "WDQ42", "{v}");
    assert_eq!(v["search"][0]["match"]["text"], "WDQ43", "{v}");
    let adams = owner.entity("WDQ42").await;
    assert_eq!(values(&adams, &p), [("ours".to_string(), 0)]);
    // Upstream's content is not moved.
    assert_eq!(adams["aliases"], json!({}), "{adams}");

    // Across namespaces nothing moves.
    let ours = owner
        .new_item(&json!({"labels": {"en": term("en", "Our Adams")}}))
        .await;
    let r = bob.merged(&ours, "WDQ42", "").await;
    assert_eq!(
        (&r["success"], &r["redirected"]),
        (&json!(1), &json!(0)),
        "{r}"
    );
    assert!(r.get("warnings").is_none(), "{r}");
    assert_eq!(r["ts-link"], "active", "{r}");
    assert_eq!(owner.alias(&ours).await, None);
    let one = owner.entity(&ours).await;
    assert_eq!(
        one["sitelinks"]["enwiki"]["title"], "Douglas Adams",
        "{one}"
    );
    // Again, nothing is written.
    let r = owner.merged("WDQ42", &ours, "").await;
    assert!(r["warnings"]["wbmergeitems"].is_object(), "{r}");
    // A second item of the wiki's for the same mirrored one is held, which is said.
    let second = owner
        .new_item(&json!({"labels": {"en": term("en", "Another")}}))
        .await;
    let r = owner.merged(&second, "WDQ42", "").await;
    assert!(r["warnings"].to_string().contains("held"), "{r}");
    assert_eq!(r["ts-link"], "held", "{r}");

    // A local item that is linked is merged with its link.
    let r = bob.merged(&ours, &second, "").await;
    assert_eq!(r["redirected"], 1, "{r}");
    let fused = owner.entity(&second).await;
    assert_eq!(
        fused["sitelinks"]["enwiki"]["title"], "Douglas Adams",
        "{fused}"
    );
}

// 0004 §9 (A32); 04 §4.10: an ID is made to stand for another.
#[tokio::test]
async fn an_id_is_made_a_redirect() {
    let Some(mut made) = wiki("tscreateredirect_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let target = owner
        .new_item(&json!({"labels": {"en": term("en", "Moon")}}))
        .await;
    let other = owner
        .new_item(&json!({"labels": {"en": term("en", "Sun")}}))
        .await;
    let empty = owner.new_item(&json!({})).await;
    let (p, q) = (
        owner.property("string").await,
        owner.property("string").await,
    );
    let item_valued = owner.property("wikibase-item").await;
    let says = owner
        .new_item(&json!({"claims": [said(&p, "ours", &[])]}))
        .await;
    for (from, to, expected) in [
        ("Q 1", target.as_str(), "invalid-entity-id"),
        (&empty, "Q999", "no-such-entity"),
        ("Q999", &target, "no-such-entity"),
        (&empty, &empty, "source-and-target-are-the-same"),
        (&other, &target, "origin-not-empty"),
        (&empty, &p, "target-is-incompatible"),
        (&empty, "WDQ42", "target-is-incompatible"),
        // Changing what a property is takes a right of its own.
        (&p, &q, "permissiondenied"),
    ] {
        let r = bob.redirected(from, to).await;
        assert_eq!(code(&r), expected, "{from} to {to}: {r}");
    }
    let r = bob.redirected(&empty, &target).await;
    assert_eq!(r, json!({"success": 1, "redirect": target}));
    assert_eq!(owner.alias(&empty).await.as_deref(), Some(target.as_str()));
    let r = bob.redirected(&other, &empty).await;
    assert_eq!(code(&r), "target-is-redirect", "{r}");
    // A redirect may be pointed elsewhere, and pointing it where it leads writes nothing.
    let r = bob.redirected(&empty, &target).await;
    assert!(r["warnings"]["wbcreateredirect"].is_object(), "{r}");
    let r = bob.redirected(&empty, &other).await;
    assert_eq!(r["redirect"], other.as_str(), "{r}");
    assert_eq!(owner.alias(&empty).await.as_deref(), Some(other.as_str()));
    // The rollback leaves the item that was there, and not the redirect before.
    let r = rolled_back(owner, &empty, "Bob").await;
    assert!(r.get("error").is_none(), "{r}");
    assert_eq!(owner.alias(&empty).await, None);
    // A mirrored item says nothing of the wiki's own, and is no more than its upstream's.
    let r = bob.redirected("WDQ64", "WDQ42").await;
    assert_eq!(r["success"], 1, "{r}");

    // A property keeps what it says, and its values must be of one kind.
    let r = owner.redirected(&p, &item_valued).await;
    assert_eq!(code(&r), "target-is-incompatible", "{r}");
    let r = owner.redirected(&p, &q).await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(owner.alias(&p).await.as_deref(), Some(q.as_str()));
    // 0004 §9 (A31, A32): what is said with it is said with the other, until a rollback.
    assert_eq!(values(&owner.entity(&says).await, &q).len(), 1);
    let fields = [("id", p.as_str()), ("language", "fr"), ("value", "chaîne")];
    let r = bob.write("wbsetlabel", &fields).await;
    assert_eq!(code(&r), "unresolved-redirect", "{r}");
    let t = owner.api("action=query&meta=tokens&type=userrights").await;
    let token = t["query"]["tokens"]["userrightstoken"].as_str().unwrap();
    let form = format!("user=Bob&add=sysop&token={}", enc(token));
    let r = owner.post_api("action=userrights", &form).await;
    assert!(r.get("error").is_none(), "{r}");
    let r = bob.redirected(&p, &target).await;
    assert_eq!(code(&r), "target-is-incompatible", "{r}");
    let retired = owner.property("string").await;
    let claim = json!({"claims": [said(&retired, "theirs", &[])]}).to_string();
    let fields = [("id", says.as_str()), ("data", claim.as_str())];
    assert_eq!(owner.write("wbeditentity", &fields).await["success"], 1);
    let r = bob.redirected(&retired, &q).await;
    assert_eq!(r["success"], 1, "{r}");
    assert_eq!(values(&owner.entity(&says).await, &q).len(), 2);
    let r = rolled_back(owner, &retired, "Bob").await;
    assert!(r.get("error").is_none(), "{r}");
    let entity = owner.entity(&says).await;
    assert_eq!(values(&entity, &q).len(), 1, "{entity}");
    assert_eq!(values(&entity, &retired).len(), 1, "{entity}");
}

impl Browser {
    /// Sends one of the two forms as the page at `address` has it, with `changed` in place
    /// of its fields, and answers what the browser shows then.
    async fn submit(&mut self, address: &str, changed: &[(&str, &str)]) -> Got {
        let page = self.get(address).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        let token = page.body.split("name=\"token\" value=\"").nth(1);
        let token = token.and_then(|t| t.split('"').next()).unwrap();
        let mut fields = vec![("token", token)];
        fields.extend_from_slice(changed);
        let body: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect();
        let path = address.split('&').next().unwrap();
        let form = "application/x-www-form-urlencoded".to_string();
        let sent = Some((form, body.join("&").into_bytes()));
        let answer = self.send("POST", path, sent).await;
        if answer.status != StatusCode::SEE_OTHER {
            return answer;
        }
        self.get(&answer.location).await
    }
}

const MERGE: &str = "/w/index.php?title=Special:MergeItems";
const REDIRECT: &str = "/w/index.php?title=Special:RedirectEntity";

fn two<'a>(from: &'a str, to: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![("fromid", from), ("toid", to)]
}

// 0047 §5 (A55); 21 §3.1: the two forms write what the modules write, and say what was done
// or what was in the way.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_forms_merge_link_and_redirect() {
    let Some(mut made) = wiki("tsmergeforms_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let described = |d: &str| json!({"descriptions": {"en": term("en", d)}});
    let one = owner.new_item(&described("one")).await;
    let other = owner.new_item(&described("two")).await;
    let plain = owner
        .new_item(&json!({"labels": {"en": term("en", "Moon")}}))
        .await;
    let empty = owner.new_item(&json!({})).await;

    // A reader is asked to log in, and the link there says what the form held.
    let filled = format!("{MERGE}&fromid={one}&toid={other}&ignoreconflicts=sitelink");
    let mut reader = Browser {
        router: bob.router.clone(),
        cookie: None,
    };
    let page = reader.get(&filled).await;
    let back =
        format!("returntoquery=fromid%3D{one}%26toid%3D{other}%26ignoreconflicts%3Dsitelink");
    assert!(
        page.body.contains(&back.replace('&', "&amp;")),
        "{}",
        page.body
    );
    assert!(!page.body.contains("name=\"token\""), "{}", page.body);

    // An address fills the form, and writes nothing.
    let page = bob.get(&filled).await;
    for shown in [
        format!("name=\"fromid\" value=\"{one}\""),
        format!("name=\"toid\" value=\"{other}\""),
        "name=\"ignore-sitelink\" value=\"1\" checked".to_string(),
    ] {
        assert!(page.body.contains(&shown), "{shown}: {}", page.body);
    }
    assert!(!page.body.contains("ignore-description"), "{}", page.body);
    assert_eq!(bob.alias(&one).await, None);

    // A conflict is said, with the box that goes past it; then the source keeps it.
    let page = bob.submit(MERGE, &two(&one, &other)).await;
    assert!(
        page.body
            .contains("Conflicting descriptions for language en."),
        "{}",
        page.body
    );
    assert!(
        page.body
            .contains("name=\"ignore-description\" value=\"1\">"),
        "{}",
        page.body
    );
    assert!(
        page.body.contains(&format!("value=\"{one}\"")),
        "{}",
        page.body
    );
    let mut past = two(&one, &other);
    past.push(("ignore-description", "1"));
    let page = bob.submit(MERGE, &past).await;
    assert!(page.body.contains("It is not a redirect."), "{}", page.body);
    assert_eq!(bob.alias(&one).await, None);

    // Nothing in the way.
    let page = bob.submit(MERGE, &two(&plain, &other)).await;
    let said = format!("{plain} was merged into {other} and redirected.");
    assert!(page.body.contains(&said), "{}", page.body);
    assert!(
        page.body.contains(&format!("href=\"/wiki/Item:{other}\"")),
        "{}",
        page.body
    );
    assert!(
        page.body.contains("name=\"fromid\" value=\"\""),
        "{}",
        page.body
    );
    assert_eq!(bob.alias(&plain).await.as_deref(), Some(other.as_str()));

    // Across namespaces the form links only when it is told to.
    let page = bob.submit(MERGE, &two(&other, "WDQ42")).await;
    assert!(page.body.contains("they cannot be merged"), "{}", page.body);
    assert!(
        page.body.contains("name=\"link\" value=\"1\""),
        "{}",
        page.body
    );
    assert!(
        owner
            .entity(&other)
            .await
            .get("sitelinks")
            .is_none_or(|l| l["enwiki"].is_null())
    );
    let mut link = two(&other, "WDQ42");
    link.push(("link", "1"));
    let page = bob.submit(MERGE, &link).await;
    let said = format!("{other} and WDQ42 are linked as the same item.");
    assert!(page.body.contains(&said), "{}", page.body);
    let fused = owner.entity(&other).await;
    assert_eq!(
        fused["sitelinks"]["enwiki"]["title"], "Douglas Adams",
        "{fused}"
    );

    // The other form.
    let page = bob.submit(REDIRECT, &two(&one, &other)).await;
    assert!(
        page.body.contains("No redirect was made: "),
        "{}",
        page.body
    );
    let page = bob.submit(REDIRECT, &two(&empty, &other)).await;
    let said = format!("{empty} was redirected to {other}.");
    assert!(page.body.contains(&said), "{}", page.body);
    assert_eq!(bob.alias(&empty).await.as_deref(), Some(other.as_str()));

    // A token that is not the session's writes nothing.
    let mut stale = two(&other, &one);
    stale.push(("token", "stale+\\"));
    let page = bob.submit(MERGE, &stale).await;
    assert!(page.body.contains("Your session expired"), "{}", page.body);

    // Both are among the special pages of who may use them.
    for (who, offered) in [(bob, true), (&mut reader, false)] {
        let page = who.get("/wiki/Special:SpecialPages").await;
        for name in ["Special:MergeItems", "Special:RedirectEntity"] {
            assert_eq!(page.body.contains(name), offered, "{name}");
        }
    }
}

// 0084 §2 (A4): an edit made while a merge is on its way is moved with the rest, stops the
// merge or is refused; it is never on an item nobody reads any more.
#[tokio::test]
async fn an_edit_beside_a_merge_is_not_lost() {
    let Some(mut made) = wiki("tsmergerace_test").await else {
        return;
    };
    let (owner, bob) = (&mut made.owner, &mut made.bob);
    let mut conflicts = 0;
    for round in 0..12 {
        let label = json!({"labels": {"en": term("en", "Moon")}});
        let (from, to) = (owner.new_item(&label).await, owner.new_item(&label).await);
        let word = format!("Lune {round}");
        let fields = [("id", from.as_str()), ("language", "fr"), ("value", &word)];
        let (merged, edited) = tokio::join!(bob.merged(&from, &to, ""), async {
            tokio::time::sleep(std::time::Duration::from_millis(round * 2)).await;
            owner.write("wbsetlabel", &fields).await
        });
        let answer = merged.to_string();
        let merged = code(&merged);
        assert!(["", "editconflict"].contains(&merged), "{merged}");
        conflicts += usize::from(merged == "editconflict");
        // The alias answers with its target, so either is read by the source's ID.
        let shown = owner.entity(&from).await["labels"]["fr"]["value"] == word.as_str();
        assert_eq!(
            shown,
            code(&edited).is_empty(),
            "round {round}: {edited}, {answer}"
        );
    }
    eprintln!("{conflicts} merges met an edit");
}
