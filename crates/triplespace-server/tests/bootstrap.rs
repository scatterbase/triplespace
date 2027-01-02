//! Bootstrap mode over Postgres (0013 §9, A70; 05 §3.8): `triplespace sync` into an empty
//! instance mirror with no key map loads in blocks by binary `COPY`, from records prepared
//! on worker threads, and writes what the ordinary sync writes. The same JSON dump goes
//! into fresh instances, each way, and the mirror's records, its tree and the `view` rows
//! a mirror fills are compared; then a bootstrapped instance is rebuilt from its log, which
//! reads every `COPY`-written record back from its bytes. Several blocks written at once
//! (A82) write what one block at a time writes, and a load that fails with blocks in
//! flight leaves a prefix of whole blocks, which a rerun completes.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use futures_util::FutureExt as _;
use scatter_ingest::{Attestation, IngestStore as _, SyncItem};
use scatter_log_postgres::PgClient as _;
use scatter_projection::{Backend as _, Pipeline};
use scatter_providers::Registry;
use scatter_wikibase_changeset::{JobHeader, Mode, Upstream};
use scatter_wikibase_model::entity::Entity;
use scatter_wikibase_model::id::EntityId;
use tokio_postgres::{Config, NoTls};
use triplespace_api_ingest::PgIngest;
use triplespace_api_ingest::erasure::{Asked, erase_mirror};
use triplespace_cli::{common, instance, status, sync};

const HOST: &str = "reader.example";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let name = &triplespace_db::scratch::name(name);
    let admin = admin_config().expect("checked by the caller");
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(name);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap()
}

/// A query's rows, each as its columns joined by `|`.
async fn rows(database: &str, sql: &str) -> Vec<String> {
    let config: Config = database.parse().unwrap();
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .simple_query(sql)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => Some(
                (0..r.len())
                    .map(|i| r.get(i).unwrap_or("∅").to_string())
                    .collect::<Vec<_>>()
                    .join("|"),
            ),
            _ => None,
        })
        .collect()
}

/// The internetdomains JSON fixture, six entities.
fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/internetdomains.json")
}

/// A JSON dump of `n` items shaped like the fixture's, each with a label and a statement,
/// so that a load of it takes many blocks. With `repeat`, the item at that line names the
/// first item's subject again, as a dump that lists an entity twice does.
fn generated(n: u32, repeat: Option<u32>) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "tsbootstrap-{}-gen{n}-{}.json",
        std::process::id(),
        repeat.unwrap_or(0)
    ));
    let mut lines = vec!["[".to_string()];
    for i in 1..=n {
        let q = if repeat == Some(i) { 1001 } else { 1000 + i };
        let comma = if i < n { "," } else { "" };
        lines.push(format!(
            r#"{{"type":"item","id":"Q{q}","labels":{{"en":{{"language":"en","value":"site{q}.example"}}}},"descriptions":{{}},"aliases":{{}},"claims":{{"P1":[{{"mainsnak":{{"snaktype":"value","property":"P1","datatype":"string","datavalue":{{"value":"site{q}.example","type":"string"}}}},"type":"statement","rank":"normal","id":"Q{q}$00000000-0000-0000-0000-{q:012X}"}}]}},"sitelinks":{{"enwiki":{{"site":"enwiki","title":"Site {q}","badges":["Q17437796"]}}}},"lastrevid":{q},"modified":"2026-10-01T00:00:00Z"}}{comma}"#
        ));
    }
    lines.push("]".into());
    std::fs::write(&path, lines.join("\n")).unwrap();
    path
}

/// How an instance is loaded.
struct Load {
    dump: PathBuf,
    no_bootstrap: bool,
    writers: usize,
    batch: usize,
}

/// An instance mirroring Librarybase (which has no key map), created empty.
async fn created(name: &str) -> String {
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("tsbootstrap-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: dir.join("triplespace.key"),
        tenant: "reader".into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec!["librarybase".into()],
        adopt: None,
        owner: Some(1),
        owner_name: "Owner".into(),
        owner_password_file: None,
    })
    .await
    .expect("instance create");
    database
}

/// Syncs a dump into an instance, read as Librarybase's.
async fn sync_into(database: &str, load: &Load) -> anyhow::Result<()> {
    sync_with(database, load, None).await
}

async fn sync_with(database: &str, load: &Load, rejects: Option<PathBuf>) -> anyhow::Result<()> {
    sync::run(sync::Sync {
        job_id: None,
        database: database.to_string(),
        provider: Some("librarybase".into()),
        tenant: None,
        source: None,
        dump: Some(load.dump.clone()),
        version: Some("20261001".into()),
        snapshot: false,
        threshold: 1000,
        batch: load.batch,
        rejects,
        no_bootstrap: load.no_bootstrap,
        writers: load.writers,
        no_gap_check: true,
        keep_stream: false,
        subsidiary: None,
    })
    .await
}

