//! An owner's password that could not be set refuses `instance create` and `tenant create`
//! before anything is written (0018 A46; 08 §1.1), and the variable set to nothing gives
//! none. Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tokio_postgres::{Client, Config, NoTls};
use triplespace_cli::{common, instance, tenant};

const DB: &str = "tsownerpassword_test";

fn admin_config() -> Option<Config> {
    let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return None;
    };
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn connected(config: &Config) -> Client {
    let (client, connection) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// An empty database, and a key file's path in an empty directory.
async fn empty(admin: &Config, name: &str) -> (String, PathBuf) {
    let db = triplespace_db::scratch::name(&format!("{DB}_{name}"));
    let admin = connected(admin).await;
    let _ = admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"))
        .await;
    admin
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(&db);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let database = url
        .rsplit_once('/')
        .map(|(head, _)| format!("{head}/{db}"))
        .unwrap();
    let dir = std::env::temp_dir().join(format!("{DB}-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (database, dir.join("triplespace.key"))
}

/// `triplespace instance create`, with `TRIPLESPACE_OWNER_PASSWORD` as given.
fn create_instance(database: &str, key_file: &Path, password: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_triplespace"))
        .args(["instance", "create", "--farm-slug", "testfarm"])
        .args(["--tenant", "alpha", "--base", "https://alpha.example"])
        .args(["--owner-name", "Owner"])
        .env("TRIPLESPACE_DATABASE_URL", database)
        .env("TRIPLESPACE_KEY_FILE", key_file)
        .env("TRIPLESPACE_OWNER_PASSWORD", password)
        .env_remove("TRIPLESPACE_ENV_FILE")
        .current_dir(key_file.parent().unwrap())
        .stdin(Stdio::null())
        .output()
        .expect("it runs")
}

async fn count(client: &Client, sql: &str) -> i64 {
    client.query_one(sql, &[]).await.expect("a count").get(0)
}

/// 0018 A46; 08 §1.1: a short password leaves the database as it was, not even migrated,
/// and no key file, so that the same command with a good one then creates the instance.
#[tokio::test]
async fn a_short_password_creates_no_instance() {
    let Some(admin) = admin_config() else { return };
    let (database, key_file) = empty(&admin, "instance").await;
    let refused = create_instance(&database, &key_file, "seven77");
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{said}");
    assert!(
        said.contains("the owner's password") && said.contains("at least 8 characters"),
        "{said}"
    );
    assert!(!key_file.exists(), "a key file was written");
    let client = connected(&database.parse().unwrap()).await;
    let schemas = count(
        &client,
        "SELECT count(*) FROM pg_namespace WHERE nspname IN ('log', 'view', 'private', 'ops')",
    )
    .await;
    assert_eq!(schemas, 0, "the database was migrated");

    let created = create_instance(&database, &key_file, "eight888");
    let said = String::from_utf8_lossy(&created.stderr);
    assert!(created.status.success(), "{said}");
    assert_eq!(
        count(&client, "SELECT count(*) FROM private.password").await,
        1
    );
}

/// 0018 A46; 08 §1.1: the variable set to nothing gives no password.
#[tokio::test]
async fn an_empty_variable_is_no_password() {
    let Some(admin) = admin_config() else { return };
    let (database, key_file) = empty(&admin, "empty").await;
    let created = create_instance(&database, &key_file, "");
    let said = String::from_utf8_lossy(&created.stderr);
    assert!(created.status.success(), "{said}");
    let said = String::from_utf8_lossy(&created.stdout);
    assert!(said.contains("the owner has no password yet"), "{said}");
    let client = connected(&database.parse().unwrap()).await;
    assert_eq!(
        count(&client, "SELECT count(*) FROM private.password").await,
        0
    );
}

/// 0018 A46; 08 §1.1; 0101 §1: a later tenant is refused for a short password, and for any
/// where logins come only from external identities, with nothing appended to the log; without
/// a password it is created.
#[tokio::test]
async fn a_password_that_cannot_be_set_creates_no_tenant() {
    let Some(admin) = admin_config() else { return };
    let (database, key_file) = empty(&admin, "tenant").await;
    instance::create_with(
        instance::Create {
            database: database.clone(),
            key_file: key_file.clone(),
            farm_slug: "testfarm".into(),
            farm_base: None,
            tenancy: "isolated".into(),
            tenant: "alpha".into(),
            base: "https://alpha.example".into(),
            name: None,
            providers: vec![],
            adopt: None,
            owner: None,
            owner_name: "Owner".into(),
            owner_password_file: None,
        },
        None,
    )
    .await
    .expect("instance create");
    let client = common::connect(&database).await.unwrap();
    let create = |password: Option<&'static str>| {
        tenant::create_with(
            tenant::Create {
                database: database.clone(),
                key_file: key_file.clone(),
                tenant: "beta".into(),
                base: "https://beta.example".into(),
                name: None,
                adopt: None,
                owner: None,
                owner_name: "Owner".into(),
                owner_password_file: None,
                operator: None,
                auth_base: Some("https://auth.example".into()),
                owner_login_of: None,
                new_use: false,
            },
            password,
        )
    };
    let records = "SELECT count(*) FROM log.record";
    let before = count(&client, records).await;

    let e = create(Some("seven77")).await.expect_err("a short password");
    assert!(format!("{e:#}").contains("at least 8 characters"), "{e:#}");
    assert_eq!(count(&client, records).await, before);

    client
        .execute(
            "INSERT INTO view.registry (tenant, kind, code, config, \"offset\")
             VALUES ('', 'site', 'login.external_required', $1, 0)",
            &[&serde_json::json!({"kind": "site", "value": true})],
        )
        .await
        .expect("the instance setting");
    let e = create(Some("eight888"))
        .await
        .expect_err("no login of its own");
    assert!(
        format!("{e:#}").contains("login.external_required"),
        "{e:#}"
    );
    assert_eq!(count(&client, records).await, before);

    create(None).await.expect("a tenant without a password");
    assert!(count(&client, records).await > before);
    let tenants = triplespace_projections::tenants::tenants(&client)
        .await
        .unwrap();
    assert!(tenants.iter().any(|t| t.slug == "beta"));
}
