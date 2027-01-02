//! Creating a tenant by request (ADR 0111 §1, §2, §3, §4, §5, §6, §8): requests filed in
//! the instance `log` by a holder of `ts-createtenant` (§8),
//! carried out by the provisioner running as `ts_provision`, which may not create a record
//! table itself and does so through `log.create_record_table` (§3); the checks and
//! their refusals (§4); a new owner bound to an existing login (§5); the records each
//! writes; and an address used once unless a new use of it is declared
//! (08 §1.1). Needs `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use scatter_projection::Backend as _;
use tokio_postgres::{Config, NoTls};
use triplespace_api_ingest::address::Earlier;
use triplespace_api_ingest::tenant_requests::{self, act};
use triplespace_cli::log_bundle;
use triplespace_cli::provision::{
    self, Ask, LOCK, Outcome, Provisioner, file, instance_log, pending,
};
use triplespace_cli::{common, instance, restore, tenant};

const DB: &str = "tsrequests_test";
const ALPHA: &str = "alpha.example";
const BETA: &str = "beta.example";
const AUTH: &str = "auth.example";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let db = &triplespace_db::scratch::name(name);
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

/// `url` with the session's role set to `role` at connection, as a login granted that role
/// would have it: row-level security and the role's grants apply, not the superuser's.
fn as_role(url: &str, role: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}options=-c%20role%3D{role}")
}

