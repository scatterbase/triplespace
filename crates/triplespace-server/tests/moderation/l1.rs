//! The `e:` key and L1's consumer of the purge queue (03 §9.4, §9.6 step 2, §12.1; 0119
//! §4, A5): an entity read once is kept in Valkey at its versions and served from there,
//! as it would be served composed; a write moves its version and so its key; a purge of
//! its tag deletes every key of it; a server that finds another composing it waits for
//! the entry the other writes (0119 §6, A6). Needs `TRIPLESPACE_TEST_VALKEY_URL` beside the
//! database; vacuous without it.

use super::*;
use triplespace_cache::L1;

/// L1 on `app`, at the database's cache epoch as the server takes it at start, with the
/// purge consumer's position made at the queue's end; `None` without a test Valkey.
pub(super) async fn with_l1(app: &App, database: &str) -> Option<L1> {
    let url = std::env::var("TRIPLESPACE_TEST_VALKEY_URL").ok()?;
    let l1 = L1::new(&triplespace_cache::settings::Checked {
        url,
        password: None,
        ca: None,
        timeout: triplespace_cache::settings::DEFAULT_TIMEOUT,
        failures: vec![],
    })
    .unwrap();
    assert!(l1.probe().await, "the test Valkey answers");
    let db = direct(database).await;
    l1.set_epoch(triplespace_cache::epoch::read(&db).await.unwrap());
    assert!(app.set_l1(l1.clone()));
    triplespace_api_action::l1_purge::pass(app.pool(), &l1)
        .await
        .unwrap();
    Some(l1)
}

/// The `e:` key `id` is kept under now.
pub(super) async fn e_key(l1: &L1, database: &str, id: &str) -> String {
    let db = direct(database).await;
    let versions = triplespace_projections::read::versions(&db, TENANT, &[id.to_string()])
        .await
        .unwrap();
    let vis: i64 = db
        .query_opt(
            "SELECT epoch FROM ops.visibility_epoch WHERE tenant = $1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .map_or(0, |r| r.get(0));
    triplespace_api_action::entity_cache::key_of(l1.epoch(), TENANT, id, &versions[id], vis)
        .unwrap()
}

/// Runs L1's purge consumer until the queue is consumed.
pub(super) async fn purge_l1(app: &App, l1: &L1) {
    while triplespace_api_action::l1_purge::pass(app.pool(), l1)
        .await
        .unwrap()
        > 0
    {}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_entity_is_served_from_l1_at_its_versions() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1entity").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let t = alice.csrf().await;
    let q = item(&mut alice, "Cached item", &enc(&t)).await;
    let read = format!("action=wbgetentities&ids={q}");

    // 03 §12.1: read once, the entity is kept under its key; read again, it is served
    // from there as it was served composed.
    let first = alice.api(&read).await;
    let k = e_key(&l1, &database, &q).await;
    let kept = l1.get(&k).await.expect("kept under its key");
    let second = alice.api(&read).await;
    assert_eq!(first["entities"], second["entities"]);

    // What is served is what the key holds.
    let mut composed: triplespace_api_action::entity_json::Composed =
        serde_json::from_slice(&kept).unwrap();
    composed.lastrevid = Some(987_654);
    assert!(
        l1.set(
            &k,
            &serde_json::to_vec(&composed).unwrap(),
            std::time::Duration::from_mins(1)
        )
        .await
    );
    let served = alice.api(&read).await;
    assert_eq!(served["entities"][&q]["lastrevid"], 987_654, "{served}");

    // 03 §9.3: a write moves the version, and with it the key: the entry is never found
    // again.
    let edit = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Changed&token={}",
            enc(&t)
        ))
        .await;
    assert!(edit.get("error").is_none(), "{edit}");
    let after = alice.api(&read).await;
    assert_ne!(after["entities"][&q]["lastrevid"], 987_654, "{after}");
    assert_eq!(
        after["entities"][&q]["descriptions"]["en"]["value"], "Changed",
        "{after}"
    );
    let moved = e_key(&l1, &database, &q).await;
    assert_ne!(moved, k);
    assert!(l1.get(&moved).await.is_some());

    // 03 §9.6 step 2: a purge of the entity's tag deletes every key of it, under every
    // version, and leaves another entity's.
    let other = item(&mut alice, "Other item", &enc(&t)).await;
    alice
        .api(&format!("action=wbgetentities&ids={other}"))
        .await;
    let other_key = e_key(&l1, &database, &other).await;
    assert!(l1.get(&other_key).await.is_some());
    let db = direct(&database).await;
    db.execute(
        "INSERT INTO ops.purge (tenant, tag, reason) VALUES ($1, $2, 'erase')",
        &[&TENANT, &format!("entity:{q}")],
    )
    .await
    .unwrap();
    purge_l1(&app, &l1).await;
    assert!(l1.get(&k).await.is_none());
    assert!(l1.get(&moved).await.is_none());
    assert!(l1.get(&other_key).await.is_some());
}

// 03 §9.4: a read that misses while another server holds the lock on composing the entry
// waits for the entry that server writes, and serves it, rather than compose the entity
// itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_waits_for_the_server_composing_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("l1lock").await;
    let Some(l1) = with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    let t = alice.csrf().await;
    let q = item(&mut alice, "Locked item", &enc(&t)).await;
    let read = format!("action=wbgetentities&ids={q}");

    // The entry as another server would write it, told apart by its revision.
    alice.api(&read).await;
    let k = e_key(&l1, &database, &q).await;
    let mut composed: triplespace_api_action::entity_json::Composed =
        serde_json::from_slice(&l1.get(&k).await.expect("kept")).unwrap();
    composed.lastrevid = Some(424_242);
    l1.unlink(std::slice::from_ref(&k)).await.unwrap();

    // Another server holds the lock: the read waits.
    let lock_key = triplespace_cache::state::lock(&k);
    let held = l1
        .lock(&lock_key, std::time::Duration::from_mins(1))
        .await
        .unwrap()
        .expect("the lock is free");
    let reader = tokio::spawn(async move { alice.api(&read).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !reader.is_finished(),
        "the read waits while the lock is held"
    );

    // The holder writes its entry and lets go: the read serves it.
    assert!(
        l1.set(
            &k,
            &serde_json::to_vec(&composed).unwrap(),
            std::time::Duration::from_mins(1)
        )
        .await
    );
    l1.unlock(held).await;
    let served = reader.await.unwrap();
    assert_eq!(served["entities"][&q]["lastrevid"], 424_242, "{served}");
}
