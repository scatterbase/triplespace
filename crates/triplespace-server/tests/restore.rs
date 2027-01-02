//! `triplespace restore` (0103 A2, A9; SCA-357): an instance backed up, then restored into
//! an empty database with one holder's share, compared with the original table by table, and
//! served: the owner logs in with the password of before and reads the page of before.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use scatter_integrity::backup_key::SecretKey;
use serde_json::{Value, json};
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::backup_key::{self, BackupKey};
use triplespace_cli::{backup, forwarder, instance, log_bundle, restore, status};

/// The entries of a `bundle.cbor`, for a test to doctor.
type Pairs = Vec<(scatter_log::cbor::Value, scatter_log::cbor::Value)>;

const HOST: &str = "librarybase.org";
const TENANT: &str = "lbwiki";
const REST: &str = "/w/rest.php/triplespace/v0";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(db: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(db);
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

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A client with one session cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

struct Reply {
    status: StatusCode,
    body: Value,
}

impl Client {
    async fn send(
        &mut self,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Option<String>,
        extra: &[(header::HeaderName, &str)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        if let Some(ct) = content_type {
            req = req.header(header::CONTENT_TYPE, ct);
        }
        for (name, value) in extra {
            req = req.header(name, *value);
        }
        let mut req = req.body(body.map_or_else(Body::empty, Body::from)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        if let Some(sc) = headers.get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap()
                .to_string();
            self.cookie = if value.is_empty() { None } else { Some(value) };
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Reply { status, body }
    }

    async fn api(&mut self, query: &str) -> Value {
        let r = self
            .send(
                "GET",
                &format!("/w/api.php?{query}&format=json&formatversion=2"),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn api_post(&mut self, form: &str) -> Value {
        let r = self
            .send(
                "POST",
                "/w/api.php",
                Some("application/x-www-form-urlencoded"),
                Some(format!("{form}&format=json&formatversion=2")),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn rest(&mut self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let body = body.map(|b| b.to_string());
        let ct = body.as_ref().map(|_| "application/json");
        self.send(method, &format!("{REST}{path}"), ct, body, &[])
            .await
    }

    async fn csrf(&mut self) -> String {
        self.api("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

/// A server over the database, whose workers run when they are asked to.
async fn running(database: &str) -> App {
    App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap()
}

async fn app(database: &str) -> Client {
    Client {
        router: router_with(running(database).await, triplespace_api_rest::routes()),
        cookie: None,
    }
}

async fn log_in(c: &mut Client) {
    let t = c.api("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = c
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
}

/// Rows of `sql` on each database, as text, for comparing.
async fn rows(database: &str, sql: &str) -> Vec<Vec<Option<String>>> {
    let c = triplespace_cli::common::connect(database).await.unwrap();
    c.query(&format!("SELECT * FROM ({sql}) q"), &[])
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (0..r.len())
                .map(|i| r.get::<_, Option<String>>(i))
                .collect()
        })
        .collect()
}

/// Writes a bundle of `database` into `out`, of one tenant or of all.
async fn export(
    database: &str,
    scope: log_bundle::Scope,
    tenant: Option<&str>,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    let _ = std::fs::remove_dir_all(out);
    log_bundle::export(&log_bundle::Export {
        database: database.to_string(),
        scope,
        tenant: tenant.map(str::to_string),
        out: out.to_path_buf(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .map(|_| ())
}

fn verify_args(bundle: &std::path::Path, level: log_bundle::VerifyLevel) -> log_bundle::Verify {
    log_bundle::Verify {
        bundle: bundle.to_path_buf(),
        level,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    }
}

/// What `triplespace verify` exits with, at one level.
async fn verify_at(bundle: &std::path::Path, level: log_bundle::VerifyLevel) -> anyhow::Result<()> {
    log_bundle::run_verify(verify_args(bundle, level)).await
}

/// The same at both levels, which agree.
async fn verified(bundle: &std::path::Path) -> bool {
    let structure = verify_at(bundle, log_bundle::VerifyLevel::Structure).await;
    let bodies = verify_at(bundle, log_bundle::VerifyLevel::Bodies).await;
    assert_eq!(
        structure.is_ok(),
        bodies.is_ok(),
        "{structure:?}, {bodies:?}"
    );
    bodies.is_ok()
}

/// What `verify` finds of what a bundle holds beside the log.
async fn beside(bundle: &std::path::Path, read: bool) -> backup::Checked {
    let opened = scatter_integrity::bundle::Bundle::open(bundle).unwrap();
    backup::check(&opened, bundle, read, false).await
}

/// Changes the CBOR map in the file at `path`.
fn doctor(path: &std::path::Path, change: impl FnOnce(&mut Pairs)) {
    use scatter_log::cbor::{self, Value};
    let Value::Map(mut pairs) = cbor::decode(&std::fs::read(path).unwrap()).unwrap() else {
        panic!("{} is a map", path.display())
    };
    change(&mut pairs);
    std::fs::write(path, cbor::encode(&Value::map(pairs)).unwrap()).unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_backup_restores_into_an_empty_database() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let original = fresh_database("tsrestore_from").await;
    let dir = std::env::temp_dir().join(format!("tsrestore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: original.clone(),
        key_file: dir.join("triplespace.key"),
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

    // Life on the instance: an edit, a preference, a watch, a forwarder key, a key set.
    let mut c = app(&original).await;
    log_in(&mut c).await;
    let token = c.csrf().await;
    let r = c
        .api_post(&format!(
            "action=edit&title=Restored&text=Before%20the%20move.&watchlist=watch&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let r = c
        .api_post(&format!(
            "action=options&change=language=de&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["options"], "success", "{r}");
    forwarder::run(forwarder::Forwarder::Create(forwarder::Create {
        target: forwarder::Target {
            database: original.clone(),
        },
        label: "edge".into(),
    }))
    .await
    .unwrap();
    let holder = SecretKey::generate();
    let r = c
        .rest(
            "PUT",
            "/backup-keys",
            Some(json!({"keys": [holder.public().to_text()], "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The backup, and the holder's share of it.
    let bundle = dir.join("backup");
    log_bundle::export(&log_bundle::Export {
        database: original.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let key_file = dir.join("holder.key");
    std::fs::write(&key_file, holder.to_text()).unwrap();
    let share = dir.join("holder.share");
    backup_key::run(BackupKey::Unseal(backup_key::Unseal {
        sealed: restore::sealed_key_path(&bundle),
        key: key_file,
        out: share.clone(),
    }))
    .await
    .unwrap();

    // A sealed backup needs a share; a database that is not empty is refused.
    let restored = fresh_database("tsrestore_to").await;
    let args = |database: &str, shares: Vec<std::path::PathBuf>| restore::Restore {
        database: database.to_string(),
        bundle: bundle.clone(),
        shares,
        without_private: false,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    };
    let refused = restore::restore(&args(&restored, vec![]))
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("--share"), "{refused:#}");
    let refused = restore::restore(&args(&original, vec![share.clone()]))
        .await
        .unwrap_err();
    assert!(format!("{refused:#}").contains("empty"), "{refused:#}");

    // 01 §8.3 (0103 A24): `verify` passes it, and says what it checked of it without the
    // share.
    assert!(verified(&bundle).await);
    let checked = beside(&bundle, true).await;
    assert_eq!(checked.problems, Vec::<String>::new());
    let carried = triplespace_db::ops::carried_tables().len();
    assert_eq!(checked.said[0], format!("carried tables: {carried} ok"));
    assert!(
        checked.said[1].starts_with("sealed: ")
            && checked.said[1].ends_with(" files whole, not opened"),
        "{checked:?}"
    );

    // The restore.
    let summary = restore::restore(&args(&restored, vec![share]))
        .await
        .unwrap();
    assert!(
        summary.partitions >= 9 && summary.slots > 0 && summary.tables > 10,
        "{summary:?}"
    );

    // The same log, record for record, with its checkpoints and manifests; the same
    // sequences; the same projections; the same private rows; the same carried ops rows.
    for sql in [
        "SELECT partition::text, \"offset\"::text, encode(leaf, 'hex'), erased::text FROM log.record ORDER BY 1, 2",
        "SELECT partition::text, tenant, name, graph_iri, history, integrity, export, hash, origin, next_offset::text FROM log.partition ORDER BY 1",
        "SELECT partition::text, tree_size::text, signed_note FROM log.checkpoint ORDER BY 1, 2",
        "SELECT sequencename::text, last_value::text FROM pg_sequences WHERE schemaname = 'log' ORDER BY 1",
        "SELECT tenant, actor_key, name FROM view.actor ORDER BY 1, 2",
        "SELECT tenant, kind, code, config::text FROM view.registry ORDER BY 1, 2, 3",
        "SELECT login::text, hash FROM private.password ORDER BY 1",
        "SELECT id::text, name FROM private.login ORDER BY 1",
        "SELECT actor_key, key, value::text FROM private.preference ORDER BY 1, 2",
        "SELECT actor_key, target_kind::text, target_id FROM private.watch ORDER BY 1, 2, 3",
        "SELECT key_id, label, hash FROM ops.forwarder_key ORDER BY 1",
    ] {
        assert_eq!(
            rows(&original, sql).await,
            rows(&restored, sql).await,
            "{sql}"
        );
    }
    // The log is still signed in the first database, and not in this one (0006 A75).
    let standing = async |database: &str| {
        let client = triplespace_cli::common::connect(database).await.unwrap();
        triplespace_cli::signer::Standing::of(&client)
            .await
            .unwrap()
    };
    assert_eq!(
        (standing(&original).await, standing(&restored).await),
        (
            triplespace_cli::signer::Standing::Here,
            triplespace_cli::signer::Standing::Elsewhere
        )
    );
    // Every tenant's visibility epoch has moved past any the old instance used (0103 A4),
    // a tenant the backup holds no row for included: this instance never bumped its own.
    let before = rows(
        &original,
        "SELECT tenant, epoch::text FROM ops.visibility_epoch ORDER BY 1",
    )
    .await;
    assert!(before.is_empty(), "{before:?}");
    let after = rows(
        &restored,
        "SELECT tenant, epoch::text FROM ops.visibility_epoch ORDER BY 1",
    )
    .await;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0][0].as_deref(), Some(TENANT));
    let epoch: i64 = after[0][1].as_deref().unwrap().parse().unwrap();
    assert!(epoch > 1_000_000_000_000_000, "{epoch}");

    // The instance has moved here: it is signed here from now on.
    let mut signing = log_bundle::Checkpoint {
        database: restored.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: None,
        take_over: false,
    };
    log_bundle::checkpoint(&signing).await.unwrap_err();
    signing.take_over = true;
    assert!(log_bundle::checkpoint(&signing).await.unwrap().checkpoints > 0);
    assert_eq!(
        standing(&restored).await,
        triplespace_cli::signer::Standing::Here
    );

    // A fresh backup of the restored instance verifies (SCA-357): the log, its checkpoints
    // and its manifests came back whole.
    let again = dir.join("again");
    log_bundle::export(&log_bundle::Export {
        database: restored.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: again.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = log_bundle::verify(&log_bundle::Verify {
        bundle: again.clone(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    assert!(!reports.is_empty());
    for (p, r) in &reports {
        assert!(r.is_clean(), "{}: {:?}", p.origin, r.problems);
    }

    // The restored instance serves: the owner logs in with the password of before, has the
    // preference of before, and reads the page of before.
    let mut c = app(&restored).await;
    log_in(&mut c).await;
    let ui = c.api("action=query&meta=userinfo&uiprop=options").await;
    assert_eq!(ui["query"]["userinfo"]["options"]["language"], "de", "{ui}");
    let page = c
        .api("action=query&prop=revisions&rvprop=content&rvslots=main&titles=Restored")
        .await;
    assert!(page.to_string().contains("Before the move."), "{page}");

    // 0103 §4 (A13): without the sealed sections `private.login` is empty, and the next
    // login is still numbered past every login the log holds.
    let bare = fresh_database("tsrestore_bare").await;
    restore::restore(&restore::Restore {
        database: bare.clone(),
        bundle: bundle.clone(),
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .unwrap();
    let held = rows(
        &bare,
        "SELECT (SELECT count(*) FROM private.login)::text,
                (nextval('private.login_id') >
                 (SELECT max(substring(key from '^login:([0-9]+)$')::bigint) FROM log.record r
                  JOIN log.partition p USING (partition) WHERE p.name = 'logins'))::text",
    )
    .await;
    assert_eq!(held, vec![vec![Some("0".into()), Some("true".into())]]);

    // 0103 §1 (A13): a backup that lost part of itself is refused before the database
    // is touched: a carried table's file cut short, then a partition's segment file gone.
    let untouched = fresh_database("tsrestore_cut").await;
    let cut = dir.join("cut");
    let copy = |to: &std::path::Path| {
        let _ = std::fs::remove_dir_all(to);
        let status = std::process::Command::new("cp")
            .arg("-r")
            .arg(&bundle)
            .arg(to)
            .status()
            .unwrap();
        assert!(status.success());
    };
    let refused = |bundle: std::path::PathBuf| {
        let database = untouched.clone();
        let share = dir.join("holder.share");
        async move {
            let e = restore::restore(&restore::Restore {
                database: database.clone(),
                bundle,
                shares: vec![share],
                without_private: false,
                blob_dir: None,
                without_blobs: false,
                accept_lost: false,
            })
            .await
            .unwrap_err();
            assert_eq!(
                rows(
                    &database,
                    "SELECT nspname::text FROM pg_namespace WHERE nspname IN ('log', 'ops')"
                )
                .await,
                Vec::<Vec<Option<String>>>::new(),
                "refused before the database was touched"
            );
            format!("{e:#}")
        }
    };
    copy(&cut);
    let file = cut.join("carried/ops.forwarder_key.bin");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() - 2]).unwrap();
    let e = refused(cut.clone()).await;
    assert!(e.contains("cut short"), "{e}");
    assert!(!verified(&cut).await);
    copy(&cut);
    let sealed_file = cut.join("sealed/private.password.bin");
    let bytes = std::fs::read(&sealed_file).unwrap();
    std::fs::write(&sealed_file, &bytes[..bytes.len() - 2]).unwrap();
    let e = refused(cut.clone()).await;
    assert!(e.contains("does not open"), "{e}");
    assert!(!verified(&cut).await);
    // One changed at its length shows where the files are read through, and so does a
    // carried one.
    for name in [
        "sealed/private.password.bin",
        "carried/ops.forwarder_key.bin",
    ] {
        copy(&cut);
        let mut bytes = std::fs::read(cut.join(name)).unwrap();
        let at = bytes.len() / 2;
        bytes[at] ^= 1;
        std::fs::write(cut.join(name), bytes).unwrap();
        refused(cut.clone()).await;
        assert_eq!(beside(&cut, false).await.problems, Vec::<String>::new());
        assert_eq!(beside(&cut, true).await.problems.len(), 1, "{name}");
        let level = log_bundle::VerifyLevel::Bodies;
        verify_at(&cut, level).await.unwrap_err();
    }
    // 01 §8.3 (0103 A24): a section or a file of one that is not there.
    for gone in [
        "carried",
        "sealed",
        "carried/manifest.cbor",
        "sealed/manifest.cbor",
        "sealed/key.cbor",
        "carried/ops.job_queue.bin",
        "sealed/private.login.bin",
    ] {
        copy(&cut);
        let path = cut.join(gone);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        refused(cut.clone()).await;
        let checked = beside(&cut, true).await;
        assert_eq!(
            (checked.said.len(), checked.problems.len()),
            (2, 1),
            "{gone}"
        );
        assert!(!verified(&cut).await, "{gone}");
    }
    // One from before its manifests stated digests (0103 A13, A24) passes, saying what does
    // not show; a file cut inside a chunk, or before the end of its rows, shows still.
    let undigested = |bundle: &std::path::Path| {
        let without = |file: &str, keys: &[&str]| {
            doctor(&bundle.join(file), |pairs| {
                pairs.retain(|(k, _)| !keys.iter().any(|key| k.text_eq(key)));
            });
        };
        without("carried/manifest.cbor", &["digests"]);
        without("sealed/manifest.cbor", &["digests"]);
        without("sealed/key.cbor", &["sha256"]);
        without("bundle.cbor", &["finished", "blobs", "files"]);
    };
    copy(&cut);
    undigested(&cut);
    assert!(verified(&cut).await);
    let checked = beside(&cut, true).await;
    assert!(
        checked.said.iter().all(|s| s.contains("no digests")),
        "{checked:?}"
    );
    for name in [
        "sealed/private.password.bin",
        "carried/ops.forwarder_key.bin",
    ] {
        copy(&cut);
        undigested(&cut);
        let bytes = std::fs::read(cut.join(name)).unwrap();
        std::fs::write(cut.join(name), &bytes[..bytes.len() / 2]).unwrap();
        refused(cut.clone()).await;
        assert_eq!(beside(&cut, true).await.problems.len(), 1, "{name}");
    }
    copy(&cut);
    let config = cut.join("0000000000000000");
    let mut segments: Vec<_> = std::fs::read_dir(&config)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "seg"))
        .collect();
    segments.sort();
    std::fs::remove_file(segments.last().unwrap()).unwrap();
    let e = refused(cut.clone()).await;
    assert!(e.contains("missing or changed"), "{e}");

    // 01 §8.2 (0103 A16): a bundle that is not a backup is refused, and so is a backup
    // that did not finish, whose `bundle.cbor` never came to say whether it is sealed.
    let manifest = cut.join("bundle.cbor");
    copy(&cut);
    doctor(&manifest, |pairs| {
        for (k, v) in pairs.iter_mut() {
            if k.text_eq("scope") {
                *v = scatter_log::cbor::Value::text("export");
            }
        }
    });
    let e = refused(cut.clone()).await;
    assert!(e.contains("not a backup"), "{e}");
    copy(&cut);
    doctor(&manifest, |pairs| {
        pairs.retain(|(k, _)| !k.text_eq("sealed"));
    });
    let e = refused(cut.clone()).await;
    assert!(e.contains("did not finish"), "{e}");
    assert!(!verified(&cut).await);

    // 0103 A24: one stopped after that, in its last step, says that it is not finished.
    let unfinished = |path: &std::path::Path| {
        doctor(path, |pairs| {
            let said = pairs.iter_mut().find(|(k, _)| k.text_eq("finished"));
            said.unwrap().1 = scatter_log::cbor::Value::Bool(false);
        });
    };
    copy(&cut);
    unfinished(&manifest);
    let e = refused(cut.clone()).await;
    assert!(e.contains("it is not finished"), "{e}");
    assert!(!verified(&cut).await);
    // An export, or one tenant's backup, says so too.
    for scope in [log_bundle::Scope::Backup, log_bundle::Scope::Export] {
        let one = dir.join("one");
        export(&restored, scope, Some(TENANT), &one).await.unwrap();
        assert!(verified(&one).await, "{scope:?}");
        unfinished(&one.join("bundle.cbor"));
        let problems = beside(&one, true).await.problems;
        assert_eq!(problems.len(), 1, "{scope:?}: {problems:?}");
        assert!(!verified(&one).await, "{scope:?}");
    }

    // The sections of another backup, each whole in itself.
    for section in ["carried", "sealed"] {
        copy(&cut);
        std::fs::remove_dir_all(cut.join(section)).unwrap();
        std::fs::rename(again.join(section), cut.join(section)).unwrap();
        let e = refused(cut.clone()).await;
        assert!(e.contains("another bundle's"), "{section}: {e}");
        let problems = beside(&cut, false).await.problems;
        assert_eq!(problems.len(), 1, "{section}: {problems:?}");
        assert!(!verified(&cut).await, "{section}");
    }

    // The data key the shares are of: changed, it is found without them, and one resealed
    // by a release that states no digest is taken, and said.
    let key = cut.join("sealed/key.cbor");
    copy(&cut);
    let mut bytes = std::fs::read(&key).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    std::fs::write(&key, bytes).unwrap();
    refused(cut.clone()).await;
    let problems = beside(&cut, false).await.problems;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("key.cbor"), "{problems:?}");
    assert!(!verified(&cut).await);
    copy(&cut);
    doctor(&key, |pairs| pairs.retain(|(k, _)| !k.text_eq("sha256")));
    let checked = beside(&cut, true).await;
    assert_eq!(checked.problems, Vec::<String>::new());
    assert!(
        checked.said[1].contains("key states no digest"),
        "{checked:?}"
    );

    // A partition that is gone from the bundle and from its manifest: a tenant's `pages`,
    // which its `config` registers; that `config`, which the tenant's registration implies;
    // and the instance's own, without which nothing says what the instance is.
    let without = |tenant: Option<&'static str>, name: &'static str| {
        copy(&cut);
        doctor(&manifest, |pairs| {
            let partitions = pairs.iter_mut().find(|(k, _)| k.text_eq("partitions"));
            let scatter_log::cbor::Value::Array(list) = &mut partitions.unwrap().1 else {
                panic!("the partitions are a list");
            };
            let before = list.len();
            list.retain(|p| {
                let owner = p.get("registry").and_then(|r| r.get("tenant"));
                p.get("name").unwrap().as_text() != Some(name)
                    || owner.and_then(scatter_log::cbor::Value::as_text) != tenant
            });
            assert_eq!(list.len() + 1, before, "{name}");
        });
    };
    for (name, missing) in [
        ("pages", "gone, the whole partition"),
        ("config", "`config` of `lbwiki` is gone"),
    ] {
        without(Some(TENANT), name);
        let e = refused(cut.clone()).await;
        assert!(e.contains(missing) && e.contains("--accept-lost"), "{e}");
        assert!(!verified(&cut).await, "{name}");
    }
    without(None, "config");
    refused(cut.clone()).await;
    let problems = beside(&cut, true).await.problems;
    assert!(
        problems[0].contains("`config` partition is missing"),
        "{problems:?}"
    );
    assert!(!verified(&cut).await);

    // 0033 §4 (A31): a database a newer binary migrated is not one this binary migrates,
    // and its backup says what it was migrated under, so this binary refuses that too.
    let mut newer = triplespace_cli::common::connect(&restored).await.unwrap();
    newer
        .execute(
            "INSERT INTO ops.migration (crate_name, name, checksum)
             VALUES ('triplespace-db', '9999_from_the_future', 'x')",
            &[],
        )
        .await
        .unwrap();
    let unknown = triplespace_db::migrator().unknown(&newer).await.unwrap();
    assert_eq!(
        unknown,
        vec![(
            "triplespace-db".to_string(),
            "9999_from_the_future".to_string()
        )]
    );
    assert!(matches!(
        triplespace_db::migrator().apply(&mut newer).await,
        Err(triplespace_db::MigrateError::Newer(_))
    ));
    let ahead = dir.join("ahead");
    log_bundle::export(&log_bundle::Export {
        database: restored.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: ahead.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let e = refused(ahead).await;
    assert!(e.contains("9999_from_the_future"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Loses records of a partition, as a damaged table does: no trigger is asked. All of them
/// without `offsets`.
async fn lose(db: &tokio_postgres::Client, partition: u64, offsets: Option<&str>) {
    let id = scatter_log_postgres::ids::partition_to_db(partition);
    db.batch_execute(&match offsets {
        None => format!(
            "ALTER TABLE log.record_{partition:016x} DISABLE TRIGGER append_only_truncate;
             TRUNCATE log.record_{partition:016x};
             ALTER TABLE log.record_{partition:016x} ENABLE TRIGGER append_only_truncate"
        ),
        Some(offsets) => format!(
            "ALTER TABLE log.record DISABLE TRIGGER append_only_delete;
             DELETE FROM log.record WHERE partition = {id} AND \"offset\" IN ({offsets});
             ALTER TABLE log.record ENABLE TRIGGER append_only_delete"
        ),
    })
    .await
    .unwrap();
}

/// An instance made in `database`, and a directory of its own, which holds its key.
async fn made(dir: &str, database: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("{dir}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.to_string(),
        key_file: dir.join("triplespace.key"),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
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
    dir
}

/// What a rebuild says, where it stops.
async fn rebuilt(database: &str, accept_lost: bool) -> Result<(), String> {
    status::rebuild(status::Rebuild {
        database: database.to_string(),
        accept_lost,
        wait_for_reads: 0,
    })
    .await
    .map_err(|e| format!("{e:#}"))
}

/// Where the record under `key` is in a partition.
async fn offset_of(db: &tokio_postgres::Client, partition: u64, key: &str) -> String {
    let id = scatter_log_postgres::ids::partition_to_db(partition);
    db.query_one(
        "SELECT \"offset\"::text FROM log.record WHERE partition = $1 AND key = $2
         ORDER BY \"offset\" LIMIT 1",
        &[&id, &key],
    )
    .await
    .unwrap()
    .get(0)
}

/// 03 §6.1; 01 §8.2, §8.3 (0006 A83; 0103 A24): what is left of a log is replayed where that
/// is asked, also where a record that is left rests on one that is not: a job's end on its
/// start, and a tenant's accounts on its registration. Only the `farm` record is not gone on
/// without, though all the rest is still written to a bundle; and a partition that is gone
/// whole, or whose row says that it is compacted, is no less lost.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_log_is_replayed_without_what_rested_on_a_lost_record() {
    use log_bundle::Scope::Backup;
    use scatter_ingest::{Attestation, Job};
    use scatter_projection::Backend as _;
    use scatter_wikibase_changeset::JobHeader;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database("tsrests_from").await;
    let dir = made("tsrests", &database).await;
    let mut c = app(&database).await;
    log_in(&mut c).await;
    let token = enc(&c.csrf().await);
    let edit = format!("action=edit&title=Kept&text=Still%20here.&token={token}");
    let r = c.api_post(&edit).await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let now = triplespace_cli::common::now;
    let mut cx = store.begin().await.unwrap();
    let by = Attestation::by(&farm.operator().to_string());
    let header = JobHeader::local("test");
    let job = Job::start(&store, &pipeline, &mut cx, "", header, by, now())
        .await
        .unwrap();
    let (counts, more) = (scatter_ingest::Counts::default(), serde_json::Map::new());
    job.finish(&store, &pipeline, &mut cx, &counts, more, now())
        .await
        .unwrap();
    store.commit(cx).await.unwrap();

    // The start of the job is lost: the rest is replayed, and is served.
    let db = triplespace_cli::common::connect_to_log(&database)
        .await
        .unwrap();
    let reads = "action=query&prop=revisions&rvprop=content&rvslots=main&titles=Kept";
    let jobs = "SELECT job_id::text FROM view.job WHERE tenant = ''";
    assert_eq!(rows(&database, jobs).await.len(), 1);
    lose(&db, job.log_partition, Some(&job.start_offset.to_string())).await;
    let e = rebuilt(&database, false).await.unwrap_err();
    assert!(
        e.contains("lacks 1 record") && !e.contains("registers"),
        "{e}"
    );
    rebuilt(&database, true).await.unwrap();
    assert_eq!(rows(&database, jobs).await.len(), 0);
    assert_eq!(status::views(&database).await.unwrap(), "whole");
    let page = app(&database).await.api(reads).await;
    assert!(page.to_string().contains("Still here."), "{page}");

    // So is what a tenant is registered by: its wiki is not served, which is said.
    let config = scatter_log::header::CONFIG_PARTITION;
    let at = offset_of(&db, config, &format!("tenant:{TENANT}")).await;
    lose(&db, config, Some(&at)).await;
    let e = rebuilt(&database, false).await.unwrap_err();
    assert!(e.contains("registers `lbwiki` is gone"), "{e}");
    rebuilt(&database, true).await.unwrap();
    assert_eq!(status::views(&database).await.unwrap(), "whole");

    // A backup of it is restored likewise. One tenant's holds, in its extract, the leaf of
    // the record that is lost and that its own rest on, and says so.
    let out = dir.join("out");
    export(&database, Backup, None, &out).await.unwrap_err();
    let restored = fresh_database("tsrests_to").await;
    let mut args = restore::Restore {
        database: restored.clone(),
        bundle: out.clone(),
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    };
    let e = format!("{:#}", restore::restore(&args).await.unwrap_err());
    assert!(e.contains("registers `lbwiki` is gone"), "{e}");
    args.accept_lost = true;
    let done = restore::restore(&args).await.unwrap();
    assert_eq!(done.unregistered, [TENANT]);
    let passed = done.passed_over.iter().map(|(_, p)| p.projection.as_str());
    assert!(passed.collect::<Vec<_>>().contains(&"job"), "{done:?}");
    assert_eq!(status::views(&restored).await.unwrap(), "whole");
    let tenant = dir.join("tenant");
    let e = export(&database, Backup, Some(TENANT), &tenant).await;
    let e = format!("{:#}", e.unwrap_err());
    let named = format!("`config` (0x0000000000000000) lacks 1 record, at offset {at}");
    assert!(e.contains(&named), "{e}");

    // A partition gone whole, by the record that registers it; a row that says a partition
    // is compacted, by the same; and a tenant's `config`, by the partitions it registered.
    let of = async |name: &str| {
        let row = scatter_log_postgres::registry::find(&db, Some(TENANT), name).await;
        row.unwrap().unwrap().partition
    };
    let (pages, accounts, tenants) = (of("pages").await, of("accounts").await, of("config").await);
    let id = scatter_log_postgres::ids::partition_to_db;
    lose(&db, accounts, None).await;
    db.batch_execute(&format!(
        "ALTER TABLE log.partition DISABLE TRIGGER USER;
         UPDATE log.partition SET history = 'latest' WHERE partition = {};
         DROP TABLE log.record_{pages:016x};
         DELETE FROM log.partition WHERE partition = {};
         ALTER TABLE log.partition ENABLE TRIGGER USER",
        id(accounts),
        id(pages)
    ))
    .await
    .unwrap();
    let e = rebuilt(&database, false).await.unwrap_err();
    for part in [
        format!("`pages` of `{TENANT}` ({pages:#018x}) is gone, the whole partition"),
        format!("`accounts` of `{TENANT}` ({accounts:#018x}) lacks 1 record"),
    ] {
        assert!(e.contains(&part), "`{part}` in: {e}");
        let e = export(&database, Backup, Some(TENANT), &out).await;
        assert!(format!("{:#}", e.unwrap_err()).contains(&part));
        assert!(!verified(&out).await);
    }
    db.batch_execute(&format!(
        "ALTER TABLE log.partition DISABLE TRIGGER USER;
         DROP TABLE log.record_{tenants:016x};
         DELETE FROM log.partition WHERE partition = {};
         ALTER TABLE log.partition ENABLE TRIGGER USER",
        id(tenants)
    ))
    .await
    .unwrap();
    let gone = format!("`config` of `{TENANT}` is gone, the whole partition");
    let e = export(&database, Backup, None, &out).await.unwrap_err();
    assert!(format!("{e:#}").contains(&gone), "{e:#}");
    assert_eq!(beside(&out, true).await.problems, [gone]);
    // One tenant's bundle is verified under the key chain that partition held.
    let e = export(&database, Backup, Some(TENANT), &tenant).await;
    let e = format!("{:#}", e.unwrap_err());
    assert!(e.contains("has no config partition"), "{e}");

    // The farm: nothing is replayed without it, whatever is accepted, and before anything
    // is emptied. What there is can still be written to a bundle, which no restore takes.
    let farm = offset_of(&db, config, "farm").await;
    lose(&db, config, Some(&farm)).await;
    let shown = "SELECT count(*)::text FROM view.registry";
    let before = rows(&database, shown).await;
    for accepted in [false, true] {
        let e = rebuilt(&database, accepted).await.unwrap_err();
        assert!(e.contains("--accept-lost does not help"), "{e}");
    }
    assert_eq!(rows(&database, shown).await, before);
    assert_eq!(status::views(&database).await.unwrap(), "whole");
    let e = export(&database, Backup, None, &out).await.unwrap_err();
    assert!(format!("{e:#}").contains("wrote everything"), "{e:#}");
    assert!(!verified(&out).await);
    args.database = fresh_database("tsrests_none").await;
    let e = format!("{:#}", restore::restore(&args).await.unwrap_err());
    assert!(e.contains("--accept-lost does not help"), "{e}");
    let made = "SELECT nspname::text FROM pg_namespace WHERE nspname IN ('log', 'ops')";
    assert!(rows(&args.database, made).await.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The epoch of the cache, and the next number of each sequence of `ops` and `private` whose
/// numbers a column of theirs takes.
async fn numbers(database: &str) -> Vec<(String, i64)> {
    let c = triplespace_cli::common::connect(database).await.unwrap();
    let mut out = vec![(
        "ops.cache_epoch".to_string(),
        triplespace_cache::epoch::read(&c).await.unwrap(),
    )];
    for table in [
        "ops.purge",
        "ops.delivery",
        "ops.projection_work",
        "private.inbox",
    ] {
        let sql = format!("SELECT nextval(pg_get_serial_sequence('{table}', 'id'))");
        out.push((
            table.to_string(),
            c.query_one(&sql, &[]).await.unwrap().get(0),
        ));
    }
    out
}

/// 0103 §1 (A25); 0032 §6 (A29); 0119 §6 (A18); 01 §8.2: what readers and caches remember of
/// the instance a backup was taken of is nothing a restored one gives. A stream that was on is
/// served again once a worker has run. A position in it from before is refused as an expired
/// one is, and so is one in a stream that was first turned on after the backup, in both. The
/// cache epoch, a purge's ID and a notification's are past any the other instance has given
/// since.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_restored_instance_repeats_no_number_the_other_gave() {
    use triplespace_cli::settings;
    use triplespace_rdf::updates;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let original = fresh_database("tsrepeats_from").await;
    let dir = made("tsrepeats", &original).await;
    settings::run(settings::Settings::Set(settings::Set {
        at: settings::Where {
            database: original.clone(),
            tenant: Some(TENANT.into()),
            instance: false,
            key_file: dir.join("triplespace.key"),
        },
        key: "updates.enabled".into(),
        value: "true".into(),
        default: false,
        lock: false,
        tenancy: false,
        summary: None,
    }))
    .await
    .unwrap();
    let all = log_bundle::Scope::Backup;
    let head = async |database: &str| {
        let c = triplespace_cli::common::connect(database).await.unwrap();
        updates::head(&c, TENANT).await.unwrap().map(|h| h.cursor)
    };
    // What a running server does every minute, and what its workers do.
    let follow_the_setting = async |database: &str| {
        let c = triplespace_cli::common::connect(database).await.unwrap();
        updates::reconcile(&c).await.unwrap();
    };
    let work = async |database: &str| {
        let app = running(database).await;
        app.work_until_idle(1000).await.unwrap();
    };
    let restored = async |bundle: &std::path::Path, name: &str| {
        let database = fresh_database(name).await;
        restore::restore(&restore::Restore {
            database: database.clone(),
            bundle: bundle.to_path_buf(),
            shares: vec![],
            without_private: true,
            blob_dir: None,
            without_blobs: false,
            accept_lost: false,
        })
        .await
        .unwrap();
        database
    };

    // A restriction, whose purge the replay of its record queues again.
    let mut owner = app(&original).await;
    log_in(&mut owner).await;
    let token = owner.csrf().await;
    let r = owner
        .rest(
            "PUT",
            "/acl/namespace/4",
            Some(json!({"restrictions": {"read": {"group": "user"}}, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // One backup before the stream is turned on, and one after; the instance then goes on,
    // and is rebuilt.
    let (off, on) = (dir.join("off"), dir.join("on"));
    export(&original, all, None, &off).await.unwrap();
    follow_the_setting(&original).await;
    work(&original).await;
    let position = head(&original).await.expect("the stream is on");
    export(&original, all, None, &on).await.unwrap();
    rebuilt(&original, false).await.unwrap();
    let given = numbers(&original).await;
    let stands = "SELECT tenant, epoch::text, filled::text, c.cache::text
                    FROM ops.tenant_epoch, (SELECT epoch AS cache FROM ops.cache_epoch) c
                   ORDER BY tenant";
    let left = rows(&original, stands).await;

    let was_on = restored(&on, "tsrepeats_on").await;
    assert_eq!(head(&was_on).await, None, "nothing is filled yet");
    let was_off = restored(&off, "tsrepeats_off").await;
    follow_the_setting(&was_off).await;
    let mut epochs = vec![position.epoch];
    for database in [&was_on, &was_off] {
        work(database).await;
        let now = head(database).await.expect("the stream is served again");
        assert!(!epochs.contains(&now.epoch), "{now} beside {epochs:?}");
        epochs.push(now.epoch);
        let mut reader = app(database).await;
        let gone = reader
            .rest("GET", &format!("/updates?from={position}"), None)
            .await;
        assert_eq!(gone.status, StatusCode::GONE, "{}", gone.body);
        assert_eq!(gone.body["code"], "ts-updates-gone");
        assert_eq!(gone.body["cursor"], now.to_string());
        let on = reader
            .rest("GET", &format!("/updates?from={now}"), None)
            .await;
        assert_eq!(on.status, StatusCode::OK, "{}", on.body);
        for ((what, here), (_, there)) in numbers(database).await.iter().zip(&given) {
            assert!(here > there, "{what}: {here} here, and {there} there");
        }
        // What reads the purges from the last it saw there reads here those of the replay.
        let purges = "SELECT min(id)::text FROM ops.purge WHERE tag = 'ns:4'";
        let first: i64 = rows(database, purges).await[0][0]
            .as_deref()
            .expect("the replay queued the restriction's purge")
            .parse()
            .unwrap();
        let seen = given.iter().find(|(t, _)| t == "ops.purge").unwrap().1;
        assert!(first > seen, "{first} here, and {seen} there");
    }
    // No restore reaches the instance the backup was taken of.
    assert_eq!(rows(&original, stands).await, left);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §8.2, §8.3 (0006 A82, A83; 0103 A24): a record lost from a partition that is never
/// compacted leaves its leaf, over which every root still verifies. Every bundle that lacks
/// it is written, and named as lacking it; `verify` fails it; a restore and a rebuild refuse
/// it before they touch anything, and go on without it where they are told to.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_lost_record_is_named_and_never_passed_over() {
    use log_bundle::Scope::{Backup, Export};
    use scatter_integrity::verify::Problem;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database("tslost_from").await;
    let dir = made("tslost", &database).await;
    let mut c = app(&database).await;
    log_in(&mut c).await;
    let token = c.csrf().await;
    for n in 0..5 {
        let r = c
            .api_post(&format!(
                "action=edit&title=Kept&text=Text%20{n}.&token={}",
                enc(&token)
            ))
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
    }

    // A bundle of each scope, while the log is whole.
    let scopes = [
        ("whole", Backup, None),
        ("tenant", Backup, Some(TENANT)),
        ("export", Export, Some(TENANT)),
    ];
    let out = dir.join("out");
    for (what, scope, tenant) in scopes {
        export(&database, scope, tenant, &out).await.unwrap();
        assert!(verified(&out).await, "{what}");
        let opened = scatter_integrity::bundle::Bundle::open(&out).unwrap();
        assert_eq!(opened.lost().unwrap(), [], "{what}");
        if what == "tenant" {
            let checked = beside(&out, true).await;
            assert!(checked.said[0].starts_with("one tenant's"), "{checked:?}");
        }
    }

    let db = triplespace_cli::common::connect(&database).await.unwrap();
    let of = async |name: &str| {
        scatter_log_postgres::registry::find(&db, Some(TENANT), name)
            .await
            .unwrap()
            .unwrap()
    };
    let (actors, pages) = (of("actors").await, of("pages").await);
    assert!(actors.next_offset > 0 && pages.next_offset >= 5);
    lose(&db, actors.partition, None).await;
    lose(&db, pages.partition, Some("1, 2, 4")).await;

    let gone = [
        Problem::Lost { first: 1, last: 2 },
        Problem::Lost { first: 4, last: 4 },
    ];
    for (what, scope, tenant) in scopes {
        let e = export(&database, scope, tenant, &out).await.unwrap_err();
        let said = format!("{e:#}");
        for part in [
            "the log has lost records".to_string(),
            format!("`pages` of `{TENANT}`"),
            "lacks 3 records, at offsets 1 to 2, 4".to_string(),
        ] {
            assert!(said.contains(&part), "{what}, `{part}` in: {said}");
        }
        // Everything there is was written, and `verify` fails it for the records alone: a
        // tenant's export states no policy but the signed `graph:` record's.
        assert!(!verified(&out).await, "{what}");
        let level = log_bundle::VerifyLevel::Bodies;
        let reports = log_bundle::verify(&verify_args(&out, level)).await.unwrap();
        for (p, r) in &reports {
            let ours = p.registry.as_ref().is_none_or(|r| r.tenant.is_some());
            match p.name.as_str() {
                "pages" if ours => assert_eq!(r.problems, gone, "{what}"),
                "actors" if ours => {
                    let last = actors.next_offset - 1;
                    assert_eq!(r.problems[0], Problem::Lost { first: 0, last }, "{what}");
                    assert_eq!(r.lost, actors.next_offset, "{what}");
                }
                _ => assert_eq!(r.lost, 0, "{what}: {}", p.name),
            }
        }
        if scope == Backup {
            assert_eq!(beside(&out, true).await.problems, Vec::<String>::new());
        }
    }

    // A MediaWiki dump leaves a lost revision out of its page, and says so.
    let mediawiki = dir.join("mediawiki");
    let e = triplespace_cli::mediawiki_dump::run(triplespace_cli::mediawiki_dump::MediawikiDump {
        database: database.clone(),
        tenant: TENANT.into(),
        out: mediawiki.clone(),
        reader: None,
    })
    .await
    .unwrap_err();
    assert!(e.to_string().contains("lacks 3 records"), "{e:#}");
    assert!(mediawiki.join("manifest.json").exists());

    // The views still show what the records held, and a rebuild would be the end of it.
    let shown = "SELECT revid::text FROM view.activity WHERE tenant = 'lbwiki' ORDER BY revid";
    let before = rows(&database, shown).await;
    let said = rebuilt(&database, false).await.unwrap_err();
    assert!(
        said.contains("nothing was rebuilt") && said.contains("--accept-lost"),
        "{said}"
    );
    assert_eq!(rows(&database, shown).await, before);
    assert_eq!(status::views(&database).await.unwrap(), "whole");

    // The damaged log's own backup is refused before the database is touched, and is
    // restored without the records where that is said.
    export(&database, Backup, None, &out).await.unwrap_err();
    let restored = fresh_database("tslost_to").await;
    let mut args = restore::Restore {
        database: restored.clone(),
        bundle: out.clone(),
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    };
    let said = format!("{:#}", restore::restore(&args).await.unwrap_err());
    assert!(
        said.contains("lacks 3 records") && said.contains("--accept-lost"),
        "{said}"
    );
    let made = "SELECT nspname::text FROM pg_namespace WHERE nspname IN ('log', 'ops')";
    assert!(rows(&restored, made).await.is_empty());
    args.accept_lost = true;
    let done = restore::restore(&args).await.unwrap();
    let records: Vec<(u64, u64)> = done
        .lost
        .iter()
        .map(|l| (l.partition.unwrap(), l.records()))
        .collect();
    let want = [(actors.partition, actors.next_offset), (pages.partition, 3)];
    assert!(
        records.len() == 2 && want.iter().all(|w| records.contains(w)),
        "{records:?}"
    );
    let after = rows(&restored, shown).await;
    assert!(after.len() < before.len(), "{after:?} of {before:?}");

    // They stay lost there, and are not passed over either.
    rebuilt(&restored, false).await.unwrap_err();
    rebuilt(&restored, true).await.unwrap();
    assert_eq!(rows(&restored, shown).await, after);
    export(&restored, Backup, None, &out).await.unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
}
