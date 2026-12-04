//! Compacting a mirror over Postgres (0013 §3, A96): the keys of a range of offsets keep
//! their newest record and the one carrying their highest revision ID, which a tombstoned
//! or redirected key keeps with its parts erased (A112, A114); a retained key and a `full` partition are left
//! whole. Named by `TRIPLESPACE_TEST_DATABASE_URL`; vacuous
//! without it.

use std::sync::atomic::{AtomicU32, Ordering};

use scatter_ingest::IngestStore;
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::registry::{Export, History, Integrity};
use scatter_log::store::{Draft, LogStore};
use scatter_log::tree::Segments;
use scatter_log_postgres::{PartitionInfo, PgLog, log};
use scatter_projection::Backend;
use tokio_postgres::{Client, Config, NoTls};
use triplespace_api_ingest::PgIngest;
use triplespace_projections::PgBackend;

static COUNTER: AtomicU32 = AtomicU32::new(0);

const MIRROR: u64 = 0x4001;
const FULL: u64 = 0x4002;

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn connect(config: &Config) -> Client {
    let (client, connection) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

async fn fresh(admin: Config) -> (Client, PgIngest) {
    let name = format!(
        "tscompact_test_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    connect(&admin)
        .await
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(&name);
    let mut config = admin;
    config.dbname(&name);
    let mut client = connect(&config).await;
    triplespace_db::migrator()
        .apply(&mut client)
        .await
        .expect("migrate");
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let url = url
        .rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap();
    let pool = triplespace_db::pool::pool(&url, 2).unwrap();
    (client, PgIngest::new(PgBackend::new(pool)))
}

async fn partition(client: &Client, partition: u64, name: &str, history: History) {
    log::create_partition(
        client,
        partition,
        Segments::new(8).unwrap(),
        &PartitionInfo {
            tenant: None,
            name: name.into(),
            graph_iri: format!("https://scatter.example/instance/graph/{name}"),
            history,
            integrity: Integrity::Hashed,
            export: Export::Public,
            hash: "sha-256".into(),
            origin: None,
        },
    )
    .await
    .unwrap();
}

fn record(n: u64, key: &str, revid: Option<u64>) -> Draft {
    Draft {
        appended_at: 1_790_000_000_000_000 + n,
        payload_type: "scatter:v0/changeset".into(),
        key: Some(key.into()),
        revid,
        logid: None,
        page_id: Some(100),
        body: Body::core(
            &Value::map(vec![(Value::text("n"), Value::Int(i128::from(n)))]),
            &Value::Null,
            &Value::map(vec![(
                Value::text("actor"),
                Value::text("instance:scatter"),
            )]),
        )
        .unwrap(),
    }
}

/// A deletion, or a merge into `to`, as a mirror's sync writes it: a tombstone or a
/// redirect, without a revision ID.
fn gone(n: u64, key: &str, to: Option<&str>) -> Draft {
    use scatter_wikibase_changeset::{Operation, Upstream};
    use scatter_wikibase_model::id::EntityId;
    let mut d = record(n, key, None);
    let id = EntityId::parse(key).unwrap();
    let op = match to {
        None => Operation::Tombstone {
            id,
            upstream: Upstream::revision(n, None),
        },
        Some(to) => Operation::Redirect {
            from: id,
            to: EntityId::parse(to).unwrap(),
            upstream: Some(Upstream::revision(n, None)),
        },
    };
    d.body = Body::core(
        &scatter_log::cbor::to_value(&op).unwrap(),
        &Value::Null,
        &Value::map(vec![(
            Value::text("actor"),
            Value::text("instance:scatter"),
        )]),
    )
    .unwrap();
    d
}

/// The mask of erased parts at each offset still in the partition.
async fn erased(client: &Client, partition: u64) -> Vec<(i64, i16)> {
    client
        .query(
            "SELECT \"offset\", erased FROM log.record WHERE partition = $1 ORDER BY 1",
            &[&scatter_log_postgres::ids::partition_to_db(partition)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

async fn offsets(client: &Client, partition: u64) -> Vec<i64> {
    client
        .query(
            "SELECT \"offset\" FROM log.record WHERE partition = $1 ORDER BY 1",
            &[&scatter_log_postgres::ids::partition_to_db(partition)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

async fn compact_range(store: &PgIngest, partition: u64, from: u64, to: u64) -> u64 {
    let mut cx = store.begin().await.unwrap();
    let n = store
        .compact_range(&mut cx, partition, from, to)
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    n
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_mirror_compacts_by_the_keys_of_a_range() {
    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (client, store) = fresh(admin).await;
    partition(&client, MIRROR, "mirror/wikidata", History::Latest).await;
    partition(&client, FULL, "mirror/kept", History::Full).await;
    let records = [
        ("Q1", Some(10)), // 0
        ("Q2", Some(20)), // 1
        ("Q3", Some(30)), // 2
        ("Q1", Some(11)), // 3: Q1's newest state
        ("Q2", None),     // 4: Q2 deleted; 1 still claims revision 20
        ("Q3", Some(31)), // 5: Q3 is retained
        ("Q4", Some(40)), // 6: Q4 is outside the range
        ("Q4", Some(41)), // 7
        ("Q5", Some(50)), // 8
        ("Q5", None),     // 9: Q5 merged into Q4
        ("Q6", Some(60)), // 10
        ("Q6", None),     // 11: Q6 retained and deleted
        ("Q7", Some(70)), // 12
        ("Q7", None),     // 13: neither a tombstone nor a redirect
    ];
    let mut log = PgLog::new(client);
    for p in [MIRROR, FULL] {
        for (n, (key, revid)) in (0u64..).zip(records) {
            let draft = match n {
                4 | 11 => gone(n, key, None),
                9 => gone(n, key, Some("Q4")),
                _ => record(n, key, revid),
            };
            log.append(p, draft).await.unwrap();
        }
    }
    let client = log.into_inner();
    client
        .execute(
            "INSERT INTO view.entity (tenant, id, type, page_id, canonical_id, retention,
                                      first_seen, resolved_version, resolved_kind, resolved_size)
             VALUES ('librarybase', 'Q3', 'item', 100, 'Q3', 'retain', now(), 0, 'source', 0),
                    ('librarybase', 'Q6', 'item', 101, 'Q6', 'retain', now(), 0, 'source', 0)",
            &[],
        )
        .await
        .unwrap();

    assert_eq!(compact_range(&store, MIRROR, 3, 6).await, 1);
    assert_eq!(
        offsets(&client, MIRROR).await,
        [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]
    );
    // Again: nothing more goes.
    assert_eq!(compact_range(&store, MIRROR, 3, 6).await, 0);
    // A `full` partition keeps everything.
    assert_eq!(compact_range(&store, FULL, 0, 14).await, 0);
    assert_eq!(offsets(&client, FULL).await.len(), 14);
    assert!(erased(&client, FULL).await.iter().all(|(_, e)| *e == 0));
    // The highest revision a key claims survives its deletion.
    let mut cx = store.begin().await.unwrap();
    assert_eq!(
        store.highest_revid(&mut cx, MIRROR, "Q2").await.unwrap(),
        Some(20)
    );
    store.rollback(cx).await.unwrap();

    // 0013 §3 (A112, A114): the record a tombstoned or redirected key keeps for its
    // revision ID keeps its header and loses its content, comment and attestation; a key
    // whose newest record is neither keeps that record whole, and so does a retained key.
    assert_eq!(compact_range(&store, MIRROR, 8, 14).await, 0);
    assert_eq!(
        erased(&client, MIRROR).await,
        [
            (1, 0b111),
            (2, 0),
            (3, 0),
            (4, 0),
            (5, 0),
            (6, 0),
            (7, 0),
            (8, 0b111),
            (9, 0),
            (10, 0),
            (11, 0),
            (12, 0),
            (13, 0)
        ]
    );
    let log = PgLog::new(client);
    let scatter_log::store::Slot::Record(kept) = log.read(MIRROR, 1).await.unwrap() else {
        panic!("offset 1 is kept");
    };
    assert_eq!(kept.header().revid, Some(20));
    assert!(
        kept.body()
            .parts()
            .iter()
            .all(scatter_log::body::Part::is_erased)
    );
    kept.body().verify(&kept.header().commitment).unwrap();
    let scatter_log::store::Slot::Record(merged) = log.read(MIRROR, 8).await.unwrap() else {
        panic!("offset 8 is kept");
    };
    assert_eq!(merged.header().revid, Some(50));
    assert!(
        merged
            .body()
            .parts()
            .iter()
            .all(scatter_log::body::Part::is_erased)
    );
}
