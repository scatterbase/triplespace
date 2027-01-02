//! The step-1 projections against a real database named by
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::sync::atomic::{AtomicU32, Ordering};

use ed25519_dalek::SigningKey;
use scatter_actors::acl::{Acl, ReadKind, Target};
use scatter_actors::actor::ActorRecord;
use scatter_actors::issuer::IssuerRegistry;
use scatter_actors::key::ActorKey;
use scatter_actors::membership::{Block, Membership};
use scatter_log::body::{ATTESTATION, Body, CONTENT};
use scatter_log::cbor::{self, Value};
use scatter_log::genesis::Genesis;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::{
    Export, GraphRegistry, History, Integrity, KeyEntry, PAYLOAD_CONFIG, Scope,
};
use scatter_log::store::{Draft, LogStore};
use scatter_log::tree::Segments;
use scatter_log_postgres::{PartitionInfo, PgLog, log};
use scatter_projection::{Backend, Budget, Pipeline};
use tokio_postgres::{Client, Config, NoTls};
use triplespace_projections::actors::payload;
use triplespace_projections::{Farm, PgBackend, milestone_pipeline};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const TENANT: &str = "librarybase";
const ACTORS: u64 = 0x1001;
const TENANT_LOG: u64 = 0x1002;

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

/// A fresh, migrated database: its name, a client, and a pool-backed projection backend.
async fn fresh() -> (String, Client, PgBackend) {
    let admin = admin_config().expect("checked by the caller");
    let name = format!(
        "tsproj_test_{}_{}",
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
    let pool = triplespace_db::pool::pool(&url, 4).unwrap();
    (
        name,
        client,
        PgBackend::new(pool).waits_for_reads(std::time::Duration::ZERO),
    )
}

fn skipped() -> bool {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return true;
    }
    false
}

fn farm() -> Farm {
    Farm {
        slug: "scatter".into(),
        code: "scatter".into(),
        base: "https://scatter.example".into(),
    }
}

fn pipeline() -> Pipeline<PgBackend> {
    milestone_pipeline(IssuerRegistry::default_registry().clone(), farm()).unwrap()
}

