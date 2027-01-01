//! The update stream on shared rows (0032 §4; 08 §10.5): a provider's mirror is composed
//! once, under the empty-string tenant, and its deltas are stored once, rendered under the
//! reserved base. A tenant's stream reads them under its own base until it overlays the
//! entity, and its own deltas from then on. The check is the stream's contract each time:
//! a dump with every event after its cursor applied is the dump taken later. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{instance, sync};
use triplespace_rdf::updates;

const DB: &str = "tsupdates_shared_test";
const TENANT: &str = "sharedtest";
const HOST: &str = "shared.example";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(DB);
    let admin = admin_config().expect("checked by the caller");
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap()
}

async fn setup() -> Option<(String, PathBuf, PathBuf)> {
    admin_config()?;
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsupdates-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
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
        providers: vec!["internetdomains".into()],
        adopt: None,
        owner: Some(1),
        owner_name: "Librarybase".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    Some((database, key_file, dir))
}

struct Client {
    router: Router,
    cookie: Option<String>,
}

impl Client {
    async fn call(&mut self, method: &str, uri: &str, form: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match form {
            Some(f) => req
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(f.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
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
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&mut self, query: &str) -> Value {
        self.call(
            "GET",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            None,
        )
        .await
        .1
    }

    async fn post(&mut self, query: &str, form: &str) -> Value {
        self.call(
            "POST",
            &format!("/w/api.php?{query}&format=json&formatversion=2"),
            Some(form),
        )
        .await
        .1
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// One file of the newest dump, as the set of its lines, without comments and without
/// the dump's own header node, whose date is the dump's.
fn dump_lines(dumps: &Path, file: &str) -> (Option<String>, BTreeSet<String>) {
    use std::io::Read as _;
    let dir = dumps.join(TENANT);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| dir.join(n).join("manifest.json").exists())
        .collect();
    names.sort();
    let newest = dir.join(names.last().expect("a dump"));
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(newest.join("manifest.json")).unwrap()).unwrap();
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(newest.join(file)).unwrap())
        .read_to_string(&mut text)
        .unwrap();
    let lines = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("<http://wikiba.se/ontology#Dump>"))
        .map(str::to_string)
        .collect();
    (manifest["cursor"].as_str().map(str::to_string), lines)
}

async fn dump(database: &str, dumps: &Path) {
    // A dump is named by its second.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.into(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.to_path_buf(),
        keep: Some(5),
    })
    .await
    .unwrap();
}

/// A dump of the provider: two items and two properties, with what varies given.
fn provider_dump(example_label: &str, wikipedia_description: &str) -> String {
    let st = |p: &str, v: &str, guid: &str| {
        serde_json::json!({"mainsnak": {"snaktype": "value", "property": p, "datatype": "string",
            "datavalue": {"value": v, "type": "string"}},
            "type": "statement", "rank": "normal", "id": guid})
    };
    let items = [
        serde_json::json!({"type": "item", "id": "Q9", "labels": {"en": {"language": "en", "value": example_label}},
            "descriptions": {}, "aliases": {},
            "claims": {"P1": [st("P1", "example.org", "Q9$00000000-0000-0000-0000-0000000000A1")]},
            "sitelinks": {}, "lastrevid": 55, "modified": "2026-10-01T00:00:00Z"}),
        serde_json::json!({"type": "item", "id": "Q11", "labels": {"en": {"language": "en", "value": "Wikipedia"}},
            "descriptions": {"en": {"language": "en", "value": wikipedia_description}}, "aliases": {},
            "claims": {"P1": [st("P1", "wikipedia.org", "Q11$00000000-0000-0000-0000-0000000000B1")]},
            "sitelinks": {}, "lastrevid": 56, "modified": "2026-10-01T00:00:00Z"}),
        serde_json::json!({"type": "property", "id": "P1", "datatype": "string",
            "labels": {"en": {"language": "en", "value": "domain name"}},
            "descriptions": {}, "aliases": {}, "claims": {}, "lastrevid": 3, "modified": "2026-10-01T00:00:00Z"}),
    ];
    let lines: Vec<String> = items.iter().map(ToString::to_string).collect();
    format!("[\n{}\n]\n", lines.join(",\n"))
}

