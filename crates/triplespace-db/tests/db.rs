//! Integration tests against a real database named by `TRIPLESPACE_TEST_DATABASE_URL`
//! (a role that may create databases and roles). Without it they pass vacuously.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use scatter_log::conformance::draft;
use scatter_log::registry::{Export, GraphRegistry};
use scatter_log::store::LogStore;
use scatter_log::tree::Segments;
use scatter_log_postgres::{Migration, PartitionInfo, PgLog};
use tokio_postgres::{Client, Config, NoTls};
use triplespace_db::grants::{CREATE_RECORD_TABLE, Ensured, grant_partition, role};
use triplespace_db::migrate::{self, Beside, MigrateError};
use triplespace_db::rebuild::Patience;
use triplespace_db::routing::{Lsn, Route, current_lsn, replay_lsn, route};
use triplespace_db::{Migrator, migrator, private, projection_state};

static COUNTER: AtomicU32 = AtomicU32::new(0);
static EDITED: &[Migration] = &[Migration {
    name: "0001_log",
    sql: "SELECT 1",
}];
static BROKEN: &[Migration] = &[Migration {
    name: "9999_broken",
    sql: "CREATE TABLE ops.half (a int); SELECT nonsense;",
}];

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

/// A fresh, empty database and a client on it.
async fn fresh() -> Client {
    let admin = admin_config().expect("checked by the caller");
    let name = format!(
        "tsdb_test_{}_{}",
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
    connect(&config).await
}

fn skipped() -> bool {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return true;
    }
    false
}

#[tokio::test]
async fn migrations_apply_once_and_notice_edits() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let m = migrator();
    // Before anything is applied, everything is pending; a database an older binary
    // made is the same from the newer binary's side, which is what `triplespace migrate`
    // and the server's startup check read.
    let pending = m.pending(&client).await.unwrap();
    assert_eq!(pending.len(), m.migrations().count());
    assert_eq!(
        pending[0],
        ("scatter-log-postgres".into(), "0001_log".into())
    );
    let first = m.apply(&mut client).await.unwrap();
    assert_eq!(first.applied.len(), m.migrations().count());
    assert!(first.skipped.is_empty());
    assert!(m.pending(&client).await.unwrap().is_empty());
    let second = m.apply(&mut client).await.unwrap();
    assert!(second.applied.is_empty());
    assert_eq!(second.skipped.len(), first.applied.len());
    let status = m.status(&client).await.unwrap();
    assert!(status.iter().all(|s| s.applied_at.is_some()));

    // Every schema is there and the private tables are classified.
    for schema in ["log", "view", "private", "ops"] {
        let n: i64 = client
            .query_one(
                "SELECT count(*) FROM information_schema.tables WHERE table_schema = $1",
                &[&schema],
            )
            .await
            .unwrap()
            .get(0);
        assert!(n > 0, "{schema} has tables");
    }
    private::check(&client).await.unwrap();
    triplespace_db::ops::check(&client).await.unwrap();

    // An edited migration is refused.
    let edited = Migrator::new().with("scatter-log-postgres", EDITED);
    assert!(matches!(
        edited.apply(&mut client).await,
        Err(MigrateError::Changed { .. })
    ));
    // A failing migration applies nothing and records nothing.
    let broken = triplespace_db::migrator().with("triplespace-db", BROKEN);
    assert!(matches!(
        broken.apply(&mut client).await,
        Err(MigrateError::Sql { .. })
    ));
    let half = client
        .query_opt("SELECT 1 FROM information_schema.tables WHERE table_schema = 'ops' AND table_name = 'half'", &[])
        .await
        .unwrap();
    assert!(half.is_none(), "rolled back");
    let recorded = client
        .query_opt(
            "SELECT 1 FROM ops.migration WHERE name = '9999_broken'",
            &[],
        )
        .await
        .unwrap();
    assert!(recorded.is_none());
    // 0033 §4 (A31): a binary with fewer migrations than the database records is behind
    // it, and migrates nothing.
    let older = Migrator::new().with("scatter-log-postgres", scatter_log_postgres::MIGRATIONS);
    assert!(!older.unknown(&client).await.unwrap().is_empty());
    assert!(matches!(
        older.apply(&mut client).await,
        Err(MigrateError::Newer(_))
    ));
    assert!(m.unknown(&client).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_large_view_tables_vacuum_after_a_hundredth() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let rows = client
        .query(
            "SELECT c.oid::regclass::text, c.reloptions FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'view' AND c.reloptions IS NOT NULL ORDER BY 1",
            &[],
        )
        .await
        .unwrap();
    let tables: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    assert_eq!(
        tables,
        [
            "view.activity",
            "view.entity",
            "view.entity_source",
            "view.identifier",
            "view.sitelink",
            "view.term"
        ]
    );
    for r in &rows {
        let options: Vec<String> = r.get(1);
        assert!(
            options.contains(&"autovacuum_vacuum_scale_factor=0.01".to_string()),
            "{options:?}"
        );
    }
}

#[tokio::test]
async fn an_unclassified_private_table_is_caught() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    client
        .batch_execute("CREATE TABLE private.stray (a int)")
        .await
        .unwrap();
    assert!(matches!(
        private::check(&client).await,
        Err(private::PrivateError::Unclassified(t)) if t == "stray"
    ));
    client
        .batch_execute("DROP TABLE private.stray; COMMENT ON TABLE private.password IS 'portability: portable'")
        .await
        .unwrap();
    assert!(matches!(
        private::check(&client).await,
        Err(private::PrivateError::Disagrees { .. })
    ));
}

/// 0126 §1 (A37, A39); 03 §9.9: every table of `view`, `private` and `ops` in a migrated
/// database says what erasure and hiding do to it; a table added with no decision is caught,
/// and so is a registry name with no table.
#[tokio::test]
async fn a_table_with_no_erasure_declaration_is_caught() {
    use triplespace_db::stores::{self, StoreError};
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    stores::check(&client).await.unwrap();
    for schema in ["view", "private", "ops"] {
        client
            .batch_execute(&format!("CREATE TABLE {schema}.stray (a text)"))
            .await
            .unwrap();
        assert_eq!(
            stores::check(&client).await,
            Err(StoreError::Undeclared(format!("{schema}.stray")))
        );
        client
            .batch_execute(&format!("DROP TABLE {schema}.stray"))
            .await
            .unwrap();
    }
    // 08 §6.6; 0111 §10 (A8): what a table of `private` says of the erasure of a tenant is
    // true of its columns, so that an account's key is not overlooked where it is `kept`.
    for (change, table, why) in [
        (
            "ALTER TABLE private.api_key RENAME COLUMN actor_key TO whose",
            "private.api_key",
            "no text column `actor_key`",
        ),
        (
            "ALTER TABLE private.rate_event RENAME COLUMN tenant TO wiki",
            "private.rate_event",
            "no text column `tenant`",
        ),
        // A later tenant may have the slug, and the account's key is then what tells.
        (
            "ALTER TABLE private.rate_event ADD COLUMN actor_key text",
            "private.rate_event",
            "it is `tenant`, and `actor_key` holds an account's key",
        ),
        (
            "ALTER TABLE private.name_tombstone ADD COLUMN actor_key text",
            "private.name_tombstone",
            "`actor_key` holds an account's key",
        ),
    ] {
        client
            .batch_execute(&format!("BEGIN; {change}"))
            .await
            .unwrap();
        let Err(StoreError::TenantColumn { table: of, why: w }) = stores::check(&client).await
        else {
            panic!("{change}");
        };
        assert!(of == table && w.contains(why), "{of}: {w}");
        client.batch_execute("ROLLBACK").await.unwrap();
    }
    client
        .batch_execute("DROP TABLE view.site_stats")
        .await
        .unwrap();
    assert_eq!(
        stores::check(&client).await,
        Err(StoreError::Missing("view.site_stats".into()))
    );
}