fn draft(payload_type: &str, key: &str, content: &Value) -> Draft {
    // Membership records project as `rights/rights` events, whose log IDs are unique.
    static LOGID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    Draft {
        appended_at: 1_790_000_000_000_000,
        payload_type: payload_type.into(),
        key: Some(key.into()),
        revid: None,
        logid: Some(LOGID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
        page_id: None,
        body: Body::core(
            content,
            &Value::text("test"),
            &Value::map(vec![(Value::text("actor"), Value::text("local:1"))]),
        )
        .unwrap(),
    }
}

fn config_draft(kind: &str, code: &str, entry: &Value) -> Draft {
    draft(PAYLOAD_CONFIG, &format!("{kind}:{code}"), entry)
}

fn serde_value<T: serde::Serialize>(v: &T) -> Value {
    cbor::to_value(v).unwrap()
}

/// Genesis, a tenant with its actors and log partitions, and a set of actor-side records.
#[allow(clippy::too_many_lines)]
async fn seed(client: Client) -> Client {
    let key = SigningKey::from_bytes(&[17; 32]);
    let mut store = PgLog::new(client);
    Genesis {
        partition: CONFIG_PARTITION,
        scope: Scope::Instance,
        key: KeyEntry::ed25519(key.verifying_key().to_bytes()),
        segment_exponent: 16,
        appended_at: 1,
        founding: Value::map(Vec::new()),
        attestation: Value::map(vec![(
            Value::text("actor"),
            Value::text("instance:scatter"),
        )]),
        comment: None,
    }
    .append(&mut store, &GraphRegistry::embedded())
    .await
    .unwrap();
    store
        .append(
            0,
            config_draft(
                "tenant",
                TENANT,
                &Value::map(vec![
                    (Value::text("kind"), Value::text("tenant")),
                    (Value::text("slug"), Value::text(TENANT)),
                    (Value::text("base"), Value::text("https://librarybase.org")),
                    (Value::text("issuer"), Value::text(TENANT)),
                ]),
            ),
        )
        .await
        .unwrap();
    store
        .append(
            0,
            config_draft(
                "group",
                "sysop",
                &Value::map(vec![
                    (Value::text("kind"), Value::text("group")),
                    (Value::text("name"), Value::text("sysop")),
                    (
                        Value::text("permissions"),
                        Value::Array(vec![
                            Value::text("edit"),
                            Value::text("delete"),
                            Value::text("block"),
                        ]),
                    ),
                ]),
            ),
        )
        .await
        .unwrap();
    let client = store.into_inner();
    for (partition, name, export) in [
        (ACTORS, "actors", Export::Internal),
        (TENANT_LOG, "log", Export::Internal),
    ] {
        log::create_partition(
            &client,
            partition,
            Segments::new(8).unwrap(),
            &PartitionInfo {
                tenant: Some(TENANT.into()),
                name: name.into(),
                graph_iri: format!("https://librarybase.org/graph/{name}"),
                history: History::Full,
                integrity: Integrity::Logged,
                export,
                hash: "sha-256".into(),
                origin: None,
            },
        )
        .await
        .unwrap();
    }
    let mut store = PgLog::new(client);
    let alice = ActorKey::local(1);
    let bot = ActorKey::local(2);
    for d in [
        draft(
            payload::ACTOR,
            &alice.to_string(),
            &serde_value(&ActorRecord::registered("Alice")),
        ),
        draft(
            payload::ACTOR,
            &bot.to_string(),
            &serde_value(&ActorRecord::subsidiary("Alice-bot", alice.clone())),
        ),
        draft(
            payload::LINK,
            &alice.to_string(),
            &Value::map(vec![(
                Value::text("foreign"),
                Value::text("wikidatawiki:12345"),
            )]),
        ),
        draft(
            payload::MEMBERSHIP,
            &alice.to_string(),
            &serde_value(&Membership::add("sysop", None)),
        ),
        draft(
            payload::MEMBERSHIP,
            &alice.to_string(),
            &serde_value(&Membership::add("bot", None)),
        ),
        draft(
            payload::MEMBERSHIP,
            &alice.to_string(),
            &serde_value(&Membership::remove("bot")),
        ),
        draft(
            payload::BLOCK,
            &bot.to_string(),
            &serde_value(&Block::full(None)),
        ),
    ] {
        store.append(ACTORS, d).await.unwrap();
    }
    let acl = Acl::read(
        Target::parse("acl:page:7").unwrap(),
        ReadKind::Moderation,
        "sysop",
        None,
    );
    store
        .append(
            TENANT_LOG,
            draft(payload::ACL, "acl:page:7", &serde_value(&acl)),
        )
        .await
        .unwrap();
    store.into_inner()
}

async fn count(client: &Client, sql: &str) -> i64 {
    client.query_one(sql, &[]).await.unwrap().get(0)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn step_one_catches_up() {
    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let client = seed(client).await;
    let p = pipeline();
    let store = PgLog::new(client);
    for partition in [CONFIG_PARTITION, ACTORS, TENANT_LOG] {
        let progress = p.catch_up(&backend, &store, partition, 3).await.unwrap();
        assert_eq!(progress.head, store.head(partition).await.unwrap().size);
        assert_eq!(progress.records, progress.head);
    }
    let client = store.into_inner();

    // Registry: key:, graph:config, tenant:, group: — all at the instance tenant ''.
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.registry WHERE tenant = ''"
        )
        .await,
        4
    );
    let tenant_base: serde_json::Value = client
        .query_one(
            "SELECT config FROM view.registry WHERE kind = 'tenant' AND code = 'librarybase'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(tenant_base["base"], "https://librarybase.org");
    let public_key: serde_json::Value = client
        .query_one("SELECT config FROM view.registry WHERE kind = 'key'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        public_key["public_key"].as_str().unwrap().len(),
        64,
        "bytes become hex"
    );

    // Groups.
    let perms: Vec<String> = client
        .query_one(
            "SELECT permissions FROM view.\"group\" WHERE tenant = '' AND name = 'sysop'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(perms, vec!["edit", "delete", "block"]);

    // Actors, with IRIs minted under the tenant base; the subsidiary names its operator.
    let rows = client
        .query(
            "SELECT actor_key, kind, name, status, operator, iri, groups FROM view.actor WHERE tenant = $1 ORDER BY actor_key",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<_, String>(0), "local:1");
    assert_eq!(rows[0].get::<_, String>(1), "registered");
    assert_eq!(
        rows[0].get::<_, Option<String>>(2).as_deref(),
        Some("Alice")
    );
    assert_eq!(
        rows[0].get::<_, String>(5),
        "https://librarybase.org/user/1"
    );
    assert_eq!(
        rows[0].get::<_, Vec<String>>(6),
        vec!["sysop"],
        "bot was added then removed"
    );
    assert_eq!(rows[1].get::<_, String>(1), "bot");
    assert_eq!(rows[1].get::<_, String>(3), "active");
    assert_eq!(
        rows[1].get::<_, Option<String>>(4).as_deref(),
        Some("local:1")
    );
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.account_link WHERE foreign_actor = 'wikidatawiki:12345'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.membership WHERE actor_key = 'local:1' AND layer = 'tenant'"
        )
        .await,
        1
    );
    let removes: Option<Vec<String>> = client
        .query_one(
            "SELECT removes FROM view.block WHERE actor_key = 'local:2'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(removes, None, "all-but-read");
    let acl: serde_json::Value = client
        .query_one(
            "SELECT restrictions FROM view.acl WHERE target = 'acl:page:7'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(acl["read"]["group"], "sysop");
    let read_kind: String = client
        .query_one(
            "SELECT read_kind FROM view.acl WHERE target = 'acl:page:7'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(read_kind, "moderation");

    // Lag is zero everywhere.
    let lags = p.lags(&backend, &PgLog::new(client), ACTORS).await.unwrap();
    assert!(lags.iter().all(|l| l.behind() == 0), "{lags:?}");
}

/// A unit of work whose caller passed over a statement's failure is not reported as
/// committed, on a connection of its own or a request's; the pool hands out no connection
/// left inside it.
#[tokio::test]
async fn a_unit_of_work_with_a_failed_statement_is_not_reported_committed() {
    use scatter_log_postgres::PgClient as _;
    use triplespace_db::lease;
    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    client
        .batch_execute("CREATE TABLE ops.written (n int)")
        .await
        .unwrap();
    let insert = "INSERT INTO ops.written VALUES (1)";
    let cx = backend.begin().await.unwrap();
    cx.batch_execute(insert).await.unwrap();
    assert!(cx.batch_execute("SELECT 1 / 0").await.is_err());
    let refused = backend.commit(cx).await.unwrap_err();
    assert!(refused.to_string().contains("25P02"), "{refused}");
    let leased = lease::scoped(async {
        let conn = lease::get(backend.pool()).await.unwrap();
        assert!(conn.begin().await.unwrap());
        conn.batch_execute(insert).await.unwrap();
        assert!(conn.batch_execute("SELECT 1 / 0").await.is_err());
        let refused = conn.finish(true).await;
        // The connection is free for the request's next unit of work.
        assert!(conn.begin().await.unwrap());
        conn.batch_execute(insert).await.unwrap();
        conn.finish(true).await.unwrap();
        refused
    })
    .await;
    assert_eq!(
        leased.unwrap_err().code(),
        Some(&tokio_postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
    );
    let written: i64 = client
        .query_one("SELECT count(*) FROM ops.written", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(written, 1, "only the unit of work that committed");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn inline_in_the_appending_transaction_then_rebuild() {
    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let client = seed(client).await;
    let p = pipeline();
    let store = PgLog::new(client);
    for partition in [CONFIG_PARTITION, ACTORS, TENANT_LOG] {
        p.catch_up(&backend, &store, partition, 100).await.unwrap();
    }
    let client = store.into_inner();

    // The write path: append and project in one unit of work, then commit.
    let mut cx = backend.begin().await.unwrap();
    let appended = log::append(
        cx.conn(),
        ACTORS,
        draft(
            payload::ACTOR,
            "local:3",
            &serde_value(&ActorRecord::registered("Carol")),
        ),
        &*triplespace_projections::attestors::Rules::shared(),
    )
    .await
    .unwrap();
    let record = log::read(cx.conn(), ACTORS, appended.offset)
        .await
        .unwrap()
        .record()
        .unwrap()
        .clone();
    let inline = p
        .apply_inline(&backend, &mut cx, &record, Budget::default())
        .await
        .unwrap();
    assert_eq!(inline.rows, 1);
    // Not visible outside the transaction yet.
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.actor WHERE actor_key = 'local:3'"
        )
        .await,
        0
    );
    backend.commit(cx).await.unwrap();
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.actor WHERE actor_key = 'local:3'"
        )
        .await,
        1
    );
    let lags = p
        .lags(&backend, &PgLog::new(connect_same(&client).await), ACTORS)
        .await
        .unwrap();
    assert!(lags.iter().all(|l| l.behind() == 0), "{lags:?}");

    // A rolled-back unit of work leaves neither the record nor the row.
    let mut cx = backend.begin().await.unwrap();
    let appended = log::append(
        cx.conn(),
        ACTORS,
        draft(
            payload::ACTOR,
            "local:4",
            &serde_value(&ActorRecord::registered("Dave")),
        ),
        &*triplespace_projections::attestors::Rules::shared(),
    )
    .await
    .unwrap();
    let record = log::read(cx.conn(), ACTORS, appended.offset)
        .await
        .unwrap()
        .record()
        .unwrap()
        .clone();
    p.apply_inline(&backend, &mut cx, &record, Budget::default())
        .await
        .unwrap();
    backend.rollback(cx).await.unwrap();
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.actor WHERE actor_key = 'local:4'"
        )
        .await,
        0
    );
    assert_eq!(
        PgLog::new(connect_same(&client).await)
            .head(ACTORS)
            .await
            .unwrap()
            .size,
        8,
        "the offset was released"
    );

    // Erasing an actor record's content drops the name on the next apply.
    let mut store = PgLog::new(connect_same(&client).await);
    store
        .erase_parts(ACTORS, 0, &[CONTENT, ATTESTATION])
        .await
        .unwrap();
    // Corrupt a derived row and rebuild everything from the log.
    client
        .batch_execute("UPDATE view.actor SET name = 'Mallory' WHERE actor_key = 'local:3'; INSERT INTO view.registry (tenant, kind, code, config, \"offset\") VALUES ('', 'stray', 'x', '{}', 0)")
        .await
        .unwrap();
    let progress = p
        .rebuild(&backend, &store, &[CONFIG_PARTITION, ACTORS, TENANT_LOG], 4)
        .await
        .unwrap();
    assert_eq!(progress.len(), 3);
    assert_eq!(
        client
            .query_one(
                "SELECT name FROM view.actor WHERE actor_key = 'local:3'",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Option<String>>(0)
            .as_deref(),
        Some("Carol")
    );
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.registry WHERE kind = 'stray'"
        )
        .await,
        0
    );
    assert_eq!(
        client
            .query_one(
                "SELECT name FROM view.actor WHERE actor_key = 'local:1'",
                &[]
            )
            .await
            .unwrap()
            .get::<_, Option<String>>(0),
        None,
        "the erased record projects no name"
    );
    assert_eq!(
        count(
            &client,
            "SELECT count(*) FROM view.actor WHERE tenant = 'librarybase'"
        )
        .await,
        3
    );
}

