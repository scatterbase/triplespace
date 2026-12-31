//! Integration tests against a real database (0033 §4, §15), named by
//! `TRIPLESPACE_TEST_DATABASE_URL`, a libpq-style URL for a role that may create
//! databases. Without it every test here passes vacuously and says so.

use std::sync::atomic::{AtomicU32, Ordering};

use scatter_integrity::checkpoint::Checkpoint;
use scatter_integrity::checkpoints::{CheckpointStore, checkpoint, segment_manifest};
use scatter_integrity::proof::{verify_consistency, verify_inclusion};
use scatter_log::body::{ATTESTATION, COMMENT, Part};
use scatter_log::conformance::{self, draft};
use scatter_log::header::Header;
use scatter_log::store::{LogStore, Slot};
use scatter_log::tree::{Segments, root_of};
use scatter_log_postgres::sequences::{self, Sequence};
use scatter_log_postgres::signer::{self, Cadence, SignError, Signed};
use scatter_log_postgres::{PgCheckpoints, PgLog, checkpoints, log, merkle, migrate};
use tokio_postgres::{Client, Config, NoTls};

static COUNTER: AtomicU32 = AtomicU32::new(0);
/// The scratch databases this thread made, dropped when the thread ends, whether its test
/// passed or panicked: the harness runs each test on a thread of its own. Per thread, not
/// per process: `DROP DATABASE … WITH (FORCE)` on another test's would terminate that
/// test's connections mid-run (SQLSTATE 57P01). `triplespace_db::scratch` does the same
/// for the triplespace crates, which this one cannot depend on.
#[derive(Default)]
struct Made(Vec<String>);

impl Drop for Made {
    fn drop(&mut self) {
        let names = std::mem::take(&mut self.0);
        let Ok(url) = std::env::var("TRIPLESPACE_TEST_DATABASE_URL") else {
            return;
        };
        if names.is_empty() {
            return;
        }
        // The test's runtime is gone by now: drop them on a thread with one of its own.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let Ok((client, connection)) = tokio_postgres::connect(&url, NoTls).await else {
                    return;
                };
                tokio::spawn(connection);
                for n in names {
                    let _ = client
                        .batch_execute(&format!("DROP DATABASE IF EXISTS {n} WITH (FORCE)"))
                        .await;
                }
            });
        })
        .join();
    }
}

thread_local! {
    static CREATED: std::cell::RefCell<Made> = std::cell::RefCell::new(Made::default());
}

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn connect(config: &Config) -> Client {
    let (client, connection) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            eprintln!("connection: {e}");
        }
    });
    client
}

/// A fresh, migrated database, and a client on it.
async fn fresh() -> Client {
    let admin = admin_config().expect("checked by the caller");
    let name = format!(
        "scatter_test_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    connect(&admin)
        .await
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    CREATED.with_borrow_mut(|c| c.0.push(name.clone()));
    let mut config = admin;
    config.dbname(&name);
    let client = connect(&config).await;
    migrate(&client).await.expect("migrate");
    client
}

/// Reconnects to the database a client is on.
async fn reconnect(client: Client) -> Client {
    let name: String = client
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    drop(client);
    let mut config = admin_config().unwrap();
    config.dbname(&name);
    connect(&config).await
}

fn skipped() -> bool {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return true;
    }
    false
}