/// 0103 A4: an `ops` table without a backup class, or whose comment disagrees with
/// `OPS_TABLES`, is caught, as a `private` table without a portability class is.
#[tokio::test]
async fn an_unclassified_ops_table_is_caught() {
    use triplespace_db::ops;
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    ops::check(&client).await.unwrap();
    client
        .batch_execute("CREATE TABLE ops.stray (a int)")
        .await
        .unwrap();
    assert!(matches!(
        ops::check(&client).await,
        Err(ops::OpsError::Unclassified(t)) if t == "stray"
    ));
    client
        .batch_execute("DROP TABLE ops.stray; COMMENT ON TABLE ops.delivery IS 'backup: carried'")
        .await
        .unwrap();
    assert!(matches!(
        ops::check(&client).await,
        Err(ops::OpsError::Disagrees { .. })
    ));
}

#[tokio::test]
async fn the_public_role_cannot_read_private() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    // A log partition for the grants to apply to, and an accounts one that is hidden.
    let mut log = PgLog::new(client);
    log.create_partition(7, Segments::new(4).unwrap())
        .await
        .unwrap();
    log.create_partition(8, Segments::new(4).unwrap())
        .await
        .unwrap();
    log.append(7, draft(0)).await.unwrap();
    log.append(8, draft(1)).await.unwrap();
    let client = log.into_inner();
    grant_partition(&client, 7, false).await.unwrap();
    grant_partition(&client, 8, true).await.unwrap();

    let as_role = |r: &str, sql: &str| {
        let sql = sql.to_string();
        let r = r.to_string();
        let c = &client;
        async move {
            c.batch_execute(&format!("SET ROLE {r}")).await.unwrap();
            let out = c.query(&sql, &[]).await.map(|rows| rows.len());
            c.batch_execute("RESET ROLE").await.unwrap();
            out
        }
    };
    assert!(
        as_role(role::SERVER, "SELECT * FROM view.entity")
            .await
            .is_ok()
    );
    assert!(
        as_role(role::SERVER, "SELECT * FROM ops.projection_state")
            .await
            .is_ok()
    );
    assert_eq!(
        as_role(role::SERVER, "SELECT * FROM log.record_0000000000000007")
            .await
            .unwrap(),
        1
    );
    assert!(
        as_role(role::SERVER, "SELECT * FROM private.password")
            .await
            .is_err(),
        "0013 §4"
    );
    assert!(
        as_role(role::SERVER, "SELECT * FROM private.api_key")
            .await
            .is_err()
    );
    assert!(
        as_role(role::SERVER, "SELECT * FROM log.record_0000000000000008")
            .await
            .is_err(),
        "the accounts partition is hidden from the public role"
    );
    assert!(
        as_role(role::ACCOUNTS, "SELECT * FROM private.password")
            .await
            .is_ok()
    );
    assert_eq!(
        as_role(role::ACCOUNTS, "SELECT * FROM log.record_0000000000000008")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        as_role(role::VERIFY, "SELECT * FROM log.record_0000000000000007")
            .await
            .unwrap(),
        1
    );
    assert!(
        as_role(role::VERIFY, "SELECT * FROM view.entity")
            .await
            .is_err()
    );
    assert!(as_role(role::VERIFY, "INSERT INTO log.partition (partition, name, graph_iri, history, integrity, export, segment_k, hash) VALUES (99, 'x', '', 'full', 'logged', 'public', 1, 'sha-256') RETURNING partition").await.is_err());
}

/// A partition of each graph of the registry, those with a slug in their name included, made
/// as the command line makes one and holding one record, with whether it is private.
async fn every_graph(client: &Client) -> Vec<(u64, String, bool)> {
    let registry = GraphRegistry::embedded();
    let mut made = Vec::new();
    for (partition, graph) in (0x100..).zip(registry.graphs()) {
        let name = graph.instantiate(&format!("probe{partition:x}"));
        let info = PartitionInfo {
            name: name.clone(),
            export: graph.export,
            ..PartitionInfo::unnamed(partition)
        };
        scatter_log_postgres::log::create_partition_via(
            client,
            partition,
            Segments::new(4).unwrap(),
            &info,
            CREATE_RECORD_TABLE,
        )
        .await
        .unwrap();
        made.push((partition, name, graph.export == Export::Private));
    }
    let private: Vec<&str> = made
        .iter()
        .filter(|(_, _, private)| *private)
        .map(|(_, name, _)| name.as_str())
        .collect();
    assert!(
        private.contains(&"accounts") && private.contains(&"logins"),
        "{private:?}"
    );
    made
}

/// What `role` gets of `sql`, a count.
async fn count_as(client: &Client, role: &str, sql: &str) -> Result<i64, tokio_postgres::Error> {
    client
        .batch_execute(&format!("SET ROLE {role}"))
        .await
        .unwrap();
    let n = client.query_one(sql, &[]).await.map(|row| row.get(0));
    client.batch_execute("RESET ROLE").await.unwrap();
    n
}

/// Checks that every partition is read by the roles it should be and by no other, through
/// `log.record` and through the partition's own table.
async fn private_ones_are_hidden(client: &Client, partitions: &[(u64, String, bool)]) {
    for (partition, name, private) in partitions {
        let parent = format!("SELECT count(*) FROM log.record WHERE partition = {partition}");
        let child = format!(
            "SELECT count(*) FROM {}",
            scatter_log_postgres::ids::record_table(*partition)
        );
        for r in [role::SERVER, role::NOTIFY, role::FEDERATION, role::VERIFY] {
            let seen = count_as(client, r, &parent).await.unwrap();
            assert_eq!(
                seen,
                i64::from(!private),
                "{r} reads `{name}` by log.record"
            );
            let own = count_as(client, r, &child).await;
            assert_eq!(own.is_ok(), !private, "{r} reads the table of `{name}`");
        }
        for sql in [&parent, &child] {
            let seen = count_as(client, role::ACCOUNTS, sql).await.unwrap();
            assert_eq!(seen, 1, "the accounts role reads `{name}`");
        }
    }
}