async fn connect_same(client: &Client) -> Client {
    let name: String = client
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    let mut config = admin_config().unwrap();
    config.dbname(&name);
    connect(&config).await
}

// 0129 §1; 22 §1.2 rule 13; 0024 A32: one actor owns a signing key, by the unique index of
// `view.signing_key` on `(tenant, key_id)`. Replaying two actors' records of one key
// leaves the first actor's row: the second's registration and revocation write nothing,
// and the first's revocation changes the row; a rebuild gives the same.
#[tokio::test]
async fn a_signing_key_belongs_to_the_actor_that_registered_it_first() {
    use scatter_actors::signing::{KeyRecord, PublicKey};
    use scatter_actors::time::Timestamp;

    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let client = seed(client).await;
    let p = pipeline();
    let mut store = PgLog::new(client);
    let alice = ActorKey::local(1).to_string();
    let bot = ActorKey::local(2).to_string();
    let public = PublicKey(SigningKey::from_bytes(&[23; 32]).verifying_key().to_bytes());
    let registered = KeyRecord::register(public, Timestamp(1_000), None).unwrap();
    let key_id = registered.key_id.clone();
    // The first actor registers the key; a second registers the same key and revokes it.
    let first = store
        .append(
            ACTORS,
            draft(payload::KEY, &alice, &serde_value(&registered)),
        )
        .await
        .unwrap();
    let first = i64::try_from(first.offset).unwrap();
    for record in [registered.clone(), registered.revoke()] {
        store
            .append(ACTORS, draft(payload::KEY, &bot, &serde_value(&record)))
            .await
            .unwrap();
    }
    p.catch_up(&backend, &store, CONFIG_PARTITION, 3)
        .await
        .unwrap();
    p.catch_up(&backend, &store, ACTORS, 3).await.unwrap();
    let client = store.into_inner();
    assert_eq!(
        key_rows(&client, &key_id).await,
        vec![(alice.clone(), false, first, first)],
        "the second actor's records of a held key write nothing"
    );

    // The owner's revocation changes the row.
    let mut store = PgLog::new(client);
    let revoked = store
        .append(
            ACTORS,
            draft(payload::KEY, &alice, &serde_value(&registered.revoke())),
        )
        .await
        .unwrap();
    let revoked = i64::try_from(revoked.offset).unwrap();
    p.catch_up(&backend, &store, ACTORS, 3).await.unwrap();
    let client = store.into_inner();
    assert_eq!(
        key_rows(&client, &key_id).await,
        vec![(alice.clone(), true, first, revoked)]
    );

    // A rebuild replays in log order, so the first registrant owns the key again.
    let store = PgLog::new(client);
    p.rebuild(&backend, &store, &[CONFIG_PARTITION, ACTORS, TENANT_LOG], 4)
        .await
        .unwrap();
    let client = store.into_inner();
    assert_eq!(
        key_rows(&client, &key_id).await,
        vec![(alice, true, first, revoked)]
    );
}