fn ask(slug: &str, host: &str, source: Option<&str>) -> Ask {
    Ask {
        slug: slug.into(),
        base: format!("https://{host}"),
        name: Some(format!("Wiki {slug}")),
        owner_name: "Owner".into(),
        owner_login_source: source.map(str::to_owned),
        adopt: None,
        owner_id: None,
        ..Ask::default()
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn tenants_by_request() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database(DB).await;
    let dir = std::env::temp_dir().join(format!("tsrequests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key_file = dir.join("triplespace.key");
    let _ = std::fs::remove_file(&key_file);
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        farm_slug: "acme".into(),
        farm_base: None,
        tenancy: "isolated".into(),
        tenant: "alpha".into(),
        base: format!("https://{ALPHA}"),
        name: Some("Alpha".into()),
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        // The password gives alpha's owner a login, which a request may name (§5).
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");

    let db = common::connect(&database).await.unwrap();
    let farm = common::farm_of(&db).await.unwrap();
    let alpha_issuer = common::issuer_of(&db, "alpha").await.unwrap();
    let alpha_owner = format!("{alpha_issuer}:1");
    let key = tenant::current_key(&db, &key_file).await.unwrap();

    // The test's own login acts as the two roles, as a deployment's logins granted them
    // would. A superuser needs no grant; a `CREATEROLE` user, which made the roles, may give
    // itself them.
    db.batch_execute("GRANT ts_provision, ts_accounts TO CURRENT_USER")
        .await
        .unwrap();

    // 0111 §3: `ts_provision` may not create a partition of `log.record` itself.
    let prov_url = as_role(&database, "ts_provision");
    let prov = common::connect(&prov_url).await.unwrap();
    let role: String = prov
        .query_one("SELECT current_user::text", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(role, "ts_provision");
    let err = prov
        .batch_execute(
            "CREATE TABLE log.record_00000000deadbeef PARTITION OF log.record FOR VALUES IN (3735928559)",
        )
        .await
        .unwrap_err();
    // Refused for want of privilege: no `CREATE` on schema `log`, and not the owner of
    // `log.record`.
    assert_eq!(
        err.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
        "{err:?}"
    );

    let provisioner = Provisioner {
        database: prov_url.clone(),
        accounts_database: as_role(&database, "ts_accounts"),
        key: key.clone(),
        auth_base: Some(format!("https://{AUTH}")),
    };

    // 0111 §2: a request is a log event in the instance `log`, keyed by the slug, and it
    // is pending until the provisioner answers it.
    let beta = file(
        &database,
        &alpha_owner,
        &ask("beta", BETA, Some(&alpha_owner)),
        None,
    )
    .await
    .unwrap();
    let ilog = instance_log(&db).await.unwrap();
    assert_eq!(beta.partition, ilog);
    assert_eq!(pending(&db).await.unwrap().len(), 1);

    // 0111 §4: carried out by the provisioner as `ts_provision`.
    let done = provisioner.pass().await.unwrap();
    assert_eq!(done.len(), 1);
    let Outcome::Created(created) = &done[0].1 else {
        panic!("{done:?}");
    };
    assert_eq!(created.entry.slug, "beta");
    assert!(pending(&db).await.unwrap().is_empty());

    // The `tenant:` record is the instance's, citing the request by its offset.
    let row = db
        .query_one(
            "SELECT actor, instance_act, config->>'request' FROM view.registry
             WHERE tenant = '' AND kind = 'tenant' AND code = 'beta'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        row.get::<_, Option<String>>(0),
        Some(farm.operator().to_string())
    );
    assert!(row.get::<_, bool>(1));
    assert_eq!(
        row.get::<_, Option<String>>(2),
        Some(beta.offset.to_string())
    );

    // 0111 §3: every partition of beta has the record table `create_partition` would make:
    // its autovacuum options, its key index, and the grants, the accounts partition hidden
    // from the public roles.
    let tables = db
        .query(
            "SELECT p.name, c.oid::regclass::text, c.reloptions::text[]
             FROM log.partition p
             JOIN pg_class c ON c.relname = 'record_' || lpad(to_hex(p.partition), 16, '0')
             WHERE p.tenant = 'beta'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(tables.len(), 6, "config and the five source partitions");
    for t in &tables {
        let name: String = t.get(0);
        let table: String = t.get(1);
        let options: Vec<String> = t.get(2);
        for o in scatter_log_postgres::log::RECORD_TABLE_OPTIONS.split(", ") {
            let o = o.replace(' ', "");
            assert!(options.contains(&o), "{table}: {options:?}");
        }
        let indexes: i64 = db
            .query_one(
                "SELECT count(*) FROM pg_index WHERE indrelid = $1::text::regclass",
                &[&table],
            )
            .await
            .unwrap()
            .get(0);
        assert!(indexes >= 1, "{table}");
        let server_reads: bool = db
            .query_one(
                "SELECT has_table_privilege('ts_server', $1::text, 'SELECT')",
                &[&table],
            )
            .await
            .unwrap()
            .get(0);
        let accounts_reads: bool = db
            .query_one(
                "SELECT has_table_privilege('ts_accounts', $1::text, 'SELECT')",
                &[&table],
            )
            .await
            .unwrap()
            .get(0);
        let vacuums: bool = db
            .query_one(
                "SELECT has_table_privilege('ts_server', $1::text, 'MAINTAIN')",
                &[&table],
            )
            .await
            .unwrap()
            .get(0);
        assert!(vacuums, "{name}: {table}");
        assert!(accounts_reads, "{table}");
        assert_eq!(server_reads, name != "accounts", "{name}: {table}");
    }

    // 0111 §5: beta's owner is bound to the login of alpha's owner.
    let beta_issuer = common::issuer_of(&db, "beta").await.unwrap();
    let alpha_login = triplespace_accounts::logins::login_of(&db, "alpha", &alpha_owner)
        .await
        .unwrap();
    assert!(alpha_login.is_some());
    assert_eq!(
        triplespace_accounts::logins::login_of(&db, "beta", &format!("{beta_issuer}:1"))
            .await
            .unwrap(),
        alpha_login
    );

    // 0111 §4: the refusals, each a `tenant/refuse` naming the request, attested by the
    // instance.
    let refused = [
        // The slug is taken.
        (
            alpha_owner.clone(),
            ask("beta", "beta2.example", None),
            "ts-tenant-invalid",
        ),
        // The filer holds no `ts-createtenant` on the primary tenant.
        (
            format!("{alpha_issuer}:99"),
            ask("gamma", "gamma.example", None),
            "ts-not-entitled",
        ),
        // The owner login source has no login.
        (
            alpha_owner.clone(),
            ask("delta", "delta.example", Some(&format!("{beta_issuer}:7"))),
            "ts-owner-no-login",
        ),
        // The host is the auth base's.
        (
            alpha_owner.clone(),
            ask("epsilon", AUTH, None),
            "ts-tenant-invalid",
        ),
    ];
    for (filer, a, _) in &refused {
        file(&database, filer, a, Some("a test")).await.unwrap();
    }
    let done = provisioner.pass().await.unwrap();
    assert_eq!(done.len(), refused.len(), "{done:?}");
    for ((slug, outcome), (_, a, code)) in done.iter().zip(&refused) {
        assert_eq!(slug, &a.slug);
        match outcome {
            Outcome::Refused(c, _) => assert_eq!(c, code, "{slug}"),
            other => panic!("{slug}: {other:?}"),
        }
    }
    assert!(pending(&db).await.unwrap().is_empty());
    let refusals = db
        .query(
            "SELECT \"offset\" FROM log.record WHERE partition = $1 AND key = 'tenant:gamma' ORDER BY \"offset\"",
            &[&scatter_log_postgres::ids::partition_to_db(ilog)],
        )
        .await
        .unwrap();
    assert_eq!(refusals.len(), 2, "the request and its refusal");

    // A third tenant with no auth base configured is refused (0089 §1).
    let no_auth = Provisioner {
        auth_base: None,
        ..provisioner.clone()
    };
    file(
        &database,
        &alpha_owner,
        &ask("zeta", "zeta.example", None),
        None,
    )
    .await
    .unwrap();
    let done = no_auth.pass().await.unwrap();
    assert!(
        matches!(&done[0].1, Outcome::Refused(c, _) if c == "ts-auth-base-required"),
        "{done:?}"
    );

    // 0111 §6: `tenant create` files a request and carries it out at once.
    tenant::run(tenant::TenantCommand::Create(tenant::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: "eta".into(),
        base: "https://eta.example".into(),
        name: Some("Eta".into()),
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: None,
        operator: None,
        auth_base: Some(format!("https://{AUTH}")),
        owner_login_of: Some(alpha_owner.clone()),
        new_use: false,
    }))
    .await
    .expect("tenant create");
    let eta_request: Option<String> = db
        .query_one(
            "SELECT config->>'request' FROM view.registry WHERE tenant = '' AND kind = 'tenant' AND code = 'eta'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(eta_request.is_some());
    assert!(pending(&db).await.unwrap().is_empty());

    // 0013 A134: a rebuild that begins once the tenant is in the log. The request is done
    // and not looked at again, so its owner is bound to the login after the rebuild, by the
    // pass that made the tenant. Before, the pass ended there and the owner had no login.
    // The views are emptied with the mark, the registry the login is found by among them.
    let asked = ask("theta", "theta.example", Some(&alpha_owner));
    file(&database, &alpha_owner, &asked, None).await.unwrap();
    db.batch_execute(
        "CREATE FUNCTION log.emptied() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS
         $$ BEGIN INSERT INTO ops.rebuild DEFAULT VALUES ON CONFLICT DO NOTHING;
                  DELETE FROM view.registry; RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER emptied AFTER UPDATE ON log.partition
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION log.emptied()",
    )
    .await
    .unwrap();
    let rebuilt = async {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while db
            .query_opt("SELECT 1 FROM ops.rebuild", &[])
            .await
            .unwrap()
            .is_none()
        {
            assert!(std::time::Instant::now() < end, "the tenant was not made");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        db.batch_execute("DROP TRIGGER emptied ON log.partition")
            .await
            .unwrap();
        triplespace_cli::status::rebuild(triplespace_cli::status::Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
        .await
    };
    let (done, rebuilt) = tokio::join!(provisioner.pass(), rebuilt);
    rebuilt.expect("the rebuild");
    let done = done.expect("the pass");
    assert!(matches!(&done[0].1, Outcome::Created(_)), "{done:?}");
    let theta_issuer = common::issuer_of(&db, "theta").await.unwrap();
    assert_eq!(
        triplespace_accounts::logins::login_of(&db, "theta", &format!("{theta_issuer}:1"))
            .await
            .unwrap(),
        alpha_login
    );
}

/// Has a deleted tenant erased by the provisioner's next pass.
async fn no_grace(database: &str, key_file: &std::path::Path) {
    triplespace_cli::settings::run(triplespace_cli::settings::Settings::Set(
        triplespace_cli::settings::Set {
            at: triplespace_cli::settings::Where {
                key_file: key_file.to_path_buf(),
                database: database.to_string(),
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
    .expect("settings set");
}

/// Files a request for `act` on `slug` as `filer`, with an offer for an acceptance.
async fn file_act(database: &str, filer: &str, act: &str, slug: &str, offer: Option<u64>) {
    let mut a = Ask::on(act, slug);
    a.offer = offer;
    file(database, filer, &a, None).await.unwrap();
}

/// The other tenant acts (0111 §10, A3; 08 §6.3, §6.6, §7.5, §7.6): freezing refuses every
/// insert into the tenant's record tables until it is unfrozen; deleting freezes and dates
/// the erasure, cancelling lifts it; erasing after the grace period drops the tenant; the
/// primary role passes by offer and acceptance, and the primary tenant
/// is neither frozen nor deleted.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn tenant_lifecycle() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database("tslifecycle_test").await;
    let dir = std::env::temp_dir().join(format!("tslifecycle-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key_file = dir.join("triplespace.key");
    let _ = std::fs::remove_file(&key_file);
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        farm_slug: "acme".into(),
        farm_base: None,
        tenancy: "isolated".into(),
        tenant: "alpha".into(),
        base: format!("https://{ALPHA}"),
        name: Some("Alpha".into()),
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    let db = common::connect(&database).await.unwrap();
    db.batch_execute("GRANT ts_provision, ts_accounts TO CURRENT_USER")
        .await
        .unwrap();
    let alpha_owner = format!("{}:1", common::issuer_of(&db, "alpha").await.unwrap());
    let key = tenant::current_key(&db, &key_file).await.unwrap();
    let provisioner = Provisioner {
        database: as_role(&database, "ts_provision"),
        accounts_database: as_role(&database, "ts_accounts"),
        key,
        auth_base: Some(format!("https://{AUTH}")),
    };
    for (slug, host) in [("beta", BETA), ("gamma", "gamma.example")] {
        file(
            &database,
            &alpha_owner,
            &ask(slug, host, Some(&alpha_owner)),
            None,
        )
        .await
        .unwrap();
    }
    let done = provisioner.pass().await.unwrap();
    assert_eq!(done.len(), 2, "{done:?}");
    let beta_local = {
        let id: i64 = db
            .query_one(
                "SELECT partition FROM log.partition WHERE tenant = 'beta' AND name = 'local'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        scatter_log_postgres::ids::partition_from_db(id)
    };
    // One of `beta`'s own actors: the freeze refuses it, which the attestor check would not.
    let beta_actor = format!("{}:1", common::issuer_of(&db, "beta").await.unwrap());
    let try_append = || async {
        let c = common::connect(&database).await.unwrap();
        let d = common::draft(
            "scatter:v0/other",
            "probe",
            &serde_json::json!({"probe": true}),
            &beta_actor,
            None,
            common::now(),
        )
        .unwrap();
        tenant::transaction(&c, async {
            Ok(scatter_log_postgres::log::append(
                &c,
                beta_local,
                d,
                &*triplespace_projections::attestors::Rules::shared(),
            )
            .await?)
        })
        .await
    };
    let status = |slug: &'static str| {
        let db = &db;
        async move {
            triplespace_projections::tenants::tenant(db, slug)
                .await
                .unwrap()
                .map(|t| t.status)
        }
    };

    // 0111 §10: the primary tenant is not frozen or deleted (08 §7.6).
    file_act(&database, &alpha_owner, act::FREEZE, "alpha", None).await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(c, _))] if c == "ts-primary-tenant"),
        "{done:?}"
    );

    // Freezing refuses every insert, by any path, until unfrozen.
    try_append().await.expect("beta takes writes");
    file_act(&database, &alpha_owner, act::FREEZE, "beta", None).await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Carried(a))] if a == "freeze"),
        "{done:?}"
    );
    assert_eq!(status("beta").await.as_deref(), Some("frozen"));
    let err = try_append().await.unwrap_err();
    assert!(format!("{err:#}").contains("ts-tenant-frozen"), "{err:#}");
    file_act(&database, &alpha_owner, act::FREEZE, "beta", None).await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(c, _))] if c == "ts-tenant-state"),
        "{done:?}"
    );
    // Unfreezing it, or deleting it now, waits for whoever reads its tables, and readers
    // wait behind: it gives up after two seconds, and the request is pending still
    // (08 §6.6; 0111 A5).
    for asked in [act::DELETE, act::UNDELETE, act::FREEZE, act::UNFREEZE] {
        file_act(&database, &alpha_owner, asked, "beta", None).await;
        if asked != act::FREEZE {
            let before = status("beta").await;
            let mut reader = common::connect(&database).await.unwrap();
            let read = reader.transaction().await.unwrap();
            read.execute("SELECT count(*) FROM log.record", &[])
                .await
                .unwrap();
            let done = tokio::time::timeout(std::time::Duration::from_secs(30), provisioner.pass())
                .await
                .expect("it gives up")
                .unwrap();
            assert!(done.is_empty(), "{asked}: {done:?}");
            assert_eq!(status("beta").await, before, "{asked}");
            read.commit().await.unwrap();
        }
        let done = provisioner.pass().await.unwrap();
        assert!(
            matches!(&done[..], [(_, Outcome::Carried(a))] if a == asked),
            "{asked}: {done:?}"
        );
    }
    assert_eq!(status("beta").await.as_deref(), Some("active"));
    try_append().await.expect("beta takes writes again");

    // Deleting freezes it and dates its erasure; cancelling lifts both.
    file_act(&database, &alpha_owner, act::DELETE, "beta", None).await;
    provisioner.pass().await.unwrap();
    let t = triplespace_projections::tenants::tenant(&db, "beta")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.status, "deleted");
    let days = (t.erase_after.unwrap() - common::now()) / (86_400 * 1_000_000);
    assert!((89..=90).contains(&days), "{days} days of grace by default");
    assert!(try_append().await.is_err(), "a deleted tenant is read-only");
    file_act(&database, &alpha_owner, act::UNDELETE, "beta", None).await;
    provisioner.pass().await.unwrap();
    assert_eq!(status("beta").await.as_deref(), Some("active"));
    try_append()
        .await
        .expect("a cancelled deletion lifts the freeze");

    // With no grace, the next pass erases it: its storage and rows go.
    no_grace(&database, &key_file).await;
    // Its blob scope (08 §6.6; 0039 A26): an object, its count and a queued deletion,
    // which are keyed by scope and not by tenant; and one of alpha's, which stays.
    let blobs = scatter_blob::BlobStore::filesystem(dir.join("blobs")).unwrap();
    let scope = |s: &str| scatter_blob::Scope::parse(s).unwrap();
    let put = |s: &'static str, bytes: &'static [u8]| {
        let (blobs, at) = (blobs.clone(), scope(s));
        async move {
            let stored = blobs
                .put(&at, bytes::Bytes::from_static(bytes))
                .await
                .unwrap();
            let hash = stored.digest.sha256;
            (scatter_blob::Key::sha256(at, hash), hash.hex())
        }
    };
    let (beta_object, beta_hash) = put("beta", b"beta's file").await;
    let (alpha_object, _) = put("alpha", b"alpha's file").await;
    db.execute(
        "INSERT INTO view.blob (scope, sha256, size, refs, readable_refs)
         VALUES ('beta', $1, 11, 1, 1)",
        &[&beta_hash],
    )
    .await
    .unwrap();
    db.execute(
        "INSERT INTO ops.blob_delete (scope, sha256, reason) VALUES ('beta', $1, 'erase')",
        &[&beta_hash],
    )
    .await
    .unwrap();
    file_act(&database, &alpha_owner, act::DELETE, "beta", None).await;
    // 08 §6.6; 0111 §10, A5: the tables are dropped once no transaction has the log open, as a
    // backup has, and that is waited for two seconds and no more, since whoever comes to the
    // log meanwhile waits behind. The tenant is deleted beside such a transaction and is not
    // erased, whether that one has beta's own tables open or only another's; a later look
    // erases it.
    for (open, carried) in [("", 1), ("WHERE partition = 0", 0)] {
        let mut reader = common::connect(&database).await.unwrap();
        let read = reader.transaction().await.unwrap();
        read.execute(&format!("SELECT count(*) FROM log.record {open}"), &[])
            .await
            .unwrap();
        let done = tokio::time::timeout(std::time::Duration::from_secs(30), provisioner.pass())
            .await
            .expect("it gives up")
            .unwrap();
        assert_eq!(done.len(), carried, "{open}: {done:?}");
        assert!(done.iter().all(|(_, o)| matches!(o, Outcome::Carried(_))));
        let kept: i64 = db
            .query_one("SELECT count(*) FROM view.blob WHERE scope = 'beta'", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(kept, 1, "{open}: nothing of an erasure that gave up");
        read.commit().await.unwrap();
    }
    // The tables go last: while the rest of beta's storage is deleted, which takes a while
    // for a large wiki, nobody is shut out of the log.
    let mut reader = common::connect(&database).await.unwrap();
    let held = reader.transaction().await.unwrap();
    let rows = held
        .execute(
            "SELECT 1 FROM log.partition WHERE tenant = 'beta' FOR UPDATE",
            &[],
        )
        .await
        .unwrap();
    assert!(rows > 0);
    let (done, shut) = tokio::join!(provisioner.pass(), async {
        loop {
            let waits: bool = db
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'
                       AND query LIKE '%drop_tenant_storage%')",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waits {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        db.query_one(
            "SELECT count(*) FROM pg_locks
             WHERE relation = 'log.record'::regclass AND mode = 'AccessExclusiveLock'",
            &[],
        )
        .await
        .unwrap()
        .get::<_, i64>(0)
    });
    assert!(done.unwrap().is_empty(), "it gives up on the rows as well");
    assert_eq!(shut, 0, "the whole log is taken before the end");
    held.rollback().await.unwrap();
    let done = provisioner.pass().await.unwrap();
    assert!(
        done.iter()
            .any(|(s, o)| s == "beta" && matches!(o, Outcome::Erased)),
        "{done:?}"
    );
    for (table, left) in [("view.blob", vec![]), ("ops.blob_delete", vec![""])] {
        let rows: Vec<String> = db
            .query(
                &format!("SELECT sha256 FROM {table} WHERE scope = 'beta'"),
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        // One row stands for the whole scope, until the blob worker has emptied it (A6).
        assert_eq!(rows, left, "{table}");
    }
    // The blob worker's sweep deletes the erased tenant's scope whole, and no other.
    let app = triplespace_api_action::App::new(
        triplespace_db::scratch::pools(&database, 2),
        triplespace_accounts::Secret::derive(&common::signing_key(&key_file).unwrap().to_bytes()),
        triplespace_api_action::Config {
            mode: triplespace_api_action::Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: common::farm_at(&database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    app.set_blobs(blobs.clone());
    let swept = triplespace_api_action::blob_worker::sweep(&app, std::time::SystemTime::now())
        .await
        .unwrap();
    assert!(
        swept.iter().any(|(t, s)| t == "beta" && s.erased == 1),
        "{swept:?}"
    );
    assert!(!blobs.exists(&beta_object).await.unwrap());
    assert!(blobs.exists(&alpha_object).await.unwrap());
    let left: i64 = db
        .query_one(
            "SELECT count(*) FROM log.partition WHERE tenant = 'beta'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    for table in ["view.actor", "view.membership", "view.registry"] {
        let rows: i64 = db
            .query_one(
                &format!("SELECT count(*) FROM {table} WHERE tenant = 'beta'"),
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(rows, 0, "{table}");
    }
    assert!(
        !triplespace_projections::tenants::tenants(&db)
            .await
            .unwrap()
            .iter()
            .any(|t| t.slug == "beta")
    );
    assert_eq!(status("beta").await.as_deref(), Some("erased"));

    // 0046 §5: the primary role passes by offer and acceptance.
    let farm = common::farm_of(&db).await.unwrap();
    let (store, pipeline) = common::store(&database, &farm).unwrap();
    let mut cx = store.begin().await.unwrap();
    let withdrawn = tenant_requests::offer(
        &store,
        &pipeline,
        &mut cx,
        "gamma",
        &alpha_owner,
        None,
        common::now(),
    )
    .await
    .unwrap();
    tenant_requests::withdraw(
        &store,
        &pipeline,
        &mut cx,
        &withdrawn,
        &alpha_owner,
        common::now(),
    )
    .await
    .unwrap();
    let offered = tenant_requests::offer(
        &store,
        &pipeline,
        &mut cx,
        "gamma",
        &alpha_owner,
        None,
        common::now(),
    )
    .await
    .unwrap();
    store.commit(cx).await.unwrap();
    let open = tenant_requests::open_offers(&db, common::now())
        .await
        .unwrap();
    assert_eq!(open.len(), 1, "the withdrawn offer is closed");
    assert_eq!(open[0].offset, offered.offset);
    // Gamma's owner is bound to alpha's owner's login, but is gamma's own account.
    let gamma_owner = format!("{}:1", common::issuer_of(&db, "gamma").await.unwrap());
    // Only a member of `owner` on the offered tenant accepts.
    file_act(
        &database,
        &alpha_owner,
        act::ACCEPT_PRIMARY,
        "gamma",
        Some(offered.offset),
    )
    .await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(c, _))] if c == "ts-not-entitled"),
        "{done:?}"
    );
    file_act(
        &database,
        &gamma_owner,
        act::ACCEPT_PRIMARY,
        "gamma",
        Some(withdrawn.offset),
    )
    .await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(c, _))] if c == "ts-no-offer"),
        "{done:?}"
    );
    file_act(
        &database,
        &gamma_owner,
        act::ACCEPT_PRIMARY,
        "gamma",
        Some(offered.offset),
    )
    .await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Carried(a))] if a == "accept-primary"),
        "{done:?}"
    );
    assert_eq!(
        triplespace_projections::tenants::primary(&db)
            .await
            .unwrap()
            .as_deref(),
        Some("gamma")
    );
    assert!(
        tenant_requests::open_offers(&db, common::now())
            .await
            .unwrap()
            .is_empty()
    );
    // Now alpha may be frozen, and gamma may not.
    file_act(&database, &gamma_owner, act::FREEZE, "gamma", None).await;
    file_act(&database, &gamma_owner, act::FREEZE, "alpha", None).await;
    let done = provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(c, _)), (_, Outcome::Carried(a))] if c == "ts-primary-tenant" && a == "freeze"),
        "{done:?}"
    );
}

