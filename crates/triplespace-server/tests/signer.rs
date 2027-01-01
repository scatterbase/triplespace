//! The signing worker (01 §4.2; 0006 A74): the log's heads are signed as it grows, by the
//! cadence the instance sets and at once when a job ends, on the public API's role; a
//! process that outlived a rotation of the key signs nothing, and neither does a copy of
//! the database (0006 A75); a log that no longer extends what was signed is reported and
//! left; a verifier pairs the head a job names with the checkpoint that covers it; nothing but
//! the worker signs; and a server starts only with the instance's key. Needs
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use scatter_ingest::write::Attestation;
use scatter_integrity::checkpoint::{tenant_origin, verifier_for};
use scatter_integrity::proof::verify_consistency;
use scatter_log::cbor::Value;
use scatter_log_postgres::{checkpoints, log, merkle};
use tokio_postgres::{Client, Config, NoTls};
use triplespace_api_ingest::import::ImportRequest;
use triplespace_api_ingest::jobs;
use triplespace_cli::log_bundle::{self, Checkpoint, Export, Scope, Signed, Verify, VerifyLevel};
use triplespace_cli::signer::{RECORD, Signer, Standing, record, run_forever};
use triplespace_cli::{common, instance, key, settings};

const TENANT: &str = "wiki";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