/// Runs `sql`, which rewrites `log.{table}` as nothing but damage does: the triggers that
/// refuse it (0013 A126) are set aside while it runs, which only the tables' owner may do.
async fn rewritten(tx: &tokio_postgres::Transaction<'_>, table: &str, sql: &str) {
    tx.batch_execute(&format!(
        "ALTER TABLE log.{table} DISABLE TRIGGER append_only_update;
         {sql};
         ALTER TABLE log.{table} ENABLE TRIGGER append_only_update;"
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn conformance_suite() {
    if skipped() {
        return;
    }
    conformance::run(async || PgLog::new(fresh().await)).await;
    conformance::run_reopen(
        async || PgLog::new(fresh().await),
        async |s: PgLog<Client>| PgLog::new(reconnect(s.into_inner()).await),
    )
    .await;
}

#[tokio::test]
async fn a_rolled_back_append_releases_its_offset() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    {
        let tx = client.transaction().await.unwrap();
        let mut log = PgLog::new(&tx);
        log.create_partition(7, Segments::new(4).unwrap())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let root_before = {
        let tx = client.transaction().await.unwrap();
        let mut log = PgLog::new(&tx);
        log.append(7, draft(0)).await.unwrap();
        log.append(7, draft(1)).await.unwrap();
        tx.commit().await.unwrap();
        PgLog::new(reconnect_same(&client).await)
            .head(7)
            .await
            .unwrap()
    };
    {
        let tx = client.transaction().await.unwrap();
        let mut log = PgLog::new(&tx);
        let a = log.append(7, draft(2)).await.unwrap();
        assert_eq!(a.offset, 2);
        assert_eq!(
            log.head(7).await.unwrap().size,
            3,
            "visible inside the transaction"
        );
        tx.rollback().await.unwrap();
    }
    let head = PgLog::new(reconnect_same(&client).await)
        .head(7)
        .await
        .unwrap();
    assert_eq!(head.size, 2, "the offset was released");
    assert_eq!(head, root_before);
    let tx = client.transaction().await.unwrap();
    let a = PgLog::new(&tx).append(7, draft(2)).await.unwrap();
    assert_eq!(a.offset, 2, "and is taken again");
    tx.commit().await.unwrap();
}

async fn reconnect_same(client: &Client) -> Client {
    let name: String = client
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    let mut config = admin_config().unwrap();
    config.dbname(&name);
    connect(&config).await
}

/// 01 §4.1: two appenders on one partition at once, each on its own connection, interleave
/// under the append lock: every offset is taken once, and the persisted tree is the tree
/// of the leaves in offset order, with proofs across segment boundaries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_appenders_on_one_partition() {
    if skipped() {
        return;
    }
    let mut store = PgLog::new(fresh().await);
    store
        .create_partition(3, Segments::new(2).unwrap())
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for base in [0u64, 1000] {
        let mut s = PgLog::new(reconnect_same(store.client()).await);
        tasks.push(tokio::spawn(async move {
            let mut offsets = Vec::new();
            for n in base..base + 40 {
                offsets.push(s.append(3, draft(n)).await.unwrap().offset);
            }
            offsets
        }));
    }
    let mut offsets = Vec::new();
    for t in tasks {
        offsets.extend(t.await.unwrap());
    }
    offsets.sort_unstable();
    assert_eq!(offsets, (0..80).collect::<Vec<u64>>(), "every offset once");
    let mut leaves = Vec::new();
    for offset in 0..80 {
        leaves.push(store.read(3, offset).await.unwrap().leaf());
    }
    let want = root_of(&leaves);
    let head = store.head(3).await.unwrap();
    assert_eq!((head.size, head.root), (80, want));
    let client = store.client();
    assert_eq!(merkle::root(client, 3, 80).await.unwrap(), want);
    for index in [0, 3, 4, 37, 79] {
        let proof = merkle::inclusion_proof(client, 3, index, 80).await.unwrap();
        verify_inclusion(
            &leaves[usize::try_from(index).unwrap()],
            index,
            80,
            &proof,
            &want,
        )
        .unwrap_or_else(|e| panic!("index {index}: {e}"));
    }
}

#[tokio::test]
async fn merkle_nodes_give_roots_and_proofs() {
    if skipped() {
        return;
    }
    let mut store = PgLog::new(fresh().await);
    store
        .create_partition(1, Segments::new(2).unwrap())
        .await
        .unwrap();
    let mut leaves = Vec::new();
    for n in 0..21 {
        let a = store.append(1, draft(n)).await.unwrap();
        leaves.push(a.leaf);
        assert_eq!(a.root, root_of(&leaves), "root after {n}");
    }
    store.compact(1, &[3, 4, 5]).await.unwrap();
    let client = store.client();
    for size in 1..=21u64 {
        let want = root_of(&leaves[..usize::try_from(size).unwrap()]);
        assert_eq!(
            merkle::root(client, 1, size).await.unwrap(),
            want,
            "root at {size}"
        );
        for index in 0..size {
            let proof = merkle::inclusion_proof(client, 1, index, size)
                .await
                .unwrap();
            verify_inclusion(
                &leaves[usize::try_from(index).unwrap()],
                index,
                size,
                &proof,
                &want,
            )
            .unwrap_or_else(|e| panic!("size {size} index {index}: {e}"));
        }
        // Consistency with every smaller tree (RFC 9162 §2.1.4).
        for first in 1..size {
            let old = root_of(&leaves[..usize::try_from(first).unwrap()]);
            let proof = merkle::consistency_proof(client, 1, first, size)
                .await
                .unwrap();
            verify_consistency(first, size, &old, &want, &proof)
                .unwrap_or_else(|e| panic!("{first} to {size}: {e}"));
        }
    }
    // A range's proofs share their nodes, and each one verifies.
    let size = 21u64;
    let want = root_of(&leaves);
    let (nodes, paths) = merkle::range_proof(client, 1, 5, 17, size).await.unwrap();
    assert_eq!(paths.len(), 12);
    let mut separate = 0;
    for (n, path) in paths.iter().enumerate() {
        let index = 5 + u64::try_from(n).unwrap();
        let proof: Vec<_> = path.iter().map(|&at| nodes[at].2).collect();
        separate += proof.len();
        verify_inclusion(&leaves[n + 5], index, size, &proof, &want)
            .unwrap_or_else(|e| panic!("range proof of {index}: {e}"));
    }
    assert!(nodes.len() < separate, "the shared nodes are sent once");
    // Compacted offsets still read as their leaves.
    assert_eq!(
        store.read(1, 4).await.unwrap(),
        Slot::Compacted { leaf: leaves[4] }
    );
    assert!(matches!(store.read(1, 6).await.unwrap(), Slot::Record(_)));
}

#[tokio::test]
async fn header_columns_reproduce_the_header_bytes() {
    if skipped() {
        return;
    }
    let mut store = PgLog::new(fresh().await);
    store
        .create_partition(0x42, Segments::new(3).unwrap())
        .await
        .unwrap();
    for n in 0..4 {
        store.append(0x42, draft(n)).await.unwrap();
    }
    store
        .erase_parts(0x42, 1, &[COMMENT, ATTESTATION])
        .await
        .unwrap();
    let rows = store
        .client()
        .query(
            "SELECT partition, \"offset\", appended_at, payload_type, key, commitment, revid, logid, page_id,
                    header, leaf, erased
             FROM log.record WHERE partition = $1 ORDER BY \"offset\"",
            &[&scatter_log_postgres::ids::partition_to_db(0x42)],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    for r in &rows {
        let commitment: Vec<u8> = r.get(5);
        let h = Header {
            version: 1,
            partition: scatter_log_postgres::ids::partition_from_db(r.get(0)),
            offset: u64::try_from(r.get::<_, i64>(1)).unwrap(),
            appended_at: u64::try_from(r.get::<_, i64>(2)).unwrap(),
            payload_type: r.get(3),
            key: r.get(4),
            commitment: commitment.try_into().unwrap(),
            revid: r
                .get::<_, Option<i64>>(6)
                .map(|v| u64::try_from(v).unwrap()),
            logid: r
                .get::<_, Option<i64>>(7)
                .map(|v| u64::try_from(v).unwrap()),
            page_id: r
                .get::<_, Option<i64>>(8)
                .map(|v| u64::try_from(v).unwrap()),
        };
        let header: Vec<u8> = r.get(9);
        assert_eq!(
            h.encode(),
            header,
            "0013 §2: the columns reproduce the bytes"
        );
        let leaf: Vec<u8> = r.get(10);
        assert_eq!(h.leaf().to_vec(), leaf);
        let erased: i16 = r.get(11);
        assert_eq!(erased, if h.offset == 1 { 0b110 } else { 0 });
    }
}

#[tokio::test]
async fn checkpoints_in_rows() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let client = fresh().await;
    // By its row: the contract's partitions are `hashed`, which has no checkpoints.
    let info = scatter_log_postgres::partition::PartitionInfo::unnamed(9);
    log::create_partition(&client, 9, Segments::new(1).unwrap(), &info)
        .await
        .unwrap();
    let mut store = PgLog::new(client);
    let mut cps = PgCheckpoints::new(reconnect_same(store.client()).await);
    for n in 0..5 {
        store.append(9, draft(n)).await.unwrap();
        cps.put(
            9,
            &checkpoint(&store, 9, "h/log/local", &key).await.unwrap(),
        )
        .await
        .unwrap();
    }
    let list = cps.list(9).await.unwrap();
    assert_eq!(
        list.iter().map(|c| c.checkpoint.size).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
    assert_eq!(cps.latest(9).await.unwrap().unwrap().checkpoint.size, 5);
    // 0006 A55: the same size and root again keeps the first row; another root is refused.
    let again = Checkpoint {
        origin: "h/log/local".into(),
        size: 5,
        root: list[4].checkpoint.root,
    }
    .sign(&key)
    .unwrap();
    cps.put(9, &again).await.unwrap();
    assert_eq!(cps.list(9).await.unwrap().len(), 5);
    let forked = Checkpoint {
        origin: "h/log/local".into(),
        size: 5,
        root: list[3].checkpoint.root,
    }
    .sign(&key)
    .unwrap();
    let refused = cps.put(9, &forked).await.unwrap_err();
    assert!(
        matches!(
            refused,
            scatter_integrity::checkpoints::CheckpointStoreError::Conflict(_)
        ),
        "{refused}"
    );
    assert_eq!(
        cps.list(9).await.unwrap()[4].checkpoint.root,
        list[4].checkpoint.root
    );
    // One checkpoint is read alone: a partition may hold hundreds of thousands (0006 A34).
    let of_size = async |n| checkpoints::of_size(cps.client(), 9, n).await.unwrap();
    assert_eq!(of_size(3).await.as_ref(), Some(&list[2]));
    assert_eq!(of_size(6).await, None);
    assert_eq!(of_size(u64::MAX).await, None);
    let covering = scatter_log_postgres::checkpoints::covering(cps.client(), 9, 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(covering.checkpoint.size, 3);
    assert!(
        scatter_log_postgres::checkpoints::covering(cps.client(), 9, 5)
            .await
            .unwrap()
            .is_none()
    );
    let m0 = segment_manifest(&store, 9, 0, "h/log/local", &key)
        .await
        .unwrap();
    cps.put_manifest(9, 0, &m0).await.unwrap();
    cps.put_manifest(9, 0, &m0).await.unwrap();
    cps.put_manifest(
        9,
        1,
        &segment_manifest(&store, 9, 1, "h/log/local", &key)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let manifests = cps.manifests(9).await.unwrap();
    assert_eq!(
        manifests.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert_eq!(manifests[0].1, m0);
    // 0006 A55: segment 0's manifest under another root is refused.
    let m1 = &manifests[1].1;
    assert!(matches!(
        cps.put_manifest(9, 0, m1).await,
        Err(scatter_integrity::checkpoints::CheckpointStoreError::Conflict(_))
    ));
}

#[tokio::test]
async fn sequences_and_floors() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    sequences::create(&client, "librarybase", &["item", "property"])
        .await
        .unwrap();
    sequences::create(&client, "librarybase", &["item"])
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "librarybase", &Sequence::Revision)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sequences::next(&client, "librarybase", &Sequence::Revision)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sequences::next(&client, "librarybase", &Sequence::Log)
            .await
            .unwrap(),
        1
    );
    let item = Sequence::Entity("item".into());
    assert_eq!(
        sequences::next(&client, "librarybase", &item)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sequences::next(&client, "librarybase", &Sequence::User)
            .await
            .unwrap(),
        1
    );
    // The instance's own, under the reserved name.
    assert!(sequences::create(&client, "", &[]).await.is_err());
    sequences::create_instance(&client, &["domain"])
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "", &Sequence::Job).await.unwrap(),
        1
    );
    assert_eq!(
        sequences::next(&client, "", &Sequence::Surrogate("domain".into()))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sequences::next(&client, "instance", &Sequence::Job)
            .await
            .unwrap(),
        2,
        "`` and `instance` name the same sequences"
    );
    // An adoption floors the item counter at what the source consumed.
    sequences::floor(&client, "librarybase", &item, 350_000)
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "librarybase", &item)
            .await
            .unwrap(),
        350_001
    );
    // A lower floor never lowers it.
    sequences::floor(&client, "librarybase", &item, 10)
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "librarybase", &item)
            .await
            .unwrap(),
        350_002
    );
    assert!(
        sequences::next(&client, "other", &Sequence::Revision)
            .await
            .is_err()
    );
}

