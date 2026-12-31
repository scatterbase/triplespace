//! Entity sources end to end (0078 §1–§4, §10): a tenant declares a source, loads it from a
//! Wikibase dump through `sync --tenant --source`, and reads its entities by their
//! colon-form IDs through the Action API and the REST API, on that tenant only. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{instance, reconcile, source, sync, worker};

const DB: &str = "tssources_test";
const TENANT: &str = "reader";

/// The tenant owner's actor key: a source's load runs as an account of its tenant
/// (01 §1.4; 08 §8.1).
async fn owner_key(database: &str) -> String {
    triplespace_cli::common::connect(database)
        .await
        .unwrap()
        .query_one(
            "SELECT actor_key FROM view.membership WHERE tenant = $1 AND \"group\" = 'owner' ORDER BY actor_key LIMIT 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0)
}
const HOST: &str = "reader.example";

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

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/samples/librarybase/dump/librarybase-sample.xml.gz")
}

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let config: Config = database.parse().unwrap();
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client.query(sql, &[]).await.unwrap()
}

async fn connect_to(database: &str) -> tokio_postgres::Client {
    let config: Config = database.parse().unwrap();
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

struct Client {
    router: Router,
}

impl Client {
    async fn raw(&self, uri: &str) -> (StatusCode, Value) {
        let (status, body) = self.text(uri).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// The status and the body as text.
    async fn text(&self, uri: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// A request with a session cookie, answering the reply and the cookie it set.
    async fn send(
        &self,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        form: Option<(&str, String)>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let body = match form {
            Some((ct, b)) => {
                req = req.header(header::CONTENT_TYPE, ct);
                Body::from(b)
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [203, 0, 113, 9],
                50000,
            ))));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let set = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("triplespace_session="))
            .and_then(|v| v.split(';').next())
            .map(str::to_string);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            set,
        )
    }

    /// The owner's session cookie and a CSRF token for it.
    async fn owner_session(&self) -> (String, String) {
        let api = |q: &str| format!("/w/api.php?{q}&format=json&formatversion=2");
        let (_, v, cookie) = self
            .send(
                "GET",
                &api("action=query&meta=tokens&type=login"),
                None,
                None,
            )
            .await;
        let mut cookie = cookie.expect("a session for the login");
        let token = v["query"]["tokens"]["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
        let form = format!(
            "action=clientlogin&username=Reader&password=owner-secret-1234&logintoken={}\
             &loginreturnurl=https://{HOST}/&format=json&formatversion=2",
            token.replace('+', "%2B").replace('\\', "%5C")
        );
        let (_, v, set) = self
            .send(
                "POST",
                "/w/api.php",
                Some(&cookie),
                Some(("application/x-www-form-urlencoded", form)),
            )
            .await;
        assert_eq!(v["clientlogin"]["status"], "PASS", "{v}");
        if let Some(c) = set {
            cookie = c;
        }
        let (_, v, _) = self
            .send("GET", &api("action=query&meta=tokens"), Some(&cookie), None)
            .await;
        let csrf = v["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string();
        (cookie, csrf)
    }

    async fn get(&self, q: &str) -> Value {
        let (status, v) = self
            .raw(&format!("/w/api.php?{q}&format=json&formatversion=2"))
            .await;
        assert_eq!(status, StatusCode::OK, "{q}: {v}");
        v
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_source_is_declared_loaded_and_read_on_its_tenant() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tssources-{}", std::process::id()));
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
        owner_name: "Reader".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");

    // 1. The declaration: numbered, with its partition (0078 §1, §6.4).
    let at = || source::At {
        key_file: key_file.clone(),
        database: database.clone(),
        tenant: TENANT.into(),
    };
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: at(),
            name: "lb".into(),
            reason: "the test".into(),
        },
        label: "Librarybase as a source".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: "https://lb.example/entity/{upstream_id}".into(),
        api: Some("https://librarybase.org/w/api.php".into()),
        entity_data: None,
        revision_ids: true,
        licence: Some("CC0-1.0".into()),
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await
    .expect("source add");
    let declared = query(
        &database,
        "SELECT config->>'number' FROM view.registry WHERE tenant = 'reader' AND kind = 'entity-source' AND code = 'lb'",
    )
    .await;
    assert_eq!(declared[0].get::<_, String>(0), "4096");
    assert_eq!(
        query(
            &database,
            "SELECT count(*)::int FROM log.partition WHERE tenant = 'reader' AND name = 'source/lb'"
        )
        .await[0]
            .get::<_, i32>(0),
        1
    );
    // Declared again, the source is updated: the record changes, the number and the
    // partition stay.
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: at(),
            name: "lb".into(),
            reason: "relabelled".into(),
        },
        label: "Librarybase".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: "https://lb.example/entity/{upstream_id}".into(),
        api: Some("https://librarybase.org/w/api.php".into()),
        entity_data: None,
        revision_ids: true,
        licence: Some("CC0-1.0".into()),
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await
    .expect("source add again");
    let redeclared = query(
        &database,
        "SELECT config->>'number', config->>'label' FROM view.registry WHERE tenant = 'reader' AND kind = 'entity-source' AND code = 'lb'",
    )
    .await;
    assert_eq!(
        (
            redeclared[0].get::<_, String>(0),
            redeclared[0].get::<_, String>(1)
        ),
        ("4096".to_string(), "Librarybase".to_string())
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*)::int FROM log.partition WHERE tenant = 'reader' AND name = 'source/lb'"
        )
        .await[0]
            .get::<_, i32>(0),
        1
    );
    // A registry name is refused (0078 §3 rule 1).
    let taken = source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: at(),
            name: "librarybase".into(),
            reason: String::new(),
        },
        label: "x".into(),
        types: vec!["Q=item".into()],
        iri: "https://x.example/{upstream_id}".into(),
        api: None,
        entity_data: None,
        revision_ids: false,
        licence: None,
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await;
    assert!(
        taken
            .as_ref()
            .is_err_and(|e| e.to_string().contains("ts-source-name-taken")),
        "{taken:?}"
    );

    // A source with a registry provider's templates is refused: the tenant adds the
    // provider instead (05 §6.8).
    let duplicate = source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: at(),
            name: "lbcopy".into(),
            reason: String::new(),
        },
        label: "x".into(),
        types: vec!["Q=item".into()],
        iri: "https://librarybase.org/entity/{upstream_id}".into(),
        api: None,
        entity_data: None,
        revision_ids: false,
        licence: None,
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await;
    assert!(
        duplicate
            .as_ref()
            .is_err_and(|e| e.to_string().contains("ts-source-is-provider")),
        "{duplicate:?}"
    );

    // 2. The load from the dump (0092 §4), recording where it ended (0092 §5). It runs as
    // one of the tenant's accounts, which attests its records and its job (01 §1.4; 0046 §4,
    // A13): with
    // none named, or the operator, nothing is written, since only the tenant's own actors
    // attest in its partitions without an authority record (08 §8.1).
    let load_as = |subsidiary: Option<String>| sync::Sync {
        job_id: None,
        database: database.clone(),
        provider: None,
        tenant: Some(TENANT.into()),
        source: Some("lb".into()),
        dump: Some(fixture()),
        version: Some("sample".into()),
        snapshot: false,
        threshold: 100,
        batch: 50,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary,
    };
    let operator = triplespace_cli::common::farm_at(&database)
        .await
        .unwrap()
        .operator()
        .to_string();
    let owner = owner_key(&database).await;
    let stranger = format!("{}:99", owner.split(':').next().unwrap());
    for (who, refused) in [
        (None, "pass --subsidiary"),
        (Some(operator), "without an authority record"),
        (Some(stranger), "not an account of `reader`"),
    ] {
        let load = sync::run(load_as(who.clone())).await;
        assert!(
            load.as_ref()
                .is_err_and(|e| e.to_string().contains(refused)),
            "{who:?}: {load:?}"
        );
    }
    assert!(
        query(
            &database,
            "SELECT 1 FROM view.job WHERE tenant = 'reader' AND graph = 'source/lb'"
        )
        .await
        .is_empty(),
        "a refused load writes no job"
    );
    sync::run(load_as(Some(owner.clone())))
        .await
        .expect("sync into the source");
    // 01 §1.4: the job and every record it wrote name the account it ran as.
    let actors = query(
        &database,
        "SELECT DISTINCT a.actor_key FROM view.job j JOIN view.activity a
           ON a.tenant = j.tenant AND a.job_id = j.job_id
         WHERE j.tenant = 'reader' AND j.graph = 'source/lb'
         UNION SELECT actor_key FROM view.job WHERE tenant = 'reader' AND graph = 'source/lb'",
    )
    .await;
    assert_eq!(
        actors
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>(),
        std::slice::from_ref(&owner),
        "the load's job and records are attested by `{owner}`"
    );
    // The source's own snak and reference hashes are recomputed, IDs in the form the source
    // wrote them (`lb:P1` as `P1`), so none is kept as a mismatch.
    let mismatches = query(
        &database,
        "SELECT counts->'hash_mismatches' FROM view.job WHERE tenant = 'reader' AND graph = 'source/lb'",
    )
    .await;
    assert_eq!(mismatches.len(), 1);
    assert_eq!(
        mismatches[0].get::<_, Option<Value>>(0),
        None,
        "every hash matches the source's own"
    );
    let loaded = query(
        &database,
        "SELECT entity_id FROM view.entity_source WHERE tenant = 'reader' AND graph = 'source/lb' ORDER BY entity_id",
    )
    .await;
    assert_eq!(
        loaded.len(),
        254,
        "every entity of the sample, as tenant rows"
    );
    assert!(
        loaded
            .iter()
            .all(|r| r.get::<_, String>(0).starts_with("lb:"))
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*)::int FROM view.entity_source WHERE tenant = '' AND graph = 'source/lb'"
        )
        .await[0]
            .get::<_, i32>(0),
        0,
        "no shared row (0078 §4)"
    );
    let cursor = query(
        &database,
        "SELECT kind, name FROM ops.repo_cursor WHERE tenant = 'reader' AND loaded_to IS NOT NULL",
    )
    .await;
    assert_eq!(
        (cursor[0].get::<_, String>(0), cursor[0].get::<_, String>(1)),
        ("source".to_string(), "lb".to_string())
    );

    // 3. Reads on the tenant.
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
    // L0 serves clusters while it hears their changes (03 §9.2; 0014 A38): the reads below
    // go through it, and `clusters` changes one under it.
    let l0 = app.l0().clone();
    tokio::spawn(triplespace_api_action::l0::listen(
        l0.clone(),
        database.clone(),
    ));
    for _ in 0..100 {
        if l0.live() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(l0.live(), "the L0 listener connects");
    let c = Client {
        router: router_with(app, triplespace_api_rest::routes()),
    };
    let v = c
        .get("action=wbgetentities&ids=LB:q1&props=info|labels|claims")
        .await;
    let e = &v["entities"]["lb:Q1"];
    assert_eq!(
        e["id"], "lb:Q1",
        "canonicalized from `LB:q1` (0078 §2): {v}"
    );
    assert_eq!(e["type"], "item");
    assert_eq!(e["title"], "Item:lb:Q1");
    assert_eq!(e["ns"], 120);
    assert!(e["labels"]["en"]["value"].is_string());
    // Statements and values are in the source's form too.
    let claims = e["claims"].as_object().unwrap();
    assert!(claims.keys().all(|p| p.starts_with("lb:P")), "{claims:?}");
    let v = c
        .get("action=wbgetentities&ids=lb:Q999999&props=info")
        .await;
    assert!(v["entities"]["lb:Q999999"]["missing"].is_string(), "{v}");
    let v = c.get("action=wbgetentities&ids=lb:X1").await;
    assert_eq!(v["error"]["code"], "invalid-entity-id", "{v}");
    let v = c.get("action=wbgetentities&ids=nosuch:Q1").await;
    assert_eq!(v["error"]["code"], "invalid-entity-id", "{v}");
    let v = c
        .get("action=wbsearchentities&search=Librarybase&language=en&limit=3")
        .await;
    let hit = v["search"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|r| r["id"].as_str().is_some_and(|s| s.starts_with("lb:")))
        })
        .cloned();
    assert!(hit.is_some(), "the source's entities are searchable: {v}");
    let (status, p) = c
        .raw("/w/rest.php/triplespace/v0/entity/lb:Q1/provenance")
        .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["minted_by"]["kind"], "source", "{p}");
    assert_eq!(p["minted_by"]["upstream_id"], "Q1");
    assert_eq!(p["dominant"], "source/lb");
    let (status, _) = c
        .raw("/w/rest.php/triplespace/v0/entity/lb:Q999999/provenance")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // `registry check` reads the tenant's sources (0078 §9): `lb` names no registry
    // provider's graph, so there is nothing to report; the check changes nothing.
    triplespace_cli::registry::run(triplespace_cli::registry::RegistryCommand::Check(
        triplespace_cli::registry::Check {
            database: database.clone(),
            tenant: Some("reader".into()),
        },
    ))
    .await
    .expect("registry check");
    let declared =
        triplespace_projections::entity_sources::declared(&connect_to(&database).await, "reader")
            .await
            .unwrap();
    assert!(
        triplespace_api_ingest::sources::findings(
            &declared[0],
            scatter_providers::Registry::default_registry()
        )
        .is_empty()
    );

    // The tenant's sources (0078 §10): `GET /entity-sources`, and the same list in
    // `siprop=triplespace`.
    let (status, listed) = c.raw("/w/rest.php/triplespace/v0/entity-sources").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let sources = listed["sources"].as_array().expect("a list");
    assert_eq!(sources.len(), 1, "{listed}");
    assert_eq!(sources[0]["name"], "lb");
    assert_eq!(sources[0]["label"], "Librarybase");
    assert!(
        sources[0]["number"].as_u64().is_some_and(|n| n >= 4096),
        "{listed}"
    );
    assert_eq!(
        sources[0]["types"][0]["iri"],
        "https://lb.example/entity/{upstream_id}"
    );
    assert_eq!(sources[0]["promoted_to"], Value::Null);
    assert_eq!(sources[0]["retired"], false);
    let site = c.get("action=query&meta=siteinfo&siprop=triplespace").await;
    assert_eq!(
        site["query"]["triplespace"]["entity_sources"], listed["sources"],
        "{site}"
    );

    // The source's mirror status (18 §3.2; 0092 A15): loaded, not yet followed.
    let mirror = "/w/rest.php/triplespace/v0/provider/lb/mirror";
    let (status, body) = c.raw(mirror).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "source");
    assert_eq!(body["followed_by"], "recentchanges");
    assert_eq!(body["status"], "not-followed");
    assert!(body["follow"].is_null() && body["gap"].is_null(), "{body}");
    // The read of `lb:Q999999` above found nothing and queued it (0070 A13).
    assert_eq!(
        body["queued"], 1,
        "the unheld read waits to be fetched: {body}"
    );
    assert_eq!(
        query(
            &database,
            "SELECT entity_id || ' ' || reason FROM ops.entity_fetch WHERE tenant = 'reader'"
        )
        .await
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>(),
        ["Q999999 read"]
    );
    // Per type, the setting the follower applies and the set's size (0070 §9, A11, A12):
    // a loaded source with no setting is followed whole.
    assert_eq!(body["types"]["item"]["setting"], "all", "{body}");
    assert!(
        body["types"]["item"]["size"].as_i64().unwrap() > 0,
        "{body}"
    );
    assert!(body["types"]["property"]["size"].is_i64(), "{body}");

    // Queuing by hand needs `ts-runjob` (0070 §9): the owner has it.
    let fetch = "/w/rest.php/triplespace/v0/provider/lb/mirror/fetch";
    let (status, body, _) = c
        .send(
            "POST",
            fetch,
            None,
            Some(("application/json", r#"{"ids": ["Q5"]}"#.into())),
        )
        .await;
    assert!(status.is_client_error(), "anonymous: {status} {body}");
    let (cookie, csrf) = c.owner_session().await;
    let post = |ids: Value| {
        (
            "application/json",
            serde_json::json!({"token": csrf, "ids": ids}).to_string(),
        )
    };
    let (status, body, _) = c
        .send(
            "POST",
            fetch,
            Some(&cookie),
            Some(post(serde_json::json!(["Q5", "lb:Q6", "Q5"]))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["queued"].as_u64(), body["asked"].as_u64()),
        (Some(2), Some(3))
    );
    let (status, body, _) = c
        .send(
            "POST",
            fetch,
            Some(&cookie),
            Some(post(serde_json::json!(["WDQ5"]))),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "ts-not-this-provider", "{body}");
    let (_, body) = c.raw(mirror).await;
    assert_eq!(body["queued"], 3, "{body}");
    connect_to(&database)
        .await
        .execute("DELETE FROM ops.entity_fetch", &[])
        .await
        .unwrap();
    assert!(body["load"]["loaded_to"].is_string(), "{body}");
    assert_eq!(body["load"]["handed_over"], false);
    // A gap the follower found is reported until a position is saved or a load records a
    // new end.
    let pg = connect_to(&database).await;
    triplespace_api_ingest::follow::record_gap(
        &pg,
        TENANT,
        "source",
        "lb",
        1_700_000_000,
        1_790_000_000,
        1_795_000_000,
    )
    .await
    .unwrap();
    let (_, body) = c.raw(mirror).await;
    assert_eq!(body["status"], "follow-gap", "{body}");
    assert_eq!(body["gap"]["position"], "2023-11-14T22:13:20Z", "{body}");
    triplespace_api_ingest::follow::record_load(&pg, TENANT, "source", "lb", 1_900_000_000)
        .await
        .unwrap();
    let (_, body) = c.raw(mirror).await;
    assert_eq!(
        body["status"], "not-followed",
        "a new load clears the gap: {body}"
    );
    // 0092 A17: what the wiki said when it last refused for lag is reported with the
    // position, as the follower saved it.
    pg.execute(
        "UPDATE ops.repo_cursor SET rc_time = now(), upstream_lag = $1
         WHERE tenant = $2 AND kind = 'source' AND name = 'lb'",
        &[
            &serde_json::json!({"type": "wikibase-queryservice", "seconds": 40848, "reading": true}),
            &TENANT,
        ],
    )
    .await
    .unwrap();
    let (_, body) = c.raw(mirror).await;
    assert_eq!(body["status"], "following", "{body}");
    assert_eq!(
        body["follow"]["upstream_lag"]["type"], "wikibase-queryservice",
        "{body}"
    );
    // A registry provider by its code, followed by the instance; anything else is not
    // found.
    let (status, body) = c.raw("/w/rest.php/triplespace/v0/provider/WD/mirror").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["kind"].as_str(), body["slug"].as_str()),
        (Some("provider"), Some("wikidata"))
    );
    assert_eq!(body["status"], "not-followed");
    for nosuch in ["ZZ", "nosuch"] {
        let (status, body) = c
            .raw(&format!(
                "/w/rest.php/triplespace/v0/provider/{nosuch}/mirror"
            ))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{nosuch}: {body}");
        assert_eq!(body["code"], "provider-not-found", "{body}");
    }

    let local = clusters(&c, &l0).await;
    a_restricted_member_leaves_its_cluster(&c, &local).await;
    a_loaded_record_follows_its_entity(&c, &database).await;
    a_compacted_source_is_exported_whole(&database, &dir).await;
    policy_records(&database, &dir).await;
    standalone_worker(&database).await;

    // 4. What the first record fixed stays fixed (05 §6.4).
    let add = |name: &str, iri: &str| source::Add {
        which: source::Which {
            at: at(),
            name: name.into(),
            reason: String::new(),
        },
        label: "Librarybase".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: iri.into(),
        api: Some("https://librarybase.org/w/api.php".into()),
        entity_data: None,
        revision_ids: true,
        licence: Some("CC0-1.0".into()),
        namespace: None,
        namespace_aliases: vec![],
    };
    let moved = source::run(source::SourceCommand::Add(add(
        "lb",
        "https://elsewhere.example/entity/{upstream_id}",
    )))
    .await;
    assert!(
        moved
            .as_ref()
            .is_err_and(|e| e.to_string().contains("ts-source-binding")),
        "{moved:?}"
    );

    // 5. Retired, the record stays: its IDs still resolve, it loads nothing, and its number
    //    is not given to another source.
    source::run(source::SourceCommand::Retire(source::Which {
        at: at(),
        name: "lb".into(),
        reason: "the test".into(),
    }))
    .await
    .expect("retire");
    let retired = query(
        &database,
        "SELECT config->>'number', config->>'retired' FROM view.registry WHERE tenant = 'reader' AND kind = 'entity-source' AND code = 'lb'",
    )
    .await;
    assert_eq!(
        (
            retired[0].get::<_, String>(0),
            retired[0].get::<_, String>(1)
        ),
        ("4096".to_string(), "true".to_string())
    );
    let v = c.get("action=wbgetentities&ids=lb:Q1&props=info").await;
    assert_eq!(v["entities"]["lb:Q1"]["id"], "lb:Q1", "{v}");
    let again = source::run(source::SourceCommand::Retire(source::Which {
        at: at(),
        name: "lb".into(),
        reason: String::new(),
    }))
    .await;
    assert!(again.is_err(), "retired twice");
    let load = sync::run(sync::Sync {
        job_id: None,
        database: database.clone(),
        provider: None,
        tenant: Some(TENANT.into()),
        source: Some("lb".into()),
        dump: Some(fixture()),
        version: Some("sample".into()),
        snapshot: false,
        threshold: 100,
        batch: 50,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: Some(owner_key(&database).await),
    })
    .await;
    assert!(
        load.as_ref()
            .is_err_and(|e| e.to_string().contains("retired")),
        "{load:?}"
    );
    source::run(source::SourceCommand::Add(add(
        "other",
        "https://other.example/entity/{upstream_id}",
    )))
    .await
    .expect("another source");
    let number = |name: &'static str| {
        let database = database.clone();
        async move {
            query(
                &database,
                &format!("SELECT config->>'number' FROM view.registry WHERE tenant = 'reader' AND kind = 'entity-source' AND code = '{name}'"),
            )
            .await[0]
                .get::<_, String>(0)
        }
    };
    assert_eq!(number("other").await, "4097", "4096 stays lb's");

    // 6. Declared again, the retired source is current under its own number.
    source::run(source::SourceCommand::Add(add(
        "lb",
        "https://lb.example/entity/{upstream_id}",
    )))
    .await
    .expect("lb again");
    assert_eq!(number("lb").await, "4096");
    assert!(
        query(
            &database,
            "SELECT config->'retired' FROM view.registry WHERE tenant = 'reader' AND kind = 'entity-source' AND code = 'lb'",
        )
        .await[0]
            .get::<_, Option<serde_json::Value>>(0)
            .is_none()
    );
}

