//! The keys of L1 beyond `e:`'s own test (03 §9.4, §12.1; 0119 §6, A8), on a mirrored
//! entity: its `e:` entry is the shared view's, kept once under the shared key for every
//! tenant with no row of its own; its labels in the languages `view.term` does not hold come through `t:`; its
//! provenance through `prov:`; the change view of the record that loaded it through `d:`;
//! a suggestion naming it through `sug:` (0119 A9). In each case what the key holds is
//! what is served. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL` and `TRIPLESPACE_TEST_VALKEY_URL`; vacuous without
//! either.

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cache::L1;
use triplespace_cache::settings::{Checked, DEFAULT_TIMEOUT};
use triplespace_cli::{instance, sync};

const DB: &str = "tsl1keys_test";
const HOST: &str = "keys.example";
const TENANT: &str = "keystest";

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

async fn direct(database: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(database, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// The provider's dump: one item, labelled in English and in Low German, which no
/// instance holds in `view.term` by default.
fn provider_dump() -> String {
    let item = json!({"type": "item", "id": "Q11",
        "labels": {"en": {"language": "en", "value": "Wikipedia"},
                   "nds": {"language": "nds", "value": "Wikipedia op Platt"}},
        "descriptions": {"en": {"language": "en", "value": "an encyclopedia"}},
        "aliases": {},
        "claims": {"P1": [{"mainsnak": {"snaktype": "value", "property": "P1", "datatype": "string",
            "datavalue": {"value": "wikipedia.org", "type": "string"}},
            "type": "statement", "rank": "normal", "id": "Q11$00000000-0000-0000-0000-0000000000B1"}]},
        "sitelinks": {}, "lastrevid": 56, "modified": "2026-10-01T00:00:00Z"});
    let property = json!({"type": "property", "id": "P1", "datatype": "string",
        "labels": {"en": {"language": "en", "value": "domain name"}},
        "descriptions": {}, "aliases": {}, "claims": {}, "lastrevid": 3,
        "modified": "2026-10-01T00:00:00Z"});
    format!("[\n{item},\n{property}\n]\n")
}

async fn get(router: &Router, path: &str) -> Value {
    let mut req = Request::get(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let r = router.clone().oneshot(req).await.unwrap();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The keys matching `pattern`.
async fn keys(l1: &L1, pattern: &str) -> Vec<triplespace_cache::Key> {
    l1.keys_matching(pattern).await.unwrap()
}

/// Changes the JSON kept under `key` with `f`.
async fn tamper(l1: &L1, key: &triplespace_cache::Key, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_slice(&l1.get(key).await.expect("kept")).unwrap();
    f(&mut v);
    assert!(
        l1.set(
            key,
            &serde_json::to_vec(&v).unwrap(),
            Duration::from_mins(1)
        )
        .await
    );
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_mirrored_entity_is_kept_once_and_its_terms_and_provenance_beside_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_VALKEY_URL") else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tsl1keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["internetdomains".into()],
        adopt: None,
        owner: Some(1),
        owner_name: "Keys".into(),
        owner_password_file: None,
    })
    .await
    .expect("instance create");
    let file = dir.join("internetdomains.json");
    std::fs::write(&file, provider_dump()).unwrap();
    sync::run(sync::Sync {
        job_id: None,
        database: database.clone(),
        provider: Some("internetdomains".into()),
        tenant: None,
        source: None,
        dump: Some(file),
        version: Some("20261001".into()),
        snapshot: false,
        threshold: 1000,
        batch: 200,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: None,
    })
    .await
    .expect("sync");

    let db = direct(&database).await;
    let id: String = db
        .query_one(
            "SELECT id FROM view.entity WHERE tenant = '' AND id LIKE 'domain:%' LIMIT 1",
            &[],
        )
        .await
        .expect("the mirrored item has a shared row")
        .get(0);
    let app = App::new(
        triplespace_db::scratch::pools(&database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    let l1 = L1::new(&Checked {
        url,
        password: None,
        ca: None,
        timeout: DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap();
    assert!(l1.probe().await, "the test Valkey answers");
    let epoch = triplespace_cache::epoch::read(&db).await.unwrap();
    l1.set_epoch(epoch);
    assert!(app.set_l1(l1.clone()));
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let escaped = triplespace_cache::key::escape(&id);

    // 03 §7, §9.4: the tenant has no row of its own, so the entity is the shared view's,
    // kept under the shared key, with no tenant and no tenant epoch.
    let read = format!("/w/api.php?action=wbgetentities&ids={id}&format=json");
    let first = get(&api, &read).await;
    assert_eq!(first["entities"][&id]["id"], id.as_str(), "{first}");
    let shared = keys(&l1, &format!("c{epoch}::e:{escaped}:*")).await;
    assert_eq!(shared.len(), 1, "{shared:?}");
    assert!(shared[0].contains(":-:"), "{shared:?}");
    assert!(
        keys(&l1, &format!("c{epoch}:{TENANT}:e:{escaped}:*"))
            .await
            .is_empty()
    );
    // What is served is what the shared key holds.
    tamper(&l1, &shared[0], |v| v["lastrevid"] = json!(777_001)).await;
    let served = get(&api, &read).await;
    assert_eq!(served["entities"][&id]["lastrevid"], 777_001, "{served}");

    // 03 §12.1: a label in a language `view.term` does not hold comes through `t:`, one
    // entry for each such language asked, under the shared key.
    let labels = format!("/w/rest.php/triplespace/v0/labels?ids={id}&language=nds|en");
    let got = get(&api, &labels).await;
    assert_eq!(got["labels"][&id]["value"], "Wikipedia op Platt", "{got}");
    let t = keys(&l1, &format!("c{epoch}::t:nds:{escaped}:*")).await;
    assert_eq!(t.len(), 1, "{t:?}");
    tamper(&l1, &t[0], |v| v["label"] = json!("Kept in L1")).await;
    let got = get(&api, &labels).await;
    assert_eq!(got["labels"][&id]["value"], "Kept in L1", "{got}");

    // 03 §12.1: the provenance response through `prov:`, the tenant's.
    let prov = format!("/w/rest.php/triplespace/v0/entity/{id}/provenance");
    let body = get(&api, &prov).await;
    assert_eq!(body["id"], id.as_str(), "{body}");
    let p = keys(&l1, &format!("c{epoch}:{TENANT}:prov:{escaped}:*")).await;
    assert_eq!(p.len(), 1, "{p:?}");
    tamper(&l1, &p[0], |v| v["kept"] = json!(true)).await;
    assert_eq!(get(&api, &prov).await["kept"], true);

    // 03 §12.1: the change view of the load's record through `d:`, the tenant's, keyed by
    // the record (0119 A9).
    let row = db
        .query_one(
            "SELECT p.partition, s.\"offset\" FROM view.entity_source s
             JOIN view.partition p ON p.tenant = s.tenant AND p.name = s.graph
             WHERE s.entity_id = $1 AND s.graph = 'mirror/internetdomains'",
            &[&id],
        )
        .await
        .unwrap();
    let (partition, offset): (i64, i64) = (row.get(0), row.get(1));
    let partition = scatter_log_postgres::ids::partition_from_db(partition);
    let change = format!("/w/rest.php/triplespace/v0/entity/{id}/changes/{partition}/{offset}");
    let body = get(&api, &change).await;
    assert_eq!(body["entity"], id.as_str(), "{body}");
    let d = keys(&l1, &format!("c{epoch}:{TENANT}:d:{partition}:{offset}:*")).await;
    assert_eq!(d.len(), 1, "{d:?}");
    tamper(&l1, &d[0], |v| v["kept"] = json!(true)).await;
    assert_eq!(get(&api, &change).await["kept"], true);

    // 03 §12.1: a suggestion list through `sug:`, keyed by the reader's index, here the
    // public form's (0119 A9).
    let suggest = "/w/rest.php/triplespace/v0/suggest?q=Wikiped&language=en";
    let body = get(&api, suggest).await;
    assert_eq!(body["q"], "Wikiped", "{body}");
    let sug = keys(&l1, &format!("c{epoch}:{TENANT}:sug:*")).await;
    assert_eq!(sug.len(), 1, "{sug:?}");
    assert!(sug[0].contains(":-"), "{sug:?}");
    tamper(&l1, &sug[0], |v| v["body"]["kept"] = json!(true)).await;
    assert_eq!(get(&api, suggest).await["kept"], true);

    // 03 §9.6 step 2: a purge of the entity's tag deletes its keys of every family,
    // shared or the tenant's.
    triplespace_api_action::l1_purge::pass(app.pool(), &l1)
        .await
        .unwrap();
    db.execute(
        "INSERT INTO ops.purge (tenant, tag, reason) VALUES ($1, $2, 'erase')",
        &[&TENANT, &format!("entity:{id}")],
    )
    .await
    .unwrap();
    while triplespace_api_action::l1_purge::pass(app.pool(), &l1)
        .await
        .unwrap()
        > 0
    {}
    for family in ["e", "t:*", "prov"] {
        assert!(
            keys(&l1, &format!("c{epoch}:*:{family}:{escaped}:*"))
                .await
                .is_empty(),
            "{family}"
        );
    }
    let fresh = get(&api, &read).await;
    assert_ne!(fresh["entities"][&id]["lastrevid"], 777_001, "{fresh}");
}