/// 0035 §4: raising a sequence never lowers it, whoever is drawing from it meanwhile, so no
/// number is handed out twice: neither by a floor it is already past, as when an adoption is
/// run again, nor by one a little ahead of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_floor_set_while_ids_are_drawn_repeats_none() {
    const EACH: i64 = 1_000;
    if skipped() {
        return;
    }
    let client = fresh().await;
    let page = Sequence::Page;
    sequences::create(&client, "librarybase", &[])
        .await
        .unwrap();
    // Nothing consumed, nothing to raise: the first number is still 1.
    sequences::floor(&client, "librarybase", &page, 0)
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "librarybase", &page)
            .await
            .unwrap(),
        1
    );
    let mut config = admin_config().unwrap();
    let name: String = client
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    config.dbname(&name);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut drawers = Vec::new();
    for _ in 0..3 {
        let client = connect(&config).await;
        drawers.push(tokio::spawn(async move {
            let mut out: Vec<i64> = Vec::new();
            for _ in 0..60 {
                let rows = client
                    .query(
                        "SELECT nextval('log.\"librarybase.page_id\"') FROM generate_series(1, $1::bigint)",
                        &[&EACH],
                    )
                    .await
                    .unwrap();
                out.extend(rows.iter().map(|r| r.get::<_, i64>(0)));
            }
            out
        }));
    }
    let mut floors = Vec::new();
    for ahead in [0, 3] {
        let (client, stop) = (connect(&config).await, stop.clone());
        floors.push(tokio::spawn(async move {
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                let at: i64 = client
                    .query_one("SELECT last_value FROM log.\"librarybase.page_id\"", &[])
                    .await
                    .unwrap()
                    .get(0);
                let consumed = u64::try_from(at).unwrap() + ahead;
                let consumed = if ahead == 0 { 1 } else { consumed };
                sequences::floor(&client, "librarybase", &Sequence::Page, consumed)
                    .await
                    .unwrap();
                n += 1;
            }
            n
        }));
    }
    let mut drawn = Vec::new();
    for d in drawers {
        drawn.extend(d.await.unwrap());
    }
    stop.store(true, Ordering::Relaxed);
    for f in floors {
        assert!(f.await.unwrap() > 10, "the floors were set meanwhile");
    }
    let total = drawn.len();
    drawn.sort_unstable();
    drawn.dedup();
    assert_eq!(drawn.len(), total, "every number was handed out once");
    // A floor far ahead is reached at once.
    sequences::floor(&client, "librarybase", &page, 9_000_000)
        .await
        .unwrap();
    assert_eq!(
        sequences::next(&client, "librarybase", &page)
            .await
            .unwrap(),
        9_000_001
    );
}

/// Postgres answers the `COMMIT` of a transaction a statement failed in with a rollback and
/// no error. A caller that passed over the failure is told at the commit, and the
/// connection is free for the next transaction.
#[tokio::test]
async fn a_commit_after_a_failed_statement_is_an_error() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let rows = async || -> i64 {
        client
            .query_one("SELECT count(*) FROM written", &[])
            .await
            .unwrap()
            .get(0)
    };
    client
        .batch_execute("CREATE TABLE written (n int)")
        .await
        .unwrap();
    client
        .batch_execute("BEGIN; INSERT INTO written VALUES (1)")
        .await
        .unwrap();
    assert!(client.batch_execute("SELECT 1 / 0").await.is_err());
    let refused = scatter_log_postgres::client::commit(&client)
        .await
        .unwrap_err();
    assert_eq!(
        refused.code(),
        Some(&tokio_postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
    );
    assert_eq!(rows().await, 0, "nothing was saved");
    client
        .batch_execute("BEGIN; INSERT INTO written VALUES (2)")
        .await
        .unwrap();
    scatter_log_postgres::client::commit(&client).await.unwrap();
    client.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(rows().await, 1, "the commit had ended the transaction");
}

#[tokio::test]
async fn compaction_by_key() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    mirror_partition(&tx, 5).await;
    let mut store = PgLog::new(&tx);
    for n in [1, 2, 1, 3, 1, 2] {
        store.append(5, draft(n)).await.unwrap(); // keys Q1, Q2, Q1, Q3, Q1, Q2
    }
    let removed = log::compact_keys(&tx, 5, &["Q1".into(), "Q2".into()])
        .await
        .unwrap();
    assert_eq!(removed, vec![0, 1, 2]);
    assert_eq!(
        store
            .scan(5, 0, 10)
            .await
            .unwrap()
            .iter()
            .map(|(o, _)| *o)
            .collect::<Vec<_>>(),
        vec![3, 4, 5]
    );
    assert_eq!(store.head(5).await.unwrap().size, 6);
    assert!(matches!(
        store.read(5, 0).await.unwrap(),
        Slot::Compacted { .. }
    ));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn compaction_keeps_the_highest_revision() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    mirror_partition(&tx, 5).await;
    let mut store = PgLog::new(&tx);
    // Q1: puts at revisions 10 and 20, then a deletion and a redirect without one.
    for revid in [Some(10), Some(20), None, None] {
        let mut d = draft(1);
        d.revid = revid;
        store.append(5, d).await.unwrap();
    }
    let removed = log::compact_keys(&tx, 5, &["Q1".into()]).await.unwrap();
    assert_eq!(removed, vec![0, 2]);
    assert_eq!(
        store
            .scan(5, 0, 10)
            .await
            .unwrap()
            .iter()
            .map(|(o, _)| *o)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
    tx.commit().await.unwrap();
}