/// 0013 §4, A98, A139; 03 §1.2: a private partition is hidden from the public roles however
/// it is read: the tenants' accounts, the instance's logins, and whatever graph the registry
/// makes private later. Postgres checks privileges only on the table a query names, so
/// revoking the child table is not enough while a public role may read the parent
/// `log.record`: the parent's row-level security excludes the private partitions' rows, for
/// reads and for writes.
#[tokio::test]
async fn the_public_roles_cannot_read_a_private_partition() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let partitions = every_graph(&client).await;
    let mut log = PgLog::new(client);
    for (partition, _, _) in &partitions {
        log.append(*partition, draft(0)).await.unwrap();
    }
    let client = log.into_inner();
    private_ones_are_hidden(&client, &partitions).await;

    // Nor may the public role write there through the parent; it may elsewhere.
    for (partition, name, private) in &partitions {
        client.batch_execute("SET ROLE ts_server").await.unwrap();
        let out = client
            .execute(
                &format!(
                    "INSERT INTO log.record (partition, \"offset\", appended_at, payload_type, \
                     commitment, header, leaf, body) \
                     VALUES ({partition}, 99, 0, 'test', '', '', '', '')"
                ),
                &[],
            )
            .await;
        client.batch_execute("RESET ROLE").await.unwrap();
        if *private {
            let refused = out.unwrap_err();
            assert!(
                refused
                    .as_db_error()
                    .is_some_and(|e| e.message().contains("row-level security")),
                "`{name}`: {refused:?}"
            );
        } else {
            assert_eq!(out.unwrap(), 1, "`{name}`");
        }
    }
}

/// 0013 A139: a database from before the logins were hidden hides them once it is migrated:
/// the policy is replaced, and the grants on the tables that exist are taken back.
#[tokio::test]
async fn an_upgrade_hides_the_logins() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    let before = triplespace_db::MIGRATIONS
        .iter()
        .position(|m| m.name == "0105_private_partitions")
        .unwrap();
    Migrator::new()
        .with("scatter-log-postgres", scatter_log_postgres::MIGRATIONS)
        .with(triplespace_db::CRATE, &triplespace_db::MIGRATIONS[..before])
        .apply(&mut client)
        .await
        .unwrap();
    let partitions = every_graph(&client).await;
    let mut log = PgLog::new(client);
    for (partition, _, _) in &partitions {
        log.append(*partition, draft(0)).await.unwrap();
    }
    let mut client = log.into_inner();
    let (logins, _, _) = partitions.iter().find(|p| p.1 == "logins").unwrap();
    let logins = format!("SELECT count(*) FROM log.record WHERE partition = {logins}");
    assert_eq!(
        count_as(&client, role::SERVER, &logins).await.unwrap(),
        1,
        "as it was"
    );

    migrator().apply(&mut client).await.unwrap();
    private_ones_are_hidden(&client, &partitions).await;
}

