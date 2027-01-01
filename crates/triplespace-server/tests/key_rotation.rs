//! Rotating the instance key (01 §4.3; 08 §2.2, §8.6; 0006 A54): `triplespace key rotate`
//! extends the instance's chain and every tenant's, a checkpoint signed before it still
//! verifies, `triplespace checkpoint` signs only with the new key, and a bundle of the
//! whole instance verifies across the rotation. Nothing breaks a chain (0006 A70): not two
//! rotations at once, not a provisioner that outlived one, not a tenant that is frozen
//! (08 §6.3; 0111 A4). A chain found short of a rotation is repaired (0006 A73):
//! `triplespace key repair`. And no signature is dated outside its key's time, whatever the
//! clocks of the machines that sign and rotate say (0013 A136).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_integrity::checkpoint::SignedCheckpoint;
use scatter_integrity::keys::KeyChain;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::record::Record;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{common, instance, key, log_bundle, provision, restore, tenant};

const DB: &str = "tskeyrotation_test";
const HOST: &str = "librarybase.org";
const TENANT: &str = "lbwiki";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(&format!("{DB}_{name}"));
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

/// An instance and its own directory, with its key at `old.key` there.
async fn fresh_instance(name: &str) -> (String, PathBuf, PathBuf) {
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("tskeyrotation-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let old_key = dir.join("old.key");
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
    (database, dir, old_key)
}

/// A provisioner holding the key of `key_file`, as `triplespace provision` holds it from
/// its start.
async fn provisioner(database: &str, key_file: &Path) -> provision::Provisioner {
    let db = common::connect(database).await.unwrap();
    provision::Provisioner {
        database: database.into(),
        accounts_database: database.into(),
        key: tenant::current_key(&db, key_file).await.unwrap(),
        auth_base: Some("https://auth.example".into()),
    }
}

/// Files a request for the owner's account.
async fn request(database: &str, ask: &provision::Ask) {
    let db = common::connect(database).await.unwrap();
    let owner = format!("{}:7", common::issuer_of(&db, TENANT).await.unwrap());
    provision::file(database, &owner, ask, None).await.unwrap();
}

/// A request for the tenant `slug`.
fn creation(slug: &str) -> provision::Ask {
    provision::Ask {
        slug: slug.into(),
        base: format!("https://{slug}.example"),
        name: Some(slug.into()),
        owner_name: "Owner".into(),
        ..Default::default()
    }
}

/// The arguments that rotate from `key_file` to `new_key_file`.
fn rotation(database: &str, key_file: &Path, new_key_file: &Path) -> key::Rotate {
    key::Rotate {
        database: database.into(),
        key_file: key_file.to_path_buf(),
        new_key_file: new_key_file.to_path_buf(),
    }
}

/// How many keys the chain of a `config` partition holds, the instance's for `None`.
async fn chain_length(database: &str, tenant: Option<&str>) -> usize {
    let db = common::connect(database).await.unwrap();
    let keys = triplespace_rdf::bundle::key_records(&db, tenant)
        .await
        .unwrap();
    KeyChain::from_records(&keys)
        .expect("the chain verifies")
        .keys()
        .len()
}

/// Rotates as releases before 0006 A70 could, with no look at any tenant's chain: the
/// `key:` record goes to the instance's `config`, and a copy to those of `tenants` alone.
async fn rotate_unchecked(database: &str, old: &Path, new: &Path, tenants: &[&str]) {
    let db = common::connect(database).await.unwrap();
    let mut partitions = vec![CONFIG_PARTITION];
    for slug in tenants {
        partitions.push(config_of(&db, slug).await);
    }
    rotate_in(database, old, new, &partitions, common::now()).await;
}

/// Appends a rotation dated `t` to each of `partitions`: the first cites the instance's
/// founding record, the others that first one. It is written as a restore writes a slot, so
/// that `t` may be before records the log holds, as in one from before 0013 A136.
async fn rotate_in(database: &str, old: &Path, new: &Path, partitions: &[u64], t: u64) {
    use scatter_integrity::attest::{Authority, instance_attestation};
    use scatter_log::body::Body;
    use scatter_log::cbor::Value;
    use scatter_log::registry::{KeyEntry, PAYLOAD_CONFIG};
    let db = common::connect(database).await.unwrap();
    let old = common::signing_key(old).unwrap();
    let new = if new.exists() {
        common::signing_key(new)
    } else {
        common::new_signing_key(new)
    }
    .unwrap();
    let operator = common::farm_of(&db).await.unwrap().operator().to_string();
    let entry = KeyEntry::ed25519(new.verifying_key().to_bytes());
    let mut authority = tenant::instance_founding(&db).await.unwrap();
    let mut own: Option<Authority> = None;
    for &partition in partitions {
        let (content, comment) = (entry.to_value(), Value::text("rotation"));
        let attestation =
            instance_attestation(&old, &operator, &authority, None, true, &content, &comment)
                .unwrap();
        let draft = scatter_log::store::Draft {
            appended_at: t,
            payload_type: PAYLOAD_CONFIG.into(),
            key: Some(entry.key()),
            revid: None,
            logid: None,
            page_id: None,
            body: Body::core(&content, &comment, &attestation).unwrap(),
        };
        db.batch_execute("BEGIN").await.unwrap();
        let size = scatter_log_postgres::log::size(&db, partition)
            .await
            .unwrap();
        let slot = scatter_log::store::Slot::Record(draft.seal(partition, size));
        let appended = scatter_log_postgres::log::append_slot(&db, partition, slot)
            .await
            .unwrap();
        db.batch_execute("COMMIT").await.unwrap();
        authority = *own.get_or_insert_with(|| tenant::authority_of(partition, &appended));
    }
    tenant::project(
        database,
        &common::farm_of(&db).await.unwrap(),
        common::connect(database).await.unwrap(),
        partitions,
    )
    .await
    .unwrap();
}

/// The `config` partition of a tenant.
async fn config_of(db: &tokio_postgres::Client, tenant: &str) -> u64 {
    let id: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'config'",
            &[&tenant],
        )
        .await
        .unwrap()
        .get(0);
    scatter_log_postgres::ids::partition_from_db(id)
}