/// A dump load of the provider's mirror. `keep` leaves the update stream on, so that the
/// load's changes are deltas; without it the load is a reload (0032 A18, A19).
async fn mirror(database: &str, dir: &Path, version: &str, dump: String, first: bool, keep: bool) {
    let file = dir.join(format!("internetdomains-{version}.json"));
    std::fs::write(&file, dump).unwrap();
    sync::run(sync::Sync {
        job_id: None,
        database: database.into(),
        provider: Some("internetdomains".into()),
        tenant: None,
        source: None,
        dump: Some(file),
        version: Some(version.into()),
        snapshot: false,
        threshold: 1000,
        batch: 200,
        rejects: None,
        no_bootstrap: !first,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: keep,
        subsidiary: None,
    })
    .await
    .expect("sync");
}

/// Takes out of `resolved` what one pattern of a `DELETE WHERE` matches: `<s> ?p ?o .`, or
/// `?s <p> <o> . ?s ?p ?o .` (02 §6.3).
fn retract(resolved: &mut BTreeSet<String>, pattern: &str) {
    let subjects: Vec<String> = match pattern.strip_prefix("?s ") {
        Some(rest) => {
            let tail = format!(" {}", rest.strip_suffix(" ?s ?p ?o .").unwrap());
            resolved
                .iter()
                .filter_map(|l| l.strip_suffix(&tail))
                .map(str::to_string)
                .collect()
        }
        None => vec![pattern.strip_suffix(" ?p ?o .").unwrap().to_string()],
    };
    for s in subjects {
        let prefix = format!("{s} ");
        resolved.retain(|l| !l.starts_with(&prefix));
    }
}

/// Applies the tenant's events after `from` to `resolved`, and returns where they end.
async fn follow(
    client: &tokio_postgres::Client,
    from: updates::Cursor,
    resolved: &mut BTreeSet<String>,
) -> (usize, i64) {
    let base = format!("https://{HOST}/");
    let events = updates::events(
        client,
        TENANT,
        &base,
        &["resolved".to_string()],
        from.seq,
        1000,
    )
    .await
    .unwrap();
    for event in &events {
        for pattern in event.retracted.iter().flat_map(|(_, patterns)| patterns) {
            retract(resolved, pattern);
        }
        for (_, delta) in &event.parts {
            for l in &delta.deleted {
                resolved.remove(l);
            }
            for l in &delta.inserted {
                resolved.insert(l.clone());
            }
        }
    }
    (events.len(), events.last().map_or(from.seq, |e| e.seq))
}