/// 05 §3.3; 01 §3.5: an entity that no record can hold is printed and written to the
/// `--rejects` file whichever way the dump is read, as upstream calls it, and the rest is
/// loaded.
#[tokio::test]
async fn an_entity_with_a_null_character_is_among_the_rejects_of_every_load() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let dir = std::env::temp_dir();
    let json = std::fs::read_to_string(generated(3, None)).unwrap();
    let dump = dir.join(format!("tsbootstrap-{}-null.json", std::process::id()));
    std::fs::write(
        &dump,
        json.replacen("\"site1002.example\"", r#""a\u0000b""#, 1),
    )
    .unwrap();
    // An XML dump, which is read on the caller's thread.
    let page = |id: u32, label: &str| {
        let text = format!(
            r#"{{"type":"item","id":"Q{id}","labels":{{"en":{{"language":"en","value":"{label}"}}}},"descriptions":[],"aliases":[],"claims":[],"sitelinks":[]}}"#
        );
        format!(
            "<page><title>Item:Q{id}</title><ns>120</ns><id>{id}</id><revision><id>{id}</id>\
             <timestamp>2026-10-02T00:00:00Z</timestamp><model>wikibase-item</model>\
             <format>application/json</format><text>{}</text></revision></page>",
            text.replace('"', "&quot;")
        )
    };
    let xml = dir.join(format!("tsbootstrap-{}-null.xml", std::process::id()));
    let pages = [page(1002, r"a\u0000b"), page(1004, "four")].concat();
    std::fs::write(&xml, format!("<mediawiki>{pages}</mediawiki>")).unwrap();

    let database = created("tsbootstrap_null").await;
    let rejects = dir.join(format!("tsbootstrap-{}-null.tsv", std::process::id()));
    for (way, dump, no_bootstrap) in [
        ("bootstrap", &dump, false),
        ("JSON", &dump, true),
        ("XML", &xml, true),
    ] {
        let load = Load {
            dump: dump.clone(),
            no_bootstrap,
            writers: 1,
            batch: 2,
        };
        sync_with(&database, &load, Some(rejects.clone()))
            .await
            .unwrap();
        let said = std::fs::read_to_string(&rejects).unwrap();
        assert!(
            said.starts_with("Q1002\tits text holds the null character")
                && said.lines().count() == 1,
            "{way}: {said}"
        );
    }
    let held = "SELECT entity_id FROM view.entity_source ORDER BY 1";
    assert_eq!(
        rows(&database, held).await,
        ["LBQ1001", "LBQ1003", "LBQ1004"]
    );
    for file in [dump, xml, rejects] {
        std::fs::remove_file(file).unwrap();
    }
}

/// A fresh instance with a dump loaded.
async fn loaded(name: &str, load: &Load) -> String {
    let database = created(name).await;
    sync_into(&database, load).await.expect("sync");
    database
}

const MIRROR: &str = "(SELECT partition FROM log.partition WHERE name = 'mirror/librarybase')";

/// What both loads must agree on: the mirror's records, its size and tree shape, and the
/// view rows a mirror fills.
fn compared() -> Vec<(&'static str, String)> {
    vec![
        ("records", format!("SELECT \"offset\", key, revid, page_id, payload_type FROM log.record WHERE partition = {MIRROR} ORDER BY \"offset\"")),
        ("size", "SELECT next_offset FROM log.partition WHERE name = 'mirror/librarybase'".into()),
        ("tree", format!("SELECT level, count(*) FROM log.merkle_node WHERE partition = {MIRROR} GROUP BY level ORDER BY level")),
        ("entity", "SELECT tenant, id, type, page_id, resolved_kind, resolved_size, deleted FROM view.entity ORDER BY tenant, id".into()),
        ("term", "SELECT tenant, entity_id, kind, lang, ordinal, text FROM view.term ORDER BY 1, 2, 3, 4, 5".into()),
        ("identifier", "SELECT tenant, property, value_key, entity_id, graph, statement_id FROM view.identifier ORDER BY 1, 2, 3, 4, 5".into()),
        ("sitelink", "SELECT tenant, url_key, entity_id, host, site_id, title, badges, graph FROM view.sitelink ORDER BY 1, 2, 3".into()),
        ("entity_source", "SELECT tenant, entity_id, graph, \"offset\", upstream_version, prev_upstream, size FROM view.entity_source ORDER BY 1, 2, 3".into()),
        ("job counts", "SELECT counts::text FROM view.job ORDER BY job_id".into()),
    ]
}