/// 0103 §4 (A10): a restore's block of slots, by `COPY`, leaves what restoring them one
/// statement each leaves, erased parts and compacted slots included, and refuses a block
/// with a slot that is not what its header commits to before writing any of it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn slots_restored_in_bulk_are_the_slots_restored_one_by_one() {
    if skipped() {
        return;
    }
    // A source with an erased part and a compacted slot.
    let mut source = PgLog::new(fresh().await);
    source
        .create_partition(3, Segments::new(2).unwrap())
        .await
        .unwrap();
    for n in 0..11 {
        source.append(3, draft(n)).await.unwrap();
    }
    source.erase_parts(3, 4, &[COMMENT]).await.unwrap();
    source.compact(3, &[6]).await.unwrap();
    let head = source.head(3).await.unwrap();
    let mut slots = Vec::new();
    for offset in 0..head.size {
        slots.push(source.read(3, offset).await.unwrap());
    }

    let mut one = fresh().await;
    let mut bulk = fresh().await;
    for client in [&mut one, &mut bulk] {
        let tx = client.transaction().await.unwrap();
        PgLog::new(&tx)
            .create_partition(3, head.segments)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    {
        let tx = one.transaction().await.unwrap();
        let mut frontiers = log::Frontiers::new();
        for slot in &slots {
            log::append_slot_with(&tx, 3, slot.clone(), &mut frontiers)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }
    {
        // Two blocks, so the second starts from a frontier the first left.
        let tx = bulk.transaction().await.unwrap();
        let mut frontiers = log::Frontiers::new();
        let mut leaves = log::append_slots(&tx, 3, &slots[..7], &mut frontiers)
            .await
            .unwrap();
        leaves.extend(
            log::append_slots(&tx, 3, &slots[7..], &mut frontiers)
                .await
                .unwrap(),
        );
        assert_eq!(leaves, slots.iter().map(Slot::leaf).collect::<Vec<_>>());
        assert_eq!(root_of(&leaves), head.root);
        tx.commit().await.unwrap();
    }
    for sql in [
        "SELECT \"offset\"::text, appended_at::text, payload_type, key, encode(commitment, 'hex'),
                revid::text, logid::text, page_id::text, encode(header, 'hex'), encode(leaf, 'hex'),
                encode(body, 'hex'), erased::text
         FROM log.record ORDER BY 1",
        "SELECT level::text, index::text, encode(hash, 'hex') FROM log.merkle_node ORDER BY 1, 2",
        "SELECT next_offset::text FROM log.partition",
    ] {
        let rows = async |c: &Client| -> Vec<Vec<Option<String>>> {
            c.query(sql, &[])
                .await
                .unwrap()
                .iter()
                .map(|r| (0..r.len()).map(|i| r.get(i)).collect())
                .collect()
        };
        let (a, b) = (rows(&one).await, rows(&bulk).await);
        assert!(!a.is_empty());
        assert_eq!(a, b, "{sql}");
    }
    let restored = PgLog::new(bulk);
    assert_eq!(restored.head(3).await.unwrap(), head);
    assert_eq!(restored.read(3, 4).await.unwrap(), slots[4]);
    assert!(matches!(
        restored.read(3, 6).await.unwrap(),
        Slot::Compacted { .. }
    ));

    // A record out of place stops the block whole.
    let mut refused = fresh().await;
    {
        let tx = refused.transaction().await.unwrap();
        PgLog::new(&tx)
            .create_partition(3, head.segments)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    // (A record whose body is not its header's cannot be built at all: `Record::new`
    // refuses it, so a tampered file fails where the bundle is read.)
    for bad in [
        vec![slots[0].clone(), slots[2].clone()],
        vec![slots[1].clone()],
    ] {
        let tx = refused.transaction().await.unwrap();
        let err = log::append_slots(&tx, 3, &bad, &mut log::Frontiers::new()).await;
        assert!(err.is_err());
        tx.commit().await.unwrap();
        let n: i64 = refused
            .query_one("SELECT count(*) FROM log.record", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(n, 0, "nothing of a refused block is written");
    }
}

/// The storage parameters of every record partition and of `log.merkle_node`.
async fn autovacuum_options(client: &Client) -> Vec<Option<Vec<String>>> {
    client
        .query(
            "SELECT c.reloptions FROM pg_class c
             WHERE c.oid IN (SELECT inhrelid FROM pg_inherits
                             WHERE inhparent = 'log.record'::regclass)
                OR c.oid = 'log.merkle_node'::regclass
             ORDER BY c.relname",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn record_partitions_vacuum_after_a_hundredth() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let mut store = PgLog::new(client);
    for p in [5, 6] {
        store
            .create_partition(p, Segments::new(4).unwrap())
            .await
            .unwrap();
    }
    let client = store.into_inner();
    let expected = Some(vec![
        "autovacuum_vacuum_scale_factor=0.01".to_string(),
        "autovacuum_vacuum_insert_scale_factor=0.01".to_string(),
        "autovacuum_analyze_scale_factor=0.005".to_string(),
        "autovacuum_vacuum_cost_limit=2000".to_string(),
    ]);
    // A new partition has them from its creation, and the merkle nodes from the migration.
    assert_eq!(autovacuum_options(&client).await, vec![expected.clone(); 3]);
    // A partition made before the migration gets them when the migration runs again.
    let mut tables: Vec<String> = client
        .query(
            "SELECT inhrelid::regclass::text FROM pg_inherits
             WHERE inhparent = 'log.record'::regclass",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    tables.push("log.merkle_node".into());
    for t in tables {
        client
            .batch_execute(&format!(
                "ALTER TABLE {t} RESET (autovacuum_vacuum_scale_factor, \
                 autovacuum_vacuum_insert_scale_factor, autovacuum_analyze_scale_factor, \
                 autovacuum_vacuum_cost_limit)"
            ))
            .await
            .unwrap();
    }
    assert_eq!(autovacuum_options(&client).await, vec![None; 3]);
    client
        .batch_execute(
            scatter_log_postgres::MIGRATIONS
                .iter()
                .find(|m| m.name == "0003_record_autovacuum")
                .unwrap()
                .sql,
        )
        .await
        .unwrap();
    assert_eq!(autovacuum_options(&client).await, vec![expected; 3]);
}

// 0006 A24; 0013 A57: every record of a tenant's `local`, `pages`, `log` and `actors`
// takes a log ID at append; a record that brings its own keeps it; a mirror's takes none.
/// Refuses every record of the partition named `name`, and says what it was shown.
#[derive(Debug)]
struct RefuseNamed(&'static str);

impl scatter_log_postgres::check::AppendPolicy for RefuseNamed {
    fn check<'a>(
        &'a self,
        _: &'a Client,
        appending: scatter_log_postgres::check::Appending<'a>,
    ) -> scatter_log_postgres::check::PolicyFuture<'a> {
        let refuse = appending.name == self.0;
        let shown = format!(
            "{:?}/{} at {}",
            appending.tenant, appending.name, appending.offset
        );
        Box::pin(async move {
            if refuse {
                Err(format!("no records here ({shown})"))
            } else {
                Ok(())
            }
        })
    }
}

// 01 §1.4 (0046 A15): the append family judges each record with the policy it is passed
// before writing it; a refused record is not written and takes no offset.
#[tokio::test]
async fn a_refused_append_writes_nothing() {
    use scatter_log::store::StoreError;
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    sequences::create(&client, "acme", &[]).await.unwrap();
    let tx = client.transaction().await.unwrap();
    let info = |tenant: Option<&str>, name: &str| {
        let mut i = scatter_log_postgres::partition::PartitionInfo::unnamed(0);
        i.tenant = tenant.map(str::to_string);
        i.name = name.into();
        i
    };
    let segments = Segments::new(2).unwrap();
    log::create_partition(&tx, 21, segments, &info(Some("acme"), "pages"))
        .await
        .unwrap();
    log::create_partition(&tx, 22, segments, &info(Some("acme"), "local"))
        .await
        .unwrap();
    let policy = RefuseNamed("pages");
    let err = log::append(&tx, 21, draft(0), &policy).await.unwrap_err();
    let StoreError::Refused(why) = err else {
        panic!("{err:?}")
    };
    assert_eq!(
        why,
        "partition `pages` offset 0: no records here (Some(\"acme\")/pages at 0)"
    );
    log::append(&tx, 22, draft(3), &policy).await.unwrap();
    // Through the store, with the policy it was given.
    let mut store = PgLog::new(&tx).with_policy(std::sync::Arc::new(RefuseNamed("local")));
    let err = store.append(22, draft(4)).await.unwrap_err();
    assert!(
        matches!(&err, StoreError::Refused(w) if w.starts_with("partition `local` offset 1:")),
        "{err:?}"
    );
    let count = |p: i64| {
        let tx = &tx;
        async move {
            tx.query_one(
                "SELECT count(*) FROM log.record WHERE partition = $1",
                &[&p],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        }
    };
    assert_eq!(count(21).await, 0, "nothing of the refused appends");
    assert_eq!(count(22).await, 1);
    let a = log::append(&tx, 21, draft(5), &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    assert_eq!(a.offset, 0, "the refused offset was never taken");

    // A restore is not judged (01 §1.3): a store whose policy refuses every record of
    // `pages` still takes an existing slot there through `append_slot`.
    let slot = log::read(&tx, 21, 0).await.unwrap();
    let mut other = fresh().await;
    sequences::create(&other, "acme", &[]).await.unwrap();
    let restore = other.transaction().await.unwrap();
    log::create_partition(&restore, 21, segments, &info(Some("acme"), "pages"))
        .await
        .unwrap();
    let mut restoring = PgLog::new(&restore).with_policy(std::sync::Arc::new(RefuseNamed("pages")));
    assert!(restoring.append(21, draft(6)).await.is_err());
    let restored = restoring.append_slot(21, slot).await.unwrap();
    assert_eq!(
        restored.offset, 0,
        "the slot went in where the append was refused"
    );
}

#[tokio::test]
async fn a_tenant_partition_record_takes_a_log_id_at_append() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    sequences::create(&client, "acme", &["item"]).await.unwrap();
    let tx = client.transaction().await.unwrap();
    let info = |tenant: Option<&str>, name: &str| {
        let mut i = scatter_log_postgres::partition::PartitionInfo::unnamed(0);
        i.tenant = tenant.map(str::to_string);
        i.name = name.into();
        i
    };
    let segments = Segments::new(2).unwrap();
    log::create_partition(&tx, 11, segments, &info(Some("acme"), "local"))
        .await
        .unwrap();
    log::create_partition(&tx, 12, segments, &info(None, "mirror/wikidata"))
        .await
        .unwrap();
    let mut own = draft(2);
    own.logid = Some(9_000);
    for d in [draft(0), draft(1), own] {
        log::append(&tx, 11, d, &scatter_log_postgres::check::Unchecked)
            .await
            .unwrap();
    }
    log::append(&tx, 12, draft(3), &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    let logids = |p: i64| {
        let tx = &tx;
        async move {
            tx.query(
                "SELECT logid FROM log.record WHERE partition = $1 ORDER BY \"offset\"",
                &[&p],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<_, Option<i64>>(0))
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(logids(11).await, [Some(1), Some(2), Some(9_000)]);
    assert_eq!(logids(12).await, [None]);
}

// 0006 A24: one manifest per sealed segment, keyed `(partition, segment)`, never re-signed;
// the migration that keys it so runs again harmlessly.
#[tokio::test]
async fn a_segment_has_one_manifest() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let key: Vec<String> = client
        .query(
            "SELECT a.attname::text FROM pg_index i
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY (i.indkey)
             WHERE i.indrelid = 'log.segment_manifest'::regclass AND i.indisprimary
             ORDER BY a.attname",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(key, ["partition", "segment"]);
    let replaces: i64 = client
        .query_one(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema = 'log' AND table_name = 'segment_manifest' AND column_name = 'replaces'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(replaces, 0);
    migrate(&client).await.expect("migrations run again");
}

// 0006 A24: a `hashed` partition has segment manifests and no checkpoints.
#[tokio::test]
async fn a_hashed_partition_takes_no_checkpoint() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let client = fresh().await;
    let mut info = scatter_log_postgres::partition::PartitionInfo::unnamed(21);
    info.integrity = scatter_log::registry::Integrity::Hashed;
    log::create_partition(&client, 21, Segments::new(1).unwrap(), &info)
        .await
        .unwrap();
    let mut store = PgLog::new(client);
    store.append(21, draft(0)).await.unwrap();
    let cp = checkpoint(&store, 21, "h/log/mirror", &key).await.unwrap();
    let mut cps = PgCheckpoints::new(reconnect_same(store.client()).await);
    let refused = cps.put(21, &cp).await.unwrap_err().to_string();
    assert!(refused.contains("only a `logged` partition"), "{refused}");
    assert!(cps.list(21).await.unwrap().is_empty());
}

// 0006 A24, A36: what a job's finish record names of a partition it wrote: its head, and
// for a `hashed` partition the last sealed segment and its root, the root its manifest signs.
#[tokio::test]
async fn a_written_head_names_the_last_sealed_segment() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let client = fresh().await;
    let mut hashed = scatter_log_postgres::partition::PartitionInfo::unnamed(31);
    hashed.integrity = scatter_log::registry::Integrity::Hashed;
    log::create_partition(&client, 31, Segments::new(1).unwrap(), &hashed)
        .await
        .unwrap();
    log::create_partition(
        &client,
        32,
        Segments::new(1).unwrap(),
        &scatter_log_postgres::partition::PartitionInfo::unnamed(32),
    )
    .await
    .unwrap();
    for n in 0..3 {
        log::append(
            &client,
            31,
            draft(n),
            &scatter_log_postgres::check::Unchecked,
        )
        .await
        .unwrap();
        log::append(
            &client,
            32,
            draft(n),
            &scatter_log_postgres::check::Unchecked,
        )
        .await
        .unwrap();
    }
    let (head, sealed) = log::written_head(&client, 31).await.unwrap();
    assert_eq!(head.size, 3);
    let (n, root) = sealed.expect("segment 0 of two records is sealed");
    assert_eq!(n, 0);
    let store = PgLog::new(client);
    let manifest = segment_manifest(&store, 31, 0, "h/log/mirror", &key)
        .await
        .unwrap();
    assert_eq!(
        root, manifest.checkpoint.root,
        "the root its manifest signs"
    );
    let (head, sealed) = log::written_head(store.client(), 32).await.unwrap();
    assert_eq!(head.size, 3);
    assert!(
        sealed.is_none(),
        "a logged partition is checkpointed, not sealed"
    );
}

// 01 §1.2 (0006 A50): a partition is registered only with policies that agree and a hash
// function this release computes; a partition whose row names another is refused at every
// read and append; a `logged` partition is never compacted by key.
#[tokio::test]
async fn partition_policies_are_enforced() {
    use scatter_log::registry::{History, Integrity};
    use scatter_log::store::StoreError;
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    let segments = Segments::new(2).unwrap();
    let info = |name: &str| {
        let mut i = scatter_log_postgres::partition::PartitionInfo::unnamed(0);
        i.name = name.into();
        i
    };
    let refused = |e: StoreError, want: &str| {
        let StoreError::Refused(why) = e else {
            panic!("{e:?}")
        };
        assert_eq!(why, want);
    };

    let mut both = info("both");
    both.history = History::Latest;
    refused(
        log::create_partition(&tx, 31, segments, &both)
            .await
            .unwrap_err(),
        "partition `both`: a `logged` partition keeps its full history",
    );
    let mut blake = info("blake");
    blake.hash = "blake3".into();
    refused(
        log::create_partition(&tx, 32, segments, &blake)
            .await
            .unwrap_err(),
        "partition `blake`: hash function `blake3` is not one this release computes",
    );

    log::create_partition(&tx, 33, segments, &info("kept"))
        .await
        .unwrap();
    log::append(&tx, 33, draft(0), &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    refused(
        log::compact_keys(&tx, 33, &["Q1".to_string()])
            .await
            .unwrap_err(),
        "partition `kept`: a `logged` partition is never compacted",
    );
    let mut mirror = info("mirror");
    mirror.history = History::Latest;
    mirror.integrity = Integrity::Hashed;
    log::create_partition(&tx, 34, segments, &mirror)
        .await
        .unwrap();
    log::compact_keys(&tx, 34, &["Q1".to_string()])
        .await
        .unwrap();

    rewritten(
        &tx,
        "partition",
        "UPDATE log.partition SET hash = 'blake3' WHERE partition = 33",
    )
    .await;
    let want = "partition `kept`: hash function `blake3` is not one this release computes";
    refused(log::head(&tx, 33).await.unwrap_err(), want);
    refused(log::read(&tx, 33, 0).await.unwrap_err(), want);
    // The reads that take no partition row check it in the statement that reads (0006 A61),
    // with a record to return or without one.
    refused(log::read_many(&tx, 33, &[0]).await.unwrap_err(), want);
    refused(log::read_many(&tx, 33, &[7]).await.unwrap_err(), want);
    refused(log::read_by_key(&tx, 33, "Q1").await.unwrap_err(), want);
    refused(log::read_by_key(&tx, 33, "none").await.unwrap_err(), want);
    refused(log::scan(&tx, 33, 0, 10).await.unwrap_err(), want);
    let e = log::offset_of_revid(&tx, 33, "Q1", 1).await.unwrap_err();
    refused(e, want);
    let e = log::older_claims(&tx, 33, &["Q1".into()])
        .await
        .unwrap_err();
    refused(e, want);
    refused(
        log::erase_parts(&tx, 33, 0, &[1], None).await.unwrap_err(),
        want,
    );
    let none = log::offset_of_revid(&tx, 34, "none", 1).await.unwrap();
    let gone = log::offset_of_revid(&tx, 999_999, "Q1", 1).await.unwrap();
    let claims = log::older_claims(&tx, 34, &["none".into()]).await.unwrap();
    assert!(none.is_none() && gone.is_none() && claims.is_empty());
    assert!(log::read_by_key(&tx, 34, "none").await.unwrap().is_empty());
    assert!(log::read_many(&tx, 34, &[7]).await.unwrap().is_empty());
    assert!(
        log::read_by_key(&tx, 999_999, "Q1")
            .await
            .unwrap()
            .is_empty()
    );
    refused(
        log::append(&tx, 33, draft(1), &scatter_log_postgres::check::Unchecked)
            .await
            .unwrap_err(),
        want,
    );
}

/// A stored body that no longer matches its header's commitment is refused by every read
/// (01 §2.7; 0058 §1): `read`, `read_many`, `read_by_key` and `scan` all rebuild the
/// record and check it, and the rows beside it still read.
#[tokio::test]
async fn a_tampered_body_is_refused_on_every_read() {
    use scatter_log::store::StoreError;
    use scatter_log::{BodyError, RecordError};
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    let mut info = scatter_log_postgres::partition::PartitionInfo::unnamed(0);
    info.name = "tampered".into();
    log::create_partition(&tx, 35, Segments::new(2).unwrap(), &info)
        .await
        .unwrap();
    for n in 0..2 {
        log::append(&tx, 35, draft(n), &scatter_log_postgres::check::Unchecked)
            .await
            .unwrap();
    }
    // Offset 0 takes offset 1's body: valid canonical CBOR, under the wrong commitment.
    rewritten(
        &tx,
        "record",
        "UPDATE log.record SET body = (SELECT body FROM log.record
           WHERE partition = 35 AND \"offset\" = 1)
         WHERE partition = 35 AND \"offset\" = 0",
    )
    .await;
    let mismatch = |e: StoreError| {
        assert!(
            matches!(
                e,
                StoreError::Record(RecordError::Body(BodyError::Commitment))
            ),
            "{e:?}"
        );
    };
    mismatch(log::read(&tx, 35, 0).await.unwrap_err());
    mismatch(log::read_many(&tx, 35, &[0, 1]).await.unwrap_err());
    mismatch(log::read_by_key(&tx, 35, "Q0").await.unwrap_err());
    mismatch(log::scan(&tx, 35, 0, 10).await.unwrap_err());
    assert!(matches!(
        log::read(&tx, 35, 1).await.unwrap(),
        Slot::Record(_)
    ));
    assert_eq!(log::scan(&tx, 35, 1, 10).await.unwrap().len(), 1);
}

/// A `hashed`, `latest` partition, the kind compaction by key works on (01 §1.2).
async fn mirror_partition(client: &tokio_postgres::Transaction<'_>, partition: u64) {
    let mut info = scatter_log_postgres::partition::PartitionInfo::unnamed(partition);
    info.history = scatter_log::registry::History::Latest;
    info.integrity = scatter_log::registry::Integrity::Hashed;
    log::create_partition(client, partition, Segments::new(4).unwrap(), &info)
        .await
        .unwrap();
}

// 0006 A62: the reads of `log.record` that other crates make answer from the records, and
// refuse a partition whose row names a hash function this release does not compute,
// whether or not they find a record; the registry's reads describe the partitions.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_reads_other_crates_make_check_the_hash() {
    use scatter_log::store::StoreError;
    use scatter_log_postgres::{reads, registry};
    const PAYLOAD: &str = "scatter:v0/changeset";
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    let mut info = scatter_log_postgres::partition::PartitionInfo::unnamed(0);
    info.name = "kept".into();
    info.tenant = Some("alpha".into());
    log::create_partition(&tx, 41, Segments::new(2).unwrap(), &info)
        .await
        .unwrap();
    let mut numbered = draft(2);
    numbered.key = Some("login:7".into());
    for d in [draft(0), draft(1), numbered] {
        log::append(&tx, 41, d, &scatter_log_postgres::check::Unchecked)
            .await
            .unwrap();
    }

    assert!(registry::present(&tx).await.unwrap());
    let row = registry::find(&tx, Some("alpha"), "kept")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.partition, row.next_offset), (41, 3));
    assert_eq!(
        registry::describe(&tx, 41).await.unwrap(),
        Some(row.clone())
    );
    assert!(registry::find(&tx, None, "kept").await.unwrap().is_none());
    assert_eq!(
        registry::of_tenant(&tx, "alpha").await.unwrap(),
        std::slice::from_ref(&row)
    );
    assert!(
        registry::read_by(&tx, "alpha")
            .await
            .unwrap()
            .contains(&row)
    );
    assert!(!registry::read_by(&tx, "beta").await.unwrap().contains(&row));

    let keys = ["Q0".to_string(), "Q1".to_string(), "none".to_string()];
    assert_eq!(reads::highest_revid(&tx, 41, "Q1").await.unwrap(), Some(2));
    assert_eq!(reads::highest_revid(&tx, 41, "none").await.unwrap(), None);
    let revids = reads::highest_revids(&tx, 41, &keys).await.unwrap();
    assert_eq!(
        revids.into_iter().collect::<Vec<_>>(),
        [("Q0".into(), 1), ("Q1".into(), 2)]
    );
    let (offset, header) = reads::latest_header(&tx, 41, "Q1").await.unwrap().unwrap();
    assert_eq!((offset, header.revid), (1, Some(2)));
    let from = async |key: &'static str, from: u64| -> Vec<u64> {
        let records = log::read_by_key_from(&tx, 41, key, from).await.unwrap();
        records.into_iter().map(|(offset, _)| offset).collect()
    };
    assert_eq!(from("Q1", 0).await, [1]);
    assert_eq!(from("Q1", 1).await, [1], "the offset itself is read");
    assert!(from("Q1", 2).await.is_empty() && from("Q0", 1).await.is_empty());
    let mut between = reads::keys_between(&tx, 41, 0, 2).await.unwrap();
    between.sort();
    assert_eq!(between, ["Q0", "Q1"]);
    let before = reads::keys_before(&tx, 41, &["Q0", "Q1"], 1).await.unwrap();
    assert_eq!(before.into_iter().collect::<Vec<_>>(), ["Q0"]);
    assert_eq!(
        reads::page_id_of(&tx, Some("alpha"), "Q1").await.unwrap(),
        Some(101)
    );
    assert_eq!(
        reads::page_id_of(&tx, Some("beta"), "Q1").await.unwrap(),
        None
    );
    let pages = reads::page_ids_of(&tx, Some("alpha"), &keys).await.unwrap();
    assert_eq!(
        pages.into_iter().collect::<Vec<_>>(),
        [("Q0".into(), 100), ("Q1".into(), 101)]
    );
    assert!(reads::leaf_at(&tx, 41, 0).await.unwrap().is_some());
    assert!(reads::leaf_at(&tx, 41, 9).await.unwrap().is_none());
    let prefixed = reads::by_key_prefix(&tx, 41, "Q").await.unwrap();
    assert_eq!(
        prefixed.iter().map(|(o, ..)| *o).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(
        reads::highest_numbered(&tx, 41, "login:").await.unwrap(),
        Some(7)
    );
    assert_eq!(
        reads::highest_numbered(&tx, 41, "Q").await.unwrap(),
        Some(1)
    );
    assert_eq!(
        reads::highest_numbered(&tx, 41, "login").await.unwrap(),
        None
    );

    // 0129 §1; 22 §1.2 rule 13: a slice of the partition's records returns the rows of
    // the statement written around it, each led by the partition's name and function; a
    // statement that finds no record returns none, and so does a partition the registry
    // does not hold.
    let slice = reads::Slice::new(1, 2, 3, 4);
    let keyed = |like: &'static str| {
        move |r: &str| {
            format!(
                "SELECT r.partition, r.\"offset\", r.key FROM {r} r
                  WHERE r.key LIKE '{like}' ORDER BY r.\"offset\""
            )
        }
    };
    let none = (None::<i64>, None::<Vec<i64>>);
    let read = async |ids: Vec<i64>, from: Option<i64>, like: &'static str| {
        slice
            .query(&tx, keyed(like), &[&ids, &from, &none.0, &none.1])
            .await
            .map(|rows| {
                let mut found: Vec<(String, String, i64, String)> = rows
                    .iter()
                    .map(|r| {
                        let first = reads::Slice::FIRST;
                        assert_eq!(r.get::<_, i64>(first), 41);
                        (r.get(0), r.get(1), r.get(first + 1), r.get(first + 2))
                    })
                    .collect();
                found.sort();
                found
            })
    };
    let row = |offset: i64, key: &str| {
        (
            "kept".to_string(),
            "sha-256".to_string(),
            offset,
            key.to_string(),
        )
    };
    assert_eq!(
        read(vec![41], None, "Q%").await.unwrap(),
        [row(0, "Q0"), row(1, "Q1")]
    );
    assert_eq!(
        read(vec![41], Some(1), "%").await.unwrap(),
        [row(1, "Q1"), row(2, "login:7")]
    );
    assert_eq!(read(vec![41], None, "none").await.unwrap(), []);
    assert_eq!(read(vec![40_000], None, "%").await.unwrap(), []);
    assert_eq!(read(vec![], None, "%").await.unwrap(), []);
    // A record's body is among its columns, as the log holds it: how many parts it has is
    // told from that.
    let bodies = slice
        .query(
            &tx,
            |r| format!("SELECT r.partition, r.body FROM {r} r WHERE r.key = 'Q1'"),
            &[&vec![41_i64], &none.0, &none.0, &none.1],
        )
        .await
        .unwrap();
    assert_eq!(bodies.len(), 1);
    let body = scatter_log::body::Body::decode(bodies[0].get(reads::Slice::FIRST + 1)).unwrap();
    let kept = log::read(&tx, 41, 1).await.unwrap();
    assert_eq!(
        Some(&body),
        kept.record().map(scatter_log::record::Record::body)
    );

    // 0006 §8 (A71); 0035 §3 (A17): what is under a key was erased whole once none of its
    // records has its content, one of them being of a type asked for. It is told by each
    // record's content alone, at the cost of the records there are.
    let whole = async |key: &str, payload: &str| {
        reads::erased_whole(&tx, 41, key, &[payload]).await.unwrap()
    };
    let erased = async |times: &[u64]| reads::erased_at(&tx, 41, PAYLOAD, times).await.unwrap();
    let mut second = draft(3);
    second.key = Some("Q1".into());
    log::append(&tx, 41, second, &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    assert_eq!(whole("Q1", PAYLOAD).await, None);
    let times: Vec<u64> = (0..4).map(|n| draft(n).appended_at).collect();
    assert!(!erased(&times).await);
    log::erase_parts(&tx, 41, 3, &[0], None).await.unwrap();
    assert_eq!(
        whole("Q1", PAYLOAD).await,
        None,
        "one of two has its content"
    );
    log::erase_parts(&tx, 41, 1, &[0, 1], None).await.unwrap();
    assert_eq!(whole("Q1", PAYLOAD).await, Some(3), "the newest");
    assert_eq!(whole("Q1", "scatter:v0/other").await, None);
    assert_eq!(whole("Q0", PAYLOAD).await, None);
    assert_eq!(whole("none", PAYLOAD).await, None);
    // Records 1 and 3 are erased, each appended at a time of its own.
    assert!(erased(&times).await);
    assert!(erased(&times[3..]).await);
    assert!(
        !erased(&[times[0], times[2], times[3] + 1]).await,
        "what was appended then stands"
    );
    assert!(!erased(&[]).await);
    for (payload, from, found) in [
        (PAYLOAD, 0, true),
        (PAYLOAD, 3, true),
        (PAYLOAD, 4, false),
        ("scatter:v0/other", 0, false),
    ] {
        let r = reads::appended_since(&tx, 41, payload, from).await;
        assert_eq!(r.unwrap(), found, "{payload} from {from}");
        let records = reads::of_payload_from(&tx, 41, payload, from).await;
        let offsets: Vec<u64> = records.unwrap().iter().map(|r| r.header().offset).collect();
        let all = (from..4).filter(|_| found).collect::<Vec<_>>();
        assert_eq!(offsets, all, "{payload} from {from}");
    }

    rewritten(
        &tx,
        "partition",
        "UPDATE log.partition SET hash = 'blake3' WHERE partition = 41",
    )
    .await;
    let refused = |e: StoreError| {
        let StoreError::Refused(why) = e else {
            panic!("{e:?}")
        };
        assert_eq!(
            why,
            "partition `kept`: hash function `blake3` is not one this release computes"
        );
    };
    for key in ["Q1", "none"] {
        refused(reads::highest_revid(&tx, 41, key).await.unwrap_err());
        refused(reads::latest_header(&tx, 41, key).await.unwrap_err());
        refused(
            reads::page_id_of(&tx, Some("alpha"), key)
                .await
                .unwrap_err(),
        );
        let keys = [key.to_string()];
        refused(reads::highest_revids(&tx, 41, &keys).await.unwrap_err());
        refused(
            reads::page_ids_of(&tx, Some("alpha"), &keys)
                .await
                .unwrap_err(),
        );
        refused(reads::keys_before(&tx, 41, &[key], 2).await.unwrap_err());
        refused(reads::by_key_prefix(&tx, 41, key).await.unwrap_err());
        let whole = reads::erased_whole(&tx, 41, key, &[PAYLOAD]).await;
        refused(whole.unwrap_err());
    }
    for payload in [PAYLOAD, "none"] {
        let erased = reads::erased_at(&tx, 41, payload, &times).await;
        refused(erased.unwrap_err());
        let records = reads::of_payload_from(&tx, 41, payload, 0).await;
        refused(records.unwrap_err());
        let since = reads::appended_since(&tx, 41, payload, 0).await;
        refused(since.unwrap_err());
    }
    for offset in [0, 9] {
        refused(reads::leaf_at(&tx, 41, offset).await.unwrap_err());
        refused(
            reads::keys_between(&tx, 41, offset, offset + 2)
                .await
                .unwrap_err(),
        );
    }
    refused(
        reads::highest_numbered(&tx, 41, "login:")
            .await
            .unwrap_err(),
    );
    // 0129 §1: the slice is refused with rows and with none, since the registry's row is
    // the root of what `Slice::query` runs; a slice that does not name the partition is
    // not.
    refused(read(vec![41], None, "Q%").await.unwrap_err());
    refused(read(vec![41], None, "none").await.unwrap_err());
    refused(read(vec![40_000, 41], Some(9), "%").await.unwrap_err());
    assert_eq!(read(vec![40_000], None, "%").await.unwrap(), []);
    // The registry's row holds no record: it is read whatever function it names.
    assert_eq!(
        registry::describe(&tx, 41).await.unwrap().unwrap().hash,
        "blake3"
    );
}

/// 0013 §2, A126; 03 §2.4: the database refuses every change of the log but an append, an
/// erasure, and a compaction of a `latest` partition, whoever asks: this test connects as
/// the owner of the tables.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_database_refuses_to_rewrite_the_log() {
    use scatter_log::registry::{History, Integrity};
    const KEPT: &str = "log.record_0000000000000033";
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    // A second run of the migrations leaves the triggers as they are.
    migrate(&client).await.unwrap();
    let tx = client.transaction().await.unwrap();
    let segments = Segments::new(1).unwrap();
    let mut kept = scatter_log_postgres::partition::PartitionInfo::unnamed(0x33);
    kept.history = History::Full;
    kept.integrity = Integrity::Logged;
    kept.origin = Some("h/log/kept".into());
    log::create_partition(&tx, 0x33, segments, &kept)
        .await
        .unwrap();
    let mirror = scatter_log_postgres::partition::PartitionInfo::compactable(0x34);
    log::create_partition(&tx, 0x34, segments, &mirror)
        .await
        .unwrap();
    for p in [0x33, 0x34] {
        for n in 0..4 {
            log::append(&tx, p, draft(n), &scatter_log_postgres::check::Unchecked)
                .await
                .unwrap();
        }
        tx.batch_execute(&format!(
            "INSERT INTO log.checkpoint VALUES ({p}, 1, '', '', '', now());
             INSERT INTO log.segment_manifest VALUES ({p}, 0, '', '', now())"
        ))
        .await
        .unwrap();
    }
    // An erasure, of a part at a time and of one already erased.
    log::erase_parts(&tx, 0x33, 1, &[0], Some(2)).await.unwrap();
    log::erase_parts(&tx, 0x33, 1, &[0, 1], Some(3))
        .await
        .unwrap();
    // A compaction, by key and by offset.
    let first = tx
        .query_one(
            "SELECT key FROM log.record WHERE partition = 52 AND \"offset\" = 0",
            &[],
        )
        .await
        .unwrap()
        .get::<_, Option<String>>(0);
    assert!(first.is_some());
    log::compact(&tx, 0x34, &[0]).await.unwrap();

    let mut refused: Vec<String> = [
        "\"offset\" = 9",
        "appended_at = 1",
        "payload_type = 'x'",
        "key = 'x'",
        "key = NULL",
        "commitment = ''",
        "revid = 9",
        "logid = 9",
        "page_id = 9",
        "header = ''",
        "leaf = ''",
        "body = ''",
        // With an erasure beside it, and in the partition's own table.
        "erased = 1, header = ''",
        "partition = 52",
    ]
    .iter()
    .flat_map(|set| {
        ["log.record", KEPT].map(|table| {
            format!("UPDATE {table} SET {set} WHERE partition = 51 AND \"offset\" = 0")
        })
    })
    .collect();
    refused.extend(
        [
            // An erased part comes back, or the body of an erased record changes again.
            "UPDATE log.record SET erased = 0 WHERE partition = 51 AND \"offset\" = 1",
            "UPDATE log.record SET erased = 2 WHERE partition = 51 AND \"offset\" = 1",
            "UPDATE log.record SET body = '' WHERE partition = 51 AND \"offset\" = 1",
            "DELETE FROM log.record WHERE partition = 51 AND \"offset\" = 0",
            "DELETE FROM log.record_0000000000000033",
            "UPDATE log.partition SET next_offset = 3 WHERE partition = 51",
            "UPDATE log.partition SET history = 'latest' WHERE partition = 51",
            "UPDATE log.partition SET integrity = 'hashed' WHERE partition = 51",
            "UPDATE log.partition SET name = 'x' WHERE partition = 51",
            "UPDATE log.partition SET tenant = 'x' WHERE partition = 51",
            "UPDATE log.partition SET hash = 'x' WHERE partition = 51",
            "UPDATE log.partition SET segment_k = 9 WHERE partition = 51",
            "UPDATE log.partition SET export = 'public' WHERE partition = 51",
            "UPDATE log.partition SET graph_iri = 'x' WHERE partition = 51",
            "UPDATE log.partition SET partition = 53 WHERE partition = 51",
            "UPDATE log.partition SET origin = 'x' WHERE partition = 51",
            "UPDATE log.partition SET origin = NULL WHERE partition = 51",
            "DELETE FROM log.partition WHERE partition = 51",
            "UPDATE log.merkle_node SET hash = '' WHERE partition = 51",
            "DELETE FROM log.merkle_node WHERE partition = 51",
            "DELETE FROM log.merkle_node WHERE partition = 52",
            "UPDATE log.checkpoint SET signed_note = 'x' WHERE partition = 51",
            "DELETE FROM log.checkpoint WHERE partition = 51",
            "UPDATE log.segment_manifest SET signed_note = 'x' WHERE partition = 51",
            "DELETE FROM log.segment_manifest WHERE partition = 52",
            "TRUNCATE log.partition CASCADE",
            "TRUNCATE log.record",
            "TRUNCATE log.merkle_node",
            "TRUNCATE log.checkpoint",
            "TRUNCATE log.segment_manifest",
        ]
        .map(str::to_string),
    );
    for sql in &refused {
        tx.batch_execute("SAVEPOINT s").await.unwrap();
        let e = match tx.batch_execute(sql).await {
            Ok(()) => panic!("done: {sql}"),
            Err(e) => e,
        };
        let e = e.as_db_error().unwrap_or_else(|| panic!("{sql}: {e}"));
        assert_eq!(e.code().code(), "LOGAO", "{sql}: {e}");
        assert!(e.message().starts_with("log-append-only: "), "{sql}: {e}");
        tx.batch_execute("ROLLBACK TO s").await.unwrap();
    }

    // An origin not recorded before is filled in, once.
    tx.batch_execute(
        "UPDATE log.partition SET origin = 'h/log/mirror' WHERE partition = 52;
         UPDATE log.partition SET next_offset = next_offset WHERE partition = 52",
    )
    .await
    .unwrap();
    // The log goes on, and a partition whose record table is dropped goes whole.
    log::append(&tx, 0x33, draft(4), &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    tx.batch_execute(
        "DROP TABLE log.record_0000000000000034;
         DELETE FROM log.merkle_node WHERE partition = 52;
         DELETE FROM log.checkpoint WHERE partition = 52;
         DELETE FROM log.segment_manifest WHERE partition = 52;
         DELETE FROM log.partition WHERE partition = 52",
    )
    .await
    .unwrap();
    assert_eq!(log::partitions(&tx).await.unwrap(), [0x33]);
}

/// 0013 A126: the mask of erased parts has one bit for every part from the sixteenth on,
/// so a second erasure among those does not show in it, and is not refused.
#[tokio::test]
async fn parts_past_the_mask_are_erased_one_at_a_time() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let tx = client.transaction().await.unwrap();
    let info = scatter_log_postgres::partition::PartitionInfo::compactable(0x35);
    log::create_partition(&tx, 0x35, Segments::new(1).unwrap(), &info)
        .await
        .unwrap();
    let mut d = draft(0);
    for n in d.body.parts().len()..20 {
        let part = Part::of(&scatter_log::cbor::Value::text(&format!("part {n}"))).unwrap();
        d.body.push(part).unwrap();
    }
    log::append(&tx, 0x35, d, &scatter_log_postgres::check::Unchecked)
        .await
        .unwrap();
    for part in [16, 18, 17, 3] {
        log::erase_parts(&tx, 0x35, 0, &[part], None).await.unwrap();
    }
    let Slot::Record(r) = log::read(&tx, 0x35, 0).await.unwrap() else {
        panic!("the record is there")
    };
    let erased: Vec<usize> = (0..20)
        .filter(|n| r.body().part(*n).unwrap().is_erased())
        .collect();
    assert_eq!(erased, [3, 16, 17, 18]);
}

/// Appends `n` drafts to `partition`.
async fn grow(client: &Client, partition: u64, n: u64) {
    for i in 0..n {
        log::append(
            client,
            partition,
            draft(i),
            &scatter_log_postgres::check::Unchecked,
        )
        .await
        .unwrap();
    }
}

/// A `logged` partition 61 and a `hashed` one 62, in segments of `2^k`.
async fn signable(k: u8) -> Client {
    let client = fresh().await;
    for (id, integrity) in [
        (61, scatter_log::registry::Integrity::Logged),
        (62, scatter_log::registry::Integrity::Hashed),
    ] {
        let mut info = scatter_log_postgres::partition::PartitionInfo::unnamed(id);
        info.integrity = integrity;
        log::create_partition(&client, id, Segments::new(k).unwrap(), &info)
            .await
            .unwrap();
    }
    client
}

// 01 §4.2; 0006 A34, A74: a `logged` partition is due when it has grown and has no
// checkpoint, or N more records, or T has passed, or a job that wrote it ended; a `hashed`
// one when a sealed segment has no manifest.
#[tokio::test]
async fn a_partition_is_due_by_the_cadence_and_signed_once() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let client = signable(1).await;
    let usual = Cadence::default();
    let eager = |records, secs| Cadence {
        records,
        interval: std::time::Duration::from_secs(secs),
    };
    let sign = async |p: u64| signer::sign(&client, p, "h/log/x", &key).await.unwrap();
    let due = async |c: &Cadence, asked: &[u64]| signer::due(&client, c, asked).await.unwrap();

    assert!(due(&eager(1, 0), &[61, 62]).await.is_empty(), "both empty");
    grow(&client, 61, 1).await;
    grow(&client, 62, 1).await;
    // 62's segment 0 has one record of two.
    assert_eq!(due(&usual, &[62]).await, [61], "never signed");
    assert_eq!(sign(61).await.checkpoints, 1);
    assert_eq!(sign(62).await, Signed::default());
    assert!(due(&eager(1, 0), &[61]).await.is_empty(), "nothing grew");
    assert_eq!(sign(61).await, Signed::default(), "signed once");

    grow(&client, 61, 2).await;
    assert!(due(&usual, &[]).await.is_empty(), "within N and T");
    assert!(due(&eager(3, 60), &[]).await.is_empty(), "two records, N 3");
    assert_eq!(due(&eager(2, 60), &[]).await, [61], "N records");
    assert_eq!(due(&eager(4096, 0), &[]).await, [61], "T has passed");
    assert_eq!(due(&usual, &[61]).await, [61], "a job ended");
    assert_eq!(sign(61).await.checkpoints, 1);

    // A sealed segment is due whatever the cadence, and one missed is found.
    grow(&client, 62, 6).await;
    let store = PgLog::new(client);
    let client = store.client();
    let last = segment_manifest(&store, 62, 2, "h/log/x", &key)
        .await
        .unwrap();
    checkpoints::put_manifest(client, 62, 2, &last)
        .await
        .unwrap();
    assert_eq!(signer::due(client, &usual, &[]).await.unwrap(), [62]);
    let signed = signer::sign(client, 62, "h/log/x", &key).await.unwrap();
    assert_eq!((signed.checkpoints, signed.manifests), (0, 2));
    assert!(signer::due(client, &usual, &[]).await.unwrap().is_empty());
    for n in 0..3 {
        assert_eq!(
            checkpoints::manifest(client, 62, n).await.unwrap().unwrap(),
            segment_manifest(&store, 62, n, "h/log/x", &key)
                .await
                .unwrap(),
            "the segment's own tree, from its leaves"
        );
    }
    assert_eq!(signer::covered(client, 61).await.unwrap(), 3);
    assert_eq!(signer::covered(client, 62).await.unwrap(), 6, "of seven");
    assert_eq!(
        checkpoints::latest(client, 61).await.unwrap().unwrap(),
        checkpoint(&store, 61, "h/log/x", &key).await.unwrap()
    );
}

// 01 §4.2; 0006 A74: many unsigned segments are signed a bounded number at a time, and of
// two signers at once one signs and the other finds it signed.
#[tokio::test]
async fn signers_take_turns_and_bounded_bites() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let mut client = signable(0).await;
    let tx = client.transaction().await.unwrap();
    for i in 0..300 {
        log::append(&tx, 62, draft(i), &scatter_log_postgres::check::Unchecked)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    grow(&client, 61, 1).await;
    let mut taken = Vec::new();
    while signer::due(&client, &Cadence::default(), &[])
        .await
        .unwrap()
        .contains(&62)
    {
        taken.push(
            signer::sign(&client, 62, "h/log/m", &key)
                .await
                .unwrap()
                .manifests,
        );
    }
    assert_eq!(
        taken,
        [signer::MANIFESTS_AT_ONCE, 300 - signer::MANIFESTS_AT_ONCE]
    );

    let mut other = reconnect_same(&client).await;
    let first = client.transaction().await.unwrap();
    // Its commit waits for the disk, whatever the session is set to: a crash must not take
    // back records that were signed (0006 A74).
    first
        .batch_execute("SET synchronous_commit = off")
        .await
        .unwrap();
    let signed = signer::sign(&first, 61, "h/log/l", &key).await.unwrap();
    assert_eq!(signed.checkpoints, 1);
    let commits: String = first
        .query_one("SHOW synchronous_commit", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(commits, "on");
    let second = tokio::spawn(async move {
        let tx = other.transaction().await.unwrap();
        let signed = signer::sign(&tx, 61, "h/log/l", &key).await.unwrap();
        tx.commit().await.unwrap();
        signed
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!second.is_finished(), "it waits for the first");
    first.commit().await.unwrap();
    assert_eq!(second.await.unwrap(), Signed::default());
}

// 01 §4.2; 0006 A74: a head is signed only where it extends the latest checkpoint.
#[tokio::test]
async fn a_log_that_does_not_extend_its_checkpoint_is_not_signed() {
    if skipped() {
        return;
    }
    let key = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
    let mut client = signable(4).await;
    grow(&client, 61, 3).await;
    signer::sign(&client, 61, "h/log/l", &key).await.unwrap();
    grow(&client, 61, 2).await;
    let node = |level: i16, index: i64| {
        format!(
            "UPDATE log.merkle_node SET hash = sha256(hash)
             WHERE partition = 61 AND level = {level} AND index = {index}"
        )
    };
    for (table, sql, head) in [
        // Under what was signed, over both, and what was signed cut off.
        ("merkle_node", node(1, 0), 5),
        ("merkle_node", node(2, 0), 5),
        (
            "partition",
            "UPDATE log.partition SET next_offset = 2 WHERE partition = 61".into(),
            2,
        ),
        // The same size as signed, another tree.
        (
            "partition",
            format!(
                "UPDATE log.partition SET next_offset = 3 WHERE partition = 61;
                 ALTER TABLE log.merkle_node DISABLE TRIGGER append_only_update; {}",
                node(0, 2)
            ),
            3,
        ),
    ] {
        let tx = client.transaction().await.unwrap();
        rewritten(&tx, table, &sql).await;
        let refused = signer::sign(&tx, 61, "h/log/l", &key).await.unwrap_err();
        assert_eq!(refused, SignError::Fork { signed: 3, head }, "{sql}");
        tx.rollback().await.unwrap();
    }
    let signed = signer::sign(&client, 61, "h/log/l", &key).await.unwrap();
    assert_eq!(signed.checkpoints, 1, "the log as it is");
}
