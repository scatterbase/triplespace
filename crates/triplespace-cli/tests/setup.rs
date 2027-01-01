//! `instance setup` leading into `tenant setup`, end to end against Postgres (0018 A36):
//! the answers create the instance and its primary tenant as `instance create` would, then
//! a second tenant, which is refused its host until it is free and needs the auth base;
//! each owner's password is set from the answer. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.

use tokio_postgres::{Config, NoTls};
use triplespace_cli::provision;
use triplespace_cli::setup::{self, Scripted};

const DB: &str = "tssetup_test";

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

#[tokio::test]
#[allow(clippy::too_many_lines)] // one scripted session, read top to bottom
async fn instance_setup_creates_the_instance_then_more_tenants() {
    if admin_config().is_none() {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tssetup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key_file = dir.join("triplespace.key");
    let _ = std::fs::remove_file(&key_file);

    let mut p = Scripted::new([
        // The database: one that cannot be reached is asked again.
        "postgres://nobody@127.0.0.1:1/none",
        database.as_str(),
        "",
        // The instance.
        "myfarm",
        "",
        // Its primary tenant.
        "",
        "alpha",
        "alpha.example",
        "Alpha Wiki",
        "Alice",
        "alice-secret-1234",
        "alice-secret-1234",
        // The farm base, the primary's; then the summary.
        "",
        "y",
        // Another wiki: yes, by `tenant setup`, its database and key already known.
        "y",
        "",
        "",
        // The auth host, which cannot be the primary's.
        "alpha.example",
        "auth.example",
        "",
        "beta",
        "alpha.example",
        "beta.example",
        "",
        "Bob",
        "",
        "y",
        "n",
    ]);
    setup::instance_setup(
        &mut p,
        setup::InstanceSetup {
            database: None,
            key_file: key_file.clone(),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}\n{}", p.transcript.join("\n")));
    assert!(p.finished(), "{}", p.transcript.join("\n"));
    let warnings = p.warnings();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert!(warnings[0].starts_with("cannot use that database"));
    assert!(warnings[1].contains("the host of `alpha`"));
    assert!(warnings[2].contains("the host of `alpha`"));
    assert!(
        p.transcript
            .iter()
            .any(|l| l.starts_with("triplespace instance create")),
        "the summary shows the equivalent command"
    );

    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let farm = triplespace_cli::common::farm_of(&client).await.unwrap();
    assert_eq!(farm.slug, "myfarm");
    assert_eq!(farm.base, "https://alpha.example");
    let tenants = triplespace_projections::tenants::tenants(&client)
        .await
        .unwrap();
    let mut slugs: Vec<_> = tenants
        .iter()
        .map(|t| (t.slug.as_str(), t.base.as_str()))
        .collect();
    slugs.sort_unstable();
    assert_eq!(
        slugs,
        [
            ("alpha", "https://alpha.example"),
            ("beta", "https://beta.example")
        ]
    );
    assert_eq!(
        triplespace_projections::tenants::primary(&client)
            .await
            .unwrap()
            .as_deref(),
        Some("alpha")
    );
    // Alice's password was set from her answer; Bob, who gave none, has none yet.
    let passwords: i64 = client
        .query_one("SELECT count(*) FROM private.password", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(passwords, 1);

    // Setting up again on the same database finds the instance and goes on to a tenant.
    let mut again = Scripted::new([database.as_str(), "n"]);
    let refused = setup::instance_setup(
        &mut again,
        setup::InstanceSetup {
            database: None,
            key_file: key_file.clone(),
        },
    )
    .await;
    assert!(
        refused.is_err(),
        "the script ends before a database is chosen"
    );
    assert_eq!(
        again.warnings(),
        ["this database already holds an instance"]
    );

    // Beta is erased, and its address asked for again: it was used, and is taken only where
    // a new use is declared (08 §1.1; 0111 A6).
    triplespace_cli::settings::run(triplespace_cli::settings::Settings::Set(
        triplespace_cli::settings::Set {
            at: triplespace_cli::settings::Where {
                key_file: key_file.clone(),
                database: database.clone(),
                tenant: None,
                instance: true,
            },
            key: "tenants.delete_grace_days".into(),
            value: "0".into(),
            default: false,
            lock: false,
            tenancy: false,
            summary: None,
        },
    ))
    .await
    .unwrap();
    let owner = format!(
        "{}:1",
        triplespace_cli::common::issuer_of(&client, "alpha")
            .await
            .unwrap()
    );
    provision::file(
        &database,
        &owner,
        &provision::Ask::on("delete", "beta"),
        None,
    )
    .await
    .unwrap();
    let provisioner = provision::Provisioner {
        database: database.clone(),
        accounts_database: database.clone(),
        key: triplespace_cli::tenant::current_key(&client, &key_file)
            .await
            .unwrap(),
        auth_base: None,
    };
    assert_eq!(provisioner.pass().await.unwrap().len(), 2, "and erased");
    let beta = ["", "beta", "beta.example", "", "Bob", ""];
    let mut p = Scripted::new(
        // The database, the key and the auth host as given.
        ["", "", ""]
            .into_iter()
            .chain(beta)
            .chain([""])
            .chain(beta)
            .chain(["y", "y", "n"]),
    );
    setup::tenant_setup(
        &mut p,
        setup::TenantSetup {
            database: Some(database.clone()),
            key_file,
            auth_base: Some("https://auth.example".into()),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e:#}\n{}", p.transcript.join("\n")));
    let said = p.transcript.join("\n");
    assert!(p.finished(), "{said}");
    assert_eq!(
        said.matches("An address is used once, and the slug `beta` and the host")
            .count(),
        2,
        "{said}"
    );
    assert!(
        said.contains("Then the wiki needs another slug or host."),
        "not by default: {said}"
    );
    assert!(said.contains("    --new-use"), "{said}");
    let beta = triplespace_projections::tenants::tenant(&client, "beta")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((beta.status.as_str(), beta.host_use), ("active", 2));
}