// 0129 §2 (A8); 22 §1.2 rule 14: a lookup by name takes a `UserName`, so every spelling
// of a name reaches the account that holds it: an account named `Alice smith` is found
// by `alice  smith`, and through `key_of`, which takes a name as written, by
// `alice_smith`; so is another issuer's actor, whose user page's title is written so.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_account_is_found_by_any_spelling_of_its_name() {
    use scatter_actors::UserName;
    use triplespace_projections::queries::actors;

    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let client = seed(client).await;
    let p = pipeline();
    let mut store = PgLog::new(client);
    let key = ActorKey::numeric(TENANT, 7).to_string();
    let registered = UserName::normalize("Alice_smith");
    assert_eq!(registered.as_str(), "Alice smith");
    store
        .append(
            ACTORS,
            draft(
                payload::ACTOR,
                &key,
                &serde_value(&ActorRecord::registered(registered.as_str())),
            ),
        )
        .await
        .unwrap();
    // Another issuer's actor, with a space in its name.
    let foreign = ActorKey::numeric("wikidatawiki", 9).to_string();
    store
        .append(
            ACTORS,
            draft(
                payload::ACTOR,
                &foreign,
                &serde_value(&ActorRecord::registered("Bob jones")),
            ),
        )
        .await
        .unwrap();
    p.catch_up(&backend, &store, CONFIG_PARTITION, 3)
        .await
        .unwrap();
    p.catch_up(&backend, &store, ACTORS, 3).await.unwrap();
    let client = store.into_inner();
    let local: bool = client
        .query_one(
            "SELECT local FROM view.actor WHERE tenant = $1 AND actor_key = $2",
            &[&TENANT, &foreign],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!local, "the other issuer's actor is not the tenant's own");
    // Its user page's title, as a URL writes it, names it; and so does any other spelling.
    for written in ["Bob_jones", "bob_jones", "Bob  jones", "Bob jones"] {
        assert_eq!(
            actors::key_of(&client, TENANT, written).await.unwrap(),
            Some((foreign.clone(), false)),
            "{written:?}"
        );
    }
    // The lookups of the tenant's own accounts do not find it.
    assert_eq!(
        actors::key_of_account(&client, TENANT, &UserName::normalize("Bob_jones"))
            .await
            .unwrap(),
        None
    );

    let found = Some(key.clone());
    assert_eq!(
        actors::registered_by_name(&client, TENANT, &UserName::normalize("alice  smith"))
            .await
            .unwrap(),
        found
    );
    assert_eq!(
        actors::key_of_account(&client, TENANT, &UserName::normalize(" alice_smith "))
            .await
            .unwrap(),
        found
    );
    assert_eq!(
        actors::by_name(&client, TENANT, &UserName::normalize("alice__smith"))
            .await
            .unwrap()
            .map(|(k, _, _)| k),
        found
    );
    assert!(
        actors::name_taken(&client, TENANT, &UserName::normalize("ALICE_SMITH").key())
            .await
            .unwrap()
    );
    // A name or a key as written: the name's normal form names the tenant's own account,
    // and the key names it as a key.
    for written in ["alice_smith", "Alice  smith", " Alice smith"] {
        assert_eq!(
            actors::key_of(&client, TENANT, written).await.unwrap(),
            Some((key.clone(), false)),
            "{written:?}"
        );
    }
    assert_eq!(
        actors::key_of(&client, TENANT, &key).await.unwrap(),
        Some((key.clone(), true))
    );
    // Another name is nobody's.
    assert_eq!(
        actors::registered_by_name(&client, TENANT, &UserName::normalize("Alicesmith"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        actors::key_of(&client, TENANT, "Alicesmith").await.unwrap(),
        None
    );
}

/// The rows of `view.signing_key` for one key of the tenant: the actor, whether it is
/// revoked, and the offsets of its first and latest records.
async fn key_rows(client: &Client, key_id: &str) -> Vec<(String, bool, i64, i64)> {
    client
        .query(
            "SELECT actor_key, revoked_at IS NOT NULL, registered, \"offset\"
             FROM view.signing_key WHERE tenant = $1 AND key_id = $2",
            &[&TENANT, &key_id],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

// 03 §6.1; 0013 A133, A144: the mark of a rebuild is set before the transaction that empties
// the views and taken away where that is rolled back, unless an earlier rebuild had left the
// views marked; only the rebuild that set it works under it, and one that another has
// superseded neither goes on nor calls the other's views whole.
#[tokio::test]
async fn only_the_rebuild_that_emptied_the_views_works_on_them_and_ends_the_mark() {
    if skipped() {
        return;
    }
    let (_, client, first) = fresh().await;
    let second = PgBackend::new(first.pool().clone()).waits_for_reads(std::time::Duration::ZERO);
    let reader = PgBackend::new(first.pool().clone());
    let marks = async || count(&client, "SELECT count(*) FROM ops.rebuild").await;
    let refused = async |b: &PgBackend| match b.begin().await {
        Ok(cx) => {
            b.rollback(cx).await.unwrap();
            None
        }
        Err(e) => Some(e.to_string()),
    };

    // Rolled back, as where the views cannot be emptied: marked before they would have been,
    // and no longer.
    let cx = first.begin_rebuild().await.unwrap();
    assert_eq!(marks().await, 1, "not seen before the views are emptied");
    let why = refused(&reader).await.expect("a unit of work was opened");
    assert!(why.contains("about to be emptied"), "{why}");
    first.rollback(cx).await.unwrap();
    assert_eq!(marks().await, 0);
    assert_eq!(refused(&reader).await, None);
    assert_eq!(refused(&first).await, None);

    // Committed: the first's own units of work open, and no other's but one that reads
    // nothing of the views.
    let cx = first.begin_rebuild().await.unwrap();
    first.commit(cx).await.unwrap();
    assert_eq!(marks().await, 1);
    assert_eq!(refused(&first).await, None);
    assert_eq!(refused(&first.clone()).await, None);
    assert_eq!(refused(&reader.in_any_state()).await, None);
    let why = refused(&reader).await.expect("a unit of work was opened");
    assert!(why.contains("triplespace rebuild"), "{why}");

    // One that cannot empty them, over what an earlier one left, leaves them marked.
    let cx = second.begin_rebuild().await.unwrap();
    second.rollback(cx).await.unwrap();
    assert_eq!(
        marks().await,
        1,
        "views an earlier rebuild emptied were called whole"
    );
    let why = refused(&first).await.expect("the first went on");
    assert!(why.contains("another"), "{why}");
    let first = PgBackend::new(first.pool().clone()).waits_for_reads(std::time::Duration::ZERO);
    let cx = first.begin_rebuild().await.unwrap();
    first.commit(cx).await.unwrap();

    // A second takes the mark over, but not from under a unit of work of the first.
    let batch = first.begin().await.unwrap();
    let empties = tokio::spawn({
        let second = second.clone();
        async move {
            let cx = second.begin_rebuild().await?;
            second.commit(cx).await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !empties.is_finished(),
        "emptied under a batch being replayed"
    );
    first.commit(batch).await.unwrap();
    empties.await.unwrap().unwrap();
    assert_eq!(marks().await, 1);
    let why = refused(&first).await.expect("the first went on");
    assert!(why.contains("another"), "{why}");
    let why = first.rebuilt(&[]).await.unwrap_err().to_string();
    assert!(why.contains("another"), "{why}");
    assert_eq!(marks().await, 1, "the first took the second's mark away");
    assert_eq!(refused(&second).await, None);

    assert_eq!(second.rebuilt(&[]).await.unwrap(), []);
    assert_eq!(marks().await, 0);
    assert_eq!(refused(&reader).await, None);
    assert_eq!(refused(&second).await, None);
}

// 03 §6.1; 0013 A134: a rebuild empties the views once no unit of work is open that began
// before it, and while it waits none is given that begins after it; one that never ends
// stops the rebuild, which then has emptied nothing and says what to end.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_waits_for_open_units_of_work_and_lets_none_begin_meanwhile() {
    use std::time::Duration;
    use triplespace_db::rebuild::{Patience, refused, share};
    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let rebuild = PgBackend::new(backend.pool().clone()).waits_for_reads(std::time::Duration::ZERO);
    let marks = async || count(&client, "SELECT count(*) FROM ops.rebuild").await;
    let waits = async || {
        count(
            &client,
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
              AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .await
    };

    // Two share the lock, and one inside another does.
    let (one, two) = (
        backend.begin().await.unwrap(),
        backend.begin().await.unwrap(),
    );
    let emptying = tokio::spawn({
        let rebuild = rebuild.clone();
        async move {
            let cx = rebuild.begin_rebuild().await?;
            rebuild.commit(cx).await
        }
    });
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while waits().await == 0 {
        assert!(!emptying.is_finished(), "it waits for nothing");
        assert!(std::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let why = backend.begin().await.expect_err("one began").to_string();
    assert!(why.contains("about to empty") && refused(&why), "{why}");
    assert!(
        share(&client)
            .await
            .unwrap()
            .is_some_and(|w| why.contains(w))
    );
    let any = backend.in_any_state().begin().await.unwrap();
    backend.rollback(any).await.unwrap();
    // What is open goes on to its end, and is not refused for what waits behind it.
    backend.commit(one).await.unwrap();
    assert!(!emptying.is_finished() && marks().await == 0);
    backend.commit(two).await.unwrap();
    emptying.await.unwrap().unwrap();
    assert_eq!(marks().await, 1);
    let why = backend.begin().await.expect_err("one began").to_string();
    assert!(why.contains("not whole") && refused(&why), "{why}");
    assert_eq!(rebuild.rebuilt(&[]).await.unwrap(), []);
    assert_eq!(share(&client).await.unwrap(), None);

    // One that never ends.
    let endless = backend.begin().await.unwrap();
    let pid: i32 = endless
        .conn()
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let rebuild = rebuild.with_patience(Patience {
        each: Duration::from_millis(50),
        whole: Duration::from_millis(300),
    });
    let why = rebuild
        .begin_rebuild()
        .await
        .map(|_| ())
        .expect_err("it emptied the views under a unit of work")
        .to_string();
    for part in [
        &format!("process {pid} "),
        "pg_terminate_backend",
        "gave up",
    ] {
        assert!(why.contains(part), "`{part}` in: {why}");
    }
    assert!(!refused(&why), "{why}");
    assert_eq!(marks().await, 0);
    backend.commit(endless).await.unwrap();
    let after = backend.begin().await.expect("it stays in nobody's way");
    backend.rollback(after).await.unwrap();
}

// 03 §6.1; 0013 A144: a rebuild begun while another waits for what is being read takes the
// mark over, and that one empties nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_overtaken_while_it_waits_for_what_is_read_empties_nothing() {
    use std::time::Duration;
    if skipped() {
        return;
    }
    let (_, client, backend) = fresh().await;
    let marks = async || count(&client, "SELECT count(*) FROM ops.rebuild").await;
    let waiting = PgBackend::new(backend.pool().clone()).waits_for_reads(Duration::from_secs(2));
    let waiting = tokio::spawn(async move { waiting.begin_rebuild().await.map(|_| ()) });
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while marks().await == 0 {
        assert!(std::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let other = PgBackend::new(backend.pool().clone()).waits_for_reads(std::time::Duration::ZERO);
    let cx = other.begin_rebuild().await.unwrap();
    other.commit(cx).await.unwrap();
    let why = waiting
        .await
        .unwrap()
        .expect_err("it emptied the other's views");
    assert!(why.to_string().contains("another"), "{why}");
    assert_eq!(marks().await, 1, "the other's mark was taken away");
}