fn same(applied: &BTreeSet<String>, want: &BTreeSet<String>, when: &str) {
    let missing: Vec<_> = want.difference(applied).collect();
    let extra: Vec<_> = applied.difference(want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{when}: missing {missing:#?}; extra {extra:#?}"
    );
}

// 0032 §4 (A16); 08 §10.5: shared deltas under the tenant's base, and overlay spans.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn shared_deltas_reach_a_tenant_until_it_overlays_the_entity() {
    let Some((database, key_file, dir)) = setup().await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let dumps = dir.join("dumps");
    mirror(
        &database,
        &dir,
        "20261001",
        provider_dump("example.org", "the free encyclopedia"),
        true,
        true,
    )
    .await;
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(&key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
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
    .unwrap();
    app.work_until_idle(100_000).await.unwrap();
    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let shared_rows: i64 = client
        .query_one("SELECT count(*) FROM view.entity WHERE tenant = ''", &[])
        .await
        .unwrap()
        .get(0);
    assert!(shared_rows >= 2, "the mirror is shared rows: {shared_rows}");

    // On, filled, and a first dump.
    updates::set_enabled(&client, "", true).await.unwrap();
    updates::set_enabled(&client, TENANT, true).await.unwrap();
    app.work_until_idle(100_000).await.unwrap();
    dump(&database, &dumps).await;
    let (cursor, mut resolved) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    let mut at = updates::Cursor::parse(&cursor.expect("a stamped dump")).unwrap();
    assert!(
        resolved
            .iter()
            .any(|l| l.starts_with(&format!("<https://{HOST}/wiki/Special:EntityData/"))),
        "the mirrored entities' document nodes are the tenant's"
    );

    // 1. The provider changes both items: shared deltas, stored once under the reserved
    // base and read under the tenant's.
    mirror(
        &database,
        &dir,
        "20261002",
        provider_dump("example.org, renamed", "an encyclopedia"),
        false,
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    let stored: Vec<(String, Option<String>)> = client
        .query(
            "SELECT tenant, provider FROM view.rdf_delta ORDER BY seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert!(!stored.is_empty());
    assert!(
        stored
            .iter()
            .all(|(t, p)| t.is_empty() && p.as_deref() == Some("internetdomains")),
        "{stored:?}"
    );
    let reserved: i64 = client
        .query_one(
            "SELECT count(*) FROM view.rdf_shown
              WHERE tenant = '' AND convert_from(triples, 'UTF8') LIKE '%<https://tenant.invalid/%'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        reserved > 0,
        "shared rows are recorded under the reserved base"
    );
    let (n, seq) = follow(&client, at, &mut resolved).await;
    assert!(n > 0);
    at.seq = seq;
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    assert!(
        want.iter()
            .any(|l| l.contains("\"example.org, renamed\"@en"))
    );
    assert!(!want.iter().any(|l| l.contains("tenant.invalid")));
    same(&resolved, &want, "after the provider's change");

    // 2. The tenant overlays one of them: a statement of its own on the mirrored entity.
    let mut api = Client {
        router: router_with(app.clone(), triplespace_api_rest::routes()),
        cookie: None,
    };
    let tokens = api.get("action=query&meta=tokens&type=login").await;
    let login = tokens["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = api
        .post(
            "action=clientlogin",
            &format!(
                "username=Librarybase&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(&login)
            ),
        )
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let csrf = api.get("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    let out = api
        .post(
            "action=wbeditentity",
            &format!(
                "id={}&data={}&token={}",
                enc("domain:wikipedia.org"),
                enc(r#"{"labels":{"fr":{"language":"fr","value":"Wikipédia"}}}"#),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(out["success"], 1, "{out}");
    app.work_until_idle(100_000).await.unwrap();
    let spans = async |c: &tokio_postgres::Client| -> Vec<(String, bool)> {
        c.query(
            "SELECT entity_id, to_seq IS NULL FROM view.rdf_overlay WHERE tenant = $1 ORDER BY from_seq",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    };
    assert_eq!(
        spans(&client).await,
        [("domain:wikipedia.org".to_string(), true)]
    );
    let (n, seq) = follow(&client, at, &mut resolved).await;
    assert!(n > 0);
    at.seq = seq;
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    assert!(
        want.iter()
            .any(|l| l.contains("\"Wikip\\u00E9dia\"@fr") || l.contains("\"Wikipédia\"@fr"))
    );
    same(&resolved, &want, "after the tenant's overlay");

    // 3. The provider changes both again. The overlaid entity's shared delta is not the
    // tenant's: its own delta carries the change; the other entity's shared delta is.
    mirror(
        &database,
        &dir,
        "20261003",
        provider_dump("example.org, again", "a free encyclopedia"),
        false,
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    let (n, _) = follow(&client, at, &mut resolved).await;
    assert!(n > 0);
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    assert!(
        want.iter()
            .any(|l| l.contains("\"a free encyclopedia\"@en"))
    );
    assert!(want.iter().any(|l| l.contains("\"example.org, again\"@en")));
    same(
        &resolved,
        &want,
        "after the provider's change under an overlay",
    );

    // 4. 0032 §2 (A18): a load that does not keep the stream is a reload. It stores no
    // delta; when it ends, the shared stream and the tenant's are filled again, each from
    // a new epoch, with the tenant's overlay recorded as it stands.
    let epochs = async |c: &tokio_postgres::Client| -> Vec<(String, i64, bool)> {
        c.query(
            "SELECT tenant, epoch, filled FROM ops.tenant_epoch ORDER BY tenant",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
    };
    let before = epochs(&client).await;
    assert_eq!(before.len(), 2);
    mirror(
        &database,
        &dir,
        "20261004",
        provider_dump("example.org, reloaded", "a reloaded encyclopedia"),
        false,
        false,
    )
    .await;
    assert!(
        epochs(&client).await.iter().all(|(_, _, filled)| !filled),
        "the load's end leaves every stream to be filled"
    );
    app.work_until_idle(100_000).await.unwrap();
    let after = epochs(&client).await;
    for ((tenant, was, _), (_, is, filled)) in before.iter().zip(&after) {
        assert_eq!(*is, was + 1, "a new epoch for `{tenant}`");
        assert!(filled, "`{tenant}` is filled");
    }
    let stored: i64 = client
        .query_one("SELECT count(*) FROM view.rdf_delta", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 0, "a reload stores no delta");
    assert_eq!(
        spans(&client).await,
        [("domain:wikipedia.org".to_string(), true)]
    );
    // From the reload's dump the contract holds again.
    dump(&database, &dumps).await;
    let (cursor, mut resolved) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    let at = updates::Cursor::parse(&cursor.expect("a stamped dump")).unwrap();
    assert_eq!(at.epoch, after[1].1);
    assert!(
        resolved
            .iter()
            .any(|l| l.contains("\"example.org, reloaded\"@en"))
    );
    mirror(
        &database,
        &dir,
        "20261005",
        provider_dump("example.org, after the reload", "an encyclopedia once more"),
        false,
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    let (n, _) = follow(&client, at, &mut resolved).await;
    assert!(n > 0);
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    same(&resolved, &want, "after a change that follows a reload");
    // 5. 0032 §4 (A25); 09 §9.7: the tenant restricts the namespace of `domain` entities,
    // which hides a mirrored entity it holds no row of. The restriction queues a fill (0118 A11),
    // which empties the overlays; its second pass records the hidden entity's, so the
    // provider's deltas for it stay out of the tenant's stream.
    let rights = api.get("action=query&meta=tokens&type=userrights").await["query"]["tokens"]
        ["userrightstoken"]
        .as_str()
        .unwrap()
        .to_string();
    let granted = api
        .post(
            "action=userrights",
            &format!("user=Librarybase&add=sysop&token={}", enc(&rights)),
        )
        .await;
    assert!(granted["error"].is_null(), "{granted}");
    // A batch of one entity at a time, so that the fill reaches its second pass through
    // its cursor.
    updates::set_fill_batch(1);
    let (status, body) = {
        let req = Request::builder()
            .method("PUT")
            .uri("/w/rest.php/triplespace/v0/acl/namespace/210")
            .header(header::HOST, HOST)
            .header(
                header::COOKIE,
                format!("triplespace_session={}", api.cookie.clone().unwrap()),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({"restrictions": {"read": {"group": "sysop"}},
                    "reason": "test", "token": csrf})
                .to_string(),
            ))
            .unwrap();
        let r = api.router.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).to_string())
    };
    assert_eq!(status, StatusCode::OK, "{body}");
    app.work_until_idle(100_000).await.unwrap();
    updates::set_fill_batch(updates::FILL_BATCH);
    let mut after = spans(&client).await;
    after.sort();
    assert_eq!(
        after,
        [
            ("domain:example.org".to_string(), true),
            ("domain:wikipedia.org".to_string(), true),
        ],
        "the fill recorded the hidden entity's overlay"
    );
    dump(&database, &dumps).await;
    let (cursor, mut resolved) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    let at = updates::Cursor::parse(&cursor.expect("a stamped dump")).unwrap();
    assert!(
        !resolved
            .iter()
            .any(|l| l.contains("example.org, after the reload")),
        "the hidden entity is in no dump"
    );
    // The provider changes the hidden entity: nothing of it reaches the tenant's stream.
    mirror(
        &database,
        &dir,
        "20261007",
        provider_dump("example.org, still hidden", "an encyclopedia, as before"),
        false,
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    follow(&client, at, &mut resolved).await;
    assert!(
        !resolved
            .iter()
            .any(|l| l.contains("example.org, still hidden")),
        "a hidden entity's shared delta is not the tenant's"
    );
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    same(&resolved, &want, "after a change to an entity hidden here");

    // Lifted, which begins another epoch; the stream is followed from a dump of it.
    let send = {
        let (router, session) = (api.router.clone(), api.cookie.clone().unwrap());
        async move |method: &str, path: &str, body: Value| -> Value {
            let req = Request::builder()
                .method(method)
                .uri(format!("/w/rest.php/triplespace/v0{path}"))
                .header(header::HOST, HOST)
                .header(header::COOKIE, format!("triplespace_session={session}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let r = router.clone().oneshot(req).await.unwrap();
            let status = r.status();
            let bytes = r.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            assert_eq!(status, StatusCode::OK, "{method} {path}: {body}");
            body
        }
    };
    send(
        "DELETE",
        "/acl/namespace/210",
        serde_json::json!({"reason": "test", "token": csrf}),
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    dump(&database, &dumps).await;
    let (cursor, mut resolved) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    let mut at = updates::Cursor::parse(&cursor.expect("a stamped dump")).unwrap();
    assert!(
        resolved
            .iter()
            .any(|l| l.contains("example.org, still hidden"))
    );

    // 6. 0032 §4, §5 (A16, A20, A26); 02 §6.3; 08 §10.5: the tenant says something of its
    // own about the entity, as it must to restrict it alone (a mirror's row is the
    // provider's), and then puts it in a set it restricts. The entity leaves the tenant's
    // stream by deltas of the tenant's own, which hold patterns and no triple, as do the
    // tenant's stored before; the shared rows, which are every tenant's, stay as they are.
    let out = api
        .post(
            "action=wbeditentity",
            &format!(
                "id={}&data={}&token={}",
                enc("domain:example.org"),
                enc(r#"{"labels":{"fr":{"language":"fr","value":"Exemple"}}}"#),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(out["success"], 1, "{out}");
    app.work_until_idle(100_000).await.unwrap();
    let (n, seq) = follow(&client, at, &mut resolved).await;
    assert!(n > 0);
    at.seq = seq;
    assert!(resolved.iter().any(|l| l.contains("\"Exemple\"@fr")));
    let shared_deltas = async || -> Vec<(i64, Vec<u8>, Vec<u8>)> {
        client
            .query(
                "SELECT seq, deleted, inserted FROM view.rdf_delta
                  WHERE tenant = '' AND entity_id = 'domain:example.org' ORDER BY seq",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    };
    let shared_before = shared_deltas().await;
    assert!(!shared_before.is_empty());
    // The newest delta of any graph: `at` is of the one the test follows.
    let newest: i64 = client
        .query_one("SELECT max(seq) FROM view.rdf_delta", &[])
        .await
        .unwrap()
        .get(0);
    let set = send(
        "POST",
        "/acl/set",
        serde_json::json!({"name": "Withheld", "restrictions": {"read": {"group": "sysop"}},
            "members": [{"kind": "entity", "id": "domain:example.org"}],
            "reason": "test", "token": csrf}),
    )
    .await["id"]
        .as_u64()
        .expect("the set's ID");
    // Taken out when the restriction answers, and by nothing more once the worker has run.
    for worked in [false, true] {
        if worked {
            app.work_until_idle(100_000).await.unwrap();
        }
        let own: Vec<(i64, String, i32, i32, String)> = client
            .query(
                "SELECT seq, graph, length(deleted), length(inserted),
                        convert_from(retracted, 'UTF8')
                   FROM view.rdf_delta
                  WHERE tenant = $1 AND entity_id = 'domain:example.org' ORDER BY seq",
                &[&TENANT],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
            .collect();
        assert!(own.iter().any(|r| r.0 <= newest), "{own:?}");
        assert!(
            own.iter().all(|r| (r.2, r.3) == (0, 0) && !r.4.is_empty()),
            "patterns and no triple: {own:?}"
        );
        let new: Vec<_> = own.iter().filter(|r| r.0 > newest).collect();
        assert_eq!(new.len(), 2, "one delta for each graph: {own:?}");
        let pattern = "<https://scatter.red/domain/example.org> ?p ?o .";
        assert!(
            new.iter().all(|r| r.4.lines().any(|l| l == pattern)),
            "{new:?}"
        );
    }
    assert_eq!(shared_deltas().await, shared_before);
    assert_eq!(
        spans(&client).await,
        [
            ("domain:wikipedia.org".to_string(), true),
            ("domain:example.org".to_string(), true),
        ]
    );
    let (_, seq) = follow(&client, at, &mut resolved).await;
    at.seq = seq;
    dump(&database, &dumps).await;
    let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
    assert!(!want.iter().any(|l| l.contains("example.org, still hidden")));
    same(&resolved, &want, "after the tenant hid a shared entity");
    // The provider changes it while it is hidden, and the other entity with it: a shared
    // delta is stored for it as ever, and nothing of it is the tenant's. Lifted, the entity
    // is back whole, with what the tenant says of it and as the provider has it now, and a
    // later change reaches it.
    for (version, label, other) in [
        (
            Some("20261008"),
            "example.org, while hidden",
            "an encyclopedia, meanwhile",
        ),
        (None, "example.org, while hidden", ""),
        (
            Some("20261009"),
            "example.org, shown again",
            "an encyclopedia, as before",
        ),
    ] {
        let hidden = version == Some("20261008");
        if let Some(version) = version {
            mirror(
                &database,
                &dir,
                version,
                provider_dump(label, other),
                false,
                true,
            )
            .await;
        } else {
            send(
                "DELETE",
                &format!("/acl/set/{set}"),
                serde_json::json!({"reason": "test", "token": csrf}),
            )
            .await;
        }
        app.work_until_idle(100_000).await.unwrap();
        if hidden {
            assert!(shared_deltas().await.len() > shared_before.len());
        }
        let (n, seq) = follow(&client, at, &mut resolved).await;
        assert!(n > 0, "{version:?}");
        at.seq = seq;
        for text in [label, "\"Exemple\"@fr"] {
            assert_eq!(
                resolved.iter().any(|l| l.contains(text)),
                !hidden,
                "{version:?}: {text}"
            );
        }
        dump(&database, &dumps).await;
        let (_, want) = dump_lines(&dumps, "wikibase-skolem.nt.gz");
        same(&resolved, &want, &format!("{label}, {version:?}"));
    }
}