/// 03 §9.10; 0126 A66: an erasure once gave the record of a setting, a link, a binding, a
/// login or an uploaded version a row of `view.activity`, which lists acts alone. The
/// migration deletes such a row and no other: not an erased edit's, and not a row whose
/// record has lost nothing.
#[tokio::test]
async fn the_activity_table_keeps_the_rows_of_acts_alone() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let mut log = PgLog::new(client);
    log.create_partition(7, Segments::new(4).unwrap())
        .await
        .unwrap();
    let client = log.into_inner();
    let records = [
        ("scatter:v0/config", 1_i16),
        ("scatter:v0/link-account", 7),
        ("scatter:v0/binding", 7),
        ("scatter:v0/login", 7),
        ("scatter:v0/upload", 1),
        ("scatter:v0/changeset", 7),
        ("scatter:v0/logevent", 1),
        ("scatter:v0/changeset", 0),
    ];
    for (offset, (payload, erased)) in (0_i64..).zip(records) {
        client
            .execute(
                "INSERT INTO log.record (partition, \"offset\", appended_at, payload_type, \
                 commitment, header, leaf, body, erased) VALUES (7, $1, 0, $2, '', '', '', '', $3)",
                &[&offset, &payload, &erased],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO view.activity (tenant, time, partition, \"offset\", kind, source) \
                 VALUES ('t', now(), 7, $1, 'erased', 'log')",
                &[&offset],
            )
            .await
            .unwrap();
    }
    client
        .batch_execute(include_str!("../migrations/0095_activity_acts_alone.sql"))
        .await
        .unwrap();
    let left: Vec<i64> = client
        .query("SELECT \"offset\" FROM view.activity ORDER BY 1", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(left, [5, 6, 7]);
}

/// 0013 §4, A101: the public role finds a request's caller through `ops.caller_session`
/// and `ops.caller_key`, and still may not read the tables they read; a session whose bot
/// password was revoked is ended by the lookup; a wrong secret finds nothing.
#[tokio::test]
async fn the_public_role_resolves_callers_without_reading_private() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    // The SHA-256 of "s3cret", in hex: the function compares the digest it is given.
    let hash = "1ec1c26b50d5d3c58d9583181af8076655fe00756bf7285940ba3670f99fcba0";
    client
        .batch_execute(&format!(
            "INSERT INTO private.api_key (actor_key, key_id, label, hash, grants)
               VALUES ('actor:7', 'k1', 'bot', '{hash}', ARRAY['edit']),
                      ('actor:7', 'k2', 'old', '{hash}', ARRAY['edit']);
             UPDATE private.api_key SET revoked_at = now() WHERE key_id = 'k2';
             INSERT INTO private.session (id, tenant, actor_key, key_id, expires)
               VALUES ('plain', 'demo', 'actor:7', NULL, now() + interval '1 hour'),
                      ('bot', 'demo', 'actor:7', 'k1', now() + interval '1 hour'),
                      ('dead', 'demo', 'actor:7', 'k2', now() + interval '1 hour');"
        ))
        .await
        .unwrap();
    client
        .batch_execute(&format!("SET ROLE {}", role::SERVER))
        .await
        .unwrap();
    let session = |id: &'static str, tenant: &'static str| {
        let c = &client;
        async move {
            c.query_opt(
                "SELECT actor_key, key_id, key_grants FROM ops.caller_session($1, $2)",
                &[&id, &tenant],
            )
            .await
            .unwrap()
            .map(|r| {
                (
                    r.get::<_, Option<String>>(0),
                    r.get::<_, Option<String>>(1),
                    r.get::<_, Option<Vec<String>>>(2),
                )
            })
        }
    };
    assert_eq!(
        session("plain", "demo").await,
        Some((Some("actor:7".into()), None, None))
    );
    assert_eq!(
        session("bot", "demo").await,
        Some((
            Some("actor:7".into()),
            Some("k1".into()),
            Some(vec!["edit".into()])
        ))
    );
    assert_eq!(session("plain", "other").await, None, "another tenant's");
    assert_eq!(session("dead", "demo").await, None, "its key was revoked");
    let key = |id: &'static str, h: &'static str| {
        let c = &client;
        async move {
            c.query_opt("SELECT actor_key FROM ops.caller_key($1, $2)", &[&id, &h])
                .await
                .unwrap()
                .map(|r| r.get::<_, String>(0))
        }
    };
    assert_eq!(key("k1", hash).await, Some("actor:7".into()));
    assert_eq!(key("k1", "00").await, None, "a wrong secret");
    assert_eq!(key("k2", hash).await, None, "a revoked key");
    assert!(
        client
            .query("SELECT * FROM private.session", &[])
            .await
            .is_err(),
        "the public role still may not read sessions"
    );
    assert!(
        client
            .query("SELECT hash FROM private.api_key", &[])
            .await
            .is_err()
    );
    client.batch_execute("RESET ROLE").await.unwrap();
    let left: i64 = client
        .query_one(
            "SELECT count(*) FROM private.session WHERE id = 'dead'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0, "the dead session was ended");
}

/// Creates partition `partition` as the instance's `accounts`.
async fn create_accounts(client: &Client, partition: u64) {
    let info = PartitionInfo {
        name: "accounts".into(),
        export: Export::Private,
        ..PartitionInfo::unnamed(partition)
    };
    scatter_log_postgres::log::create_partition(
        client,
        partition,
        Segments::new(4).unwrap(),
        &info,
    )
    .await
    .unwrap();
}

/// Every grant to a `ts_*` role in the database: on tables, their columns and sequences, on schemas, as
/// default privileges, and as row-level security policies, as `(kind, object, grantee,
/// privilege)`, sorted.
async fn ts_grants(client: &Client) -> Vec<(String, String, String, String)> {
    client
        .query(
            "SELECT 'object', n.nspname || '.' || c.relname, a.grantee::regrole::text, a.privilege_type
               FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(c.relacl) a
              WHERE n.nspname IN ('log', 'view', 'ops', 'private')
                AND a.grantee::regrole::text LIKE 'ts\\_%'
             UNION ALL
             SELECT 'column', n.nspname || '.' || c.relname || '.' || t.attname, a.grantee::regrole::text,
                    a.privilege_type
               FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid
                    JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(t.attacl) a
              WHERE n.nspname IN ('log', 'view', 'ops', 'private')
                AND a.grantee::regrole::text LIKE 'ts\\_%'
             UNION ALL
             SELECT 'schema', n.nspname, a.grantee::regrole::text, a.privilege_type
               FROM pg_namespace n, aclexplode(n.nspacl) a
              WHERE a.grantee::regrole::text LIKE 'ts\\_%'
             UNION ALL
             SELECT 'function', n.nspname || '.' || f.proname, a.grantee::regrole::text, a.privilege_type
               FROM pg_proc f JOIN pg_namespace n ON n.oid = f.pronamespace, aclexplode(f.proacl) a
              WHERE n.nspname IN ('log', 'view', 'ops', 'private')
                AND a.grantee::regrole::text LIKE 'ts\\_%'
             UNION ALL
             SELECT 'policy', p.schemaname || '.' || p.tablename || ':' || p.policyname,
                    array_to_string(p.roles, ','), coalesce(p.qual, '') || ' / ' || coalesce(p.with_check, '')
               FROM pg_policies p
              WHERE p.schemaname IN ('log', 'view', 'ops', 'private')
             UNION ALL
             SELECT 'default', coalesce(n.nspname, '') || ':' || d.defaclobjtype::text,
                    a.grantee::regrole::text, a.privilege_type
               FROM pg_default_acl d LEFT JOIN pg_namespace n ON n.oid = d.defaclnamespace,
                    aclexplode(d.defaclacl) a
              WHERE a.grantee::regrole::text LIKE 'ts\\_%'
             ORDER BY 1, 2, 3, 4",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

/// The version of every row of the catalogue that a grant or a change to a table rewrites.
async fn catalogue(client: &Client) -> Vec<(String, String, String)> {
    client
        .query(
            "SELECT 'table', c.oid::regclass::text, c.xmin::text FROM pg_class c
             UNION ALL SELECT 'column', a.attrelid::regclass::text || '.' || a.attname, a.xmin::text
               FROM pg_attribute a
             UNION ALL SELECT 'schema', n.nspname::text, n.xmin::text FROM pg_namespace n
             UNION ALL SELECT 'function', p.oid::text, p.xmin::text FROM pg_proc p
             UNION ALL SELECT 'default', d.oid::text, d.xmin::text FROM pg_default_acl d
             UNION ALL SELECT 'policy', p.polname::text, p.xmin::text FROM pg_policy p
             UNION ALL SELECT 'migration', m.name, m.xmin::text FROM ops.migration m
             ORDER BY 1, 2, 3",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// 0013 §4, 08 §6.7: a database restored with `pg_restore --no-owner --no-privileges` has
/// its `ops.migration` rows and none of its grants; the next migration run gives back
/// every grant the migrations and the partitions' creation gave, accounts partition
/// excluded as before.
#[tokio::test]
async fn ensure_restores_what_migrations_granted() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let mut log = PgLog::new(client);
    log.create_partition(7, Segments::new(4).unwrap())
        .await
        .unwrap();
    create_accounts(log.client(), 8).await;
    let mut client = log.into_inner();
    grant_partition(&client, 7, false).await.unwrap();
    grant_partition(&client, 8, true).await.unwrap();
    let granted = ts_grants(&client).await;
    // 0013 §4 (A142): what the migrations and the partitions' creation gave is found to be
    // all there, and nothing is given again.
    let before = catalogue(&client).await;
    let applied = migrator().apply(&mut client).await.unwrap();
    assert_eq!(applied.grants, Some(Ensured::default()));
    assert_eq!(catalogue(&client).await, before);
    assert!(granted.contains(&(
        "object".into(),
        "private.email".into(),
        role::NOTIFY.into(),
        "SELECT".into()
    )));
    // The public API's role may vacuum it, for the erasure worker (01 §5.2; 0013 A121),
    // which shows it no row.
    let vacuums = |g: &(String, String, String, String)| g.2 == role::SERVER && g.3 == "MAINTAIN";
    assert!(
        !granted
            .iter()
            .any(|g| g.1 == "log.record_0000000000000008" && g.2 != role::ACCOUNTS && !vacuums(g)),
        "the accounts partition is hidden from every role but the accounts role"
    );
    assert!(
        granted
            .iter()
            .any(|g| g.1 == "log.record_0000000000000008" && vacuums(g)),
        "and the public API's role may vacuum it"
    );
    assert_eq!(
        granted.iter().filter(|g| g.0 == "policy").count(),
        2,
        "log.record's two policies (A98, A139)"
    );

    // What `--no-privileges` leaves: no grant to any of the roles; and what a restore onto
    // a server without the roles leaves: no policy that names one.
    let roles = role::ALL.join(", ");
    client
        .batch_execute(&format!(
            "REVOKE ALL ON ALL TABLES IN SCHEMA log, view, ops, private FROM {roles};
             REVOKE ALL ON ALL SEQUENCES IN SCHEMA log, view, ops, private FROM {roles};
             REVOKE ALL ON SCHEMA log, view, ops, private FROM {roles};
             ALTER DEFAULT PRIVILEGES IN SCHEMA log, view, ops, private REVOKE ALL ON TABLES FROM {roles};
             ALTER DEFAULT PRIVILEGES IN SCHEMA log, view, ops, private REVOKE ALL ON SEQUENCES FROM {roles};
             REVOKE ALL ON ALL FUNCTIONS IN SCHEMA ops, log FROM {roles};
             DROP POLICY ts_accounts_reads_all ON log.record;
             DROP POLICY ts_public_skips_private ON log.record;"
        ))
        .await
        .unwrap();
    assert_eq!(ts_grants(&client).await, Vec::new());

    let applied = migrator().apply(&mut client).await.unwrap();
    assert!(applied.applied.is_empty(), "nothing to migrate");
    let ensured = applied.grants.expect("the migrator ensures grants");
    assert!(ensured.policies && !ensured.given.is_empty());
    assert_eq!(ts_grants(&client).await, granted);

    // A second run changes nothing, and one thing missing is all that is given: a policy, a
    // column's grant, and what a role should not have.
    let second = migrator().apply(&mut client).await.unwrap();
    assert_eq!(second.grants, Some(Ensured::default()));
    client
        .batch_execute(
            "REVOKE UPDATE (next_offset) ON log.partition FROM ts_server;
             GRANT DELETE ON log.record_0000000000000007 TO ts_notify;
             GRANT SELECT ON log.record_0000000000000008 TO ts_server;",
        )
        .await
        .unwrap();
    let third = migrator().apply(&mut client).await.unwrap().grants.unwrap();
    assert_eq!(
        third.given,
        [
            "REVOKE DELETE ON TABLE log.record_0000000000000007 FROM ts_notify",
            "REVOKE SELECT ON TABLE log.record_0000000000000008 FROM ts_server",
            "GRANT UPDATE (next_offset) ON TABLE log.partition TO ts_server",
        ]
    );
    assert!(!third.policies);
    assert_eq!(ts_grants(&client).await, granted);
}

/// A server's connection in the middle of something: the log, read in a transaction that
/// stays open until the client is told to end it.
async fn reading(client: &Client) -> Client {
    let reader = another(client).await;
    reader
        .batch_execute(
            "SET application_name = 'a busy server'; BEGIN; SELECT 1 FROM log.record LIMIT 1",
        )
        .await
        .unwrap();
    reader
}

/// One more connection to the database of `client`.
async fn another(client: &Client) -> Client {
    let name: String = client
        .query_one("SELECT current_database()::text", &[])
        .await
        .unwrap()
        .get(0);
    let mut config = admin_config().unwrap();
    config.dbname(&name);
    connect(&config).await
}

/// Returns once the process `pid` waits for a lock.
async fn until_it_waits(watch: &Client, pid: i32) {
    let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid = $1 AND NOT granted)";
    let waiting = async || -> bool { watch.query_one(waits, &[&pid]).await.unwrap().get(0) };
    soon("for the process to wait", async {
        while !waiting().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

async fn pid(client: &Client) -> i32 {
    client
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0)
}

/// What fails where something waits that should not, rather than hang.
async fn soon<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_mins(1), work)
        .await
        .unwrap_or_else(|_| panic!("{what}: it waits"))
}

/// 03 §1.4; 0013 §4 (A142): a run with nothing to do locks nothing that a server beside it
/// would notice: it ends while a transaction has the log open.
#[tokio::test]
async fn a_run_with_nothing_to_do_waits_for_nobody() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let before = catalogue(&client).await;
    let reader = reading(&client).await;
    let none = migrator().with_patience(Patience {
        each: Duration::from_mins(10),
        whole: Duration::ZERO,
    });
    let applied = soon("nothing to do", none.apply(&mut client))
        .await
        .expect("a run with nothing to do");
    assert!(applied.applied.is_empty());
    assert_eq!(applied.grants, Some(Ensured::default()));
    assert_eq!(catalogue(&client).await, before, "nothing is written");
    reader.batch_execute("COMMIT").await.unwrap();
}

/// 03 §1.4 (0013 A142): a migration that needs a table others read waits for it a turn at a
/// time, in between lets what came behind it go on, says what it waits for, and gives up
/// with that; nothing of it is there then, and the next run applies it.
#[tokio::test]
async fn a_migration_does_not_keep_the_server_waiting() {
    static NEEDS_THE_LOG: &[Migration] = &[
        Migration {
            name: "9998_before",
            sql: "CREATE TABLE ops.before (a int);",
        },
        Migration {
            name: "9999_needs_the_log",
            sql: "CREATE TABLE ops.half (a int);
                  ALTER TABLE log.record ADD COLUMN extra int;",
        },
    ];
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let watch = another(&client).await;
    let reader = reading(&client).await;
    let behind = another(&client).await;
    let (own, holder) = (pid(&client).await, pid(&reader).await);
    let short = migrator()
        .with("test", NEEDS_THE_LOG)
        .with_patience(Patience {
            each: Duration::from_secs(2),
            whole: Duration::ZERO,
        });
    let mut said = Vec::new();
    let mut say = |waits: &str| said.push(waits.to_owned());
    let mut beside = Beside::new(&watch, &mut say);
    let (done, ()) = tokio::join!(
        soon(
            "the migration",
            short.apply_beside(&mut client, &mut beside)
        ),
        async {
            // Who comes to the log as it waits is behind it, and is let go before its
            // transaction, the one it waits for, has ended.
            until_it_waits(&reader, own).await;
            let read = behind.query("SELECT 1 FROM log.record LIMIT 1", &[]);
            soon("a reader behind it", read).await.unwrap();
        }
    );
    let Err(MigrateError::Held {
        step, on, holders, ..
    }) = &done
    else {
        panic!("{done:?}");
    };
    assert_eq!(step, "test/9999_needs_the_log");
    assert_eq!(on, "log.record");
    assert!(
        holders.contains(&format!("process {holder} (a busy server), open for")),
        "{holders}"
    );
    let why = done.unwrap_err().to_string();
    for part in ["Stop the server and the provisioner", "run this again"] {
        assert!(why.contains(part), "{why}");
    }
    assert!(
        said.iter()
            .any(|s| s.starts_with("log.record, held by process") && s.contains("a busy server")),
        "{said:?}"
    );

    // What was before it is there, and nothing of it is.
    let made = async |client: &Client| -> (bool, bool, Vec<String>) {
        let row = client
            .query_one(
                "SELECT to_regclass('ops.before') IS NOT NULL, to_regclass('ops.half') IS NOT NULL,
                        ARRAY(SELECT name FROM ops.migration WHERE crate_name = 'test' ORDER BY name)",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(
        made(&client).await,
        (true, false, vec!["9998_before".into()])
    );

    // The next run goes on from there. It is told to try for long: as soon as it says what
    // it waits for, that ends, and it is applied.
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let mut say = move |waits: &str| told.send(waits.to_owned()).unwrap();
    let mut beside = Beside::new(&watch, &mut say);
    let long = short.with_patience(Patience {
        each: Duration::from_secs(2),
        whole: Duration::from_hours(1),
    });
    let (done, ()) = tokio::join!(
        soon("the migration", long.apply_beside(&mut client, &mut beside)),
        async {
            heard.recv().await.expect("it says what it waits for");
            reader.batch_execute("COMMIT").await.unwrap();
        }
    );
    assert_eq!(
        done.unwrap().applied,
        [("test".to_owned(), "9999_needs_the_log".to_owned())]
    );
    assert!(made(&client).await.1);
}

/// 03 §1.4 (0078 A13): what may be an older server's connection is counted beside a run, by a
/// name of ours or none; this program's own and another's are not.
#[tokio::test]
async fn a_server_that_may_run_on_is_seen() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let watch = another(&client).await;
    let other = another(&client).await;
    let call = async |c: &Client, name: &str| {
        let named = format!("SET application_name = '{name}'");
        c.batch_execute(&named).await.unwrap();
    };
    // The last is a name that the URL gives every program.
    for (own, name, seen) in [
        ("triplespace migrate", "", 1),
        ("triplespace migrate", "triplespace-server", 1),
        ("triplespace migrate", "triplespace migrate", 0),
        ("triplespace migrate", "psql", 0),
        ("wiki", "wiki", 1),
    ] {
        call(&client, own).await;
        call(&watch, own).await;
        call(&other, name).await;
        let found = migrate::others(&client, &watch).await.unwrap();
        assert_eq!(found, seen, "{own}, {name}");
    }
}

/// 03 §1.4 (0013 A142): two runs at once, and a run beside a restore or an `instance
/// create`, come one after the other, and the second finds applied what the first applied.
#[tokio::test]
async fn two_runs_at_once_come_one_after_the_other() {
    if skipped() {
        return;
    }
    let mut first = fresh().await;
    let mut second = another(&first).await;
    let watch = another(&first).await;
    // Both are at the door before either is let in.
    migrate::alone(&watch, &mut Beside::default())
        .await
        .unwrap();
    let pids = (pid(&first).await, pid(&second).await);
    let m = migrator();
    let (one, other, ()) = tokio::join!(m.apply(&mut first), m.apply(&mut second), async {
        until_it_waits(&watch, pids.0).await;
        until_it_waits(&watch, pids.1).await;
        migrate::release(&watch).await.unwrap();
    });
    let (one, other) = (one.expect("one run"), other.expect("the other"));
    let all = m.migrations().count();
    let mut applied = [one.applied.len(), other.applied.len()];
    applied.sort_unstable();
    assert_eq!(applied, [0, all]);

    // One that waits says for what, and names who has it, not who waits for it as well.
    let mut third = another(&first).await;
    migrate::alone(&watch, &mut Beside::default())
        .await
        .unwrap();
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let mut say = move |waits: &str| told.send(waits.to_owned()).unwrap();
    let eyes = another(&first).await;
    let mut beside = Beside::new(&eyes, &mut say);
    let holder = pid(&watch).await;
    let (ahead, waited, ()) = tokio::join!(
        m.apply(&mut second),
        async {
            until_it_waits(&watch, pids.1).await;
            m.apply_beside(&mut third, &mut beside).await
        },
        async {
            let said = soon("what it waits for", heard.recv()).await.unwrap();
            assert!(
                said.starts_with("another run of the migrations, a restore or")
                    && said.contains(&format!("held by process {holder} ("))
                    && said.matches("process ").count() == 1,
                "{said}"
            );
            migrate::release(&watch).await.unwrap();
        }
    );
    assert!(ahead.unwrap().applied.is_empty() && waited.unwrap().applied.is_empty());

    // The lock is given back, by a run that fails as well.
    let edited = Migrator::new().with("scatter-log-postgres", EDITED);
    edited.apply(&mut first).await.unwrap_err();
    soon("the lock", migrate::alone(&watch, &mut Beside::default()))
        .await
        .unwrap();
}

#[tokio::test]
async fn projection_state_and_lag() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let mut log = PgLog::new(client);
    log.create_partition(3, Segments::new(4).unwrap())
        .await
        .unwrap();
    for n in 0..5 {
        log.append(3, draft(n)).await.unwrap();
    }
    let client = log.into_inner();
    assert_eq!(
        projection_state::applied(&client, "entity", 3)
            .await
            .unwrap(),
        0
    );
    projection_state::set_applied(&client, "entity", 3, 2)
        .await
        .unwrap();
    projection_state::set_applied(&client, "term", 3, 5)
        .await
        .unwrap();
    projection_state::set_applied(&client, "entity", 3, 3)
        .await
        .unwrap();
    assert_eq!(
        projection_state::applied(&client, "entity", 3)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        projection_state::lags(&client, 3).await.unwrap(),
        vec![("entity".to_string(), 3, 5), ("term".to_string(), 5, 5)]
    );
}

#[tokio::test]
async fn lsn_routing_on_a_primary() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let before = current_lsn(&client).await.unwrap();
    client
        .batch_execute("CREATE TABLE t (a int); INSERT INTO t VALUES (1)")
        .await
        .unwrap();
    let after = current_lsn(&client).await.unwrap();
    assert!(after > before, "writes advance the WAL");
    assert_eq!(
        replay_lsn(&client).await.unwrap(),
        None,
        "a primary replays nothing"
    );
    assert_eq!(route(Some(after), None), Route::Primary);
    assert_eq!(route(Some(before), Some(after)), Route::Replica);
    assert_eq!(Lsn::parse(&after.to_text()), Some(after));
}