/// How many records the log holds.
async fn records(database: &str) -> i64 {
    let db = common::connect(database).await.unwrap();
    db.query_one("SELECT count(*) FROM log.record", &[])
        .await
        .unwrap()
        .get(0)
}

/// The IDs of the keys in a tenant's chain, or why it does not verify.
async fn chain_ids(database: &str, tenant: Option<&str>) -> Result<Vec<String>, String> {
    let db = common::connect(database).await.unwrap();
    let keys = triplespace_rdf::bundle::key_records(&db, tenant)
        .await
        .unwrap();
    let chain = KeyChain::from_records(&keys).map_err(|e| e.to_string())?;
    Ok(chain
        .keys()
        .iter()
        .map(|k| k.entry.key_id.clone())
        .collect())
}

/// The problems `verify` finds in a bundle of `scope`, by partition.
async fn problems(
    database: &str,
    scope: log_bundle::Scope,
    tenant: Option<&str>,
    out: &Path,
) -> Vec<String> {
    log_bundle::export(&log_bundle::Export {
        database: database.into(),
        scope,
        tenant: tenant.map(str::to_string),
        out: out.to_path_buf(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let verified = log_bundle::verify(&log_bundle::Verify {
        bundle: out.to_path_buf(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await;
    match verified {
        Ok(reports) => reports
            .iter()
            .flat_map(|(p, r)| {
                r.problems
                    .iter()
                    .map(|problem| format!("{}: {problem:?}", p.origin))
            })
            .collect(),
        // A bundle whose own key chain is broken does not open.
        Err(e) => vec![format!("{e:#}")],
    }
}

/// Backs the whole instance up to `out` and verifies the bundle, every chain included.
async fn backup_is_clean(database: &str, out: &Path) {
    log_bundle::export(&log_bundle::Export {
        database: database.into(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: out.to_path_buf(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = log_bundle::verify(&log_bundle::Verify {
        bundle: out.to_path_buf(),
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
}

/// Appends a record to a partition of `tenant` as the database's owner, past every check
/// but the database's own; the error's text when it is refused.
async fn append(
    database: &str,
    tenant: &str,
    graph: &str,
    payload_type: &str,
    key: &str,
) -> Result<u64, String> {
    let db = common::connect(database).await.unwrap();
    let id: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
            &[&tenant, &graph],
        )
        .await
        .unwrap()
        .get(0);
    let actor = format!("{}:1", common::issuer_of(&db, tenant).await.unwrap());
    let draft = common::draft(
        payload_type,
        key,
        &serde_json::json!({"probe": true}),
        &actor,
        None,
        common::now(),
    )
    .unwrap();
    // Rolled back whatever happens: only the answer is wanted.
    db.batch_execute("BEGIN").await.unwrap();
    let r = scatter_log_postgres::log::append(
        &db,
        scatter_log_postgres::ids::partition_from_db(id),
        draft,
        &*triplespace_projections::attestors::Rules::shared(),
    )
    .await;
    db.batch_execute("ROLLBACK").await.unwrap();
    r.map(|a| a.offset).map_err(|e| format!("{e:?}"))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_instance_key_rotates() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, old_key) = fresh_instance("rotates").await;
    let new_key = dir.join("new.key");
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
        take_over: false,
    };
    let rotate = |key_file: &Path, new_key_file: &Path| rotation(&database, key_file, new_key_file);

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
    // 01 §4.3 (0006 A82): a new key that cannot be kept is no key to rotate to. Where its
    // file is there already or cannot be made, nothing is appended.
    let held = records(&database).await;
    let exists = key::rotate(&rotate(&new_key, &old_key)).await.unwrap_err();
    assert!(exists.to_string().contains("exists"), "{exists:#}");
    let nowhere = dir.join("none/fourth.key");
    let e = key::rotate(&rotate(&new_key, &nowhere)).await.unwrap_err();
    assert!(format!("{e:#}").contains("write the key file"), "{e:#}");
    assert!(!nowhere.exists());
    assert_eq!(records(&database).await, held);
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
    backup_is_clean(&database, &dir.join("bundle")).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Names the wiki, as `triplespace settings set` does on a machine whose clock says `t`: an
/// act of the operator's, signed with the instance key at `key_file`.
async fn named(database: &str, key_file: &Path, name: &str, t: u64) {
    use scatter_projection::Backend as _;
    use triplespace_accounts::settings::plan::{Patch, Target};
    let db = common::connect(database).await.unwrap();
    let farm = common::farm_of(&db).await.unwrap();
    let (store, pipeline) = common::store(database, &farm).unwrap();
    let operator = farm.operator().to_string();
    let key = tenant::current_key(&db, key_file).await.unwrap();
    let mut cx = store.begin().await.unwrap();
    triplespace_api_ingest::instance_act::file(
        &store, &pipeline, &mut cx, &key, &operator, TENANT, "settings", "", t,
    )
    .await
    .unwrap()
    .open(&mut cx);
    let patch = Patch {
        set: [("site.name".to_string(), serde_json::json!(name))].into(),
        ..Patch::default()
    };
    let saved = triplespace_api_ingest::settings::save_in(
        &store,
        None,
        &pipeline,
        &mut cx,
        Some(TENANT),
        Target::Tenant,
        &patch,
        &operator,
        &|_: &str| true,
        t,
    )
    .await
    .unwrap();
    assert!(!saved.records.is_empty(), "{name}");
    store.commit(cx).await.unwrap();
}

/// 01 §4.3; 0013 §2 (A136): a key is current for what the log dates after its rotation, and
/// the log dates what follows the rotation after it. So a rotation made on a machine whose
/// clock is an hour behind or ahead of the one that signs the acts before and after it
/// leaves every one of them under the key that was current: in a backup of the instance, in
/// the tenant's export, and with nothing for `key repair` to do.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_by_another_clock_leaves_every_act_under_its_key() {
    const HOUR: u64 = 3_600_000_000;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    for name in ["slow", "fast"] {
        let clock = || match name {
            "slow" => common::now() - HOUR,
            _ => common::now() + HOUR,
        };
        let (database, dir, k0) = fresh_instance(name).await;
        let (k1, k2) = (dir.join("k1.key"), dir.join("k2.key"));
        named(&database, &k0, "The first", clock()).await;
        key::rotate(&rotation(&database, &k0, &k1)).await.unwrap();
        named(&database, &k1, "The second", clock()).await;
        named(&database, &k1, "The third", common::now()).await;
        key::rotate(&rotation(&database, &k1, &k2)).await.unwrap();
        named(&database, &k2, "The fourth", clock()).await;
        for (scope, tenant) in [
            (log_bundle::Scope::Backup, None),
            (log_bundle::Scope::Export, Some(TENANT)),
        ] {
            let out = dir.join(tenant.unwrap_or("all"));
            let found = problems(&database, scope, tenant, &out).await;
            assert_eq!(found, Vec::<String>::new(), "{name}: {tenant:?}");
        }
        assert_eq!(chain_length(&database, None).await, 3);
        assert_eq!(chain_length(&database, Some(TENANT)).await, 3);
        let repair = key::Repair {
            database: database.clone(),
            tenant: None,
            dry_run: false,
        };
        assert_eq!(key::repair(&repair).await.unwrap(), []);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 01 §4.3; 0006 A70: of two rotations at once one is written and the other is refused,
/// so that the chain has one record signed by each key, and still verifies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_rotations_at_once_leave_one_chain() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, old_key) = fresh_instance("twice").await;
    let files = [dir.join("a.key"), dir.join("b.key")];
    let runs = files.clone().map(|new| {
        let (database, old) = (database.clone(), old_key.clone());
        tokio::spawn(async move { key::rotate(&rotation(&database, &old, &new)).await })
    });
    let mut won = Vec::new();
    for (run, file) in runs.into_iter().zip(&files) {
        match run.await.unwrap() {
            Ok(_) => won.push(file),
            Err(e) => {
                let e = format!("{e:#}");
                assert!(e.contains("ts-instance-key-rotated"), "{e}");
                assert!(!file.exists(), "the refused rotation writes no key file");
            }
        }
    }
    assert_eq!(won.len(), 1, "one rotation is written");
    assert_eq!(chain_length(&database, None).await, 2);
    assert_eq!(chain_length(&database, Some(TENANT)).await, 2);
    // The chain goes on from the one that was written.
    key::rotate(&rotation(&database, won[0], &dir.join("c.key")))
        .await
        .unwrap();
    assert_eq!(chain_length(&database, None).await, 3);
    backup_is_clean(&database, &dir.join("bundle")).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §4.3; 0006 A70: a provisioner still running with the key a rotation replaced signs
/// nothing: the request it would have carried out waits for one with the current key.
#[tokio::test(flavor = "multi_thread")]
async fn a_provisioner_that_outlived_a_rotation_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, old_key) = fresh_instance("outlived").await;
    let outlived = provisioner(&database, &old_key).await;
    let new_key = dir.join("new.key");
    key::rotate(&rotation(&database, &old_key, &new_key))
        .await
        .unwrap();
    request(&database, &creation("beta")).await;
    let refused = format!("{:#}", outlived.pass().await.unwrap_err());
    assert!(refused.contains("ts-instance-key-rotated"), "{refused}");
    // Past the first check too, as when the rotation comes between it and the unit of
    // work: the key is checked again under the lock.
    let db = common::connect(&database).await.unwrap();
    let held = tenant::transaction(&db, async {
        Ok(triplespace_api_ingest::instance_act::hold_key(&db, &outlived.key).await?)
    })
    .await;
    assert!(held.is_err(), "the old key is not held");

    let current = provisioner(&database, &new_key).await;
    let done = current.pass().await.unwrap();
    assert_eq!(done.len(), 1, "the request was still pending");
    assert_eq!(chain_length(&database, Some("beta")).await, 1);
    // The new tenant's chain takes the next rotation, and everything verifies.
    let rotated = key::rotate(&rotation(&database, &new_key, &dir.join("third.key")))
        .await
        .unwrap();
    assert_eq!(rotated.tenants.len(), 2);
    assert_eq!(chain_length(&database, Some("beta")).await, 2);
    backup_is_clean(&database, &dir.join("bundle")).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §4.3; 0006 A70: a rotation is refused, before anything is written, while a tenant's
/// chain does not end at the key it would sign with.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_is_refused_when_a_tenants_chain_is_behind() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, old_key) = fresh_instance("behind").await;
    let (new_key, third) = (dir.join("new.key"), dir.join("third.key"));
    rotate_unchecked(&database, &old_key, &new_key, &[]).await;
    let refused = format!(
        "{:#}",
        key::rotate(&rotation(&database, &new_key, &third))
            .await
            .unwrap_err()
    );
    assert!(refused.contains(TENANT), "{refused}");
    assert!(refused.contains("Nothing was written"), "{refused}");
    assert!(refused.contains("triplespace key repair"), "{refused}");
    assert!(!third.exists());
    assert_eq!(chain_length(&database, None).await, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 08 §6.3; 0111 A4: a frozen tenant and a deleted one take the rotation's `key:` record
/// and nothing else, and 0103 A19: a restored backup freezes them again.
#[tokio::test(flavor = "multi_thread")]
async fn frozen_tenants_take_the_rotation_and_stay_frozen_when_restored() {
    use scatter_log::registry::PAYLOAD_CONFIG;
    use triplespace_api_ingest::tenant_requests::act;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, old_key) = fresh_instance("frozen").await;
    let holder = provisioner(&database, &old_key).await;
    request(&database, &creation("beta")).await;
    request(&database, &creation("gamma")).await;
    assert_eq!(holder.pass().await.unwrap().len(), 2);
    request(&database, &provision::Ask::on(act::FREEZE, "beta")).await;
    request(&database, &provision::Ask::on(act::DELETE, "gamma")).await;
    assert_eq!(holder.pass().await.unwrap().len(), 2);

    let new_key = dir.join("new.key");
    let rotated = key::rotate(&rotation(&database, &old_key, &new_key))
        .await
        .unwrap();
    assert_eq!(rotated.tenants.len(), 3, "{:?}", rotated.tenants);
    for slug in [TENANT, "beta", "gamma"] {
        assert_eq!(chain_length(&database, Some(slug)).await, 2, "{slug}");
    }
    let bundle = dir.join("bundle");
    backup_is_clean(&database, &bundle).await;
    let restored = fresh_database("frozen_restored").await;
    restore::restore(&restore::Restore {
        database: restored.clone(),
        bundle,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .unwrap();

    for (which, url) in [("the instance", &database), ("the restored one", &restored)] {
        for slug in ["beta", "gamma"] {
            for (graph, payload, key) in [
                ("local", "scatter:v0/other", "probe"),
                ("config", PAYLOAD_CONFIG, "setting:probe"),
                // A key's name is not enough: elsewhere, or as another payload type.
                ("local", PAYLOAD_CONFIG, "key:probe"),
                ("config", "scatter:v0/other", "key:probe"),
            ] {
                let refused = append(url, slug, graph, payload, key).await.unwrap_err();
                assert!(
                    refused.contains("TSFRZ") || refused.contains("ts-tenant-frozen"),
                    "{which}, {slug}, {graph}, {key}: {refused}"
                );
            }
        }
        append(url, TENANT, "local", "scatter:v0/other", "probe")
            .await
            .unwrap_or_else(|e| panic!("{which}: a tenant that is not frozen takes writes: {e}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §4.3; 0006 A73: `key repair` appends the rotations a tenant's chain lacks: one at
/// its end, one in its middle, of a frozen tenant too. Every bundle then verifies, the
/// tenant's own like the instance's, and the key can be rotated again.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_tenants_chain_is_repaired() {
    use triplespace_api_ingest::tenant_requests::act;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, k0) = fresh_instance("repaired").await;
    let holder = provisioner(&database, &k0).await;
    for slug in ["behind", "gap", "frozen"] {
        request(&database, &creation(slug)).await;
    }
    assert_eq!(holder.pass().await.unwrap().len(), 3);
    request(&database, &provision::Ask::on(act::FREEZE, "frozen")).await;
    assert_eq!(holder.pass().await.unwrap().len(), 1);
    // Of two rotations `behind` misses both, `frozen` the last and `gap` the first.
    let [k1, k2, k3] = ["k1.key", "k2.key", "k3.key"].map(|f| dir.join(f));
    rotate_unchecked(&database, &k0, &k1, &[TENANT, "frozen"]).await;
    rotate_unchecked(&database, &k1, &k2, &[TENANT, "gap"]).await;
    let whole = chain_ids(&database, None).await.unwrap();
    assert_eq!(whole.len(), 3);
    assert!(chain_ids(&database, Some("gap")).await.is_err());
    let before = problems(&database, log_bundle::Scope::Backup, None, &dir.join("b0")).await;
    for slug in ["behind", "gap", "frozen"] {
        assert!(
            before
                .iter()
                .any(|p| p.starts_with(&format!("{slug}.example/log/config: Chain("))),
            "{slug}: {before:?}"
        );
    }
    assert!(
        !before.iter().any(|p| p.starts_with(HOST)),
        "the tenant that missed nothing is clean: {before:?}"
    );

    let args = |tenant: Option<&str>, dry_run| key::Repair {
        database: database.clone(),
        tenant: tenant.map(str::to_string),
        dry_run,
    };
    let expected = [
        ("behind", &whole[1..]),
        ("frozen", &whole[2..]),
        ("gap", &whole[1..2]),
    ];
    let as_expected = |mut done: Vec<key::Repaired>, expected: &[(&str, &[String])]| {
        done.sort_by(|a, b| a.tenant.cmp(&b.tenant));
        let done: Vec<_> = done
            .iter()
            .map(|r| (r.tenant.as_str(), r.keys.as_slice()))
            .collect();
        assert_eq!(done, expected);
    };
    // A dry run says so and writes nothing; so does a tenant that is not there.
    let count = records(&database).await;
    as_expected(key::repair(&args(None, true)).await.unwrap(), &expected);
    let none = key::repair(&args(Some("none"), false)).await.unwrap_err();
    assert!(none.to_string().contains("no tenant `none`"), "{none:#}");
    assert_eq!(records(&database).await, count);
    // One tenant, then the rest, then nothing.
    as_expected(
        key::repair(&args(Some("gap"), false)).await.unwrap(),
        &expected[2..],
    );
    as_expected(
        key::repair(&args(None, false)).await.unwrap(),
        &expected[..2],
    );
    as_expected(key::repair(&args(None, false)).await.unwrap(), &[]);
    assert_eq!(records(&database).await, count + 4);
    for slug in [TENANT, "behind", "gap", "frozen"] {
        assert_eq!(
            chain_ids(&database, Some(slug)).await.as_ref(),
            Ok(&whole),
            "{slug}"
        );
    }

    // The next rotation goes to every tenant, and what the instance key signs since does.
    let rotated = key::rotate(&rotation(&database, &k2, &k3)).await.unwrap();
    assert_eq!(rotated.tenants.len(), 4);
    let holder = provisioner(&database, &k3).await;
    request(&database, &provision::Ask::on(act::FREEZE, "gap")).await;
    assert_eq!(holder.pass().await.unwrap().len(), 1);
    log_bundle::checkpoint(&log_bundle::Checkpoint {
        database: database.clone(),
        key_file: k3.clone(),
        tenant: None,
        take_over: false,
    })
    .await
    .unwrap();
    let none: Vec<String> = Vec::new();
    assert_eq!(
        problems(&database, log_bundle::Scope::Backup, None, &dir.join("b1")).await,
        none
    );
    for slug in [TENANT, "behind", "gap", "frozen"] {
        assert_eq!(
            problems(
                &database,
                log_bundle::Scope::Export,
                Some(slug),
                &dir.join(slug)
            )
            .await,
            none,
            "{slug}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §4.3; 0006 A73: a tenant founded with a key the instance had left, which signed its
/// first records, is repaired: both keys signed there, each in its time.
#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_founded_with_a_key_already_left_is_repaired() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, k0) = fresh_instance("left").await;
    let db = common::connect(&database).await.unwrap();
    // As before 0006 A70, a provisioner went on with the key a rotation had replaced: the
    // rotation is dated before the tenant's first record.
    let holder = provisioner(&database, &k0).await;
    request(&database, &creation("beta")).await;
    let since = common::now();
    assert_eq!(holder.pass().await.unwrap().len(), 1);
    let first = config_of(&db, TENANT).await;
    let k1 = dir.join("k1.key");
    rotate_in(&database, &k0, &k1, &[CONFIG_PARTITION, first], since).await;
    let config = config_of(&db, "beta").await;
    let done = key::repair(&key::Repair {
        database: database.clone(),
        tenant: None,
        dry_run: false,
    })
    .await
    .unwrap();
    assert_eq!(done.len(), 1, "{done:?}");
    let keys = triplespace_rdf::bundle::key_records(&db, Some("beta"))
        .await
        .unwrap();
    let copy = &keys[1];
    assert_eq!(copy.header().partition, config);
    assert!(keys[0].header().appended_at > since, "founded too late");
    let chain = KeyChain::from_records(&keys).unwrap();
    assert_eq!(chain.keys()[1].since, since);
    assert_eq!(chain.keys()[1].taken, copy.header().appended_at);
    // The tenant's log is sound. The instance's says what it has always said: the left key
    // signed the `tenant:` record there, after the rotation in the same partition.
    let found = problems(
        &database,
        log_bundle::Scope::Export,
        Some("beta"),
        &dir.join("beta"),
    )
    .await;
    assert_eq!(found, Vec::<String>::new());
    let found = problems(&database, log_bundle::Scope::Backup, None, &dir.join("all")).await;
    assert!(
        matches!(&found[..], [one] if one.starts_with(&format!("{HOST}/instance/log/config: StaleInstanceKey"))),
        "{found:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §4.3; 0006 A73: a chain that holds a key the instance never rotated to is not made
/// right by appending to it: the repair refuses, and writes nothing to any tenant.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_with_a_foreign_key_is_not_repaired() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, dir, k0) = fresh_instance("foreign").await;
    let holder = provisioner(&database, &k0).await;
    for slug in ["alpha", "beta"] {
        request(&database, &creation(slug)).await;
    }
    assert_eq!(holder.pass().await.unwrap().len(), 2);
    rotate_unchecked(&database, &k0, &dir.join("k1.key"), &[TENANT]).await;
    // Signed by the key the tenant knows, but not the instance's rotation.
    let db = common::connect(&database).await.unwrap();
    let beta = config_of(&db, "beta").await;
    let other = dir.join("other.key");
    rotate_in(&database, &k0, &other, &[beta], common::now()).await;
    let count = records(&database).await;
    let refused = key::repair(&key::Repair {
        database: database.clone(),
        tenant: None,
        dry_run: false,
    })
    .await
    .unwrap_err();
    let refused = format!("{refused:#}");
    assert!(refused.contains("`beta`"), "{refused}");
    assert!(refused.contains("Nothing was written"), "{refused}");
    assert_eq!(records(&database).await, count);
    let _ = std::fs::remove_dir_all(&dir);
}
