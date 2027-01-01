//! A partition is made while the wiki is read and edited (03 §2.1; 0013 A138): `tenant
//! create` and `source add` wait for no one that reads the log or writes it, and nobody
//! waits for them; and nothing in the server keeps the log open while it waits for another of
//! its own connections (03 §6.2), which the database cannot tell from one that is busy.

use super::erasure::second_tenant;
use super::moves::{moderated, save};
use super::waits::{waiting, waits};
use super::*;
use std::time::Duration;
use triplespace_cli::source;

/// How long what must not wait is given.
const SOON: Duration = Duration::from_mins(1);

/// Declares the source `name` on the tenant.
pub(super) async fn add_source(database: &str, name: &str) {
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: source::At {
                key_file: key_file(database),
                database: database.into(),
                tenant: TENANT.into(),
            },
            name: name.into(),
            reason: "the test".into(),
        },
        label: name.to_uppercase(),
        types: vec!["Q=item".into()],
        iri: format!("https://{name}.example/entity/{{upstream_id}}"),
        api: None,
        entity_data: None,
        revision_ids: true,
        licence: Some("CC0-1.0".into()),
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await
    .expect("source add");
}

/// 03 §2.1; 0013 A138: a tenant and a source are made while a backup reads the whole log and
/// an edit stands uncommitted, and pages are saved while each is made and after.
#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_and_a_source_are_made_beside_a_reader_and_an_edit() {
    use scatter_ingest::write::{Attestation, Request as Write, write_operation};
    use scatter_projection::Backend as _;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _) = moderated("newpartitions").await;
    let id = item(&mut alice, "Open", &enc(&token)).await;
    // The reader: what a backup and `pg_dump` hold for as long as they run.
    let mut reader = direct(&database).await;
    let read = reader.transaction().await.unwrap();
    let before: i64 = read
        .query_one("SELECT count(*) FROM log.record", &[])
        .await
        .unwrap()
        .get(0);
    assert!(before > 0);
    // The edit, which holds the item's partition.
    let store = app.store();
    let mut edit = store.begin().await.unwrap();
    let op =
        serde_json::from_value(json!({"op": "add", "id": id, "labels": {"de": "Offen"}})).unwrap();
    write_operation(
        store,
        app.pipeline(),
        &mut edit,
        &Write::new(
            TENANT,
            Attestation::by("local:7"),
            triplespace_api_action::edit::now_micros(),
        ),
        &op,
        scatter_providers::Registry::default_registry(),
    )
    .await
    .unwrap();

    let made = async {
        add_source(&database, "first").await;
        second_tenant(&database, "newpartitions").await;
        add_source(&database, "second").await;
    };
    let saved = async {
        for n in 0..6 {
            save(&mut alice, &token, &format!("Project:Beside {n}"), "Saved.").await;
        }
    };
    let both = Box::pin(async { tokio::join!(made, saved) });
    tokio::time::timeout(SOON, both)
        .await
        .expect("neither waits for the reader or for the edit");
    store.commit(edit).await.unwrap();
    read.commit().await.unwrap();
    save(&mut alice, &token, "Project:Beside 0", "Saved again.").await;
    let tables: i64 = direct(&database)
        .await
        .query_one(
            "SELECT count(*) FROM log.partition p JOIN pg_inherits i
                 ON i.inhparent = 'log.record'::regclass
                AND i.inhrelid = to_regclass('log.record_' || lpad(to_hex(p.partition), 16, '0'))
              WHERE p.tenant = 'beta' OR p.name IN ('source/first', 'source/second')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(tables, 8, "the tenant's six and each source's");
}

/// 03 §6.2; 0013 A138: the server's catch-up reads the log on one connection and writes on
/// another. While the second waits for a composition, the first keeps nothing open.
#[tokio::test(flavor = "multi_thread")]
async fn the_catch_up_keeps_nothing_open_while_it_waits() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _) = moderated("catchupwaits").await;
    save(&mut alice, &token, "Project:Behind", "Not yet addressed.").await;
    let db = direct(&database).await;
    // Somebody else composes every partition.
    let mut other = direct(&database).await;
    let held = other.transaction().await.unwrap();
    for r in &db
        .query("SELECT partition FROM log.partition", &[])
        .await
        .unwrap()
    {
        let partition = scatter_log_postgres::ids::partition_from_db(r.get(0)).to_string();
        held.execute(
            "SELECT pg_advisory_xact_lock(hashtext('composition'), hashtext($1))",
            &[&partition],
        )
        .await
        .unwrap();
    }
    let catch_up = tokio::spawn({
        let app = app.clone();
        async move { app.catch_up_async().await }
    });
    waiting(&db, 1).await;
    let open: Vec<String> = db
        .query(
            "SELECT DISTINCT a.query FROM pg_stat_activity a
               JOIN pg_locks l USING (pid) JOIN pg_class c ON c.oid = l.relation
              WHERE a.datname = current_database() AND a.state = 'idle in transaction'
                AND c.relnamespace = 'log'::regnamespace",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(open, [""; 0], "the log is kept open");
    assert_eq!(waits(&db).await, 1);
    held.commit().await.unwrap();
    assert!(catch_up.await.unwrap().unwrap() > 0, "it goes on");
}