/// An instance with the primary tenant alpha, whose provisioner runs as its own roles.
struct Instance {
    database: String,
    db: tokio_postgres::Client,
    dir: std::path::PathBuf,
    key_file: std::path::PathBuf,
    owner: String,
    provisioner: Provisioner,
}

impl Instance {
    async fn new(name: &str) -> Self {
        let database = fresh_database(name).await;
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("triplespace.key");
        instance::run(instance::Create {
            database: database.clone(),
            key_file: key_file.clone(),
            farm_slug: "acme".into(),
            farm_base: None,
            tenancy: "isolated".into(),
            tenant: "alpha".into(),
            base: format!("https://{ALPHA}"),
            name: Some("Alpha".into()),
            providers: vec![],
            adopt: None,
            owner: None,
            owner_name: "Owner".into(),
            owner_password_file: None,
        })
        .await
        .expect("instance create");
        no_grace(&database, &key_file).await;
        let db = common::connect(&database).await.unwrap();
        db.batch_execute("GRANT ts_provision, ts_accounts TO CURRENT_USER")
            .await
            .unwrap();
        let provisioner = Provisioner {
            database: as_role(&database, "ts_provision"),
            accounts_database: as_role(&database, "ts_accounts"),
            key: tenant::current_key(&db, &key_file).await.unwrap(),
            auth_base: Some(format!("https://{AUTH}")),
        };
        let owner = format!("{}:1", common::issuer_of(&db, "alpha").await.unwrap());
        Self {
            database,
            db,
            dir,
            key_file,
            owner,
            provisioner,
        }
    }

    /// Files a request for a tenant, with what it declares, and has the provisioner look
    /// once: what became of it.
    async fn request(&self, slug: &str, base: &str, new_use: Option<&[u64]>) -> Outcome {
        let mut a = ask(slug, "unused.example", None);
        a.base = base.into();
        a.new_use = new_use.map(<[u64]>::to_vec);
        file(&self.database, &self.owner, &a, None).await.unwrap();
        self.look().await
    }

    /// What the provisioner's next look makes of the one request there is.
    async fn look(&self) -> Outcome {
        let mut done = self.provisioner.pass().await.unwrap();
        assert_eq!(done.len(), 1, "{done:?}");
        done.remove(0).1
    }

    /// The refusal of a request: its code and why.
    async fn refused(&self, slug: &str, base: &str, new_use: Option<&[u64]>) -> (String, String) {
        match self.request(slug, base, new_use).await {
            Outcome::Refused(code, why) => (code, why),
            other => panic!("{slug} {base} {new_use:?}: {other:?}"),
        }
    }

    async fn created(&self, slug: &str, base: &str, new_use: Option<&[u64]>) -> tenant::Created {
        match self.request(slug, base, new_use).await {
            Outcome::Created(c) => *c,
            other => panic!("{slug} {base} {new_use:?}: {other:?}"),
        }
    }

    /// Deletes and erases a tenant: the offset of the `tenant/erase` record.
    async fn erase(&self, slug: &str) -> u64 {
        file_act(&self.database, &self.owner, act::DELETE, slug, None).await;
        let done = self.provisioner.pass().await.unwrap();
        assert!(
            matches!(&done[..], [(_, Outcome::Carried(_)), (s, Outcome::Erased)] if s == slug),
            "{done:?}"
        );
        self.erasure_of(slug).await
    }

    /// Deletes and erases a tenant, where others wait.
    async fn erase_beside(&self, slug: &str) {
        file_act(&self.database, &self.owner, act::DELETE, slug, None).await;
        let done = self.provisioner.pass().await.unwrap();
        let erased = done
            .iter()
            .any(|(s, o)| s == slug && matches!(o, Outcome::Erased));
        assert!(erased, "{done:?}");
    }

    /// The offset of the last `tenant/erase` record of an erased tenant.
    async fn erasure_of(&self, slug: &str) -> u64 {
        let offset: i64 = self
            .db
            .query_one(
                "SELECT max(\"offset\") FROM log.record WHERE partition = $1 AND key = $2",
                &[
                    &scatter_log_postgres::ids::partition_to_db(
                        instance_log(&self.db).await.unwrap(),
                    ),
                    &format!("tenant:{slug}"),
                ],
            )
            .await
            .unwrap()
            .get(0);
        u64::try_from(offset).unwrap()
    }

    /// A backup of the instance without what is sealed.
    async fn backup(&self, name: &str) -> std::path::PathBuf {
        self.backup_of(name, true).await
    }

    async fn backup_of(&self, name: &str, without_private: bool) -> std::path::PathBuf {
        let bundle = self.dir.join(name);
        log_bundle::export(&log_bundle::Export {
            database: self.database.clone(),
            scope: log_bundle::Scope::Backup,
            tenant: None,
            out: bundle.clone(),
            without_private,
            blobs: None,
            blob_dir: None,
        })
        .await
        .expect("backup");
        bundle
    }

    /// A backup of the instance, restored into the database `name`.
    async fn restored(&self, name: &str) -> String {
        let bundle = self.backup(name).await;
        let database = fresh_database(name).await;
        restore::restore(&restore::Restore {
            database: database.clone(),
            bundle,
            shares: vec![],
            without_private: true,
            blob_dir: None,
            without_blobs: false,
            accept_lost: false,
        })
        .await
        .expect("restore");
        database
    }

    /// As [`Self::restored`], with what is sealed, whose key the instance is given for it.
    async fn restored_whole(&self, name: &str) -> (String, restore::Restored) {
        use scatter_integrity::backup_key::{KeySet, SecretKey};
        use triplespace_cli::backup_key::{self, BackupKey};
        let holder = SecretKey::generate();
        let farm = common::farm_of(&self.db).await.unwrap();
        let (store, pipeline) = common::store(&self.database, &farm).unwrap();
        let mut cx = store.begin().await.unwrap();
        triplespace_api_ingest::backup_keys::register(
            &store,
            &pipeline,
            &mut cx,
            &KeySet::new(vec![holder.public()], 1).unwrap(),
            &self.owner,
            None,
            common::now(),
        )
        .await
        .unwrap();
        store.commit(cx).await.unwrap();
        let bundle = self.backup_of(name, false).await;
        let (key, share) = (self.dir.join("holder.key"), self.dir.join("holder.share"));
        std::fs::write(&key, holder.to_text()).unwrap();
        backup_key::run(BackupKey::Unseal(backup_key::Unseal {
            sealed: restore::sealed_key_path(&bundle),
            key,
            out: share.clone(),
        }))
        .await
        .unwrap();
        let database = fresh_database(name).await;
        let restored = restore::restore(&restore::Restore {
            database: database.clone(),
            bundle,
            shares: vec![share],
            without_private: false,
            blob_dir: None,
            without_blobs: false,
            accept_lost: false,
        })
        .await
        .expect("restore");
        (database, restored)
    }

    /// The origin of each partition of a tenant.
    async fn origins(&self, slug: &str) -> Vec<String> {
        origins(&self.db, slug).await
    }

    /// Declares the source `other` on a tenant, which makes it another partition.
    async fn add_source(&self, slug: &str) -> anyhow::Result<()> {
        use triplespace_cli::source::{Add, At, SourceCommand, Which, run};
        run(SourceCommand::Add(Add {
            which: Which {
                at: At {
                    key_file: self.key_file.clone(),
                    database: self.database.clone(),
                    tenant: slug.into(),
                },
                name: "other".into(),
                reason: "the test".into(),
            },
            label: "Another wiki".into(),
            types: vec!["Q=item".into()],
            iri: "https://another.example/entity/{upstream_id}".into(),
            api: Some("https://another.example/w/api.php".into()),
            entity_data: None,
            revision_ids: true,
            licence: None,
            namespace: None,
            namespace_aliases: vec![],
        }))
        .await
    }

    /// What the registry has of a tenant.
    async fn projected(&self, slug: &str) -> serde_json::Value {
        self.db
            .query_one(
                "SELECT config FROM view.registry
                  WHERE tenant = '' AND kind = 'tenant' AND code = $1",
                &[&slug],
            )
            .await
            .unwrap()
            .get(0)
    }