#[tokio::test]
async fn pools_connect() {
    if skipped() {
        return;
    }
    let client = fresh().await;
    let name: String = client
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    let mut config = admin_config().unwrap();
    config.dbname(&name);
    // Rebuild a URL the pool can parse from the pieces we have.
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    let url = url
        .rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap();
    let pool = triplespace_db::pool::pool(&url, 2).unwrap();
    let c = pool.get().await.unwrap();
    let one: i32 = c.query_one("SELECT 1", &[]).await.unwrap().get(0);
    assert_eq!(one, 1);
    assert!(triplespace_db::pool::pool("not a url", 1).is_err());
}

// 0014 A32: a bounded query that runs too long, or whose future is dropped, is cancelled
// in Postgres, so the connection is free for the next query at once; one that finishes is
// left alone.

/// How long the next query on `client` takes: as long as the one before it still runs.
async fn next_query_wait(client: &Client) -> std::time::Duration {
    let start = std::time::Instant::now();
    client
        .query_one("SELECT 1", &[])
        .await
        .expect("the next query");
    start.elapsed()
}

#[tokio::test]
async fn a_bounded_query_past_its_limit_is_cancelled() {
    if skipped() {
        return;
    }
    let client = connect(&admin_config().unwrap()).await;
    let out = triplespace_db::pool::bounded(
        &client,
        &triplespace_db::pool::Canceller::plain(),
        std::time::Duration::from_millis(300),
        client.query_one("SELECT pg_sleep(60)", &[]),
    )
    .await;
    assert!(out.is_err(), "the limit passed first");
    assert!(
        next_query_wait(&client).await < std::time::Duration::from_secs(10),
        "the sleep was cancelled, not left to run its minute"
    );
}