fn skipped() -> bool {
    let skip = admin_config().is_none();
    if skip {
        eprintln!("skipping: TRIPLESPACE_TEST_DATABASE_URL is not set");
    }
    skip
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let name = &triplespace_db::scratch::name(&format!("tssigner_{name}"));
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

/// An instance with its key at `triplespace.key` in a directory of its own.
struct Instance {
    database: String,
    dir: PathBuf,
    key_file: PathBuf,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Instance {
    async fn new(name: &str) -> Self {
        let database = fresh_database(name).await;
        let dir = std::env::temp_dir().join(format!("tssigner-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pw = dir.join("owner.pw");
        std::fs::write(&pw, "owner-secret-1234\n").unwrap();
        let key_file = dir.join("triplespace.key");
        instance::run(instance::Create {
            database: database.clone(),
            key_file: key_file.clone(),
            tenant: TENANT.into(),
            base: "https://wiki.example".into(),
            name: None,
            farm_slug: "testfarm".into(),
            tenancy: "isolated".into(),
            farm_base: None,
            providers: vec![],
            adopt: None,
            owner: None,
            owner_name: "Owner".into(),
            owner_password_file: Some(pw),
        })
        .await
        .expect("instance create");
        Self {
            database,
            dir,
            key_file,
        }
    }

    /// A copy of this instance's database, made by Postgres, with the same key.
    async fn copied(&self, name: &str) -> Self {
        let copy = fresh_database(name).await;
        let of = |url: &str| url.rsplit_once('/').unwrap().1.to_string();
        let (from, to) = (of(&self.database), of(&copy));
        let (admin, connection) = admin_config().unwrap().connect(NoTls).await.unwrap();
        tokio::spawn(connection);
        for sql in [
            format!("DROP DATABASE {to}"),
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{from}'"
            ),
            format!("CREATE DATABASE {to} TEMPLATE {from}"),
        ] {
            admin.batch_execute(&sql).await.expect(&sql);
        }
        let dir = self.dir.with_extension(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("triplespace.key");
        std::fs::copy(&self.key_file, &key_file).unwrap();
        Self {
            database: copy,
            dir,
            key_file,
        }
    }

    async fn checkpoint(&self, take_over: bool) -> anyhow::Result<Signed> {
        log_bundle::checkpoint(&Checkpoint {
            database: self.database.clone(),
            key_file: self.key_file.clone(),
            tenant: None,
            take_over,
        })
        .await
    }

    async fn standing(&self) -> Standing {
        Standing::of(&self.client().await).await.unwrap()
    }

    /// How many checkpoints the instance holds, and how many [`RECORD`]s.
    async fn counts(&self) -> (i64, i64) {
        let row = self
            .client()
            .await
            .query_one(
                "SELECT (SELECT count(*) FROM log.checkpoint),
                        (SELECT count(*) FROM log.record WHERE partition = 0 AND key = $1)",
                &[&RECORD],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }

    async fn client(&self) -> Client {
        common::connect(&self.database).await.unwrap()
    }

    async fn signer(&self, key_file: &Path) -> Signer {
        let farm = common::farm_of(&self.client().await).await.unwrap();
        Signer::new(common::signing_key(key_file).unwrap(), &farm)
    }

    /// Sets a setting of the instance's, or for `Some` the tenant's: a record in the
    /// `config` partition of either, and for the tenant's its authority in the instance's
    /// `log`.
    async fn set(&self, tenant: Option<&str>, key: &str, value: &str) {
        settings::run(settings::Settings::Set(settings::Set {
            at: settings::Where {
                database: self.database.clone(),
                tenant: tenant.map(str::to_string),
                instance: tenant.is_none(),
                key_file: self.key_file.clone(),
            },
            key: key.into(),
            value: value.into(),
            default: false,
            lock: false,
            tenancy: false,
            summary: None,
        }))
        .await
        .expect("settings set");
    }

    /// Each partition's ID, how many records it has and how many are signed, by its tenant
    /// and name, the instance's under the empty tenant.
    async fn partitions(&self) -> BTreeMap<(String, String), (u64, u64, u64)> {
        let client = self.client().await;
        let mut out = BTreeMap::new();
        for r in scatter_log_postgres::registry::all(&client).await.unwrap() {
            let signed = scatter_log_postgres::signer::covered(&client, r.partition)
                .await
                .unwrap();
            let id = (r.tenant.unwrap_or_default(), r.name);
            out.insert(id, (r.partition, r.next_offset, signed));
        }
        out
    }

    /// The head of `local` that the finish record of the tenant's job `id` names: its size,
    /// and its root in hex.
    async fn named_head(&self, id: u64) -> (u64, String) {
        let log_partition = self.partitions().await[&(TENANT.to_string(), "log".to_string())].0;
        let records = log::read_by_key(&self.client().await, log_partition, &id.to_string())
            .await
            .unwrap();
        let heads: Vec<(String, u64, String)> = records
            .iter()
            .filter_map(|(_, record)| record.body().content().value().unwrap())
            .filter_map(|event| event.get("params")?.get("heads").cloned())
            .flat_map(|heads| match heads {
                Value::Array(heads) => heads,
                other => panic!("the heads of job {id}: {other:?}"),
            })
            .map(|head| {
                let text = |name| head.get(name).and_then(Value::as_text).unwrap().to_string();
                let size = head.get("size").and_then(Value::as_u64).unwrap();
                (text("graph"), size, text("root"))
            })
            .collect();
        let [(graph, size, root)] = heads.as_slice() else {
            panic!("job {id} names one head, of the partition it wrote: {heads:?}");
        };
        assert_eq!(graph, "local");
        (*size, root.clone())
    }

    /// The names of the `logged` partitions that hold records no checkpoint covers.
    async fn unsigned(&self) -> Vec<String> {
        self.partitions()
            .await
            .into_iter()
            .filter(|(_, (_, size, signed))| signed < size)
            .map(|((tenant, name), _)| format!("{tenant}/{name}"))
            .collect()
    }

    /// The problems `verify` finds in a backup of the instance.
    async fn problems(&self) -> Vec<String> {
        let out = self.dir.join("bundle");
        let _ = std::fs::remove_dir_all(&out);
        log_bundle::export(&Export {
            database: self.database.clone(),
            scope: Scope::Backup,
            tenant: None,
            out: out.clone(),
            without_private: true,
            blobs: None,
            blob_dir: None,
        })
        .await
        .unwrap();
        let reports = log_bundle::verify(&Verify {
            bundle: out,
            level: VerifyLevel::Bodies,
            records: false,
            keys: None,
            blobs: triplespace_cli::blobs::Depth::Presence,
            blob_dir: None,
        })
        .await
        .unwrap();
        reports
            .iter()
            .flat_map(|(p, r)| r.problems.iter().map(|e| format!("{}: {e:?}", p.origin)))
            .collect()
    }
}

/// The tenant's owner.
async fn owner(client: &Client) -> String {
    client
        .query_one(
            "SELECT actor_key FROM view.membership WHERE \"group\" = 'owner' LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// A batch of one new item, as a job of the tenant's owner.
async fn batch(i: &Instance, label: &str) -> scatter_ingest::BatchOutcome {
    let client = i.client().await;
    let farm = common::farm_of(&client).await.unwrap();
    let owner = owner(&client).await;
    let (store, pipeline) = common::store(&i.database, &farm).unwrap();
    let text = format!(
        r#"{{"job":{{"source":"test","graph":"local","atomic":true}}}}
{{"op":"create","ref":"$w1","entity":{{"type":"item","id":"$w1","labels":{{"en":{{"language":"en","value":"{label}"}}}},"claims":{{}}}}}}
"#
    );
    scatter_ingest::run_batch(
        &store,
        &pipeline,
        TENANT,
        Attestation::by(&owner),
        &text,
        &scatter_wikibase_changeset::ProviderOrder::default(),
        scatter_providers::Registry::default_registry(),
        common::now(),
    )
    .await
    .unwrap()
}

// 01 §4.2; 0006 A34, A74: a pass signs what is due by the instance's settings, holding no
// more than the public API's role may.
#[tokio::test]
async fn the_log_is_signed_as_it_grows() {
    if skipped() {
        return;
    }
    let i = Instance::new("cadence").await;
    let mut worker = i.signer(&i.key_file).await;
    let mut client = i.client().await;
    client.batch_execute("SET ROLE ts_server").await.unwrap();
    let none = BTreeSet::new();

    // An operator's act on the tenant, which gives both `log` partitions a first record: a
    // partition never signed is due at once.
    i.set(Some(TENANT), "challenge.bits", "18").await;
    let unsigned = i.unsigned().await;
    assert!(
        unsigned.contains(&"wiki/config".to_string()),
        "{unsigned:?}"
    );
    let (signed, problems) = worker.pass(&mut client, &none).await.unwrap();
    assert_eq!(signed.checkpoints, unsigned.len(), "{unsigned:?}");
    assert!(problems.is_empty(), "{problems:?}");
    assert!(i.unsigned().await.is_empty());

    // What is written within the interval waits for it, unless a job that wrote it ends.
    i.set(Some(TENANT), "challenge.bits", "17").await;
    let grown = i.unsigned().await;
    assert!(grown.contains(&"wiki/config".to_string()), "{grown:?}");
    let (signed, _) = worker.pass(&mut client, &none).await.unwrap();
    assert_eq!(signed, Signed::default(), "a minute has not passed");
    let config = i.partitions().await[&(TENANT.to_string(), "config".to_string())].0;
    // One it does not have, too: a tenant may be erased before it is signed.
    let asked = BTreeSet::from([config, 0xdead_beef]);
    let (signed, problems) = worker.pass(&mut client, &asked).await.unwrap();
    assert_eq!((signed.checkpoints, problems.len()), (1, 0));
    assert!(!i.unsigned().await.contains(&"wiki/config".to_string()));
    let (signed, problems) = worker.sign_all(&mut client, &[0xdead_beef]).await.unwrap();
    assert_eq!((signed, problems.len()), (Signed::default(), 0));

    // N, then T, as the instance sets them.
    i.set(None, "integrity.checkpoint_records", "1").await;
    worker.pass(&mut client, &none).await.unwrap();
    assert!(i.unsigned().await.is_empty(), "after one record");
    i.set(None, "integrity.checkpoint_records", "4096").await;
    let (signed, _) = worker.pass(&mut client, &none).await.unwrap();
    assert_eq!(signed, Signed::default());
    i.set(None, "integrity.checkpoint_interval", "PT0S").await;
    worker.pass(&mut client, &none).await.unwrap();
    assert!(i.unsigned().await.is_empty(), "after no time");

    assert_eq!(i.problems().await, Vec::<String>::new());
}

// 01 §4.2; 0006 A36, A74: the heads a job leaves are signed when it ends, not when their
// cadence comes, and a job's unit of work that rolls back asks for nothing.
#[tokio::test]
async fn the_end_of_a_job_is_signed_at_once() {
    if skipped() {
        return;
    }
    let i = Instance::new("jobs").await;
    // So that nothing here is signed by the cadence once it has its first checkpoint.
    i.set(None, "integrity.checkpoint_interval", "PT1H").await;
    let farm = common::farm_of(&i.client().await).await.unwrap();
    let running = tokio::spawn(run_forever(
        i.database.clone(),
        common::signing_key(&i.key_file).unwrap(),
        farm,
    ));
    let settled = async |what: &str| {
        for _ in 0..100 {
            if i.unsigned().await.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{what}: {:?} unsigned after 10 seconds", i.unsigned().await);
    };
    // The first batch gives every partition it writes a first checkpoint.
    batch(&i, "One").await;
    settled("the first batch").await;
    let before = i.partitions().await;
    batch(&i, "Two").await;
    settled("the second batch").await;
    let after = i.partitions().await;
    for name in ["local", "log"] {
        let of = (TENANT.to_string(), name.to_string());
        assert!(after[&of].2 > before[&of].2, "`{name}` was signed again");
    }
    // What no job wrote waits.
    i.set(Some(TENANT), "challenge.bits", "17").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(i.unsigned().await.contains(&"wiki/config".to_string()));
    running.abort();
    assert_eq!(i.problems().await, Vec::<String>::new());
}

// 01 §4.2; 0006 A36, A74: a verifier pairs the head a job's finish record names with the
// signature that covers it: by size where the partition had not grown by the time it was
// signed, and where it had, by a consistency proof from the head to the larger checkpoint.
#[tokio::test]
async fn a_head_a_job_names_pairs_with_its_checkpoint() {
    if skipped() {
        return;
    }
    let i = Instance::new("paired").await;
    let worker = i.signer(&i.key_file).await;
    let mut client = i.client().await;
    let local = i.partitions().await[&(TENANT.to_string(), "local".to_string())].0;
    let origin = tenant_origin("wiki.example", "local");
    let public = common::signing_key(&i.key_file).unwrap().verifying_key();
    let verifiers = [verifier_for(&origin, public.to_bytes()).unwrap()];

    // Signed before anything else is written: the checkpoint has the head's size and root.
    let one = batch(&i, "One").await.job_id;
    let (size, root) = i.named_head(one).await;
    let unsigned = checkpoints::of_size(&client, local, size).await.unwrap();
    assert!(unsigned.is_none(), "a job signs nothing");
    worker.sign_all(&mut client, &[local]).await.unwrap();
    let signed = checkpoints::of_size(&client, local, size).await.unwrap();
    let signed = signed.expect("a checkpoint of the head's size");
    signed.verify(&origin, &verifiers).unwrap();
    assert_eq!(scatter_log::hash::hex(&signed.checkpoint.root), root);

    // Signed after another job has written too: no checkpoint has the first one's size.
    let two = batch(&i, "Two").await.job_id;
    let three = batch(&i, "Three").await.job_id;
    worker.sign_all(&mut client, &[local]).await.unwrap();
    let (size, root) = i.named_head(two).await;
    let same = checkpoints::of_size(&client, local, size).await.unwrap();
    assert!(same.is_none(), "signed once, at the later size");
    let signed = checkpoints::covering(&client, local, size - 1)
        .await
        .unwrap()
        .expect("a checkpoint that covers the head");
    signed.verify(&origin, &verifiers).unwrap();
    let later = signed.checkpoint;
    assert_eq!(
        (later.size, scatter_log::hash::hex(&later.root)),
        i.named_head(three).await,
        "which is the head the last job names"
    );
    let named = merkle::root(&client, local, size).await.unwrap();
    assert_eq!(scatter_log::hash::hex(&named), root);
    let proof = merkle::consistency_proof(&client, local, size, later.size)
        .await
        .unwrap();
    verify_consistency(size, later.size, &named, &later.root, &proof).unwrap();
    let mut other = named;
    other[0] ^= 1;
    verify_consistency(size, later.size, &other, &later.root, &proof)
        .expect_err("another head does not pair with it");
}

/// A `triplespace-server` that runs until it is dropped.
struct Running(std::process::Child);

impl Running {
    fn start(i: &Instance, args: &[&str]) -> Self {
        Self(
            std::process::Command::new(env!("CARGO_BIN_EXE_triplespace-server"))
                .args(["--database", &i.database, "--listen", "127.0.0.1:0"])
                .arg("--key-file")
                .arg(&i.key_file)
                .args(args)
                .current_dir(&i.dir)
                .env_remove("TRIPLESPACE_ENV_FILE")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("the server runs"),
        )
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Queues an import of one page, as the tenant's owner, and returns its job ID.
async fn queue_import(i: &Instance) -> u64 {
    let client = i.client().await;
    let farm = common::farm_of(&client).await.unwrap();
    let (store, _) = common::store(&i.database, &farm).unwrap();
    let request = ImportRequest {
        source: "upload".into(),
        version: None,
        prefix: "source".into(),
        issuer: None,
        summary: None,
        tags: Vec::new(),
        skip_talk: true,
        wiki: triplespace_api_ingest::talk_import::WikiNames::default(),
    };
    let xml = r#"<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/" version="0.11" xml:lang="en">
<siteinfo><sitename>Source</sitename><dbname>source</dbname><base>https://source.example/wiki/Main_Page</base>
<generator>MediaWiki 1.43.0</generator><case>first-letter</case><namespaces>
<namespace key="0" case="first-letter" /><namespace key="4" case="first-letter">Project</namespace>
</namespaces></siteinfo>
<page><title>Project:Imported</title><ns>4</ns><id>1</id><revision><id>10001</id>
<timestamp>2024-01-01T00:00:00Z</timestamp><contributor><username>Writer</username><id>2</id></contributor>
<comment>made</comment><model>wikitext</model><format>text/x-wiki</format>
<text bytes="4" xml:space="preserve">Text</text></revision></page></mediawiki>
"#;
    let job = jobs::Submission {
        tenant: TENANT.into(),
        kind: jobs::Kind::Import,
        params: serde_json::to_value(&request).unwrap(),
        payload: Some(xml.into()),
        actor: owner(&client).await,
        authority: triplespace_api_ingest::authority::Authority::operators(),
    };
    jobs::submit(&store, &job).await.unwrap()
}

// 01 §4.2; 0006 A36, A74: whatever else writes the log signs none of it, though it holds
// the instance key: a batch, a command, and a server that runs jobs and no workers. All of
// it is due at once here, so the first server with workers signs it.
#[tokio::test]
async fn nothing_but_the_worker_signs() {
    if skipped() {
        return;
    }
    let i = Instance::new("others").await;
    i.set(None, "integrity.checkpoint_interval", "PT0S").await;
    i.checkpoint(false).await.unwrap();
    assert!(i.unsigned().await.is_empty());
    let (before, (checkpoints, _)) = (i.partitions().await, i.counts().await);

    batch(&i, "One").await;
    i.set(Some(TENANT), "challenge.bits", "17").await;
    let serving = Running::start(&i, &["--workers", "0", "--job-runners", "1"]);
    let job = i64::try_from(queue_import(&i).await).unwrap();
    let client = i.client().await;
    let mut status = None;
    for _ in 0..600 {
        status = client
            .query_opt(
                "SELECT status FROM view.job WHERE tenant = $1 AND job_id = $2",
                &[&TENANT, &job],
            )
            .await
            .unwrap()
            .map(|r| r.get::<_, String>(0));
        if status.as_deref() == Some("finished") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status.as_deref(), Some("finished"), "within a minute");
    // Longer than a worker takes to look again.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let after = i.partitions().await;
    for name in ["local", "log", "config", "pages"] {
        let of = (TENANT.to_string(), name.to_string());
        assert!(after[&of].1 > before[&of].1, "`{name}` was written");
        assert_eq!(after[&of].2, before[&of].2, "`{name}` was not signed");
    }
    assert_eq!(i.counts().await.0, checkpoints, "nor was any other");
    drop(serving);

    let _working = Running::start(&i, &["--workers", "1", "--job-runners", "0"]);
    for _ in 0..600 {
        if i.unsigned().await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{:?} unsigned after a minute", i.unsigned().await);
}

// 01 §4.3; 0006 A70, A74: a process still running with the key a rotation replaced signs
// nothing with it.
#[tokio::test]
async fn a_signer_that_outlived_a_rotation_signs_nothing() {
    if skipped() {
        return;
    }
    let i = Instance::new("rotated").await;
    let mut old = i.signer(&i.key_file).await;
    let new_key = i.dir.join("new.key");
    key::rotate(&key::Rotate {
        database: i.database.clone(),
        key_file: i.key_file.clone(),
        new_key_file: new_key.clone(),
    })
    .await
    .unwrap();
    let mut client = i.client().await;
    let none = BTreeSet::new();
    let unsigned = i.unsigned().await;
    let refused = old.pass(&mut client, &none).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("ts-instance-key-rotated"),
        "{refused:#}"
    );
    assert_eq!(i.unsigned().await, unsigned);
    let mut new = i.signer(&new_key).await;
    new.pass(&mut client, &none).await.unwrap();
    assert!(i.unsigned().await.is_empty());
    assert_eq!(i.problems().await, Vec::<String>::new());
}

// 01 §4.2; 0006 A74: a log that no longer extends its checkpoint is reported, once a
// minute, and the others are signed.
#[tokio::test]
async fn a_rewritten_log_is_left_and_the_rest_signed() {
    if skipped() {
        return;
    }
    let i = Instance::new("rewritten").await;
    let mut worker = i.signer(&i.key_file).await;
    let mut client = i.client().await;
    let none = BTreeSet::new();
    worker.pass(&mut client, &none).await.unwrap();
    let config = i.partitions().await[&(TENANT.to_string(), "config".to_string())].0;
    client
        .batch_execute(&format!(
            "ALTER TABLE log.merkle_node DISABLE TRIGGER append_only_update;
             UPDATE log.merkle_node SET hash = sha256(hash) WHERE partition = {} AND level > 0;
             ALTER TABLE log.merkle_node ENABLE TRIGGER append_only_update",
            scatter_log_postgres::ids::partition_to_db(config)
        ))
        .await
        .unwrap();
    i.set(Some(TENANT), "challenge.bits", "17").await;
    i.set(None, "integrity.checkpoint_interval", "PT0S").await;
    let (signed, problems) = worker.pass(&mut client, &none).await.unwrap();
    assert!(signed.checkpoints > 0);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("partition `config` of `wiki`")
            && problems[0].contains("does not extend its checkpoint"),
        "{problems:?}"
    );
    assert_eq!(i.unsigned().await, ["wiki/config"]);
    let again = worker.pass(&mut client, &none).await.unwrap();
    assert_eq!(again, (Signed::default(), vec![]), "not at every look");
    let refused = i.checkpoint(false).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("`config` of `wiki`"),
        "{refused:#}"
    );
}

// 01 §4.2; 0006 A75: a copy of the database has the key and every checkpoint, and would
// sign a second history under the same origins. It signs nothing, by the worker or by hand,
// until an operator says that the instance has moved there.
#[tokio::test]
async fn a_copy_signs_nothing_until_the_instance_moves_there() {
    if skipped() {
        return;
    }
    let i = Instance::new("original").await;
    i.checkpoint(false).await.unwrap();
    let copy = i.copied("copy").await;
    assert_eq!(i.standing().await, Standing::Here);
    assert_eq!(copy.standing().await, Standing::Elsewhere);

    // Both go on, each its own way.
    i.set(None, "integrity.checkpoint_interval", "PT0S").await;
    copy.set(None, "integrity.checkpoint_interval", "PT0S")
        .await;
    let held = copy.counts().await;
    let farm = common::farm_of(&copy.client().await).await.unwrap();
    let running = tokio::spawn(run_forever(
        copy.database.clone(),
        common::signing_key(&copy.key_file).unwrap(),
        farm,
    ));
    batch(&copy, "One").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    running.abort();
    let refused = copy.checkpoint(false).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("--take-over"),
        "{refused:#}"
    );
    assert_eq!(copy.counts().await, held, "nothing was signed or written");
    assert!(i.checkpoint(false).await.unwrap().checkpoints > 0);

    // The operator's word, given once.
    assert!(copy.checkpoint(true).await.unwrap().checkpoints > 0);
    assert_eq!(copy.standing().await, Standing::Here);
    assert!(copy.unsigned().await.is_empty());
    copy.checkpoint(true).await.unwrap();
    assert_eq!(copy.counts().await.1, held.1 + 1, "one record names it");
    assert_eq!(copy.problems().await, Vec::<String>::new());
    let named: i64 = copy
        .client()
        .await
        .query_one(
            "SELECT count(*) FROM view.registry WHERE tenant = '' AND kind = $1",
            &[&RECORD],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(named, 1, "and it is projected");
}

// 0006 A75: a server recovered from a backup or failed over is on another timeline, and an
// instance made before the record existed names no database. Neither signs until told to.
#[tokio::test]
async fn a_recovered_database_and_an_unnamed_one_are_taken_over() {
    if skipped() {
        return;
    }
    let i = Instance::new("timeline").await;
    let client = i.client().await;
    let farm = common::farm_of(&client).await.unwrap();
    let mut before = scatter_log_postgres::signer::place(&client)
        .await
        .unwrap()
        .expect("not a standby");
    let again = scatter_log_postgres::signer::place(&i.client().await)
        .await
        .unwrap();
    assert_eq!(Some(&before), again.as_ref(), "whichever connection asks");
    before.timeline += 1;
    let key = common::signing_key(&i.key_file).unwrap();
    let founding = triplespace_cli::tenant::instance_founding(&client)
        .await
        .unwrap();
    let draft = common::draft_attested(
        scatter_log::registry::PAYLOAD_CONFIG,
        RECORD,
        &record(&before),
        None,
        common::now(),
        triplespace_cli::tenant::provision(&key, &farm, &founding),
    )
    .unwrap();
    scatter_log_postgres::log::append(&client, 0, draft, &*common::rules())
        .await
        .unwrap();
    assert_eq!(i.standing().await, Standing::Elsewhere);
    i.checkpoint(false).await.unwrap_err();
    i.checkpoint(true).await.unwrap();
    assert_eq!(i.standing().await, Standing::Here);

    let old = Instance::new("unnamed").await;
    old.client()
        .await
        .batch_execute(
            "ALTER TABLE log.record DISABLE TRIGGER USER;
             UPDATE log.record SET key = 'before' WHERE partition = 0 AND key = 'signer';
             ALTER TABLE log.record ENABLE TRIGGER USER",
        )
        .await
        .unwrap();
    assert_eq!(old.standing().await, Standing::Unnamed);
    let mut worker = old.signer(&old.key_file).await;
    let refused = worker
        .pass(&mut old.client().await, &BTreeSet::new())
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("--take-over"),
        "{refused:#}"
    );
    old.checkpoint(true).await.unwrap();
    assert_eq!(old.standing().await, Standing::Here);
}

/// Runs `triplespace-server` in `mode` with the key at `key_file` until it ends or has
/// said `until`, and returns whether it ended by itself and what it said.
fn serve(i: &Instance, mode: &str, key_file: &Path, until: &str) -> (bool, String) {
    use std::io::BufRead;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_triplespace-server"))
        .args(["--database", &i.database, "--mode", mode])
        .args(["--listen", "127.0.0.1:0"])
        .arg("--key-file")
        .arg(key_file)
        .current_dir(&i.dir)
        .env_remove("TRIPLESPACE_ENV_FILE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the server runs");
    let mut said = String::new();
    let mut ended = true;
    for line in std::io::BufReader::new(child.stderr.take().unwrap()).lines() {
        said.push_str(&line.unwrap());
        said.push('\n');
        if said.contains(until) {
            ended = false;
            break;
        }
    }
    let _ = child.kill();
    let status = child.wait().unwrap();
    assert!(!ended || !status.success(), "{said}");
    (ended, said)
}

/// What a server says once it is listening.
const UP: &str = "triplespace-server 0";

// 01 §4.3; 0006 A75: a server is started with the instance's key or, in production, not at
// all; and one given a path with no key says so rather than making one.
#[tokio::test]
async fn a_server_starts_only_with_the_instances_key() {
    if skipped() {
        return;
    }
    let i = Instance::new("serve").await;
    let missing = i.dir.join("missing.key");
    for mode in ["production", "development"] {
        let (ended, said) = serve(&i, mode, &missing, UP);
        assert!(ended && said.contains("no key file at"), "{said}");
        assert!(!missing.exists(), "and none is made");
    }
    let other = i.dir.join("other.key");
    common::new_signing_key(&other).unwrap();
    let (ended, said) = serve(&i, "production", &other, UP);
    assert!(
        ended && said.contains("is not the instance's current key"),
        "{said}"
    );
    let (ended, said) = serve(&i, "development", &other, UP);
    assert!(!ended && said.contains("Nothing is signed"), "{said}");
    let (ended, said) = serve(&i, "production", &i.key_file, UP);
    assert!(!ended && !said.contains("key: warning"), "{said}");

    // A chain that two rotations fork names no current key: the wiki is still served.
    for name in ["one.key", "two.key"] {
        let path = i.dir.join(name);
        common::new_signing_key(&path).unwrap();
        name_key(&i, &path).await;
    }
    let (ended, said) = serve(&i, "production", &i.key_file, "signer: ");
    assert!(!ended && !said.contains("nothing is signed"), "{said}");
}

/// Appends to the instance `config` a `key:` record that names the key at `path`, signed by
/// the founding key, whatever the chain says.
async fn name_key(i: &Instance, path: &Path) {
    use scatter_integrity::attest::instance_attestation;
    use scatter_log::cbor::Value;
    let client = i.client().await;
    let founder = common::signing_key(&i.key_file).unwrap();
    let new = common::signing_key(path).unwrap();
    let farm = common::farm_of(&client).await.unwrap();
    let founding = triplespace_cli::tenant::instance_founding(&client)
        .await
        .unwrap();
    let entry = scatter_log::registry::KeyEntry::ed25519(new.verifying_key().to_bytes());
    let (content, comment) = (entry.to_value(), Value::text("rotation"));
    let attestation = instance_attestation(
        &founder,
        &farm.operator().to_string(),
        &founding,
        None,
        true,
        &content,
        &comment,
    )
    .unwrap();
    let draft = scatter_log::store::Draft {
        appended_at: common::now(),
        payload_type: scatter_log::registry::PAYLOAD_CONFIG.into(),
        key: Some(entry.key()),
        revid: None,
        logid: None,
        page_id: None,
        body: scatter_log::body::Body::core(&content, &comment, &attestation).unwrap(),
    };
    scatter_log_postgres::log::append(&client, 0, draft, &*common::rules())
        .await
        .unwrap();
}