    /// Has the registry say `config` of a tenant, as it does of an earlier record where the
    /// process that wrote a later one ended before it was projected.
    async fn lag(&self, slug: &str, config: &serde_json::Value) {
        let n = self
            .db
            .execute(
                "UPDATE view.registry SET config = $2
                  WHERE tenant = '' AND kind = 'tenant' AND code = $1",
                &[&slug, config],
            )
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    /// Returns once `n` sessions of the database wait for a lock.
    async fn waiting(&self, n: i64) {
        waiting(&self.db, n).await;
    }

    /// The records of the instance `log` about a tenant that are of this action.
    async fn acts(&self, slug: &str, action: &str) -> usize {
        let log = instance_log(&self.db).await.unwrap();
        scatter_log_postgres::log::read_by_key(&self.db, log, &format!("tenant:{slug}"))
            .await
            .unwrap()
            .iter()
            .filter(|(_, r)| {
                let content = triplespace_projections::common::content(r).unwrap();
                let content = triplespace_projections::common::to_jsonb(&content.unwrap());
                content["action"] == action
            })
            .count()
    }
}

/// Returns once `n` sessions of the database of `db` wait for a lock.
async fn waiting(db: &tokio_postgres::Client, n: i64) {
    let end = std::time::Instant::now() + std::time::Duration::from_mins(1);
    loop {
        let now: i64 = db
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                  WHERE datname = current_database() AND wait_event_type = 'Lock'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if now == n {
            return;
        }
        assert!(std::time::Instant::now() < end, "{now} wait, and not {n}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn origins(db: &tokio_postgres::Client, slug: &str) -> Vec<String> {
    db.query(
        "SELECT origin FROM log.partition WHERE tenant = $1 ORDER BY name",
        &[&slug],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// The origins of a new tenant's partitions under `prefix`.
fn under(prefix: &str) -> Vec<String> {
    ["accounts", "actors", "config", "local", "log", "pages"]
        .iter()
        .map(|name| format!("{prefix}/log/{name}"))
        .collect()
}

/// An address is used once, unless a request declares a new use of it after exactly the
/// erasures that ended the last (08 §1.1, §1.4; 0111 §4, A6); each use of a host names its
/// logs by its number (01 §4.2; 0006 §6, A84).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_address_is_used_once_unless_a_new_use_is_declared() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsaddress_test").await;
    let beta = format!("https://{BETA}");

    // Nothing was used: a declaration that says otherwise is a mistake in the address.
    let (code, why) = on.refused("beta", &beta, Some(&[])).await;
    assert_eq!(code, "ts-tenant-invalid", "{why}");

    let first = on.created("beta", &beta, None).await;
    assert_eq!(first.entry.host_use, 1);
    assert_eq!(on.origins("beta").await, under("beta.example"));

    // A use that has not ended is refused as before, declared or not.
    let (code, _) = on.refused("beta", &beta, None).await;
    assert_eq!(code, "ts-tenant-invalid");
    let (code, _) = on.refused("gamma", &beta, Some(&[0])).await;
    assert_eq!(code, "ts-tenant-invalid");

    let one = on.erase("beta").await;
    // The slug, the host, and both, whatever the host is written as.
    for (slug, base, slug_used, host_used) in [
        ("beta", beta.as_str(), true, true),
        ("beta", "https://other.example", true, false),
        ("gamma", "http://BETA.example:80/", false, true),
    ] {
        let (code, why) = on.refused(slug, base, None).await;
        assert_eq!(code, "ts-address-used", "{slug} {base}: {why}");
        assert_eq!(why.contains("the slug `beta`"), slug_used, "{why}");
        assert_eq!(why.contains("the host `beta.example`"), host_used, "{why}");
        assert!(
            why.contains(&format!("the wiki `beta` at {beta}, erased on ")),
            "{why}"
        );
        // A declaration that names no erasure, another, or one too many is none.
        for wrong in [&[][..], &[one + 1], &[one, one + 1]] {
            let (code, _) = on.refused(slug, base, Some(wrong)).await;
            assert_eq!(code, "ts-address-used", "{slug} {base} {wrong:?}");
        }
    }

    // Declared, it is another wiki on the same host: the second use of it.
    let second = on.created("beta", &beta, Some(&[one])).await;
    assert_eq!(second.entry.host_use, 2);
    assert_ne!(second.entry.issuer, first.entry.issuer);
    assert_eq!(
        second.owner.numeric_subject(),
        Some(1),
        "the accounts are numbered from 1"
    );
    let config: serde_json::Value = on
        .db
        .query_one(
            "SELECT config FROM view.registry WHERE kind = 'tenant' AND code = 'beta'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(config["use"], 2, "{config}");
    let mut named = under("beta.example/use/2");
    assert_eq!(on.origins("beta").await, named);
    // A partition made later, a source's, as well.
    on.add_source("beta").await.expect("source add");
    named.push("beta.example/use/2/log/source/other".into());
    assert_eq!(on.origins("beta").await, named);

    // A change of status repeats the record, its use included, and is no use of its own.
    file_act(&on.database, &on.owner, act::FREEZE, "beta", None).await;
    assert!(matches!(on.look().await, Outcome::Carried(_)));
    file_act(&on.database, &on.owner, act::UNFREEZE, "beta", None).await;
    assert!(matches!(on.look().await, Outcome::Carried(_)));

    // Everything is signed, exported, verified and restored under those names.
    let signed = log_bundle::checkpoint(&log_bundle::Checkpoint {
        database: on.database.clone(),
        key_file: on.key_file.clone(),
        tenant: None,
        take_over: false,
    })
    .await
    .unwrap();
    assert!(signed.checkpoints > 0);
    let bundle = on.dir.join("bundle");
    log_bundle::export(&log_bundle::Export {
        database: on.database.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let checked = log_bundle::verify(&log_bundle::Verify {
        bundle: bundle.clone(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    let mut verified: Vec<String> = checked
        .iter()
        .map(|(p, _)| p.origin.clone())
        .filter(|o| o.starts_with(BETA))
        .collect();
    verified.sort();
    assert_eq!(verified, named);
    let restored = fresh_database("tsaddress_restored").await;
    triplespace_cli::restore::restore(&triplespace_cli::restore::Restore {
        database: restored.clone(),
        bundle,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .unwrap();
    let copy = common::connect(&restored).await.unwrap();
    assert_eq!(origins(&copy, "beta").await, named);
    let earlier = Earlier::read(&copy, "gamma", &beta).await.unwrap();
    assert_eq!(earlier.next(), 3, "{earlier:?}");

    // A declaration written for the first erasure does not cover the second.
    let two = on.erase("beta").await;
    assert!(two > one);
    let (code, why) = on.refused("beta", &beta, Some(&[one])).await;
    assert_eq!(code, "ts-address-used", "{why}");
    let (code, _) = on.refused("beta", &beta, Some(&[one, two])).await;
    assert_eq!(code, "ts-address-used");

    // The slug is taken again on a host of no earlier use, whose first it is.
    let moved = on
        .created("beta", "https://beta2.example", Some(&[two]))
        .await;
    assert_eq!(moved.entry.host_use, 1);
    assert_eq!(on.origins("beta").await, under("beta2.example"));
    // The registry's row of the slug now says another host, and the first is used still.
    let (code, why) = on.refused("gamma", &beta, None).await;
    assert_eq!(code, "ts-address-used");
    assert!(
        why.contains(&format!("the wiki `beta` at {beta}, erased on ")),
        "{why}"
    );
    // A slug and a host that two wikis had: the declaration names what ended both.
    let three = on.erase("beta").await;
    let (code, why) = on.refused("beta", &beta, Some(&[three])).await;
    assert_eq!(code, "ts-address-used");
    assert!(
        why.contains("https://beta2.example") && why.contains(&beta),
        "{why}"
    );
    let third = on.created("beta", &beta, Some(&[two, three])).await;
    assert_eq!(third.entry.host_use, 3);
    assert_eq!(on.origins("beta").await, under("beta.example/use/3"));

    // What was declared is said with the instance's other public events.
    let declared: Vec<serde_json::Value> = on
        .db
        .query(
            "SELECT params->'new_use' FROM view.activity
             WHERE tenant = '' AND log_type = 'tenant' AND log_action = 'request'
               AND params ? 'new_use' ORDER BY \"offset\" DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(declared, [serde_json::json!([two, three])]);
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// Two hosts are told apart only if the origins of their logs differ too: the rule compares
/// them as origins have them as well (08 §1.1; 01 §4.2; 0006 §6, A84; 0111 §4, A7).
#[tokio::test]
async fn no_two_wikis_sign_under_one_host_however_it_is_written() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsports_test").await;
    on.created("one", "https://p.example:443", None).await;
    assert_eq!(on.origins("one").await, under("p.example:443"));
    // Each is the host of `one` in the address bar or in an origin.
    let same = [
        "http://p.example:443",
        "http://P.example:443",
        "https://p.example",
        "https://P.EXAMPLE:443",
    ];
    for base in same {
        let (code, why) = on.refused("two", base, None).await;
        assert_eq!(code, "ts-tenant-invalid", "{base}: {why}");
    }
    let erased = on.erase("one").await;
    for base in same {
        let (code, why) = on.refused("two", base, None).await;
        assert_eq!(code, "ts-address-used", "{base}: {why}");
    }
    // A name with a dot at its end is another to the server, and has origins of its own.
    let dotted = on.created("dotted", "https://p.example.", None).await;
    assert_eq!(dotted.entry.host_use, 1);
    assert_eq!(on.origins("dotted").await, under("p.example."));

    let two = on
        .created("two", "http://p.example:443", Some(&[erased]))
        .await;
    assert_eq!(two.entry.host_use, 2);
    assert_eq!(on.origins("two").await, under("p.example:443/use/2"));
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// What is fixed for good is read from the log, and not from a registry that is behind it: the
/// names of a partition made later (01 §4.2; 0006 §6, A84), the tenant's next record, and
/// whether it is erased (0111 §10, A7).
#[tokio::test]
async fn a_registry_that_is_behind_decides_nothing_lasting() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsbehind_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    let first = on.projected("beta").await;
    let one = on.erase("beta").await;
    let erased = on.projected("beta").await;
    assert_eq!(erased["status"], "erased");
    let holder = async || {
        triplespace_api_ingest::address::holder(&on.db, "beta")
            .await
            .unwrap()
    };

    // Erased, no partition is made for it, whatever the registry says.
    assert_eq!(holder().await, None);
    on.lag("beta", &first).await;
    assert!(on.add_source("beta").await.is_err());
    assert!(on.origins("beta").await.is_empty());
    on.lag("beta", &erased).await;

    // The registry still has the erased wiki: a source's partition has the new one's names.
    let second = on.created("beta", &beta, Some(&[one])).await;
    let now = on.projected("beta").await;
    on.lag("beta", &erased).await;
    let held = holder().await.expect("the second wiki");
    assert_eq!((held.issuer, held.number), (second.entry.issuer.clone(), 2));
    on.add_source("beta").await.expect("source add");
    let mut named = under("beta.example/use/2");
    named.push("beta.example/use/2/log/source/other".into());
    assert_eq!(on.origins("beta").await, named);
    // No account is made under the erased wiki's issuer code.
    assert_eq!(
        triplespace_projections::tenants::issuer_of(&on.db, "beta")
            .await
            .unwrap(),
        None
    );

    // Its next record is made from its last, and not from the erased wiki's.
    file_act(&on.database, &on.owner, act::FREEZE, "beta", None).await;
    let outcome = on.look().await;
    assert!(
        matches!(&outcome, Outcome::Carried(a) if a == "freeze"),
        "{outcome:?}"
    );
    let frozen = on.projected("beta").await;
    for kept in ["issuer", "base", "use"] {
        assert_eq!(frozen[kept], now[kept], "{kept}: {frozen}");
    }

    // One that the registry has as due for erasure, and the log does not, is kept.
    let mut due = frozen.clone();
    due["status"] = serde_json::json!("deleted");
    due["erase_after"] = serde_json::json!(1);
    on.lag("beta", &due).await;
    assert!(on.provisioner.pass().await.unwrap().is_empty());
    assert_eq!(on.origins("beta").await, named);
    assert_eq!(on.acts("beta", "erase").await, 1, "the first wiki's");
    on.lag("beta", &frozen).await;

    // The slug on another host: that host's first use, which the source is named by.
    let two = on.erase("beta").await;
    let erased = on.projected("beta").await;
    on.created("beta", "https://beta2.example", Some(&[two]))
        .await;
    on.lag("beta", &erased).await;
    on.add_source("beta").await.expect("source add");
    let mut named = under("beta2.example");
    named.push("beta2.example/log/source/other".into());
    assert_eq!(on.origins("beta").await, named);
    let graph: String = on
        .db
        .query_one(
            "SELECT graph_iri FROM log.partition WHERE tenant = 'beta' AND name = 'source/other'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(graph, "https://beta2.example/graph/source/other");
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// A request is carried out once, by whoever gets there first, and is never refused for the
/// tenant it made itself (0111 §3, §4, §6, A7): `tenant create` files and carries out under
/// the provisioner's lock, and what is done is asked again where nobody else can be doing it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_request_is_carried_out_once() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsonce_test").await;

    // Another provisioner is at work. Two `tenant create` for one address and one for
    // another have made their checks, and wait for it before they file anything.
    let busy = common::connect(&on.database).await.unwrap();
    busy.execute("SELECT pg_advisory_lock($1)", &[&LOCK])
        .await
        .unwrap();
    let create = |slug: &str| {
        let args = tenant::Create {
            database: on.database.clone(),
            key_file: on.key_file.clone(),
            tenant: slug.into(),
            base: format!("https://{slug}.example"),
            name: None,
            adopt: None,
            owner: None,
            owner_name: "Owner".into(),
            owner_password_file: None,
            operator: None,
            auth_base: Some(format!("https://{AUTH}")),
            owner_login_of: None,
            new_use: false,
        };
        Box::pin(tenant::create_with(args, None))
    };
    let (mut beta, mut again, mut gamma) = (create("beta"), create("beta"), create("gamma"));
    let mut pass = Box::pin(on.provisioner.pass());
    tokio::select! {
        biased;
        r = &mut beta => panic!("carried out while another was at work: {r:?}"),
        () = on.waiting(1) => {}
    }
    tokio::select! {
        biased;
        r = &mut again => panic!("carried out while another was at work: {r:?}"),
        r = &mut gamma => panic!("carried out while another was at work: {r:?}"),
        () = on.waiting(3) => {}
    }
    assert!(pending(&on.db).await.unwrap().is_empty());
    // So does the service.
    tokio::select! {
        biased;
        r = &mut pass => panic!("carried out while another was at work: {r:?}"),
        () = on.waiting(4) => {}
    }
    busy.execute("SELECT pg_advisory_unlock($1)", &[&LOCK])
        .await
        .unwrap();
    let (beta, again, gamma, passed) = tokio::join!(beta, again, gamma, pass);
    beta.expect("the first `tenant create`");
    gamma.expect("the other address");
    let refused = again.unwrap_err().to_string();
    assert!(refused.starts_with("ts-tenant-invalid"), "{refused}");
    assert!(passed.unwrap().is_empty(), "nothing was left to do");
    assert_eq!(on.acts("beta", "request").await, 2);
    assert_eq!(on.acts("beta", "refuse").await, 1, "the second's");
    assert_eq!(on.acts("gamma", "refuse").await, 0);
    assert!(pending(&on.db).await.unwrap().is_empty());

    // A provisioner that looks while a `tenant create` that takes no lock, as that of an
    // earlier release, is carrying the request out. It finds the request undone; then either
    // it meets the tenant the request made as its address is checked, which waits here until
    // that is committed, or it has checked everything and comes to make the tenant.
    for (slug, meets_it) in [("delta", true), ("epsilon", false)] {
        let a = ask(slug, &format!("{slug}.example"), None);
        let authority = file(&on.database, &on.owner, &a, None).await.unwrap();
        let farm = common::farm_of(&on.db).await.unwrap();
        let spec = tenant::Spec {
            slug: slug.into(),
            base: a.base.clone(),
            name: a.name.clone(),
            adopt: None,
            owner: None,
            owner_name: a.owner_name.clone(),
        };
        let begun = tokio::sync::Notify::new();
        let made = tenant::transaction(&busy, async {
            let created = tenant::create(
                &busy,
                &on.provisioner.key,
                &farm,
                &spec,
                &tenant::Attester::Request(authority),
                &Earlier::default(),
                common::now(),
            )
            .await?;
            if meets_it {
                busy.batch_execute("LOCK TABLE view.registry IN ACCESS EXCLUSIVE MODE")
                    .await?;
            }
            begun.notify_one();
            on.waiting(1).await;
            Ok(created)
        });
        let looks = async {
            begun.notified().await;
            on.look().await
        };
        let (made, outcome) = tokio::join!(made, looks);
        made.unwrap();
        assert!(matches!(outcome, Outcome::Done), "{slug}: {outcome:?}");
        assert_eq!(on.acts(slug, "refuse").await, 0, "{slug}");
        assert!(pending(&on.db).await.unwrap().is_empty());
        assert_eq!(on.origins(slug).await, under(&format!("{slug}.example")));
    }
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// A new use of a slug waits until the erased wiki's files are gone, and begins with nothing
/// of the erased wiki's (08 §6.6; 0111 §10, A6; 0039 A29).
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_new_use_of_a_slug_has_nothing_of_the_last() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsnewuse_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    let blobs = scatter_blob::BlobStore::filesystem(on.dir.join("blobs")).unwrap();
    let scope = scatter_blob::Scope::parse("beta").unwrap();
    // A file of its, and an export job's, which no count names.
    let stored = blobs
        .put(&scope, bytes::Bytes::from_static(b"beta's file"))
        .await
        .unwrap();
    let hash = stored.digest.sha256;
    let object = scatter_blob::Key::sha256(scope.clone(), hash);
    let output = scatter_blob::Key::job(scope.clone(), 1, "export.xml").unwrap();
    blobs
        .put_at(&output, bytes::Bytes::from_static(b"beta's pages"))
        .await
        .unwrap();
    on.db
        .execute(
            "INSERT INTO view.blob (scope, sha256, size, refs, readable_refs)
             VALUES ('beta', $1, 11, 1, 1)",
            &[&hash.hex()],
        )
        .await
        .unwrap();
    // A name one of its accounts released, which nobody there may have again (19 §2.3).
    let secret = triplespace_accounts::Secret::derive(&on.provisioner.key.to_bytes());
    let ada = scatter_actors::UserName::normalize("Ada");
    let release = async || {
        triplespace_accounts::tombstones::reserve(&on.db, &secret, "beta", &ada, None)
            .await
            .unwrap();
    };
    let reserved = async || {
        triplespace_accounts::tombstones::held(&on.db, &secret, "beta", &ada)
            .await
            .unwrap()
            .is_some()
    };
    release().await;
    assert!(reserved().await);
    // Dumps of its: one that says what it saw, and one from before dumps did.
    let dumps = on.dir.join("dumps");
    let dump = |name: &str, partition: Option<u64>| {
        let dir = dumps.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = partition.map_or_else(
            || serde_json::json!({}),
            |p| serde_json::json!({"seen": {p.to_string(): 1}}),
        );
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    };
    let local = async || {
        let found = on
            .db
            .query_one(
                "SELECT partition FROM log.partition WHERE tenant = 'beta' AND name = 'local'",
                &[],
            )
            .await
            .unwrap();
        scatter_log_postgres::ids::partition_from_db(found.get(0))
    };
    dump("20260101T000000Z", None);
    dump("20260102T000000Z", Some(local().await));
    // The primary role, offered to it.
    let farm = common::farm_of(&on.db).await.unwrap();
    let (store, pipeline) = common::store(&on.database, &farm).unwrap();
    let mut cx = store.begin().await.unwrap();
    tenant_requests::offer(
        &store,
        &pipeline,
        &mut cx,
        "beta",
        &on.owner,
        None,
        common::now(),
    )
    .await
    .unwrap();
    store.commit(cx).await.unwrap();
    let offers = async || {
        tenant_requests::open_offers(&on.db, common::now())
            .await
            .unwrap()
            .len()
    };
    assert_eq!(offers().await, 1);

    let erased = on.erase("beta").await;
    assert_eq!(offers().await, 0, "made to the wiki that is erased");

    // The request stays pending while the files are there, and says why.
    for _ in 0..2 {
        let outcome = if pending(&on.db).await.unwrap().is_empty() {
            on.request("beta", &beta, Some(&[erased])).await
        } else {
            on.look().await
        };
        let Outcome::Waits(why) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(why.contains("files") && why.contains("`beta`"), "{why}");
        assert_eq!(pending(&on.db).await.unwrap().len(), 1);
        assert!(on.origins("beta").await.is_empty());
    }
    // Another slug on the host does not wait for them, and is not made here. The blob
    // worker empties the scope at once, and looks again once nothing can write there.
    let app = triplespace_api_action::App::new(
        triplespace_db::scratch::pools(&on.database, 2),
        triplespace_accounts::Secret::derive(&on.provisioner.key.to_bytes()),
        triplespace_api_action::Config {
            mode: triplespace_api_action::Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: common::farm_at(&on.database).await.unwrap(),
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    app.set_blobs(blobs.clone());
    let drain = async || {
        let pass = triplespace_api_action::blob_worker::drain(&app)
            .await
            .unwrap();
        (pass.emptied, pass.deferred, pass.failed)
    };
    assert_eq!(drain().await, (0, 1, 0));
    assert!(!blobs.exists(&object).await.unwrap());
    assert!(!blobs.exists(&output).await.unwrap());
    assert!(matches!(on.look().await, Outcome::Waits(_)));
    // What a job begun before the erasure stored after that look goes at the next.
    blobs
        .put_at(&output, bytes::Bytes::from_static(b"beta's pages"))
        .await
        .unwrap();
    on.db
        .execute(
            "UPDATE ops.blob_delete SET queued = queued - interval '1 hour'",
            &[],
        )
        .await
        .unwrap();
    let (_listening, mut heard) = common::listen(&on.database, tenant_requests::CHANNEL)
        .await
        .unwrap();
    assert_eq!(drain().await, (1, 0, 0));
    assert!(!blobs.exists(&output).await.unwrap());
    heard.recv().await.expect("the provisioner is told");
    assert_eq!(drain().await, (0, 0, 0), "the row is gone");

    // What a request answered as the wiki was erased wrote after it, in each schema.
    on.db
        .batch_execute(
            "INSERT INTO ops.visibility_epoch (tenant, epoch, l0_epoch) VALUES ('beta', 7, 7);
             INSERT INTO ops.upload_stash (key, tenant, actor_key, sha256, sha1, size, mime, expires)
             VALUES ('k', 'beta', 'old:1', 'x', 'x', 1, 'image/png', now() + interval '1 day');
             INSERT INTO view.registry (tenant, kind, code, config, \"offset\")
             VALUES ('beta', 'setting', 'site.name', '{\"value\": \"The old one\"}', 3)",
        )
        .await
        .unwrap();
    let Outcome::Created(created) = on.look().await else {
        panic!("it waits for nothing now");
    };
    assert_eq!(created.entry.host_use, 2);
    // Its accounts may have a name that one of the former wiki's released, and not one of
    // its own; the first wiki's hashes are made with the slug, as they always were.
    assert!(!reserved().await, "by the wiki before it");
    release().await;
    assert!(reserved().await);
    let hashes: Vec<String> = on
        .db
        .query(
            "SELECT name_hmac FROM private.name_tombstone ORDER BY released",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let under = |what: &str| triplespace_accounts::tombstones::key(&secret, what, &ada);
    assert_eq!(hashes, [under("beta"), under(&created.entry.issuer)]);
    let left = on
        .db
        .query_one(
            "SELECT (SELECT count(*) FROM ops.upload_stash WHERE tenant = 'beta'),
                    (SELECT count(*) FROM view.registry
                      WHERE tenant = 'beta' AND config->>'value' = 'The old one'),
                    (SELECT l0_epoch FROM ops.visibility_epoch WHERE tenant = 'beta'),
                    (SELECT epoch FROM ops.visibility_epoch WHERE tenant = 'beta'),
                    (SELECT count(*) FROM ops.purge WHERE tenant = 'beta' AND tag = 'tenant:beta')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(left.get::<_, i64>(0), 0, "the stash");
    assert_eq!(left.get::<_, i64>(1), 0, "the registry");
    // No number a cache or a validator of the erased wiki had.
    assert!(
        left.get::<_, i64>(2) > 1_700_000_000_000_000,
        "the L0 epoch"
    );
    assert!(left.get::<_, i64>(3) > 1_700_000_000_000_000, "the epoch");
    assert!(left.get::<_, i64>(4) >= 1, "a proxy's copies are purged");

    // Its dumps are its own: those of the erased wiki are withdrawn (09 §9.7).
    dump("20260103T000000Z", Some(local().await));
    let withdrawn = triplespace_rdf::Withdrawn::read(&on.db, "beta", &dumps)
        .await
        .unwrap();
    assert_eq!(
        withdrawn.names().collect::<Vec<_>>(),
        ["20260101T000000Z", "20260102T000000Z"]
    );

    // The sweep of erased tenants' scopes leaves the new wiki's files alone, even where a
    // rebuild that replays the registry has the slug erased for a moment.
    let kept = blobs
        .put(&scope, bytes::Bytes::from_static(b"the new wiki's"))
        .await
        .unwrap();
    on.db
        .execute(
            "UPDATE view.registry SET config = config || '{\"status\": \"erased\"}'
              WHERE tenant = '' AND kind = 'tenant' AND code = 'beta'",
            &[],
        )
        .await
        .unwrap();
    triplespace_api_action::blob_worker::sweep(&app, std::time::SystemTime::now())
        .await
        .unwrap();
    assert!(
        blobs
            .exists(&scatter_blob::Key::sha256(scope, kept.digest.sha256))
            .await
            .unwrap()
    );
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// Gives each account of `keys` a row in every table of `private` that holds an account's
/// key: on the tenant `slug`, in those that say one.
async fn give_private_rows(db: &tokio_postgres::Client, slug: &str, keys: &[&str]) {
    for key in keys {
        for (table, columns, values) in [
            ("api_key", "key_id, label, hash", "$1 || '/k', 'a key', 'x'"),
            ("preference", "key, value", "'skin', '1'"),
            ("watch", "target_kind, target_id", "1, '7'"),
            (
                "inbox",
                "partition, \"offset\", reason, published",
                "0, 1, 'watch', now()",
            ),
            ("inbox_state", "seen_at", "now()"),
            ("password", "hash", "'x'"),
            (
                "email",
                "address, address_key",
                "'a@b.example', $1 || '@b.example'",
            ),
            (
                "session",
                "id, tenant, expires",
                "gen_random_uuid()::text, '{slug}', now() + interval '1 day'",
            ),
            (
                "tenant_invitation",
                "tenant, code_hash, expires, created_by",
                "'{slug}', sha256(convert_to($1, 'UTF8')), now() + interval '1 day', 'x'",
            ),
            (
                "autoblock",
                "id, tenant, address, expires",
                "floor(random() * 1e15), '{slug}', '192.0.2.1', now() + interval '1 day'",
            ),
            (
                "binding",
                "tenant, issuer, subject, partition, \"offset\"",
                "'{slug}', 'wikimedia-central', $1, 0, 0",
            ),
        ] {
            let column = match table {
                "email" => "login",
                "binding" => "holder",
                _ => "actor_key",
            };
            let values = values.replace("{slug}", slug);
            db.execute(
                &format!("INSERT INTO private.{table} ({column}, {columns}) VALUES ($1, {values})"),
                &[key],
            )
            .await
            .unwrap_or_else(|e| panic!("{table}: {e:?}"));
        }
    }
}

/// Gives the tenant `slug` rows in `private` that say it and no account.
async fn give_tenant_rows(db: &tokio_postgres::Client, slug: &str) {
    db.batch_execute(&format!(
        "INSERT INTO private.rate_event (tenant, class, key) VALUES ('{slug}', 'login', 'k');
         INSERT INTO private.challenge_spent (tenant, mac, expires)
         VALUES ('{slug}', 'm', now() + interval '1 day');
         INSERT INTO private.oauth_flow
                (state_hash, tenant, session, issuer, purpose, door, verifier, expires)
         VALUES (gen_random_uuid()::text, '{slug}', 's', 'i', 'login', 'site', 'v',
                 now() + interval '1 day')"
    ))
    .await
    .unwrap();
}

/// The tables of `private` with rows that say the tenant `slug`, and how many.
async fn private_on(db: &tokio_postgres::Client, slug: &str) -> Vec<(String, i64)> {
    let mut found = Vec::new();
    for table in db
        .query(
            "SELECT c.table_name::text FROM information_schema.columns c
              WHERE c.table_schema = 'private' AND c.column_name = 'tenant' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
    {
        let table: String = table.get(0);
        let n: i64 = db
            .query_one(
                &format!("SELECT count(*) FROM private.{table} WHERE tenant = $1"),
                &[&slug],
            )
            .await
            .unwrap()
            .get(0);
        if n > 0 {
            found.push((table, n));
        }
    }
    found
}

/// Every value in a text column of `private` that is a key under `issuer`, with its place.
async fn private_of(db: &tokio_postgres::Client, issuer: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for column in db
        .query(
            "SELECT quote_ident(c.table_name) || '.' || quote_ident(c.column_name),
                    format('SELECT %2$I FROM private.%1$I WHERE %2$I LIKE $1 ORDER BY 1',
                           c.table_name, c.column_name)
             FROM information_schema.columns c
             WHERE c.table_schema = 'private' AND c.data_type = 'text' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
    {
        let (place, sql): (String, String) = (column.get(0), column.get(1));
        for row in db.query(&sql, &[&format!("{issuer}:%")]).await.unwrap() {
            found.push((place.clone(), row.get(0)));
        }
    }
    found
}

/// The erasure of a tenant takes what its accounts have in `private`, found by their keys
/// where a table names no tenant, and nothing of another's (08 §6.6; 0111 §10, A8). What an
/// erasure of before left goes as well: when the provisioner begins, when `triplespace
/// migrate` runs, and when another tenant takes the slug.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_erasure_takes_its_accounts_private_rows() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsaccountrows_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    on.created("gamma", "https://gamma.example", None).await;
    let issuer = common::issuer_of(&on.db, "beta").await.unwrap();
    let gamma = common::issuer_of(&on.db, "gamma").await.unwrap();
    let farm = common::farm_of(&on.db).await.unwrap().code;
    let owned = [format!("{issuer}:1"), format!("{issuer}:22")];
    let owned = owned.each_ref().map(String::as_str);
    // Another tenant's, the farm's, a login's, which was used on beta as well, and keys
    // that only look like beta's: none of them is.
    let others = [
        format!("{gamma}:1"),
        on.owner.clone(),
        format!("{farm}:1"),
        "700001".to_owned(),
        format!("{issuer}x:1"),
        format!("x{issuer}:1"),
    ];
    let others = others.each_ref().map(String::as_str);
    give_private_rows(&on.db, "beta", &owned).await;
    give_private_rows(&on.db, "alpha", &others).await;
    // A login's own rows, each found by a number.
    on.db
        .batch_execute(
            "INSERT INTO private.login (id, name, name_key, partition, \"offset\")
             VALUES (700001, 'Betty', 'betty', 0, 0);
             INSERT INTO private.password (login, hash) VALUES (700001, 'x')",
        )
        .await
        .unwrap();
    // Each table that holds an account's key, and nothing says it is another's.
    let tables = triplespace_db::stores::actor_key_columns().unwrap();
    let places: Vec<String> = tables.iter().map(|(t, c)| format!("{t}.{c}")).collect();
    let given = private_of(&on.db, &issuer).await;
    for place in &places {
        assert!(
            owned
                .iter()
                .all(|k| given.contains(&(place.clone(), (*k).to_owned()))),
            "{place}: give_private_rows gives every table of accounts a row"
        );
    }
    let of_others = async || {
        let mut rows = Vec::new();
        for (table, column) in &tables {
            let kept: i64 = on
                .db
                .query_one(
                    &format!("SELECT count(*) FROM private.{table} WHERE {column} = ANY($1)"),
                    &[&others.as_slice()],
                )
                .await
                .unwrap()
                .get(0);
            rows.push((table.clone(), kept));
        }
        let logins: i64 = on
            .db
            .query_one(
                "SELECT (SELECT count(*) FROM private.login) +
                        (SELECT count(*) FROM private.password WHERE login IS NOT NULL)",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        rows.push(("logins".into(), logins));
        rows
    };
    let before = of_others().await;
    let nothing: Vec<(String, String)> = Vec::new();

    let erased = on.erase("beta").await;
    assert_eq!(private_of(&on.db, &issuer).await, nothing);
    assert_eq!(of_others().await, before);

    // What the erasure of an earlier version left, or a request it overtook wrote after it.
    give_private_rows(&on.db, "beta", &owned).await;
    on.provisioner.begin().await.unwrap();
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "begun");
    give_private_rows(&on.db, "beta", &owned).await;
    let migrate = async || {
        triplespace_cli::status::migrate(triplespace_cli::status::Database {
            database: on.database.clone(),
        })
        .await
    };
    migrate().await.unwrap();
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "migrated");

    // A new tenant with the slug has an issuer code of its own, and keeps its accounts'.
    give_private_rows(&on.db, "beta", &owned).await;
    on.created("beta", &beta, Some(&[erased])).await;
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "taken again");
    let next = common::issuer_of(&on.db, "beta").await.unwrap();
    let key = format!("{next}:1");
    give_private_rows(&on.db, "beta", &[&key]).await;
    give_private_rows(&on.db, "beta", &owned).await;
    on.provisioner.begin().await.unwrap();
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "and begun");
    let rows = private_of(&on.db, &next).await;
    assert!(
        places
            .iter()
            .all(|p| rows.contains(&(p.clone(), key.clone()))),
        "{rows:?}"
    );
    assert_eq!(of_others().await, before);

    // Nor does a record of a tenant that cannot be read fail the migrations, which are
    // applied: what it stops is the deletion, which the next run does.
    give_private_rows(&on.db, "beta", &owned).await;
    let whole = on
        .db
        .query_one(
            "SELECT body, \"offset\" FROM log.record
              WHERE partition = 0 AND key = 'tenant:gamma' ORDER BY \"offset\" LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    let body = async |body: &[u8]| {
        on.db
            .batch_execute("ALTER TABLE log.record DISABLE TRIGGER append_only_update")
            .await
            .unwrap();
        on.db
            .execute(
                "UPDATE log.record SET body = $1 WHERE partition = 0 AND \"offset\" = $2",
                &[&body, &whole.get::<_, i64>(1)],
            )
            .await
            .unwrap();
        on.db
            .batch_execute("ALTER TABLE log.record ENABLE TRIGGER append_only_update")
            .await
            .unwrap();
    };
    body(&[0, 255, 0]).await;
    migrate().await.expect("the migrations are applied");
    assert_ne!(private_of(&on.db, &issuer).await, nothing);
    body(whole.get(0)).await;
    migrate().await.unwrap();
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "and mended");
    assert_eq!(of_others().await, before);

    // A provisioner that was not given the accounts service's login leaves what it would
    // need it for waiting, and carries out the rest.
    let erased = on.erase("beta").await;
    let without = Provisioner {
        accounts_database: on.provisioner.database.clone(),
        ..on.provisioner.clone()
    };
    let refused = format!("{:#}", without.begin().await.unwrap_err());
    assert!(refused.contains("--accounts-database"), "{refused}");
    file_act(&on.database, &on.owner, act::DELETE, "gamma", None).await;
    for a in [
        ask("delta", "delta.example", Some(&on.owner)),
        Ask {
            new_use: Some(vec![erased]),
            ..ask("beta", BETA, None)
        },
        ask("epsilon", "epsilon.example", None),
    ] {
        file(&on.database, &on.owner, &a, None).await.unwrap();
    }
    let lacks = |why: &str| why.contains("--accounts-database");
    let done = without.pass().await.unwrap();
    assert!(
        matches!(
            &done[..],
            [
                (_, Outcome::Carried(act)),
                (_, Outcome::Waits(no_login)),
                (_, Outcome::Waits(used)),
                (_, Outcome::Created(_)),
                (gone, Outcome::Waits(erasure)),
            ] if act == "delete" && lacks(no_login) && lacks(used)
                && gone == "gamma" && lacks(erasure)
        ),
        "{done:?}"
    );
    assert_eq!(on.projected("gamma").await["status"], "deleted");
    assert_eq!(
        on.projected("epsilon").await["base"],
        "https://epsilon.example"
    );
    assert_eq!(of_others().await, before);
    let done = without.pass().await.unwrap();
    assert_eq!(waits(&done).len(), 3, "{done:?}");
    let done = on.provisioner.pass().await.unwrap();
    assert!(
        matches!(
            &done[..],
            [(_, Outcome::Refused(code, _)), (_, Outcome::Created(_)), (gone, Outcome::Erased)]
                if code == "ts-owner-no-login" && gone == "gamma"
        ),
        "{done:?}"
    );
    assert_eq!(private_of(&on.db, &gamma).await, nothing);
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// 08 §6.6; 0111 A8, A10: what the members of a tenant write while it is erased, before the
/// server drops the tenant, goes with what they had, and none of it before the tenant is
/// erased; what a longer request writes goes when the provisioner looks next, and what a
/// backup brings back goes as it is restored. None of it is looked for under the slug once
/// another tenant has that.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn what_is_written_as_a_tenant_is_erased_goes_too() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tslaterows_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    let issuer = common::issuer_of(&on.db, "beta").await.unwrap();
    let member = format!("{issuer}:22");
    let (nothing, nowhere) = (Vec::<(String, String)>::new(), Vec::<(String, i64)>::new());
    // A farm account's session there says no key of the tenant's.
    let of_farm = format!("{}:7", common::farm_of(&on.db).await.unwrap().code);
    let write = async || {
        give_private_rows(&on.db, "beta", &[&member]).await;
        give_tenant_rows(&on.db, "beta").await;
        on.db
            .execute(
                "INSERT INTO private.session (id, tenant, actor_key, expires)
                 VALUES (gen_random_uuid()::text, 'beta', $1, now() + interval '1 day')",
                &[&of_farm],
            )
            .await
            .unwrap();
    };
    write().await;
    assert_eq!(private_on(&on.db, "beta").await.len(), 7);
    let had = private_of(&on.db, &issuer).await;

    // The erasing transaction deletes the tenant's rows of `view`, and waits for this one:
    // nothing says yet that the tenant is erased, and it has its private rows still.
    on.db
        .batch_execute(
            "INSERT INTO view.registry (tenant, kind, code, config, \"offset\")
             VALUES ('beta', 'setting', 'the.gate', '{}', 0)",
        )
        .await
        .unwrap();
    let gate = common::connect(&on.database).await.unwrap();
    gate.batch_execute(
        "BEGIN; SELECT FROM view.registry WHERE tenant = 'beta' AND code = 'the.gate' FOR UPDATE",
    )
    .await
    .unwrap();
    file_act(&on.database, &on.owner, act::DELETE, "beta", None).await;
    let (done, ()) = tokio::join!(on.provisioner.pass(), async {
        on.waiting(1).await;
        assert_eq!(private_of(&on.db, &issuer).await, had);
        assert_eq!(private_on(&on.db, "beta").await.len(), 7);
        give_private_rows(&on.db, "beta", &[&format!("{issuer}:23")]).await;
        gate.batch_execute("COMMIT").await.unwrap();
    });
    let done = done.unwrap();
    assert!(matches!(&done[..], [_, (_, Outcome::Erased)]), "{done:?}");
    assert_eq!(private_of(&on.db, &issuer).await, nothing);
    assert_eq!(private_on(&on.db, "beta").await, nowhere);

    // A request that took longer.
    write().await;
    assert!(on.provisioner.pass().await.unwrap().is_empty());
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "looked again");
    assert_eq!(private_on(&on.db, "beta").await, nowhere, "looked again");

    // A backup made before that look, or by a version that had no such look.
    write().await;
    let (database, restored) = on.restored_whole("tslaterows_to").await;
    let there = common::connect(&database).await.unwrap();
    assert_eq!(private_of(&there, &issuer).await, nothing, "restored");
    assert_eq!(private_on(&there, "beta").await, nowhere, "restored");
    assert_eq!(restored.forgotten, 15, "{restored:?}");

    // Another tenant has the slug: what says that and no account of the former is its own,
    // also while a rebuild that replays the registry has the slug erased.
    let erased = on.erasure_of("beta").await;
    on.created("beta", &beta, Some(&[erased])).await;
    let next = common::issuer_of(&on.db, "beta").await.unwrap();
    give_private_rows(&on.db, "beta", &[&format!("{next}:1")]).await;
    give_tenant_rows(&on.db, "beta").await;
    let (keys, rows) = (
        private_of(&on.db, &next).await,
        private_on(&on.db, "beta").await,
    );
    give_private_rows(&on.db, "beta", &[&member]).await;
    on.lag("beta", &serde_json::json!({"status": "erased"}))
        .await;
    on.provisioner.pass().await.unwrap();
    on.provisioner.begin().await.unwrap();
    assert_eq!(private_of(&on.db, &issuer).await, nothing, "taken again");
    assert_eq!(private_of(&on.db, &next).await, keys);
    assert_eq!(private_on(&on.db, "beta").await, rows);
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// 08 §6.6; 0111 §10, A9, A10: the deletion of a tenant can be cancelled until the tenant is
/// erased, also once its grace period is over, which here it is at once. A request to cancel
/// it that waits keeps it from being erased, and an erasure that is put off has taken nothing.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_deletion_is_cancelled_until_the_tenant_is_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tscancelled_test").await;
    on.created("beta", &format!("https://{BETA}"), None).await;
    let issuer = common::issuer_of(&on.db, "beta").await.unwrap();
    give_private_rows(&on.db, "beta", &[&format!("{issuer}:22")]).await;
    give_tenant_rows(&on.db, "beta").await;
    // What alpha's owner is notified of: a record of beta's, and its own rights on alpha.
    let log: i64 = on
        .db
        .query_one(
            "INSERT INTO private.inbox (actor_key, partition, \"offset\", reason, published)
             SELECT $1, partition, 0, 'mention', now() FROM log.partition
              WHERE tenant = 'beta' AND name = 'log' RETURNING partition",
            &[&on.owner],
        )
        .await
        .unwrap()
        .get(0);
    let notified = async || {
        let of = on
            .db
            .query_one(
                "SELECT count(*) FILTER (WHERE partition = $2),
                        count(*) FILTER (WHERE partition <> $2)
                 FROM private.inbox WHERE actor_key = $1",
                &[&on.owner, &log],
            )
            .await
            .unwrap();
        (of.get::<_, i64>(0), of.get::<_, i64>(1))
    };
    assert_eq!(notified().await, (1, 1));
    let private = async || {
        (
            private_of(&on.db, &issuer).await,
            private_on(&on.db, "beta").await,
            notified().await,
        )
    };
    let had = private().await;
    let asked =
        async |filer: &str, act: &str| file_act(&on.database, filer, act, "beta", None).await;
    let carried = |done: &[(String, Outcome)], acts: &[&str]| {
        assert!(
            done.len() == acts.len()
                && done
                    .iter()
                    .zip(acts)
                    .all(|((_, o), act)| matches!(o, Outcome::Carried(a) if a == act)),
            "{acts:?}: {done:?}"
        );
    };
    // Deletes it beside a transaction that has the log open, as a backup has, so that its
    // erasure, which is due, is put off.
    let due = async || {
        let mut reader = common::connect(&on.database).await.unwrap();
        let read = reader.transaction().await.unwrap();
        read.execute("SELECT count(*) FROM log.record WHERE partition = 0", &[])
            .await
            .unwrap();
        asked(&on.owner, act::DELETE).await;
        carried(&on.provisioner.pass().await.unwrap(), &[act::DELETE]);
        read.rollback().await.unwrap();
        assert_eq!(on.projected("beta").await["status"], "deleted");
        assert_eq!(private().await, had, "an erasure that was put off");
    };

    // Filed while no provisioner ran, which comes to it after the grace period.
    asked(&on.owner, act::DELETE).await;
    asked(&on.owner, act::UNDELETE).await;
    let done = on.provisioner.pass().await.unwrap();
    carried(&done, &[act::DELETE, act::UNDELETE]);
    assert_eq!(on.projected("beta").await["status"], "active");

    // Filed after the grace period, of a tenant whose erasure was put off: it is whole.
    due().await;
    asked(&on.owner, act::UNDELETE).await;
    carried(&on.provisioner.pass().await.unwrap(), &[act::UNDELETE]);
    assert_eq!(on.projected("beta").await["status"], "active");
    assert_eq!(private().await, had);

    // Filed while the provisioner is at it, and so not among the requests it began with.
    due().await;
    let farm = common::farm_of(&on.db).await.unwrap();
    let (store, pipeline) = common::store(&on.database, &farm).unwrap();
    let mut cx = store.begin().await.unwrap();
    let cancel = Ask::on(act::UNDELETE, "beta");
    tenant_requests::file(
        &store,
        &pipeline,
        &mut cx,
        &cancel,
        &on.owner,
        None,
        common::now(),
    )
    .await
    .unwrap();
    let (done, ()) = tokio::join!(on.provisioner.pass(), async {
        on.waiting(1).await;
        store.commit(cx).await.unwrap();
    });
    assert!(
        matches!(&waits(&done.unwrap())[..], [("beta", why)] if why.contains("cancel")),
        "its erasure"
    );
    carried(&on.provisioner.pass().await.unwrap(), &[act::UNDELETE]);
    assert_eq!(on.projected("beta").await["status"], "active");
    assert_eq!(private().await, had);
    assert_eq!(on.acts("beta", "erase").await, 0);

    // One that is refused does not keep it, and once it is erased there is none.
    asked(&on.owner, act::DELETE).await;
    asked(&format!("{issuer}:22"), act::UNDELETE).await;
    let done = on.provisioner.pass().await.unwrap();
    assert!(
        matches!(
            &done[..],
            [(_, Outcome::Carried(_)), (_, Outcome::Refused(code, _)), (_, Outcome::Erased)]
                if code == "ts-not-entitled"
        ),
        "{done:?}"
    );
    assert_eq!(private().await, (Vec::new(), Vec::new(), (0, 1)));
    asked(&on.owner, act::UNDELETE).await;
    let done = on.provisioner.pass().await.unwrap();
    assert!(
        matches!(&done[..], [(_, Outcome::Refused(code, _))] if code == "ts-tenant-state"),
        "{done:?}"
    );
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// 03 §1.4; 0013 A142: what migrates a database, restores into it or makes an instance in it
/// does so one after the other. Those that come while a restore is at work wait for it, and
/// then find the instance it made.
#[tokio::test]
async fn a_restore_has_its_database_to_itself() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsrestoredalone_from").await;
    let bundle = on.backup("bundle").await;
    let database = fresh_database("tsrestoredalone_test").await;
    let gate = common::connect(&database).await.unwrap();
    triplespace_db::migrate::alone(&gate, &mut triplespace_db::migrate::Beside::default())
        .await
        .unwrap();
    let restore = restore::Restore {
        database: database.clone(),
        bundle,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    };
    let create = instance::Create {
        database: database.clone(),
        key_file: on.key_file.clone(),
        farm_slug: "acme".into(),
        farm_base: None,
        tenancy: "isolated".into(),
        tenant: "alpha".into(),
        base: format!("https://{ALPHA}"),
        name: None,
        providers: vec![],
        adopt: None,
        owner: None,
        owner_name: "Owner".into(),
        owner_password_file: None,
    };
    let migrate = triplespace_cli::status::Database {
        database: database.clone(),
    };
    let (restored, migrated, created, ()) = tokio::join!(
        restore::restore(&restore),
        async {
            waiting(&gate, 1).await;
            triplespace_cli::status::migrate(migrate).await
        },
        async {
            waiting(&gate, 2).await;
            instance::run(create).await
        },
        async {
            waiting(&gate, 3).await;
            triplespace_db::migrate::release(&gate).await.unwrap();
        }
    );
    restored.expect("the restore, which was first");
    migrated.expect("the migrations, which were made");
    let refused = format!("{:#}", created.expect_err("there is an instance"));
    assert!(refused.contains("already holds an instance"), "{refused}");
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// 0013 A134: a provisioner that waits for another, or has begun, as a rebuild empties the
/// views is refused for the rebuild, which a service waits for, and not for what it reads of
/// views that are empty, at which it would end.
#[tokio::test]
async fn a_provisioner_that_meets_a_rebuild_is_refused_for_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsmeetsrebuild_test").await;
    let emptied = "INSERT INTO ops.rebuild DEFAULT VALUES;
                   CREATE TABLE ops.kept AS SELECT * FROM view.registry;
                   DELETE FROM view.registry";
    let whole = "INSERT INTO view.registry SELECT * FROM ops.kept;
                 DROP TABLE ops.kept; DELETE FROM ops.rebuild";
    let refused = |e: anyhow::Error| {
        assert!(common::refused_for_a_rebuild(&e), "{e:#}");
    };

    // During the wait for the one at work.
    let other = common::connect(&on.database).await.unwrap();
    other
        .execute("SELECT pg_advisory_lock($1)", &[&LOCK])
        .await
        .unwrap();
    let (pass, ()) = tokio::join!(on.provisioner.pass(), async {
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory'
                       AND NOT granted AND database = (SELECT oid FROM pg_database
                                                        WHERE datname = current_database()))";
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !on.db.query_one(waits, &[]).await.unwrap().get::<_, bool>(0) {
            assert!(std::time::Instant::now() < end, "the pass does not wait");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        on.db.batch_execute(emptied).await.unwrap();
        other
            .execute("SELECT pg_advisory_unlock($1)", &[&LOCK])
            .await
            .unwrap();
    });
    refused(pass.expect_err("the views are empty"));
    on.db.batch_execute(whole).await.unwrap();

    // While it works: what it fails at then is not the cause.
    let worked = provision::alone(&on.db, async {
        on.db.batch_execute(emptied).await?;
        common::farm_of(&on.db).await.map(|_| ())
    });
    refused(worked.await.expect_err("the views are empty"));
    on.db.batch_execute(whole).await.unwrap();
    on.provisioner.pass().await.expect("and goes on after it");
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// A wiki with no files leaves nothing to wait for, whether or not a blob worker runs; one
/// erased before erasures said so is looked at once (0111 A6).
#[tokio::test]
async fn a_wiki_without_files_is_not_waited_for() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tsnofiles_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    let erased = on.erase("beta").await;
    let queued = async || {
        on.db
            .query(
                "SELECT scope FROM ops.blob_delete WHERE sha256 = '' ORDER BY scope",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
    };
    assert!(queued().await.is_empty());
    // What an upgrade does, and does again without harm.
    let migration = include_str!("../../triplespace-db/migrations/0111_erased_scope.sql");
    for _ in 0..2 {
        on.db.batch_execute(migration).await.unwrap();
        assert_eq!(queued().await, ["beta"]);
    }
    on.db
        .execute("DELETE FROM ops.blob_delete", &[])
        .await
        .unwrap();
    on.created("beta", &beta, Some(&[erased])).await;
    on.db.batch_execute(migration).await.unwrap();
    assert!(queued().await.is_empty(), "the slug is taken");

    // 0039 A29: a backup written before the migration does not say whose files are still to
    // go, so a restore of it asks as the migration does; one written since does say.
    on.erase("beta").await;
    for (older, want) in [(true, vec!["beta".to_string()]), (false, vec![])] {
        let schema = if older {
            "CREATE TEMP TABLE kept AS SELECT * FROM ops.migration WHERE name = '0111_erased_scope';
             DELETE FROM ops.migration WHERE name = '0111_erased_scope'"
        } else {
            "INSERT INTO ops.migration SELECT * FROM kept"
        };
        on.db.batch_execute(schema).await.unwrap();
        let database = on.restored(&format!("tsnofiles_{older}")).await;
        let waiting: Vec<String> = common::connect(&database)
            .await
            .unwrap()
            .query("SELECT scope FROM ops.blob_delete WHERE sha256 = ''", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(waiting, want, "older: {older}");
    }
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// The offsets of the records of a partition under `key`, in order.
async fn offsets(db: &tokio_postgres::Client, partition: u64, key: &str) -> Vec<u64> {
    let records = scatter_log_postgres::log::read_by_key(db, partition, key)
        .await
        .unwrap();
    records.iter().map(|(offset, _)| *offset).collect()
}

/// Loses records of a partition, as a damaged table does.
async fn lose(db: &tokio_postgres::Client, partition: u64, offsets: &[u64]) {
    let offsets: Vec<String> = offsets.iter().map(u64::to_string).collect();
    db.batch_execute(&format!(
        "ALTER TABLE log.record DISABLE TRIGGER append_only_delete;
         DELETE FROM log.record WHERE partition = {} AND \"offset\" IN ({});
         ALTER TABLE log.record ENABLE TRIGGER append_only_delete",
        scatter_log_postgres::ids::partition_to_db(partition),
        if offsets.is_empty() {
            "NULL".into()
        } else {
            offsets.join(", ")
        }
    ))
    .await
    .unwrap();
}

/// Every row of `private` and of `ops`, less how far each reader of the log has come, and
/// each tenant's partitions with how many records they have.
async fn everything(db: &tokio_postgres::Client) -> Vec<String> {
    let tables = db
        .query(
            "SELECT format('%I.%I', table_schema, table_name) FROM information_schema.tables
              WHERE table_type = 'BASE TABLE' AND table_schema IN ('private', 'ops')
                AND table_name <> 'projection_state' ORDER BY 1",
            &[],
        )
        .await
        .unwrap();
    let mut found = Vec::new();
    for table in &tables {
        let table: String = table.get(0);
        for row in db
            .query(&format!("SELECT x::text FROM {table} x ORDER BY 1"), &[])
            .await
            .unwrap()
        {
            found.push(format!("{table} {}", row.get::<_, String>(0)));
        }
    }
    for row in db
        .query(
            "SELECT format('%s %s %s', tenant, name, next_offset) FROM log.partition
              WHERE tenant IS NOT NULL ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
    {
        found.push(row.get(0));
    }
    found
}

/// What waits, as the provisioner says it: the tenant and why.
fn waits(done: &[(String, Outcome)]) -> Vec<(&str, &str)> {
    done.iter()
        .map(|(slug, outcome)| match outcome {
            Outcome::Waits(why) => (slug.as_str(), why.as_str()),
            other => panic!("{slug}: {other:?}"),
        })
        .collect()
}

impl Instance {
    /// Loses records of a partition, and rebuilds the views without them: what the rebuild
    /// says of the loss before it is accepted.
    async fn lost(&self, partition: u64, offsets: &[u64]) -> String {
        lose(&self.db, partition, offsets).await;
        self.rebuilt_without().await
    }

    async fn rebuilt_without(&self) -> String {
        let rebuild = async |accept_lost| {
            triplespace_cli::status::rebuild(triplespace_cli::status::Rebuild {
                database: self.database.clone(),
                accept_lost,
                wait_for_reads: 0,
            })
            .await
        };
        let refused = rebuild(false).await.expect_err("the log has lost records");
        rebuild(true).await.expect("rebuild --accept-lost");
        format!("{refused:#}")
    }

    /// Signs the heads of the log, as a running server does.
    async fn signed(&self) {
        log_bundle::checkpoint(&log_bundle::Checkpoint {
            database: self.database.clone(),
            key_file: self.key_file.clone(),
            tenant: None,
            take_over: false,
        })
        .await
        .expect("checkpoint");
    }

    /// Has the provisioner look three times, each of which finds the same to wait and leaves
    /// everything as it was: what it says each time.
    async fn left_alone(&self) -> Vec<(String, Outcome)> {
        let before = everything(&self.db).await;
        let said = format!("{:?}", waits(&self.provisioner.pass().await.unwrap()));
        for _ in 0..2 {
            let done = self.provisioner.pass().await.unwrap();
            assert_eq!(format!("{:?}", waits(&done)), said);
            assert_eq!(everything(&self.db).await, before);
        }
        self.provisioner.begin().await.unwrap();
        assert_eq!(everything(&self.db).await, before);
        self.provisioner.pass().await.unwrap()
    }
}

/// 08 §1.4, §6.6; 01 §8.3; 0111 §4, §10, A11: where the log has lost records of a wiki whose
/// partitions stand, whichever of them, the provisioner deletes nothing of it, writes nothing
/// of it, and carries out what else is asked for; and nobody is given its address.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_wiki_whose_registration_is_lost_is_left_alone() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let beta = format!("https://{BETA}");
    // The records of `beta`: made, deleted and erased, and made again.
    for first_lost in [3, 2, 1, 0] {
        let on = Instance::new("tslostwiki_test").await;
        let first = on.created("beta", &beta, None).await.entry.issuer;
        let erased = on.erase("beta").await;
        let second = on.created("beta", &beta, Some(&[erased])).await;
        let (second, config) = (second.entry.issuer, offsets(&on.db, 0, "tenant:beta").await);
        assert_eq!(config.len(), 4);
        let refused = on.lost(0, &config[first_lost..]).await;
        if [3, 0].contains(&first_lost) {
            // No record of a wiki that has the slug is left.
            let named = "The record that registers `beta` is gone";
            assert!(refused.contains(named), "{first_lost}: {refused}");
        }
        give_private_rows(&on.db, "beta", &[&format!("{second}:1")]).await;
        give_tenant_rows(&on.db, "beta").await;
        let had = (
            private_of(&on.db, &second).await,
            private_on(&on.db, "beta").await,
        );

        let done = on.left_alone().await;
        let said = waits(&done);
        assert!(!said.is_empty());
        for (slug, why) in &said {
            assert_eq!(*slug, "beta");
            assert!(why.contains("the log has lost"), "{first_lost}: {why}");
        }

        // What is asked for from now on is judged, and answered: a new use of the address,
        // whatever it declares, and what is asked of the wiki that the records misstate.
        on.signed().await;
        for (slug, host, new_use) in [
            ("beta", BETA, None),
            ("beta", BETA, Some(vec![erased])),
            ("other", BETA, None),
            ("beta", "other.example", None),
        ] {
            let a = Ask {
                new_use,
                ..ask(slug, host, None)
            };
            file(&on.database, &on.owner, &a, None).await.unwrap();
        }
        file_act(&on.database, &on.owner, act::UNDELETE, "beta", None).await;
        file_act(&on.database, &on.owner, act::DELETE, "beta", None).await;
        let gamma = ask("gamma", "gamma.example", None);
        file(&on.database, &on.owner, &gamma, None).await.unwrap();
        let done = on.provisioner.pass().await.unwrap();
        let (mut refused, mut made) = (Vec::new(), Vec::new());
        for (slug, outcome) in &done {
            match outcome {
                Outcome::Refused(_, why) => refused.push(why),
                Outcome::Created(_) => made.push(slug),
                Outcome::Waits(_) => {}
                other => panic!("{first_lost}: {slug}: {other:?}"),
            }
        }
        assert_eq!(refused.len(), 6, "{first_lost}: {done:?}");
        assert_eq!(made, ["gamma"], "{first_lost}");
        let err = tenant::run(tenant::TenantCommand::Create(tenant::Create {
            database: on.database.clone(),
            key_file: on.key_file.clone(),
            tenant: "beta".into(),
            base: beta.clone(),
            name: None,
            adopt: None,
            owner: None,
            owner_name: "Owner".into(),
            owner_password_file: None,
            operator: None,
            auth_base: Some(format!("https://{AUTH}")),
            owner_login_of: None,
            new_use: true,
        }))
        .await
        .expect_err("the address is taken");
        assert!(format!("{err:#}").contains("beta"), "{err:#}");

        // Nor is a partition made for it, whose name would be the erased wiki's for good.
        on.add_source("beta").await.expect_err("nothing says it");

        // And where another wiki is erased, which has the provisioner look for what erased
        // wikis left.
        on.erase_beside("gamma").await;
        give_private_rows(&on.db, "alpha", &[&format!("{first}:1")]).await;
        on.provisioner.begin().await.unwrap();
        let now = (
            private_of(&on.db, &second).await,
            private_on(&on.db, "beta").await,
        );
        assert_eq!(now, had, "{first_lost}");
        let _ = std::fs::remove_dir_all(&on.dir);
    }
}

/// 08 §1.4, §6.6; 01 §8.3; 0111 §10, A11: a request is carried out once, also where the log
/// has lost the record that says so, or that it was refused; and a wiki whose deletion was
/// cancelled is not erased where the log has lost that. What the operator asks for instead is
/// done.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn what_became_of_a_request_is_not_guessed() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    // What was asked of `beta` after it was made, in order; the records lost of the instance
    // `config` and of its `log`, counted from the end; the status that the records left give
    // it; and how much waits.
    let (delete, undelete) = (act::DELETE, act::UNDELETE);
    for (acts, config, log, status, held) in [
        // The cancellation: its deletion is the newest left, and due.
        (&[delete, undelete][..], Some(1), None, "deleted", 2),
        // And the request for it.
        (&[delete, undelete], Some(1), Some(1), "deleted", 1),
        // The deletion, which was cancelled.
        (&[delete, undelete], Some(2), None, "active", 1),
        // The refusal of the second deletion, filed as the wiki was deleted already.
        (&[delete, delete, undelete], None, Some(1), "active", 1),
    ] {
        let on = Instance::new("tslostact_test").await;
        on.created("beta", &format!("https://{BETA}"), None).await;
        let issuer = common::issuer_of(&on.db, "beta").await.unwrap();
        give_private_rows(&on.db, "beta", &[&format!("{issuer}:1")]).await;
        give_tenant_rows(&on.db, "beta").await;
        let had = private_on(&on.db, "beta").await;
        for a in acts {
            file_act(&on.database, &on.owner, a, "beta", None).await;
        }
        let done = on.provisioner.pass().await.unwrap();
        assert_eq!(done.len(), acts.len(), "{done:?}");
        assert_eq!(on.projected("beta").await["status"], "active");

        let case = format!("{acts:?} {config:?} {log:?}");
        for (partition, back) in [(0, config), (instance_log(&on.db).await.unwrap(), log)] {
            let records = offsets(&on.db, partition, "tenant:beta").await;
            let back = back.map(|back: usize| records[records.len() - back]);
            lose(&on.db, partition, back.as_slice()).await;
        }
        on.rebuilt_without().await;
        assert_eq!(on.projected("beta").await["status"], status, "{case}");
        let done = on.left_alone().await;
        assert_eq!(waits(&done).len(), held, "{case}: {done:?}");

        // Asked for again, after the loss, it is done.
        on.signed().await;
        if status == "deleted" {
            file_act(&on.database, &on.owner, undelete, "beta", None).await;
            on.provisioner.pass().await.unwrap();
            assert_eq!(on.projected("beta").await["status"], "active", "{case}");
        }
        assert_eq!(private_on(&on.db, "beta").await, had, "{case}");
        on.erase_beside("beta").await;
        assert_eq!(private_on(&on.db, "beta").await, [], "{case}");
        let _ = std::fs::remove_dir_all(&on.dir);
    }
}

/// 08 §1.4, §6.6; 0111 §10, A11: what the log has lost stops what rests on it, and nothing
/// else: an erasure whose request is gone, and every request where nobody is known to hold the
/// right to file one.
#[tokio::test]
async fn what_lacks_its_record_waits_beside_the_rest() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let on = Instance::new("tslostrequest_test").await;
    on.created("beta", &format!("https://{BETA}"), None).await;
    let log = instance_log(&on.db).await.unwrap();
    // Deleted, and its erasure put off by a transaction that has the log open.
    let mut reader = common::connect(&on.database).await.unwrap();
    let read = reader.transaction().await.unwrap();
    read.execute("SELECT count(*) FROM log.record WHERE partition = 0", &[])
        .await
        .unwrap();
    file_act(&on.database, &on.owner, act::DELETE, "beta", None).await;
    on.provisioner.pass().await.unwrap();
    read.rollback().await.unwrap();
    assert_eq!(on.projected("beta").await["status"], "deleted");
    let asked = offsets(&on.db, log, "tenant:beta").await;
    on.lost(log, &asked[asked.len() - 1..]).await;
    on.signed().await;
    let gamma = ask("gamma", "gamma.example", None);
    file(&on.database, &on.owner, &gamma, None).await.unwrap();
    let done = on.provisioner.pass().await.unwrap();
    assert!(
        matches!(
            &done[..],
            [(made, Outcome::Created(_)), (beta, Outcome::Waits(why))]
                if made == "gamma" && beta == "beta" && why.contains("lost the request")
        ),
        "{done:?}"
    );
    file_act(&on.database, &on.owner, act::UNDELETE, "beta", None).await;
    on.provisioner.pass().await.unwrap();
    assert_eq!(on.projected("beta").await["status"], "active");

    // A partition of `beta` is gone whole, and another wiki is erased.
    let issuer = common::issuer_of(&on.db, "beta").await.unwrap();
    give_private_rows(&on.db, "beta", &[&format!("{issuer}:1")]).await;
    let accounts = scatter_log_postgres::registry::find(&on.db, Some("beta"), "accounts")
        .await
        .unwrap()
        .unwrap()
        .partition;
    let id = scatter_log_postgres::ids::partition_to_db(accounts);
    on.db
        .batch_execute(&format!(
            "UPDATE private.binding SET partition = {id} WHERE tenant = 'beta';
             DELETE FROM private.inbox;
             ALTER TABLE log.partition DISABLE TRIGGER USER;
             DROP TABLE log.record_{accounts:016x};
             DELETE FROM log.partition WHERE partition = {id};
             ALTER TABLE log.partition ENABLE TRIGGER USER"
        ))
        .await
        .unwrap();
    let had = (
        private_of(&on.db, &issuer).await,
        private_on(&on.db, "beta").await,
    );
    on.erase_beside("gamma").await;
    let now = (
        private_of(&on.db, &issuer).await,
        private_on(&on.db, "beta").await,
    );
    assert_eq!(now, had);

    // The record of an erasure, where no wiki has the address since: it is written again.
    on.erase_beside("beta").await;
    let erased = offsets(&on.db, 0, "tenant:beta").await;
    on.lost(0, &erased[erased.len() - 1..]).await;
    assert_eq!(on.projected("beta").await["status"], "deleted");
    let done = on.provisioner.pass().await.unwrap();
    assert!(matches!(&done[..], [(_, Outcome::Erased)]), "{done:?}");
    assert_eq!(on.projected("beta").await["status"], "erased");

    // The registration of the primary wiki, whose `owner` files the requests.
    let delta = ask("delta", "delta.example", None);
    file(&on.database, &on.owner, &delta, None).await.unwrap();
    let alpha = offsets(&on.db, 0, "tenant:alpha").await;
    on.lost(0, &alpha).await;
    let done = on.left_alone().await;
    assert!(
        matches!(&waits(&done)[..], [("delta", why)] if why.contains("primary")),
        "{done:?}"
    );
    let _ = std::fs::remove_dir_all(&on.dir);
}

/// 08 §6.6; 01 §8.3; 0111 §10, A11: so it is in an instance restored from a backup of what was
/// left, before the log is signed there and after: the wiki that has the address is not erased
/// for the one that had it before it.
#[tokio::test]
async fn a_restore_without_what_is_lost_erases_nobody() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let mut on = Instance::new("tslostfrom_test").await;
    let beta = format!("https://{BETA}");
    on.created("beta", &beta, None).await;
    let erased = on.erase("beta").await;
    let issuer = on
        .created("beta", &beta, Some(&[erased]))
        .await
        .entry
        .issuer;
    let config = offsets(&on.db, 0, "tenant:beta").await;
    lose(&on.db, 0, &config[2..]).await;
    let bundle = on.dir.join("bundle");
    log_bundle::export(&log_bundle::Export {
        database: on.database.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .expect_err("the log has lost records");
    let database = fresh_database("tslostto_test").await;
    restore::restore(&restore::Restore {
        database: database.clone(),
        bundle,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: true,
    })
    .await
    .expect("restore --accept-lost");
    on.db = common::connect(&database).await.unwrap();
    on.provisioner.database = as_role(&database, "ts_provision");
    on.provisioner.accounts_database = as_role(&database, "ts_accounts");
    on.database = database;
    give_private_rows(&on.db, "beta", &[&format!("{issuer}:1")]).await;
    give_tenant_rows(&on.db, "beta").await;
    let before = waits(&on.left_alone().await).len();
    log_bundle::checkpoint(&log_bundle::Checkpoint {
        database: on.database.clone(),
        key_file: on.key_file.clone(),
        tenant: None,
        take_over: true,
    })
    .await
    .expect("checkpoint --take-over");
    assert_eq!(waits(&on.left_alone().await).len(), before);
    let gamma = ask("gamma", "gamma.example", None);
    file(&on.database, &on.owner, &gamma, None).await.unwrap();
    let done = on.provisioner.pass().await.unwrap();
    assert!(
        matches!(done[before - 1].1, Outcome::Created(_)),
        "{done:?}"
    );
    let _ = std::fs::remove_dir_all(&on.dir);
}