/// Percent-encodes a form value.
fn enc(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// A local item minted as the same as a source's entity (04 §4.4, §4.9, §4.12; 0004
/// A25–A27): each reads as the cluster's fused body under its own ID, the source's with
/// `canonical` naming the local item, and a search finds the cluster once. L0 held the
/// source's entity as in no cluster, and drops that when the cluster is written (0014
/// §2, A38).
async fn clusters(c: &Client, l0: &triplespace_api_action::l0::L0) -> String {
    let source = c
        .get("action=wbgetentities&ids=lb:Q1&props=labels|claims")
        .await;
    l0.settle().await;
    let held = l0.counts();
    assert!(
        held["membership"] > 0 && held["canonical"] > 0,
        "L0 holds what the read asked of clusters: {held:?}"
    );
    let label = source["entities"]["lb:Q1"]["labels"]["en"]["value"]
        .as_str()
        .expect("lb:Q1 has an English label")
        .to_string();
    let (cookie, csrf) = c.owner_session().await;
    let data = serde_json::json!({"labels": {"en": {"language": "en", "value": "Clustered"}}});
    let (_, made, _) = c
        .send(
            "POST",
            "/w/api.php",
            Some(&cookie),
            Some((
                "application/x-www-form-urlencoded",
                format!(
                    "action=wbeditentity&new=item&data={}&ts-sameas=lb:Q1&token={}&format=json&formatversion=2",
                    enc(&data.to_string()),
                    enc(&csrf)
                ),
            )),
        )
        .await;
    let local = made["entity"]["id"].as_str().expect("minted").to_string();

    // The source's entity: the local label first, `canonical` naming the local item. The
    // cluster's notification reaches L0 a moment after the commit.
    let mut v = serde_json::Value::Null;
    for _ in 0..100 {
        v = c.get("action=wbgetentities&ids=lb:Q1").await;
        if v["entities"]["lb:Q1"]["canonical"] == local.as_str() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let e = &v["entities"]["lb:Q1"];
    assert_eq!(e["canonical"], local.as_str(), "{e}");
    assert_eq!(e["labels"]["en"]["value"], "Clustered");
    // The local item: the source's statements, under its own ID.
    let v = c.get(&format!("action=wbgetentities&ids={local}")).await;
    let e = &v["entities"][local.as_str()];
    assert!(e.get("canonical").is_none(), "{e}");
    let guids: Vec<&str> = e["claims"]
        .as_object()
        .expect("the source's claims")
        .values()
        .flat_map(|g| g.as_array().into_iter().flatten())
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(!guids.is_empty(), "{e}");
    assert!(
        guids.iter().all(|g| g.starts_with(&format!("{local}$"))),
        "{guids:?}"
    );
    // A search finds the cluster once, as its canonical member.
    let v = c
        .get(&format!(
            "action=wbsearchentities&search={}&language=en&limit=50",
            enc(&label)
        ))
        .await;
    let ids: Vec<&str> = v["search"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .filter(|id| *id == "lb:Q1" || *id == local)
        .collect();
    assert_eq!(ids, [local.as_str()], "{v}");
    // Asked for in the source's form, the hit is named as the source names it (04 §4.12).
    let v = c
        .get(&format!(
            "action=wbsearchentities&search={}&language=en&limit=50&prefer=lb",
            enc(&label)
        ))
        .await;
    let ids: Vec<&str> = v["search"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .filter(|id| *id == "lb:Q1" || *id == local)
        .collect();
    assert_eq!(ids, ["lb:Q1"], "{v}");
    // The page bundle the site reads says so too.
    let (status, bundle) = c
        .raw("/w/rest.php/triplespace/v0/entity/lb:Q1/page?prefer=local")
        .await;
    assert_eq!(status, StatusCode::OK, "{bundle}");
    assert_eq!(bundle["entity"]["canonical"], local.as_str());
    cluster_pages(c, &local).await;
    cluster_history(c, &local).await;
    local
}

/// The RDF of either member of [`clusters`]' cluster is the cluster's, under the ID asked
/// for (04 §4.9), in every serialization, and so is its page on the site.
async fn cluster_pages(c: &Client, local: &str) {
    let site = Client {
        router: triplespace_ui::router(triplespace_client::Client::new(
            triplespace_client::ServiceTransport::new(c.router.clone()),
        )),
    };
    let mut wrong = Vec::new();
    for id in ["lb:Q1", local] {
        for (client, path) in [
            (c, format!("/wiki/Special:EntityData/{id}.json")),
            (c, format!("/wiki/Special:EntityData/{id}.ttl")),
            (c, format!("/wiki/Special:EntityData/{id}.nt")),
            (&site, format!("/wiki/Item:{id}")),
        ] {
            let (status, body) = client.text(&path).await;
            if status != StatusCode::OK || !body.contains("Clustered") {
                wrong.push(format!(
                    "{path}: {status}: {}",
                    body.chars().take(300).collect::<String>()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// 09 §9.7; 0118 A7 (the audit's R13 and R21): a cluster's public form leaves out a member
/// some readers may not read. While `local` is confidential it is in no cluster: the
/// source's entity is itself again, with none of the local item's terms and no
/// `canonical`, in the Action API, the page bundle and `/labels`; a search finds the
/// source's entity and not the local one; and its group reads the local item as itself.
/// Retiring the restriction puts the cluster back.
#[allow(clippy::too_many_lines)]
async fn a_restricted_member_leaves_its_cluster(c: &Client, local: &str) {
    let (cookie, csrf) = c.owner_session().await;
    // A label only the local item has, which `/labels` takes for the source's entity from
    // its cluster.
    let (_, set, _) = c
        .send(
            "POST",
            "/w/api.php",
            Some(&cookie),
            Some((
                "application/x-www-form-urlencoded",
                format!(
                    "action=wbsetlabel&id={local}&language=gd&value=Cruinnichte&token={}&format=json&formatversion=2",
                    enc(&csrf)
                ),
            )),
        )
        .await;
    assert!(set.get("error").is_none(), "{set}");
    let labels = "/w/rest.php/triplespace/v0/labels?ids=lb:Q1&language=gd";
    let (_, before) = c.raw(labels).await;
    assert_eq!(
        before["labels"]["lb:Q1"]["value"], "Cruinnichte",
        "the cluster's label: {before}"
    );
    let (status, body, _) = c
        .send(
            "PUT",
            &format!("/w/rest.php/triplespace/v0/acl/entity/{local}"),
            Some(&cookie),
            Some((
                "application/json",
                serde_json::json!({"restrictions": {"read": {"group": "owner"}}, "token": csrf})
                    .to_string(),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The cluster's notification reaches L0 a moment after the commit.
    let mut v = serde_json::Value::Null;
    for _ in 0..100 {
        v = c.get("action=wbgetentities&ids=lb:Q1").await;
        if v["entities"]["lb:Q1"].get("canonical").is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let e = &v["entities"]["lb:Q1"];
    assert!(e.get("canonical").is_none(), "{e}");
    let own = e["labels"]["en"]["value"].as_str().expect("its own label");
    assert_ne!(own, "Clustered", "{e}");
    assert!(e["labels"].get("gd").is_none(), "{e}");
    let (status, bundle) = c
        .raw("/w/rest.php/triplespace/v0/entity/lb:Q1/page?prefer=local")
        .await;
    assert_eq!(status, StatusCode::OK, "{bundle}");
    assert!(bundle["entity"].get("canonical").is_none(), "{bundle}");
    assert!(!bundle.to_string().contains("Clustered"), "{bundle}");
    let (_, after) = c.raw(labels).await;
    assert!(after["labels"].get("lb:Q1").is_none(), "{after}");
    // The local item is not there for a reader outside its group, and a search finds the
    // source's entity under its own ID.
    let v = c.get(&format!("action=wbgetentities&ids={local}")).await;
    assert!(v["entities"][local].get("missing").is_some(), "{v}");
    let v = c
        .get(&format!(
            "action=wbsearchentities&search={}&language=en&limit=50",
            enc(own)
        ))
        .await;
    let ids: Vec<&str> = v["search"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .filter(|id| *id == "lb:Q1" || *id == local)
        .collect();
    assert_eq!(ids, ["lb:Q1"], "{v}");
    // It is still an item: the local state the link made for it does not say what it is.
    let v = c.get("action=wbgetentities&ids=lb:Q1&props=info").await;
    assert_eq!(v["entities"]["lb:Q1"]["type"], "item", "{v}");
    // Its group reads it as itself: its own label, and none of the source's statements.
    let (_, v, _) = c
        .send(
            "GET",
            &format!("/w/api.php?action=wbgetentities&ids={local}&format=json&formatversion=2"),
            Some(&cookie),
            None,
        )
        .await;
    let e = &v["entities"][local];
    assert_eq!(e["labels"]["en"]["value"], "Clustered", "{v}");
    assert!(
        e["claims"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "{e}"
    );

    // Retired, the restriction lets the member back into its cluster.
    let (status, body, _) = c
        .send(
            "DELETE",
            &format!("/w/rest.php/triplespace/v0/acl/entity/{local}"),
            Some(&cookie),
            Some((
                "application/json",
                serde_json::json!({"token": csrf}).to_string(),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut v = serde_json::Value::Null;
    for _ in 0..100 {
        v = c.get("action=wbgetentities&ids=lb:Q1").await;
        if v["entities"]["lb:Q1"]["canonical"] == local {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let e = &v["entities"]["lb:Q1"];
    assert_eq!(e["canonical"], local, "{e}");
    assert_eq!(e["labels"]["en"]["value"], "Clustered", "{e}");

    // A confidential set does the same to its member, and taking the member out of the
    // set undoes it.
    let json = |v: serde_json::Value| Some(("application/json", v.to_string()));
    let (status, body, _) = c
        .send(
            "POST",
            "/w/rest.php/triplespace/v0/acl/set",
            Some(&cookie),
            json(serde_json::json!({
                "name": "Kept back",
                "restrictions": {"read": {"group": "owner"}},
                "members": [{"kind": "entity", "id": local}],
                "token": csrf,
            })),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let set = body["id"].as_u64().expect("the set's ID");
    let canonical_of = async |want: Option<&str>| {
        let mut v = serde_json::Value::Null;
        for _ in 0..100 {
            v = c.get("action=wbgetentities&ids=lb:Q1").await;
            if v["entities"]["lb:Q1"]
                .get("canonical")
                .and_then(|c| c.as_str())
                == want
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        v["entities"]["lb:Q1"].clone()
    };
    let e = canonical_of(None).await;
    assert!(e.get("canonical").is_none(), "{e}");
    assert_ne!(e["labels"]["en"]["value"], "Clustered", "{e}");
    let (status, body, _) = c
        .send(
            "DELETE",
            &format!("/w/rest.php/triplespace/v0/acl/set/{set}/members/entity/{local}"),
            Some(&cookie),
            json(serde_json::json!({"token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let e = canonical_of(Some(local)).await;
    assert_eq!(e["canonical"], local, "{e}");
    assert_eq!(e["labels"]["en"]["value"], "Clustered", "{e}");
}

/// A record a load wrote has no activity row (03 §4.6) and is withheld with its entity all
/// the same (`docs/audits/access-control-2026-12-08.md` R19; 09 §5.3; 17 §1.1): while the
/// entity is under a confidential restriction, `GET /record` gives an outsider the leaf
/// alone, as it does for a record with a row, and the group the record; and an export
/// bundle, which asks about every record of the partition at once, holds the leaf alone.
async fn a_loaded_record_follows_its_entity(c: &Client, database: &str) {
    let rows = query(
        database,
        "SELECT s.entity_id, p.partition, s.\"offset\" FROM view.entity_source s
         JOIN view.partition p ON p.tenant = s.tenant AND p.name = s.graph
         WHERE s.tenant = 'reader' AND s.graph = 'source/lb' AND s.entity_id LIKE 'lb:Q%'
           AND s.entity_id <> 'lb:Q1'
           AND NOT EXISTS (SELECT 1 FROM view.activity a
                           WHERE a.partition = p.partition AND a.\"offset\" = s.\"offset\")
         ORDER BY s.entity_id LIMIT 1",
    )
    .await;
    let row = rows.first().expect("a loaded record with no activity row");
    let id: String = row.get(0);
    let partition = scatter_log_postgres::ids::partition_from_db(row.get(1));
    let offset: i64 = row.get(2);
    let record = format!("/w/rest.php/triplespace/v0/record/{partition}/{offset}");
    let acl = format!("/w/rest.php/triplespace/v0/acl/entity/{id}");
    let json = |v: serde_json::Value| Some(("application/json", v.to_string()));

    let (status, open) = c.raw(&record).await;
    assert_eq!(status, StatusCode::OK, "{open}");
    assert!(open["record"].is_string(), "published whole: {open}");
    assert_eq!(open["header"]["key"], id.as_str(), "{open}");

    let (cookie, csrf) = c.owner_session().await;
    let (status, body, _) = c
        .send(
            "PUT",
            &acl,
            Some(&cookie),
            json(serde_json::json!({"restrictions": {"read": {"group": "owner"}}, "token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, hidden) = c.raw(&record).await;
    assert_eq!(status, StatusCode::OK, "{hidden}");
    assert!(hidden["leaf"].is_string(), "the leaf stays: {hidden}");
    assert_eq!(hidden["record"], Value::Null, "{hidden}");
    assert_eq!(hidden["header"], Value::Null, "{hidden}");
    assert_eq!(hidden["parts"], Value::Null, "{hidden}");
    let (status, theirs, _) = c.send("GET", &record, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert!(theirs["record"].is_string(), "the group reads it: {theirs}");

    let bundle = std::env::temp_dir().join(format!("tssources-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&bundle);
    triplespace_cli::log_bundle::export(&triplespace_cli::log_bundle::Export {
        database: database.to_string(),
        scope: triplespace_cli::log_bundle::Scope::Export,
        tenant: Some(TENANT.into()),
        out: bundle.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let opened = scatter_integrity::bundle::Bundle::open(&bundle).unwrap();
    for r in &opened
        .verify(scatter_integrity::verify::Level::Bodies, None, None)
        .await
    {
        assert!(r.is_clean(), "{:?}", r.problems);
    }
    let withheld = &opened.withheld()[&partition];
    assert_eq!(
        withheld.get(&u64::try_from(offset).unwrap()),
        Some(&None),
        "the restricted entity's loaded record is a leaf alone"
    );
    assert_eq!(withheld.len(), 1, "and no other record of the load");
    let _ = std::fs::remove_dir_all(&bundle);

    let (status, body, _) = c
        .send(
            "DELETE",
            &acl,
            Some(&cookie),
            json(serde_json::json!({"token": csrf})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, again) = c.raw(&record).await;
    assert!(again["record"].is_string(), "published again: {again}");
}

/// 01 §6, §8.3 (0006 A82): an entity gone upstream leaves its key's newest record and, for
/// its revision ID, one that compaction empties, with no `erase` record. The tenant's own
/// `config` says in its signed `graph:` record that the source keeps the latest state, so
/// `verify` takes the tenant's export, whose manifest states no policy, for whole.
async fn a_compacted_source_is_exported_whole(database: &str, dir: &std::path::Path) {
    use std::io::Read as _;
    let mut xml = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(fixture()).unwrap())
        .read_to_string(&mut xml)
        .unwrap();
    let title = xml.find("<title>Item:Q246966</title>").unwrap();
    let from = xml[..title].rfind("<page>").unwrap();
    let to = title + xml[title..].find("</page>").unwrap() + "</page>".len();
    xml.replace_range(from..to, "");
    let dump = dir.join("without.xml");
    std::fs::write(&dump, xml).unwrap();
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: None,
        tenant: Some(TENANT.into()),
        source: Some("lb".into()),
        dump: Some(dump),
        version: Some("without".into()),
        snapshot: true,
        threshold: 100,
        batch: 50,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: Some(owner_key(database).await),
    })
    .await
    .expect("a snapshot without one entity");

    let client = triplespace_cli::common::connect(database).await.unwrap();
    let source = scatter_log_postgres::registry::find(&client, Some(TENANT), "source/lb")
        .await
        .unwrap()
        .expect("the source's partition");
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, _) = triplespace_cli::common::store(database, &farm).unwrap();
    let size = source.next_offset;
    scatter_ingest::compact::compact(&store, source.partition, 0, size, size, |_, _| {})
        .await
        .unwrap();

    let export = dir.join("compacted");
    triplespace_cli::log_bundle::export(&triplespace_cli::log_bundle::Export {
        database: database.to_string(),
        scope: triplespace_cli::log_bundle::Scope::Export,
        tenant: Some(TENANT.into()),
        out: export.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = triplespace_cli::log_bundle::verify(&triplespace_cli::log_bundle::Verify {
        bundle: export,
        level: triplespace_cli::log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    for (p, r) in &reports {
        assert!(p.registry.is_none(), "an export states no registry row");
        assert!(r.is_clean(), "{}: {:?}", p.origin, r.problems);
        let ours = p.partition == source.partition;
        assert_eq!((r.claims, r.unjudged), (u64::from(ours), 0), "{}", p.origin);
    }
}

/// The history of a member of the cluster `local` and `lb:Q1` are in.
async fn cluster_history(c: &Client, local: &str) {
    // 16 §4.2; 19 §3.3 (0020 A22): a member's history lists the records keyed to any
    // member of its cluster, each row's target naming the member it is keyed to. The
    // source's entity came from a load, which is a job row and no row of its own, so
    // the edits its history shows are the local item's.
    for id in [local, "lb:Q1"] {
        let (status, history) = c
            .raw(&format!("/w/rest.php/triplespace/v0/entity/{id}/history"))
            .await;
        assert_eq!(status, StatusCode::OK, "{history}");
        assert_eq!(
            history["set"],
            serde_json::json!({"kind": "entity", "id": id})
        );
        let keyed: std::collections::BTreeSet<&str> = history["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "edit")
            .filter_map(|r| r["target"]["id"].as_str())
            .collect();
        assert_eq!(
            keyed,
            [local].into_iter().collect(),
            "the history of {id}: {history}"
        );
    }
    // The one-target feed stays one target's: the source's entity has no edit of its own.
    let (_, one) = c
        .raw("/w/rest.php/triplespace/v0/activity?target=entity:lb:Q1&kind=edit")
        .await;
    assert_eq!(one["rows"], serde_json::json!([]), "{one}");
    // The one-target feed stays one target's.
    let (_, one) = c
        .raw(&format!(
            "/w/rest.php/triplespace/v0/activity?target=entity:{local}"
        ))
        .await;
    assert!(
        one["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["target"]["id"] == local),
        "{one}"
    );
    // An edit to the source's entity itself (0078 §2, §3): its key is its ID, read from
    // the tenant's table of names, so it is written to `local` with no keyed surrogate;
    // then each member's history lists the records keyed to either.
    let (cookie, csrf) = c.owner_session().await;
    let (_, edited, _) = c
        .send(
            "POST",
            "/w/api.php",
            Some(&cookie),
            Some((
                "application/x-www-form-urlencoded",
                format!(
                    "action=wbsetdescription&id=lb:Q1&language=en&value=described+here&token={}&format=json&formatversion=2",
                    enc(&csrf)
                ),
            )),
        )
        .await;
    assert_eq!(edited["success"], 1, "{edited}");
    for id in [local, "lb:Q1"] {
        let (_, history) = c
            .raw(&format!("/w/rest.php/triplespace/v0/entity/{id}/history"))
            .await;
        let keyed: std::collections::BTreeSet<&str> = history["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "edit")
            .filter_map(|r| r["target"]["id"].as_str())
            .collect();
        assert_eq!(
            keyed,
            [local, "lb:Q1"].into_iter().collect(),
            "the history of {id}: {history}"
        );
    }
}

/// The tenant's `reconcile:default` record (04 §4.10; 0004 §9, A29): it may order and link
/// its own sources and decline inferred links; what is the instance's to set is refused
/// with `ts-instance-policy`, and nothing is written.
async fn policy_records(database: &str, dir: &std::path::Path) {
    let set = |name: &str, record: serde_json::Value| {
        let file = dir.join(name);
        std::fs::write(&file, record.to_string()).unwrap();
        reconcile::run(reconcile::ReconcileCommand::Set(reconcile::Set {
            at: reconcile::At {
                key_file: dir.join("triplespace.key"),
                database: database.to_string(),
                tenant: Some(TENANT.into()),
            },
            file,
            reason: "the test".into(),
        }))
    };
    for refused in [
        serde_json::json!({"order": ["WD"]}),
        serde_json::json!({"infer": ["WDP356"]}),
        serde_json::json!({"links": {"WD": [{"property": "P10283", "target": "OA"}]}}),
    ] {
        let e = set("refused.json", refused).await.expect_err("refused");
        assert!(e.to_string().contains("ts-instance-policy"), "{e}");
    }
    let stored = "SELECT config FROM view.registry WHERE tenant <> '' AND kind = 'reconcile'";
    assert!(query(database, stored).await.is_empty());
    set(
        "own.json",
        serde_json::json!({"infer": false, "order": ["lb"],
            "links": {"lb": [{"property": "P1", "target": "WD"}]}}),
    )
    .await
    .expect("a tenant configures its own sources");
    let rows = query(database, stored).await;
    let config: Value = rows[0].get(0);
    assert_eq!(config["kind"], "reconcile");
    assert_eq!(config["infer"], false);
    assert_eq!(config["order"][0], "lb");
}

/// `triplespace worker run --until-idle` (03 §6.1; 0083 A8): the standalone worker applies
/// what every queue holds and stops, and `worker status` reads the queues.
async fn standalone_worker(database: &str) {
    let at = || worker::At {
        database: database.to_string(),
    };
    worker::run(worker::WorkerCommand::Run(worker::Run {
        at: at(),
        workers: 2,
        until_idle: true,
        idle_ms: 10,
    }))
    .await
    .expect("the worker runs until idle");
    let waiting = query(
        database,
        "SELECT count(*) FROM ops.projection_work WHERE attempts < 5",
    )
    .await;
    assert_eq!(waiting[0].get::<_, i64>(0), 0);
    worker::run(worker::WorkerCommand::Status(at()))
        .await
        .expect("status");

    // An item another process's worker holds (a server's: it has the tenant's lock, and
    // the item stays queued until it commits) is not an empty queue: `--until-idle` waits
    // for it rather than stopping on a pass that applied nothing, or whoever drains the
    // queue before reading would read what was not yet composed.
    let mut other = connect_to(database).await;
    let held = other.transaction().await.unwrap();
    held.execute(
        "SELECT pg_advisory_xact_lock(hashtext('entity'), hashtext('held'))",
        &[],
    )
    .await
    .unwrap();
    query(
        database,
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key)
         VALUES ('entity', 'held', 0, 0, 'Q1')",
    )
    .await;
    let run = tokio::spawn(worker::run(worker::WorkerCommand::Run(worker::Run {
        at: at(),
        workers: 2,
        until_idle: true,
        idle_ms: 10,
    })));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !run.is_finished(),
        "the worker stopped while another process held an item"
    );
    // The other process applies it and commits.
    held.execute(
        "DELETE FROM ops.projection_work WHERE projection = 'entity' AND tenant = 'held'",
        &[],
    )
    .await
    .unwrap();
    held.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("the worker stops once the other process has committed")
        .unwrap()
        .expect("the worker runs until idle");
}
