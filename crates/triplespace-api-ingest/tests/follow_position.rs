//! Where a load ended, as the follower continues from it (0092 §5, A4): a load moves the
//! recorded end only forward. Named by `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::sync::atomic::{AtomicU32, Ordering};

use tokio_postgres::{Client, Config, NoTls};
use triplespace_api_ingest::follow::{KIND_PROVIDER, position, record_load};

static COUNTER: AtomicU32 = AtomicU32::new(0);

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

async fn fresh(admin: Config) -> Client {
    fresh_named(admin).await.0
}

/// A migrated database, and its name.
async fn fresh_named(admin: Config) -> (Client, String) {
    let name = format!(
        "tsfollowpos_test_{}_{}",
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
    (client, name)
}

const LOAD: u64 = 1_793_101_295; // 2026-10-27T11:54:55Z
const SMALL: u64 = 1_785_151_024; // 2026-07-27T11:17:04Z
const LATER: u64 = 1_794_000_000;

async fn at(client: &Client) -> triplespace_api_ingest::follow::Position {
    position(client, "", KIND_PROVIDER, "wikidata")
        .await
        .unwrap()
}

#[tokio::test]
async fn a_load_moves_the_recorded_end_only_forward() {
    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let client = fresh(admin).await;

    assert!(
        record_load(&client, "", KIND_PROVIDER, "wikidata", LOAD)
            .await
            .unwrap()
    );
    assert_eq!(at(&client).await.loaded_to, Some(LOAD));

    // The follower runs on from the load.
    client
        .execute(
            "UPDATE ops.repo_cursor SET rc_time = to_timestamp($1::bigint), handed_over = true",
            &[&i64::try_from(LOAD + 3600).unwrap()],
        )
        .await
        .unwrap();

    // A sync of a few older entities, and the same load again, change nothing.
    for end in [SMALL, LOAD] {
        assert!(
            !record_load(&client, "", KIND_PROVIDER, "wikidata", end)
                .await
                .unwrap()
        );
        let p = at(&client).await;
        assert_eq!(p.loaded_to, Some(LOAD), "the end stays");
        assert_eq!(
            p.rc_time,
            Some(LOAD + 3600),
            "the follower's position stays"
        );
    }

    // A later load moves the end and hands the follower its position again.
    assert!(
        record_load(&client, "", KIND_PROVIDER, "wikidata", LATER)
            .await
            .unwrap()
    );
    let p = at(&client).await;
    assert_eq!(p.loaded_to, Some(LATER));
    assert_eq!(p.rc_time, None);
}

/// The follower's open job is kept with its position (0092 A6), and a load leaves it.
#[tokio::test]
async fn the_open_job_is_kept_with_the_position() {
    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let client = fresh(admin).await;
    assert!(
        record_load(&client, "", KIND_PROVIDER, "wikidata", LOAD)
            .await
            .unwrap()
    );
    assert!(at(&client).await.state.is_empty());
    let mut job = scatter_ingest::FollowJob {
        id: 42,
        day: 20_768,
        batches: 3,
        rows: 1_500,
        ..Default::default()
    };
    job.counts.merged = 700;
    client
        .execute(
            "UPDATE ops.repo_cursor SET job = $1",
            &[&serde_json::to_value(&job).unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(
        at(&client).await.state.open.as_ref(),
        Some(&job),
        "a position saved before 0092 A8 holds the open job alone"
    );
    // 0092 A8: a closed day's job still compacting is kept beside the open one.
    let state = scatter_ingest::FollowState {
        open: Some(scatter_ingest::FollowJob {
            id: 43,
            day: 20_769,
            ..Default::default()
        }),
        closing: Some(scatter_ingest::Closing {
            job: job.clone(),
            partition: 7,
            to: 90_000,
            at: 40_000,
            removed: 1_234,
        }),
    };
    client
        .execute(
            "UPDATE ops.repo_cursor SET job = $1",
            &[&serde_json::to_value(&state).unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(at(&client).await.state, state);
    assert!(
        record_load(&client, "", KIND_PROVIDER, "wikidata", LATER)
            .await
            .unwrap()
    );
    assert_eq!(at(&client).await.state, state, "a load leaves the jobs");
}

/// 0092 A10: the follower's row is written in the store's unit of work, so it commits with
/// what the unit of work wrote, and a unit of work rolled back leaves it as it was.
#[tokio::test]
async fn the_position_commits_with_the_unit_of_work() {
    use scatter_ingest::SavePosition;
    use scatter_projection::Backend;
    use triplespace_api_ingest::PgIngest;
    use triplespace_api_ingest::follow::{Saved, Saver};

    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let (client, name) = fresh_named(admin).await;
    assert!(
        record_load(&client, "", KIND_PROVIDER, "wikidata", LOAD)
            .await
            .unwrap()
    );
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let url = url
        .rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap();
    let pool = triplespace_db::pool::pool(&url, 2).unwrap();
    let store = PgIngest::new(triplespace_projections::PgBackend::new(pool));
    let saver = Saver::new("", KIND_PROVIDER, "wikidata", || LATER);
    let state = |id| scatter_ingest::FollowState {
        open: Some(scatter_ingest::FollowJob {
            id,
            day: 20_776,
            ..Default::default()
        }),
        closing: None,
    };

    // Rolled back: neither the jobs nor the position.
    let mut cx = store.begin().await.unwrap();
    saver.save(&mut cx, None, &state(1)).await.unwrap();
    saver
        .save(&mut cx, Some(&Saved::at(LATER)), &state(1))
        .await
        .unwrap();
    store.rollback(cx).await.unwrap();
    let p = at(&client).await;
    assert!(p.state.is_empty());
    assert_eq!(p.rc_time, None);

    // The jobs alone leave the position; the jobs with a position move both.
    let mut cx = store.begin().await.unwrap();
    saver.save(&mut cx, None, &state(2)).await.unwrap();
    store.commit(cx).await.unwrap();
    let p = at(&client).await;
    assert_eq!(p.state, state(2));
    assert_eq!(p.rc_time, None);
    let mut cx = store.begin().await.unwrap();
    saver
        .save(&mut cx, Some(&Saved::at(LATER)), &state(3))
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    let p = at(&client).await;
    assert_eq!(p.state, state(3));
    assert_eq!(p.rc_time, Some(LATER));

    // 0092 A17: what the wiki said when it refused for lag is saved with the position,
    // and gone with the next one once the wiki has answered a request that asked.
    let said = || async {
        client
            .query_one(
                "SELECT upstream_lag FROM ops.repo_cursor WHERE kind = 'provider' AND name = 'wikidata'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, Option<serde_json::Value>>(0)
    };
    assert_eq!(said().await, None);
    let (wiki, lagging) = lagging_wiki().await;
    wiki.get(&[("action", "wbgetentities".to_string())])
        .await
        .unwrap();
    let watching = saver.clone().watching(&wiki);
    let mut cx = store.begin().await.unwrap();
    watching
        .save(&mut cx, Some(&Saved::at(LATER)), &state(3))
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    let lag = said().await.expect("what the wiki said");
    assert_eq!(lag["type"], "wikibase-queryservice", "{lag}");
    assert_eq!(
        (&lag["seconds"], &lag["reading"]),
        (&40848.into(), &true.into()),
        "{lag}"
    );
    lagging.store(false, Ordering::SeqCst);
    // Within the minute the client reads without asking; a write always asks.
    wiki.post(&[("action", "query".to_string())]).await.unwrap();
    let mut cx = store.begin().await.unwrap();
    watching
        .save(&mut cx, Some(&Saved::at(LATER)), &state(3))
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    assert_eq!(said().await, None);
}

/// 0092 A19: what the wiki said as a pass stopped replaces what an earlier one saved, and
/// moves nothing else; a follower with no row gets none.
#[tokio::test]
async fn what_the_wiki_said_as_a_pass_stopped_is_recorded_alone() {
    use triplespace_api_ingest::follow::{record_lag, upstream_lag};

    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let client = fresh(admin).await;
    client
        .execute(
            "INSERT INTO ops.repo_cursor (tenant, kind, name, rc_time, updated, upstream_lag)
             VALUES ('', 'provider', 'wikidata', to_timestamp($1::bigint),
                     to_timestamp($1::bigint), $2)",
            &[
                &i64::try_from(LOAD).unwrap(),
                &serde_json::json!({"type": "wikibase-queryservice", "reading": true}),
            ],
        )
        .await
        .unwrap();
    let said = triplespace_upstream::Lagged {
        kind: "db".into(),
        host: None,
        lag: None,
        seconds: None,
        wait: 5,
        at: LATER,
        reading: false,
    };
    for name in ["wikidata", "openalex"] {
        record_lag(&client, "", KIND_PROVIDER, name, &said)
            .await
            .unwrap();
    }
    let rows = client
        .query(
            "SELECT name, upstream_lag, EXTRACT(EPOCH FROM updated)::bigint FROM ops.repo_cursor",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, String>(0), "wikidata");
    assert_eq!(rows[0].get::<_, serde_json::Value>(1), upstream_lag(&said));
    assert_eq!(rows[0].get::<_, i64>(2), i64::try_from(LOAD).unwrap());
    assert_eq!(at(&client).await.rc_time, Some(LOAD));
}

/// A wiki that refuses what asks for `maxlag` for its query service's lag while the flag
/// is set, and answers everything else.
async fn lagging_wiki() -> (
    triplespace_upstream::Wiki,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let lagging = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = lagging.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let (body, extra) = if flag.load(Ordering::SeqCst) && request.contains("maxlag=") {
                (
                    r#"{"error":{"code":"maxlag","info":"Waiting for wdqs1021: 680.8 seconds lagged.","host":"wdqs1021","lag":680.8,"type":"wikibase-queryservice","queryserviceLag":40848}}"#,
                    "retry-after: 1\r\n",
                )
            } else if request.contains("siprop=dbrepllag") {
                // The database itself is current (0092 A18).
                (r#"{"query":{"dbrepllag":[{"host":"","lag":0}]}}"#, "")
            } else {
                ("{}", "")
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    let wiki =
        triplespace_upstream::Wiki::new(&format!("http://127.0.0.1:{port}/w/api.php"), "test")
            .unwrap();
    (wiki, lagging)
}

/// 0092 A11: a lost position is rebuilt from the newest revision the follower's graph
/// holds, read from the version cursor; a graph with nothing in it has none, and another
/// graph's or tenant's revisions do not count.
#[tokio::test]
async fn the_newest_revision_a_graph_holds_rebuilds_a_lost_position() {
    use triplespace_api_ingest::follow::newest_revision;

    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let client = fresh(admin).await;
    assert_eq!(
        newest_revision(&client, "", "mirror/wikidata")
            .await
            .unwrap(),
        None
    );
    for (tenant, entity, graph, version) in [
        ("", "WDQ1", "mirror/wikidata", Some("900")),
        ("", "WDQ2", "mirror/wikidata", Some("2572371073")),
        ("", "WDQ3", "mirror/wikidata", None),
        ("", "OAW1", "mirror/openalex", Some("2026-11-01")),
        ("", "Q1", "mirror/other", Some("9999999999")),
        ("lb", "WDQ4", "mirror/wikidata", Some("9999999999")),
    ] {
        client
            .execute(
                "INSERT INTO view.entity_source (tenant, entity_id, graph, \"offset\",
                                                 upstream_version, content_hash, size, synced_at)
                 VALUES ($1, $2, $3, 0, $4, '\\x00', 1, now())",
                &[&tenant, &entity, &graph, &version],
            )
            .await
            .unwrap();
    }
    assert_eq!(
        newest_revision(&client, "", "mirror/wikidata")
            .await
            .unwrap(),
        Some(2_572_371_073)
    );
    assert_eq!(
        newest_revision(&client, "", "mirror/openalex")
            .await
            .unwrap(),
        None,
        "a version that is not a revision ID"
    );
}