#[tokio::test]
async fn a_dropped_bounded_query_is_cancelled() {
    if skipped() {
        return;
    }
    let client = std::sync::Arc::new(connect(&admin_config().unwrap()).await);
    let running = {
        let client = client.clone();
        tokio::spawn(async move {
            let _ = triplespace_db::pool::bounded(
                &client,
                &triplespace_db::pool::Canceller::plain(),
                std::time::Duration::from_mins(10),
                client.query_one("SELECT pg_sleep(60)", &[]),
            )
            .await;
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // The request is dropped: its future with it.
    running.abort();
    let _ = running.await;
    assert!(
        next_query_wait(&client).await < std::time::Duration::from_secs(10),
        "dropping the future cancelled the sleep"
    );
}

#[tokio::test]
async fn a_bounded_query_that_finishes_is_left_alone() {
    if skipped() {
        return;
    }
    let client = connect(&admin_config().unwrap()).await;
    let out = triplespace_db::pool::bounded(
        &client,
        &triplespace_db::pool::Canceller::plain(),
        std::time::Duration::from_secs(30),
        client.query_one("SELECT 41 + 1", &[]),
    )
    .await
    .expect("within the limit")
    .expect("the query");
    assert_eq!(out.get::<_, i32>(0), 42);
    // Nothing was sent to cancel: a query started once any cancel would have arrived
    // runs to its end.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let row = client
        .query_one("SELECT pg_sleep(0.5), 7", &[])
        .await
        .expect("not cancelled");
    assert_eq!(row.get::<_, i32>(1), 7);
}

/// 0013 §4, A126; 03 §1.2: on `log` a role holds what it uses. The public API's role and
/// the accounts role append, erase and compact, and cannot so much as ask for another
/// change; the notifier and the federation service read.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn roles_hold_what_they_use_of_the_log() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let mut log = PgLog::new(client);
    log.create_partition(7, Segments::new(1).unwrap())
        .await
        .unwrap();
    grant_partition(log.client(), 7, false).await.unwrap();
    // The first by the owner, so that every table but the two signed ones has a row.
    log.append(7, draft(0)).await.unwrap();
    log.client()
        .batch_execute(
            "CREATE SEQUENCE log.\"probe.rev\";
             INSERT INTO log.checkpoint VALUES (7, 1, '', '', '', now());
             INSERT INTO log.segment_manifest VALUES (7, 0, '', '', now())",
        )
        .await
        .unwrap();
    for r in [role::SERVER, role::ACCOUNTS] {
        log.client()
            .batch_execute(&format!("SET ROLE {r}"))
            .await
            .unwrap();
        let first = log.append(7, draft(1)).await.unwrap().offset;
        log.append(7, draft(2)).await.unwrap();
        log.erase_parts(7, first, &[0]).await.unwrap();
        log.compact(7, &[first]).await.unwrap();
        log.client()
            .query_one("SELECT nextval('log.\"probe.rev\"')", &[])
            .await
            .unwrap();
        log.client().batch_execute("RESET ROLE").await.unwrap();
    }

    let client = log.into_inner();
    let as_role = async |r: &str, sql: &str| {
        client
            .batch_execute(&format!("SET ROLE {r}"))
            .await
            .unwrap();
        let out = client.batch_execute(sql).await;
        client.batch_execute("RESET ROLE").await.unwrap();
        out.map_err(|e| {
            e.code()
                .map_or_else(|| e.to_string(), |c| c.code().to_string())
        })
    };
    let denied = Err("42501".to_string());
    let changes = [
        "UPDATE log.partition SET name = 'x'",
        "UPDATE log.partition SET history = 'latest'",
        "DELETE FROM log.partition",
        "UPDATE log.record SET header = ''",
        "UPDATE log.record SET leaf = ''",
        "UPDATE log.record_0000000000000007 SET erased = 1",
        "DELETE FROM log.record_0000000000000007",
        "UPDATE log.merkle_node SET hash = ''",
        "DELETE FROM log.merkle_node",
        "UPDATE log.checkpoint SET signed_note = ''",
        "DELETE FROM log.checkpoint",
        "UPDATE log.segment_manifest SET signed_note = ''",
        "DELETE FROM log.segment_manifest",
        "TRUNCATE log.record",
        "TRUNCATE log.record_0000000000000007",
        "ALTER TABLE log.record DISABLE TRIGGER append_only_update",
    ];
    for r in [
        role::SERVER,
        role::ACCOUNTS,
        role::NOTIFY,
        role::FEDERATION,
        role::VERIFY,
    ] {
        for sql in changes {
            assert_eq!(as_role(r, sql).await, denied, "{r}: {sql}");
        }
    }
    for r in [role::NOTIFY, role::FEDERATION] {
        for table in [
            "partition",
            "record",
            "record_0000000000000007",
            "merkle_node",
            "checkpoint",
            "segment_manifest",
        ] {
            assert_eq!(
                as_role(r, &format!("SELECT * FROM log.{table}")).await,
                Ok(()),
                "{r} reads log.{table}"
            );
            assert_eq!(
                as_role(
                    r,
                    &format!("INSERT INTO log.{table} SELECT * FROM log.{table}")
                )
                .await,
                denied,
                "{r} writes log.{table}"
            );
        }
        for sql in [
            "UPDATE log.partition SET next_offset = 99",
            "UPDATE log.record SET erased = 1",
            "DELETE FROM log.record",
            "SELECT nextval('log.\"probe.rev\"')",
        ] {
            assert_eq!(as_role(r, sql).await, denied, "{r}: {sql}");
        }
    }
}

// 0013 §2, A138, A140; 03 §2.1, §2.4: the two ways of making a partition make the same record
// table, with its indexes, its options and the triggers that refuse to rewrite it, and a table
// a running server made with the function as it was gets the one it lacked.
#[tokio::test]
async fn both_ways_of_making_a_record_table_refuse_its_truncate() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let segments = Segments::new(1).unwrap();
    let info = PartitionInfo::compactable;
    scatter_log_postgres::log::create_partition(&client, 7, segments, &info(7))
        .await
        .unwrap();
    scatter_log_postgres::log::create_partition_via(
        &client,
        8,
        segments,
        &info(8),
        triplespace_db::grants::CREATE_RECORD_TABLE,
    )
    .await
    .unwrap();
    let made = async |p: u64| -> Vec<Vec<String>> {
        let table = format!("record_{p:016x}");
        let mut out = Vec::new();
        for sql in [
            "SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = $1::text::regclass ORDER BY 1",
            "SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE tgrelid = $1::text::regclass ORDER BY 1",
            "SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::text::regclass ORDER BY 1",
        ] {
            let rows = client.query(sql, &[&format!("log.{table}")]).await.unwrap();
            out.push(
                rows.iter()
                    .map(|r| r.get::<_, String>(0).replace(&table, "TABLE"))
                    .collect(),
            );
        }
        out
    };
    let table = made(7).await;
    assert_eq!(table[1].len(), 3, "{:?}", table[1]);
    assert_eq!(table, made(8).await);

    let truncate = async |p: u64| {
        client
            .batch_execute(&format!("TRUNCATE log.record_{p:016x}"))
            .await
            .map_err(|e| e.code().unwrap().code().to_string())
    };
    for p in [7, 8] {
        assert_eq!(truncate(p).await, Err("LOGAO".to_string()), "{p}");
    }
    client
        .batch_execute("DROP TRIGGER append_only_truncate ON log.record_0000000000000008")
        .await
        .unwrap();
    assert_eq!(truncate(8).await, Ok(()));
    let migration = triplespace_db::MIGRATIONS
        .iter()
        .find(|m| m.name == "0109_record_table_truncate")
        .unwrap();
    client.batch_execute(migration.sql).await.unwrap();
    assert_eq!(truncate(8).await, Err("LOGAO".to_string()));
    assert_eq!(made(7).await, made(8).await);
}

// 0129 §1; 22 §1.2 rule 13; 0024 A32: the migration that states "one actor owns a signing
// key" as a unique index first removes what a log from before the rule projected: of the
// rows of one key on a tenant, the one with the lowest `(registered, actor_key)` stays.
#[tokio::test]
async fn the_signing_key_migration_keeps_the_first_registrant() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    let insert = "INSERT INTO view.signing_key
                    (tenant, actor_key, key_id, alg, public_key, valid_from, registered, \"offset\")
                  VALUES ($1, $2, $3, 'ed25519', '\\x00', 0, $4, $4)";
    client
        .execute(insert, &[&"t", &"local:2", &"shared", &5_i64])
        .await
        .unwrap();
    // The index is what refuses a second owner.
    let refused = client
        .execute(insert, &[&"t", &"local:1", &"shared", &9_i64])
        .await
        .expect_err("a second owner of one key");
    assert_eq!(
        refused.code(),
        Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION),
        "{refused}"
    );
    assert_eq!(
        refused.as_db_error().and_then(|e| e.constraint()),
        Some("signing_key_one_owner")
    );

    // A database as it was before the migration: no such index, and one key held by two
    // actors, a third by two that registered at one offset, the same key on another
    // tenant, and a key with one holder.
    client
        .batch_execute("DROP INDEX view.signing_key_one_owner")
        .await
        .unwrap();
    for (tenant, actor, key, registered) in [
        ("t", "local:1", "shared", 9_i64),
        ("t", "local:3", "shared", 7),
        ("t", "local:5", "tied", 4),
        ("t", "local:4", "tied", 4),
        ("u", "local:9", "shared", 1),
        ("t", "local:1", "own", 2),
    ] {
        client
            .execute(insert, &[&tenant, &actor, &key, &registered])
            .await
            .unwrap();
    }
    let sql = triplespace_db::MIGRATIONS
        .iter()
        .find(|m| m.name == "0091_signing_key_one_owner")
        .expect("the migration is registered")
        .sql;
    client.batch_execute(sql).await.unwrap();
    // Idempotent, as every migration is.
    client.batch_execute(sql).await.unwrap();
    let left: Vec<(String, String, String)> = client
        .query(
            "SELECT tenant, key_id, actor_key FROM view.signing_key ORDER BY tenant, key_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let row = |t: &str, k: &str, a: &str| (t.to_string(), k.to_string(), a.to_string());
    assert_eq!(
        left,
        vec![
            row("t", "own", "local:1"),
            row("t", "shared", "local:2"),
            row("t", "tied", "local:4"),
            row("u", "shared", "local:9"),
        ]
    );
    // And the index is back, with the one it replaced gone.
    let indexes: Vec<String> = client
        .query(
            "SELECT indexname FROM pg_indexes
             WHERE schemaname = 'view' AND tablename = 'signing_key' ORDER BY indexname",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(indexes, ["signing_key_one_owner", "signing_key_pkey"]);
}

/// 0126 §1, §2 (A57): the migration that has erasures take what the projections' queue
/// holds does so for the erasures made before it. A row the worker has given up on would
/// otherwise keep an erased title, or an error that quotes one, until an operator acts. A
/// tenant that erased nothing keeps its rows, and so does a row that only waits; applied
/// again it changes nothing.
#[tokio::test]
async fn a_migration_takes_what_an_earlier_erasure_left_in_the_queue() {
    if skipped() {
        return;
    }
    let mut client = fresh().await;
    migrator().apply(&mut client).await.unwrap();
    client
        .batch_execute(
            "INSERT INTO view.activity (tenant, time, partition, \"offset\", kind, source, log_type)
             VALUES ('erased', now(), 1, 9, 'log', 'pages', 'erase'),
                    ('other', now(), 2, 9, 'log', 'pages', 'move');
             INSERT INTO ops.projection_work
                    (projection, tenant, partition, \"offset\", key, attempts, last_error)
             SELECT p, t, 1, 7, k, a, e
               FROM (VALUES ('erased'), ('other')) AS t (t),
                    (VALUES ('report', 'title:0:Given up', 9, 'met Given up'),
                            ('report', 'category:Given up', 2, 'met Given up'),
                            ('report', 'title:0:Waiting', 0, NULL),
                            ('report', 'page:4', 9, 'met Given up'),
                            ('entity', 'Q4', 9, 'met Given up')) AS r (p, k, a, e);",
        )
        .await
        .unwrap();
    let rows = async |client: &Client| -> Vec<String> {
        client
            .query(
                "SELECT concat_ws(' | ', tenant, projection, key, attempts, last_error)
                   FROM ops.projection_work ORDER BY 1",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    let other = [
        "other | entity | Q4 | 9 | met Given up",
        "other | report | category:Given up | 2 | met Given up",
        "other | report | page:4 | 9 | met Given up",
        "other | report | title:0:Given up | 9 | met Given up",
        "other | report | title:0:Waiting | 0",
    ];
    let gone = "the text of this error went with an erasure";
    let mut expected = vec![
        format!("erased | entity | Q4 | 9 | {gone}"),
        format!("erased | report | page:4 | 9 | {gone}"),
        "erased | report | tenant | 0".to_string(),
        "erased | report | title:0:Waiting | 0".to_string(),
    ];
    expected.extend(other.map(String::from));
    let sql = include_str!("../migrations/0093_erased_queues.sql");
    for _ in 0..2 {
        client.batch_execute(sql).await.unwrap();
        assert_eq!(rows(&client).await, expected);
    }

    // A takedown in a mirror reaches every tenant, whose composition reads the mirror.
    client
        .batch_execute(
            "INSERT INTO view.mirror_hold (partition, entity_id, \"offset\", held_at)
             VALUES (3, 'XDQ21', 4, now())",
        )
        .await
        .unwrap();
    client.batch_execute(sql).await.unwrap();
    let left = rows(&client).await;
    assert!(!left.iter().any(|r| r.contains("Given up")), "{left:#?}");
}