#[tokio::test]
async fn a_bootstrap_load_writes_what_a_sync_writes_over_postgres() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let load = |no_bootstrap, writers| Load {
        dump: fixture(),
        no_bootstrap,
        writers,
        batch: 2,
    };
    let ordinary = loaded("tsbootstrap_ordinary", &load(true, 1)).await;
    let bootstrapped = loaded("tsbootstrap_loaded", &load(false, sync::WRITERS)).await;
    // The load took bootstrap mode, and the other did not.
    let job = "SELECT coalesce(params->>'bootstrap', '-') FROM view.job";
    assert_eq!(rows(&bootstrapped, job).await, ["true"]);
    assert_eq!(rows(&ordinary, job).await, ["-"]);
    for (what, sql) in compared() {
        let a = rows(&ordinary, &sql).await;
        // The fixture has no external identifiers and no sitelinks (the loads of
        // `generated` compare those); every other table has rows.
        assert!(
            ["identifier", "sitelink"].contains(&what) || !a.is_empty(),
            "{what}: no rows"
        );
        assert_eq!(rows(&bootstrapped, &sql).await, a, "{what}");
    }
    // Every stored leaf is its record's, and the tree folds over them.
    let leaves = format!(
        "SELECT count(*) FROM log.record r JOIN log.merkle_node m ON m.partition = r.partition
           AND m.level = 0 AND m.index = r.\"offset\" AND m.hash = r.leaf WHERE r.partition = {MIRROR}"
    );
    let records = format!("SELECT count(*) FROM log.record WHERE partition = {MIRROR}");
    assert_eq!(
        rows(&bootstrapped, &leaves).await,
        rows(&bootstrapped, &records).await
    );
    // A rebuild reads every record back from its bytes and gives the same views.
    let views: Vec<String> = compared().into_iter().skip(3).map(|(_, sql)| sql).collect();
    let mut before = Vec::new();
    for sql in &views {
        before.push(rows(&bootstrapped, sql).await);
    }
    status::rebuild(status::Rebuild {
        database: bootstrapped.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("rebuild");
    for (sql, rows_before) in views.iter().zip(before) {
        assert_eq!(
            rows(&bootstrapped, sql).await,
            rows_before,
            "after the rebuild: {sql}"
        );
    }
}

/// The checks every committed state of a mirror must pass: its next offset is its record
/// count, the records sit at offsets 0 to the next offset, every leaf is its record's, every
/// level of the tree has the nodes a tree of that many leaves has, and every projection has
/// applied exactly the records there are. No record is dated before the one at the offset
/// before it, nor before the start of the job that wrote it, whatever `now` the job had and
/// however many blocks it wrote at once (0013 A136, A137).
async fn assert_log(database: &str) -> u64 {
    let one = |sql: String| async move { rows(database, &sql).await.remove(0) };
    let size: u64 =
        one("SELECT next_offset FROM log.partition WHERE name = 'mirror/librarybase'".into())
            .await
            .parse()
            .unwrap();
    let records = one(format!(
        "SELECT count(*) || '|' || coalesce(min(\"offset\"), 0) || '|' || coalesce(max(\"offset\") + 1, 0) FROM log.record WHERE partition = {MIRROR}"
    ))
    .await;
    assert_eq!(
        records,
        format!("{size}|0|{size}"),
        "records at offsets 0..{size}"
    );
    let leaves = one(format!(
        "SELECT count(*) FROM log.record r JOIN log.merkle_node m ON m.partition = r.partition
           AND m.level = 0 AND m.index = r.\"offset\" AND m.hash = r.leaf WHERE r.partition = {MIRROR}"
    ))
    .await;
    assert_eq!(leaves, size.to_string(), "every leaf is its record's");
    // A tree of `size` leaves has floor(size / 2^level) complete nodes at each level.
    let levels = rows(
        database,
        &format!("SELECT level, count(*) FROM log.merkle_node WHERE partition = {MIRROR} GROUP BY level ORDER BY level"),
    )
    .await;
    let mut expected = Vec::new();
    let mut level = 0;
    while size >> level > 0 {
        expected.push(format!("{level}|{}", size >> level));
        level += 1;
    }
    assert_eq!(levels, expected, "the tree of {size} leaves");
    // 0006 §5 (A42): the coordinator folds the leaves of blocks written at once into one
    // frontier, so every interior node is H(0x01 ‖ left ‖ right) of the two below it.
    let unfolded = one(format!(
        "SELECT count(*) FROM log.merkle_node m
           LEFT JOIN log.merkle_node l ON l.partition = m.partition AND l.level = m.level - 1
                AND l.index = 2 * m.index
           LEFT JOIN log.merkle_node r ON r.partition = m.partition AND r.level = m.level - 1
                AND r.index = 2 * m.index + 1
          WHERE m.partition = {MIRROR} AND m.level > 0
            AND m.hash IS DISTINCT FROM sha256('\\x01'::bytea || l.hash || r.hash)"
    ))
    .await;
    assert_eq!(unfolded, "0", "every interior node folds its children");
    let back = one(format!(
        "SELECT count(*) FROM (SELECT appended_at, lag(appended_at) OVER (ORDER BY \"offset\") AS before
                                 FROM log.record WHERE partition = {MIRROR}) r WHERE appended_at < before"
    ))
    .await;
    assert_eq!(back, "0", "times that go back");
    let newest = one(format!(
        "SELECT newest_at = coalesce((SELECT max(appended_at) FROM log.record WHERE partition = {MIRROR}), 0)
           FROM log.partition WHERE name = 'mirror/librarybase'"
    ))
    .await;
    assert_eq!(newest, "t", "the partition's newest time is its records'");
    let within = one(format!(
        "SELECT count(*) FROM log.record r WHERE r.partition = {MIRROR} AND r.appended_at >=
           (SELECT min(s.appended_at) FROM view.job j JOIN log.partition p ON coalesce(p.tenant, '') = j.tenant AND p.name = 'log'
              JOIN log.record s ON s.partition = p.partition AND s.\"offset\" = j.start_offset)"
    ))
    .await;
    assert_eq!(within, size.to_string(), "dated from the job's start on");
    let positions = rows(
        database,
        &format!("SELECT DISTINCT applied_offset FROM ops.projection_state WHERE partition = {MIRROR} AND applied_offset <> 0"),
    )
    .await;
    assert!(
        positions.is_empty() || positions == [size.to_string()],
        "every projection at {size}: {positions:?}"
    );
    size
}

/// [`assert_log`] of a mirror every record of which is another entity's state.
async fn assert_prefix(database: &str) -> u64 {
    let size = assert_log(database).await;
    let sources = rows(
        database,
        "SELECT count(*) FROM view.entity_source WHERE graph = 'mirror/librarybase'",
    )
    .await;
    assert_eq!(sources, [size.to_string()], "an entity source per record");
    size
}

/// Several blocks written at once (0013 §9, A82) write what one block at a time writes: the
/// same records, tree, views and job counts over a load of many blocks, with a subject
/// named twice or not, a tree that folds over its records, and a rebuild that gives the
/// same views.
#[tokio::test]
async fn several_blocks_at_once_write_what_one_at_a_time_writes() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let load = |writers, repeat| Load {
        dump: generated(300, repeat),
        no_bootstrap: false,
        writers,
        batch: 7,
    };
    // A dump naming one subject twice, in adjacent blocks: the later block waits for the
    // earlier one to commit (the race it avoids is not forced here; the rule is tested in
    // `scatter-ingest`), and the later state wins, as it does one block at a time.
    let one = loaded("tsbootstrap_one_repeat", &load(1, Some(8))).await;
    let four = loaded("tsbootstrap_four_repeat", &load(4, Some(8))).await;
    for (what, sql) in compared() {
        assert_eq!(
            rows(&four, &sql).await,
            rows(&one, &sql).await,
            "repeated: {what}"
        );
    }
    let one = loaded("tsbootstrap_one_writer", &load(1, None)).await;
    let four = loaded("tsbootstrap_four_writers", &load(4, None)).await;
    for (what, sql) in compared() {
        let a = rows(&one, &sql).await;
        assert!(what == "identifier" || !a.is_empty(), "{what}: no rows");
        assert_eq!(rows(&four, &sql).await, a, "{what}");
    }
    assert_eq!(assert_prefix(&four).await, 300);
    let views: Vec<String> = compared().into_iter().skip(3).map(|(_, sql)| sql).collect();
    let mut before = Vec::new();
    for sql in &views {
        before.push(rows(&four, sql).await);
    }
    status::rebuild(status::Rebuild {
        database: four.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("rebuild");
    for (sql, rows_before) in views.iter().zip(before) {
        assert_eq!(
            rows(&four, sql).await,
            rows_before,
            "after the rebuild: {sql}"
        );
    }
}

/// A load whose block fails with others in flight (0013 §9, A82) commits no block after
/// it: what it leaves is a prefix of whole blocks, consistent in its records, tree, views
/// and positions, and a rerun, now through the ordinary sync, completes it to what one
/// uninterrupted load writes.
#[tokio::test]
async fn a_failed_block_leaves_a_prefix_of_whole_blocks() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let load = Load {
        dump: generated(300, None),
        no_bootstrap: false,
        writers: 4,
        batch: 7,
    };
    let whole = loaded("tsbootstrap_whole", &load).await;
    let failed = created("tsbootstrap_failed").await;
    // The record at offset 150 cannot be written: the 22nd block fails, with others in
    // flight around it.
    let config: Config = failed.parse().unwrap();
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!(
            "CREATE FUNCTION pg_temp_fail() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF NEW.partition = {MIRROR} AND NEW.\"offset\" = 150 THEN
                 RAISE EXCEPTION 'offset 150 refused by the test';
               END IF;
               RETURN NEW;
             END $$;
             CREATE TRIGGER fail_at_150 BEFORE INSERT ON log.record
               FOR EACH ROW EXECUTE FUNCTION pg_temp_fail();"
        ))
        .await
        .unwrap();
    // The load reports the server's message, not only the driver's "db error".
    let err = sync_into(&failed, &load).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("offset 150 refused by the test"),
        "{err:#}"
    );
    let size = assert_prefix(&failed).await;
    // The failing block (the 22nd) was set going with at most three before it in flight,
    // so the 18 before those had committed.
    assert!(
        (126..=147).contains(&size) && size % 7 == 0,
        "a prefix of whole blocks before 150: {size}"
    );
    // No unit of work was left open.
    let open = rows(
        &failed,
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state LIKE 'idle in transaction%'",
    )
    .await;
    assert_eq!(open, ["0"]);
    // The rerun goes through the ordinary sync, the partition no longer empty, and
    // completes the load.
    client
        .batch_execute("DROP TRIGGER fail_at_150 ON log.record; DROP FUNCTION pg_temp_fail()")
        .await
        .unwrap();
    sync_into(&failed, &load).await.expect("rerun");
    assert_eq!(assert_prefix(&failed).await, 300);
    // The same records and views as one uninterrupted load, but for page IDs: the blocks
    // that rolled back had reserved theirs, which are not reused.
    let compared_without_page_ids = [
        ("records", format!("SELECT \"offset\", key, revid, payload_type FROM log.record WHERE partition = {MIRROR} ORDER BY \"offset\"")),
        ("entity", "SELECT tenant, id, type, resolved_kind, resolved_size, deleted FROM view.entity ORDER BY tenant, id".into()),
        ("term", "SELECT tenant, entity_id, kind, lang, ordinal, text FROM view.term ORDER BY 1, 2, 3, 4, 5".into()),
        ("identifier", "SELECT tenant, property, value_key, entity_id, graph, statement_id FROM view.identifier ORDER BY 1, 2, 3, 4, 5".into()),
        ("sitelink", "SELECT tenant, url_key, entity_id, host, site_id, title, badges, graph FROM view.sitelink ORDER BY 1, 2, 3".into()),
        ("entity_source", "SELECT tenant, entity_id, graph, \"offset\", upstream_version, prev_upstream, size FROM view.entity_source ORDER BY 1, 2, 3".into()),
    ];
    for (what, sql) in compared_without_page_ids {
        let a = rows(&whole, &sql).await;
        assert!(what == "identifier" || !a.is_empty(), "{what}: no rows");
        assert_eq!(rows(&failed, &sql).await, a, "{what}");
    }
}

