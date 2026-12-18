//! `triplespace compact` (01 §6; 0013 §3, A96, A120): run from the command line over a
//! provider's mirror, it removes every record of each key in the range but the newest and
//! the one kept for the highest revision ID, batch by batch, and running it again removes
//! nothing more. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use serde_json::json;
use tokio_postgres::{Config, NoTls};
use triplespace_cli::{compact, instance, sync};

const DB: &str = "tscompactcli_test";
const HOST: &str = "librarybase.org";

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

/// An internetdomains-shaped dump: Q9 at `revid` with `label`, and P1.
fn dump(revid: u64, label: &str) -> String {
    let entities = [
        json!({"type": "item", "id": "Q9", "labels": {"en": {"language": "en", "value": label}},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {},
            "lastrevid": revid, "modified": "2026-10-01T00:00:00Z"}),
        json!({"type": "property", "id": "P1", "datatype": "string",
            "labels": {"en": {"language": "en", "value": "domain name"}},
            "descriptions": {}, "aliases": {}, "claims": {},
            "lastrevid": 3, "modified": "2026-10-01T00:00:00Z"}),
    ];
    let lines: Vec<String> = entities.iter().map(ToString::to_string).collect();
    format!("[\n{}\n]\n", lines.join(",\n"))
}

fn sync_args(database: &str, dump: std::path::PathBuf, version: &str) -> sync::Sync {
    sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: Some("internetdomains".into()),
        tenant: None,
        source: None,
        dump: Some(dump),
        version: Some(version.into()),
        snapshot: false,
        threshold: 1000,
        batch: 200,
        rejects: None,
        no_bootstrap: false,
        writers: sync::WRITERS,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: None,
    }
}

/// The records present in the mirror, by key.
async fn present(database: &str) -> Vec<(String, i64)> {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, _) = triplespace_cli::common::store(database, &farm).unwrap();
    let (partition, _) = scatter_ingest::compact::mirror_of(&store, "internetdomains")
        .await
        .unwrap()
        .expect("the mirror");
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client
        .query(
            "SELECT key, count(*) FROM log.record WHERE partition = $1
             GROUP BY key ORDER BY key",
            &[&scatter_log_postgres::ids::partition_to_db(partition)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

#[tokio::test]
async fn compact_from_the_command_line() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database().await;
    let dir = std::env::temp_dir().join(format!("tscompactcli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: "lbwiki".into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["internetdomains".into()],
        adopt: None,
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");

    // Two loads: Q9 changes between them, P1 does not.
    for (n, (revid, label, version)) in [
        (55, "example.org", "20261001"),
        (56, "example.com", "20261002"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.join(format!("dump{n}.json"));
        std::fs::write(&path, dump(revid, label)).unwrap();
        sync::run(sync_args(&database, path, version))
            .await
            .expect("sync");
    }
    // 01 §1.4: a mirror's sync is an instance job, so its records go to the instance
    // `log`, keyed by job ID, and none to the tenant's.
    let client = triplespace_cli::common::connect(&database).await.unwrap();
    let placed: Vec<(Option<String>, i64)> = client
        .query(
            "SELECT p.tenant, count(*) FROM log.record r
             JOIN log.partition p ON p.partition = r.partition
             WHERE p.name = 'log'
               AND r.key IN (SELECT job_id::text FROM view.job WHERE source = 'internetdomains')
             GROUP BY p.tenant",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(placed.len(), 1, "{placed:?}");
    assert!(
        placed[0].0.is_none() && placed[0].1 >= 4,
        "two jobs, each started and finished, in the instance log: {placed:?}"
    );
    let before = present(&database).await;
    let q9 = before
        .iter()
        .find(|(k, _)| k == "XDQ9")
        .unwrap_or_else(|| panic!("Q9 mirrored: {before:?}"))
        .1;
    assert!(q9 >= 2, "Q9 has a record from each load: {before:?}");

    let args = |provider: &str| compact::Compact {
        database: database.clone(),
        provider: provider.into(),
        from: 0,
        to: None,
        // One offset to a unit of work, so that every key is its own batch.
        window: 1,
    };
    compact::run(args("internetdomains")).await.unwrap();
    let after = present(&database).await;
    assert!(
        after.iter().all(|(_, n)| *n == 1),
        "the newest record of each key is kept: {after:?}"
    );
    assert_eq!(
        after.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        before.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        "no key is lost"
    );

    // Again: nothing more is removed.
    compact::run(args("internetdomains")).await.unwrap();
    assert_eq!(present(&database).await, after);

    // A provider the instance does not mirror is refused.
    let refused = compact::run(args("wikidata")).await.unwrap_err();
    assert!(refused.to_string().contains("has no mirror"), "{refused:#}");
    let _ = std::fs::remove_dir_all(&dir);
}
