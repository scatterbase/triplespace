//! Rotating the instance key (01 §4.3; 08 §2.2, §8.6; 0006 A54): `triplespace key rotate`
//! extends the instance's chain and every tenant's, a checkpoint signed before it still
//! verifies, `triplespace checkpoint` signs only with the new key, and a bundle of the
//! whole instance verifies across the rotation.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_integrity::checkpoint::SignedCheckpoint;
use scatter_integrity::keys::KeyChain;
use scatter_log::record::Record;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{instance, key, log_bundle};

const DB: &str = "tskeyrotation_test";
const HOST: &str = "librarybase.org";
const TENANT: &str = "lbwiki";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database() -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(DB);
    let (client, connection) = admin_config()
        .unwrap()
        .connect(NoTls)
        .await
        .expect("connect");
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

/// `GET path` at the tenant's base: the status and the body's bytes.
async fn get(router: &Router, path: &str) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder()
        .uri(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let response = router.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

/// The key chain `/.well-known/tlog/keys` serves.
async fn served_chain(router: &Router) -> KeyChain {
    let (status, seq) = get(router, "/.well-known/tlog/keys").await;
    assert_eq!(status, StatusCode::OK);
    let mut records = Vec::new();
    let mut left = seq.as_slice();
    while !left.is_empty() {
        let (v, used) = scatter_log::cbor::decode_prefix(left).unwrap();
        records.push(Record::from_value(&v).unwrap());
        left = &left[used..];
    }
    KeyChain::from_records(&records).expect("the served chain verifies")
}

/// The tenant's latest `config` checkpoint, as served.
async fn config_checkpoint(router: &Router) -> SignedCheckpoint {
    let (status, note) = get(router, "/.well-known/tlog/config/checkpoint").await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&note));
    SignedCheckpoint::parse(&note).unwrap()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_instance_key_rotates() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tskeyrotation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let old_key = dir.join("old.key");
    let new_key = dir.join("new.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: old_key.clone(),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: Some("Library Base".into()),
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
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
    let router = router_with(app, triplespace_api_rest::routes());
    let checkpoint = |key_file: &std::path::Path| log_bundle::Checkpoint {
        database: database.clone(),
        key_file: key_file.to_path_buf(),
        tenant: None,
    };
    let rotate = |key_file: &std::path::Path, new_key_file: &std::path::Path| key::Rotate {
        database: database.clone(),
        key_file: key_file.to_path_buf(),
        new_key_file: new_key_file.to_path_buf(),
    };

    // Before: one key, and a checkpoint under it.
    assert!(
        log_bundle::checkpoint(&checkpoint(&old_key))
            .await
            .unwrap()
            .checkpoints
            > 0
    );
    let origin = format!("{HOST}/log/config");
    let before = config_checkpoint(&router).await;
    let chain = served_chain(&router).await;
    assert_eq!(chain.keys().len(), 1);

    // The rotation: the instance's chain and the tenant's both take the new key.
    let rotated = key::rotate(&rotate(&old_key, &new_key)).await.unwrap();
    assert_eq!(rotated.tenants, [TENANT.to_string()]);
    assert!(new_key.exists(), "the new key is written");
    let chain = served_chain(&router).await;
    assert_eq!(chain.keys().len(), 2, "the tenant's chain is extended");
    assert_eq!(chain.current().unwrap().entry.key_id, rotated.key_id);
    // A checkpoint signed before the rotation still verifies, under the old key.
    before.verify(&origin, &chain.verifiers(&origin)).unwrap();

    // The old key no longer signs or rotates; the new one does.
    let refused = log_bundle::checkpoint(&checkpoint(&old_key))
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("not the instance's current key"),
        "{refused:#}"
    );
    let again = key::rotate(&rotate(&old_key, &dir.join("third.key")))
        .await
        .unwrap_err();
    assert!(
        again.to_string().contains("not the instance's current key"),
        "{again:#}"
    );
    let exists = key::rotate(&rotate(&new_key, &old_key)).await.unwrap_err();
    assert!(exists.to_string().contains("exists"), "{exists:#}");
    assert!(
        log_bundle::checkpoint(&checkpoint(&new_key))
            .await
            .unwrap()
            .checkpoints
            > 0
    );
    let after = config_checkpoint(&router).await;
    assert!(after.checkpoint.size > before.checkpoint.size);
    after.verify(&origin, &chain.verifiers(&origin)).unwrap();

    // A bundle of the whole instance verifies across the rotation, every chain included.
    let bundle = dir.join("bundle");
    log_bundle::export(&log_bundle::Export {
        database: database.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = log_bundle::verify(&log_bundle::Verify {
        bundle,
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    for (p, r) in &reports {
        assert!(r.is_clean(), "{}: {:?}", p.origin, r.problems);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