/// The item `LBQ{q}` as the adapter gives it from a dump: a label and a statement, as
/// [`generated`]'s items have.
fn state(q: u32) -> SyncItem {
    let site = format!("site{q}.example");
    let mut entity = Entity::from_value(serde_json::json!({
        "type": "item", "id": format!("Q{q}"),
        "labels": {"en": {"language": "en", "value": site}},
        "claims": {"P1": [{"type": "statement", "rank": "normal",
            "id": format!("Q{q}$00000000-0000-0000-0000-{q:012X}"),
            "mainsnak": {"snaktype": "value", "property": "P1", "datatype": "string",
                "datavalue": {"value": site, "type": "string"}}}]},
    }))
    .unwrap()
    .entity;
    entity.id = lb(q);
    SyncItem::State {
        entity: Box::new(entity),
        upstream: Upstream::revision(u64::from(q), Some("2026-10-01T00:00:00Z")),
        upstream_id: None,
        upstream_aliases: Vec::new(),
    }
}

/// The item `Q{q}` of Librarybase's, by its ID here.
fn lb(q: u32) -> EntityId {
    EntityId::parse(&format!("LBQ{q}")).unwrap()
}

/// A store and a pipeline of the instance at `database`, over a pool of their own, and its
/// operator's key.
async fn store_of(database: &str) -> (PgIngest, Pipeline<PgIngest>, String) {
    let config: Config = database.parse().unwrap();
    let (client, connection) = config.connect(NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let farm = common::farm_of(&client).await.unwrap();
    let (store, pipeline) = common::store_sized(database, &farm, 8).unwrap();
    (store, pipeline, farm.operator().to_string())
}

/// Takes `Q{q}` of the instance's mirror down, as `POST /entity/{id}/mirror/erase` does, in
/// a unit of work of its own; whether the mirror held a record of it.
async fn taken_down(database: &str, q: u32) -> Result<bool, String> {
    let (store, pipeline, operator) = store_of(database).await;
    let mut cx = store.begin().await.map_err(|e| e.to_string())?;
    let taken = erase_mirror(
        &store,
        &pipeline,
        &mut cx,
        Registry::default_registry(),
        "reader",
        &lb(q),
        &Asked {
            parts: None,
            reason: "legal".into(),
            authority: "notice:1".into(),
            comment: None,
            actor: &operator,
            now: NOW,
        },
    )
    .await;
    match taken {
        Ok(taken) => {
            store.commit(cx).await.map_err(|e| e.to_string())?;
            Ok(taken.erased.is_some())
        }
        Err(e) => {
            let _ = store.rollback(cx).await;
            Err(e.to_string())
        }
    }
}

/// Writes a later state of `Q{q}` than a dump's [`state`] into the instance's mirror, as a
/// job that fetches it does. What a server composes after the commit is left undone, as by
/// one that stops there (0083 A9): whoever writes the partition next composes it.
async fn fetched(database: &str, q: u32) -> Result<(), String> {
    let (store, pipeline, operator) = store_of(database).await;
    store.compose_after_commit(Pipeline::new());
    let mut item = state(q);
    if let SyncItem::State { upstream, .. } = &mut item {
        *upstream = Upstream::revision(LATEST, Some("2026-10-02T00:00:00Z"));
    }
    let mut header = JobHeader::mirror("librarybase", "20261002", Mode::Upsert);
    header.source = "fetch".into();
    scatter_ingest::run_sync(
        &store,
        &pipeline,
        header,
        Attestation::by(&operator),
        [item],
        1000,
        Registry::default_registry(),
        NOW,
        1,
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

const NOW: u64 = 1_790_000_000_000_000;
const LATEST: u64 = 1_000_000;

/// The dump of a load others write beside: items one after another; once forty have been
/// read, a takedown of the first of them, a takedown of one still to come and a fetch of
/// another still to come; more items until the three are answered; then those three, a
/// refusal that quotes the second, another refusal, and more items. What waits for the
/// load is what the items run out on, at [`Self::MOST`].
struct Interrupted {
    database: String,
    next: u32,
    beside: Option<tokio::task::JoinHandle<()>>,
    over: bool,
    tail: std::vec::IntoIter<SyncItem>,
    /// How many items had been read when the three were answered as they should be.
    answered: Arc<AtomicU32>,
}

impl Interrupted {
    const FIRST: u32 = 1001;
    const LATER: u32 = 900_001;
    const FETCHED: u32 = 900_002;
    const MOST: u32 = 20_000;
    const TAIL: u32 = 60;

    fn new(database: &str) -> Self {
        let mut tail = vec![
            state(Self::LATER),
            state(Self::FIRST),
            state(Self::FETCHED),
            SyncItem::Rejected {
                upstream_id: format!("Q{}", Self::LATER),
                reason: "`site900001.example` is no name".into(),
            },
            SyncItem::Rejected {
                upstream_id: "Q5".into(),
                reason: "not a name".into(),
            },
        ];
        tail.extend((1..=Self::TAIL).map(|i| state(950_000 + i)));
        Self {
            database: database.into(),
            next: 0,
            beside: None,
            over: false,
            tail: tail.into_iter(),
            answered: Arc::default(),
        }
    }
}

impl Iterator for Interrupted {
    type Item = SyncItem;

    fn next(&mut self) -> Option<SyncItem> {
        if self.next == 40 {
            let database = self.database.clone();
            self.beside = Some(tokio::spawn(async move {
                assert_eq!(taken_down(&database, Self::FIRST).await, Ok(true));
                assert_eq!(taken_down(&database, Self::LATER).await, Ok(false));
                assert_eq!(fetched(&database, Self::FETCHED).await, Ok(()));
            }));
        }
        if let Some(task) = self.beside.take_if(|t| t.is_finished()) {
            self.over = true;
            if matches!(task.now_or_never(), Some(Ok(()))) {
                self.answered.store(self.next, Ordering::SeqCst);
            }
        }
        if self.over || self.next == Self::MOST {
            return self.tail.next();
        }
        self.next += 1;
        Some(state(1000 + self.next))
    }
}

/// A takedown made while a mirror's first load runs (01 §5.4; 0126 A71) is answered while
/// it runs, and holds in what the load has still to write: the load goes on after it, one
/// block at a time or several, and leaves out the entity it had written, which the dump
/// lists again, the one it had yet to come to, and what the adapter said of that one. So
/// it is with any other write (0013 A132): the later state a fetch wrote meanwhile is not
/// followed by the dump's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takedown_during_a_load_is_answered_and_holds() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    for writers in [1, 4] {
        let database = created(&format!("tsbootstrap_held_{writers}")).await;
        let (store, pipeline, operator) = store_of(&database).await;
        let items = Interrupted::new(&database);
        let answered = Arc::clone(&items.answered);
        let outcome = Box::pin(scatter_ingest::run_bootstrap(
            &store,
            &pipeline,
            JobHeader::mirror("librarybase", "20261001", Mode::Upsert),
            Attestation::by(&operator),
            Registry::default_registry(),
            NOW,
            7,
            writers,
            |prepare| items.map(move |item| prepare.item(item)),
        ))
        .await
        .unwrap_or_else(|e| panic!("{writers} at once: the load ends: {e}"));
        let read = answered.load(Ordering::SeqCst);
        assert!(
            (40..Interrupted::MOST).contains(&read),
            "{writers} at once: what comes beside the load is answered while it runs: {read}"
        );
        let written = u64::from(read + Interrupted::TAIL);
        assert_eq!(
            (
                outcome.counts.created,
                outcome.counts.unchanged,
                outcome.counts.rejected
            ),
            (written, 4, 1),
            "{writers} at once"
        );
        // The records are the items, the first one's erased, the state the fetch wrote, the
        // erasure and two holds.
        let mirror =
            |what: &str| format!("SELECT {what} FROM log.record WHERE partition = {MIRROR}");
        assert_eq!(
            rows(&database, &mirror("count(*) || '|' || count(key)")).await,
            [format!("{}|{}", written + 4, written + 1)]
        );
        assert_eq!(assert_log(&database).await, written + 4);
        let of =
            |q: u32| mirror("\"offset\", erased <> 0") + &format!(" AND key = 'LBQ{q}' ORDER BY 1");
        assert_eq!(rows(&database, &of(Interrupted::FIRST)).await, ["0|t"]);
        assert_eq!(
            rows(&database, &of(Interrupted::LATER)).await,
            Vec::<String>::new()
        );
        let shown = "SELECT entity_id, upstream_version FROM view.entity_source
             WHERE entity_id IN ('LBQ1001', 'LBQ900001', 'LBQ900002')";
        assert_eq!(
            rows(&database, shown).await,
            [format!("LBQ900002|{LATEST}")]
        );
        // Nothing in any partition says the later one's name; the other refusal stands.
        let said = |what: &str| {
            format!("SELECT count(*) FROM log.record WHERE position('{what}'::bytea IN body) > 0")
        };
        assert_eq!(rows(&database, &said("site900001")).await, ["0"]);
        assert_eq!(rows(&database, &said("Q5: not a name")).await, ["1"]);
        // A rebuild gives the same views.
        let views: Vec<String> = compared().into_iter().skip(3).map(|(_, sql)| sql).collect();
        let mut before = Vec::new();
        for sql in &views {
            before.push(rows(&database, sql).await);
        }
        status::rebuild(status::Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
        .await
        .expect("rebuild");
        for (sql, rows_before) in views.iter().zip(before) {
            assert_eq!(
                rows(&database, sql).await,
                rows_before,
                "after the rebuild: {sql}"
            );
        }
    }
}

/// Takes `Q{q}` of the instance's mirror down, and keeps the takedown open until `over` is
/// set or a session of the database waits for a lock; `begun` is set once it holds the
/// partition and has written its hold.
async fn taken_down_slowly(database: &str, q: u32, begun: &AtomicU32, over: &AtomicU32) {
    let (store, pipeline, operator) = store_of(database).await;
    let mut cx = store.begin().await.unwrap();
    erase_mirror(
        &store,
        &pipeline,
        &mut cx,
        Registry::default_registry(),
        "reader",
        &lb(q),
        &Asked {
            parts: None,
            reason: "legal".into(),
            authority: "notice:1".into(),
            comment: None,
            actor: &operator,
            now: NOW,
        },
    )
    .await
    .unwrap();
    begun.store(1, Ordering::SeqCst);
    let waiting = "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND wait_event_type = 'Lock'";
    while over.load(Ordering::SeqCst) == 0 && rows(database, waiting).await == ["0"] {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    store.commit(cx).await.unwrap();
}

/// A takedown still being written when a mirror's first load comes to its end (01 §5.4;
/// 0126 A71) holds in the load's job record: nothing is left to write but what the load
/// refused, so no block of it waits for the takedown, and its finish does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takedown_at_the_end_of_a_load_holds_in_its_job_record() {
    const LATER: u32 = Interrupted::LATER;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    for writers in [1, 4] {
        let database = created(&format!("tsbootstrap_heldend_{writers}")).await;
        let (store, pipeline, operator) = store_of(&database).await;
        let begun: Arc<AtomicU32> = Arc::default();
        let over: Arc<AtomicU32> = Arc::default();
        let refused = |q: u32, reason: &str| SyncItem::Rejected {
            upstream_id: format!("Q{q}"),
            reason: reason.into(),
        };
        // Two whole blocks, then refusals alone until the takedown is written.
        let mut read = 0;
        let mut beside = None;
        let items = {
            let (database, begun, over) = (database.clone(), Arc::clone(&begun), Arc::clone(&over));
            let beside = &mut beside;
            std::iter::from_fn(move || {
                read += 1;
                match read {
                    1..=14 => Some(state(1000 + read)),
                    15 => Some(refused(LATER, "`site900001.example` is no name")),
                    _ => {
                        if beside.is_none() {
                            let (database, begun, over) =
                                (database.clone(), Arc::clone(&begun), Arc::clone(&over));
                            *beside = Some(tokio::spawn(async move {
                                taken_down_slowly(&database, LATER, &begun, &over).await;
                            }));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        assert!(read < Interrupted::MOST, "the takedown is written");
                        (begun.load(Ordering::SeqCst) == 0).then(|| refused(5, "not a name"))
                    }
                }
            })
        };
        let outcome = Box::pin(scatter_ingest::run_bootstrap(
            &store,
            &pipeline,
            JobHeader::mirror("librarybase", "20261001", Mode::Upsert),
            Attestation::by(&operator),
            Registry::default_registry(),
            NOW,
            7,
            writers,
            |prepare| items.map(move |item| prepare.item(item)),
        ))
        .await;
        over.store(1, Ordering::SeqCst);
        let outcome = outcome.unwrap_or_else(|e| panic!("{writers} at once: the load ends: {e}"));
        beside.expect("the takedown began").await.unwrap();
        assert_eq!(
            (outcome.counts.created, outcome.counts.unchanged),
            (14, 1),
            "{writers} at once"
        );
        let said = |what: &str| {
            format!("SELECT count(*) FROM log.record WHERE position('{what}'::bytea IN body) > 0")
        };
        assert_eq!(
            rows(&database, &said("site900001")).await,
            ["0"],
            "{writers} at once"
        );
        assert_eq!(rows(&database, &said("Q5: not a name")).await, ["1"]);
    }
}

/// 03 §9.10; 0013 §2 (A137); 05 §3.8: a load takes its mirror before the start record of its
/// job, one block at a time or several, and holds nothing of the `log` while it waits for
/// it. With one writer that record dates the first block too, so what another wrote to the
/// mirror meanwhile would otherwise be dated after records that follow it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_load_takes_its_mirror_before_its_job_starts() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    for writers in [1, 4] {
        let database = created(&format!("tsbootstrap_order_{writers}")).await;
        let (store, _, operator) = store_of(&database).await;
        let mut holder = store.begin().await.unwrap();
        let mirror = store
            .partition(&mut holder, "", "mirror/librarybase")
            .await
            .unwrap()
            .unwrap();
        let log = store
            .partition(&mut holder, "", "log")
            .await
            .unwrap()
            .unwrap();
        store.lock_partition(&mut holder, mirror).await.unwrap();
        let on = database.clone();
        let load = tokio::spawn(async move {
            let (store, pipeline, _) = store_of(&database).await;
            let outcome = Box::pin(scatter_ingest::run_bootstrap(
                &store,
                &pipeline,
                JobHeader::mirror("librarybase", "20261001", Mode::Upsert),
                Attestation::by(&operator),
                Registry::default_registry(),
                NOW,
                7,
                writers,
                |prepare| (1..=20).map(move |q| prepare.item(state(1000 + q))),
            ))
            .await;
            (database, outcome)
        });
        let waiting = "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'";
        for _ in 0..400 {
            if load.is_finished() || rows(&on, waiting).await != ["0"] {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!load.is_finished(), "{writers} at once: it waits");
        holder
            .batch_execute("SET LOCAL lock_timeout = '2s'")
            .await
            .unwrap();
        let free = store.lock_partition(&mut holder, log).await;
        store.rollback(holder).await.unwrap();
        let (database, outcome) = load.await.unwrap();
        let outcome = outcome.unwrap_or_else(|e| panic!("{writers} at once: the load ends: {e}"));
        assert!(
            free.is_ok(),
            "{writers} at once: nothing holds the log that waits for the mirror"
        );
        assert_eq!(outcome.counts.created, 20, "{writers} at once");
        assert_eq!(assert_log(&database).await, 20, "{writers} at once");
    }
}

/// A takedown made while an ordinary sync runs (01 §5.4; 0126 A76) holds in the sync's job
/// record too: what the adapter said of the entity in a unit of work before the takedown is
/// in no record after it, and the other refusal stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takedown_during_a_sync_holds_in_its_job_record() {
    const LATER: u32 = Interrupted::LATER;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = created("tsbootstrap_heldsync").await;
    let (store, pipeline, operator) = store_of(&database).await;
    let refused = |q: u32, reason: &str| SyncItem::Rejected {
        upstream_id: format!("Q{q}"),
        reason: reason.into(),
    };
    // Both refusals are in the first unit, which is written before the takedown, and
    // items come until it is answered.
    let (mut read, mut beside, mut answered) = (0, None, None);
    let from = database.clone();
    let items = std::iter::from_fn(move || {
        read += 1;
        match read {
            1 => return Some(refused(LATER, "`site900001.example` is no name")),
            2 => return Some(refused(5, "not a name")),
            40 => {
                let database = from.clone();
                beside = Some(tokio::spawn(async move {
                    assert_eq!(taken_down(&database, LATER).await, Ok(false));
                }));
            }
            _ => {}
        }
        if let Some(task) = beside.take_if(|t| t.is_finished()) {
            assert!(matches!(task.now_or_never(), Some(Ok(()))), "taken down");
            answered = Some(read);
        }
        let over = answered.is_some_and(|at| read > at + 10);
        assert!(
            read < Interrupted::MOST,
            "it is answered while the sync runs"
        );
        (!over).then(|| state(1000 + read))
    });
    let outcome = Box::pin(scatter_ingest::run_sync(
        &store,
        &pipeline,
        JobHeader::mirror("librarybase", "20261001", Mode::Upsert),
        Attestation::by(&operator),
        items,
        1000,
        Registry::default_registry(),
        NOW,
        7,
    ))
    .await
    .unwrap();
    let said = |what: &str| {
        format!("SELECT count(*) FROM log.record WHERE position('{what}'::bytea IN body) > 0")
    };
    assert_eq!(rows(&database, &said("site900001")).await, ["0"]);
    assert_eq!(rows(&database, &said("Q5: not a name")).await, ["1"]);
    assert_eq!((outcome.counts.rejected, outcome.counts.unchanged), (1, 1));
}
