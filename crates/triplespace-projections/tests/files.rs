//! The file projection (0039 §20; 03 §4.9) against a real database named by
//! `TRIPLESPACE_TEST_DATABASE_URL`; vacuous without it. Upload records are appended to a
//! tenant's `pages` partition and projected; a `record` ACL hides one version and a page
//! ACL deletes the page; a rebuild reproduces the rows.

use std::sync::atomic::{AtomicU32, Ordering};

use ed25519_dalek::SigningKey;
use scatter_actors::issuer::IssuerRegistry;
use scatter_files::{Action, MediaType, PAYLOAD_UPLOAD, RevertTo, Upload};
use scatter_log::body::Body;
use scatter_log::cbor::Value;
use scatter_log::genesis::Genesis;
use scatter_log::header::CONFIG_PARTITION;
use scatter_log::registry::{
    Export, GraphRegistry, History, Integrity, KeyEntry, PAYLOAD_CONFIG, Scope,
};
use scatter_log::store::{Draft, LogStore};
use scatter_log::tree::Segments;
use scatter_log_postgres::{PartitionInfo, PgLog, log};
use scatter_projection::Pipeline;
use serde_json::json;
use tokio_postgres::{Client, Config, NoTls};
use triplespace_projections::queries::files as q;
use triplespace_projections::{Farm, PgBackend, milestone_pipeline};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const TENANT: &str = "librarybase";
const PAGES: u64 = 0x3001;
const TENANT_LOG: u64 = 0x3002;
const PAGE: u64 = 900;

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

async fn fresh() -> (Client, PgBackend) {
    let admin = admin_config().expect("checked by the caller");
    let name = format!(
        "tsfiles_test_{}_{}",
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
        client,
        PgBackend::new(pool).waits_for_reads(std::time::Duration::ZERO),
    )
}

fn pipeline() -> Pipeline<PgBackend> {
    milestone_pipeline(
        IssuerRegistry::default_registry().clone(),
        Farm {
            slug: "scatter".into(),
            code: "scatter".into(),
            base: "https://scatter.example".into(),
        },
    )
    .unwrap()
}

fn draft(
    payload_type: &str,
    key: &str,
    content: &serde_json::Value,
    page_id: Option<u64>,
    revid: Option<u64>,
) -> Draft {
    Draft {
        appended_at: 1_790_000_000_000_000 + u64::from(COUNTER.fetch_add(1, Ordering::Relaxed)),
        payload_type: payload_type.into(),
        key: Some(key.into()),
        revid,
        logid: None,
        page_id,
        body: Body::core(
            &Value::from_json(content),
            &Value::text("test upload"),
            &Value::map(vec![(Value::text("actor"), Value::text("local:1"))]),
        )
        .unwrap(),
    }
}

async fn seed(client: Client) -> PgLog<Client> {
    let key = SigningKey::from_bytes(&[23; 32]);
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
            draft(
                PAYLOAD_CONFIG,
                &format!("tenant:{TENANT}"),
                &json!({"kind": "tenant", "slug": TENANT, "base": "https://librarybase.org", "issuer": TENANT}),
                None,
                None,
            ),
        )
        .await
        .unwrap();
    let client = store.into_inner();
    scatter_log_postgres::sequences::create(&client, TENANT, &["item"])
        .await
        .unwrap();
    for (partition, name) in [(PAGES, "pages"), (TENANT_LOG, "log")] {
        log::create_partition(
            &client,
            partition,
            Segments::new(8).unwrap(),
            &PartitionInfo {
                tenant: Some(TENANT.to_owned()),
                name: name.into(),
                graph_iri: format!("https://scatter.example/graph/{name}"),
                history: History::Full,
                integrity: Integrity::Logged,
                export: Export::Public,
                hash: "sha-256".into(),
                origin: None,
            },
        )
        .await
        .unwrap();
    }
    // The file page: its `create`, which a first upload appends with the upload record.
    let mut store = PgLog::new(client);
    store
        .append(
            PAGES,
            draft(
                scatter_pages::PAYLOAD_PAGE,
                &PAGE.to_string(),
                &json!({"op": "create", "ns": 6, "title": "Logo.png", "model": "wikitext"}),
                Some(PAGE),
                Some(1),
            ),
        )
        .await
        .unwrap();
    store
}

fn upload(action: Action, byte: &str, size: u64) -> Upload {
    Upload {
        action,
        sha256: byte.repeat(32),
        sha1: byte.repeat(20),
        size,
        mime: "image/png".into(),
        media_type: MediaType::Bitmap,
        width: Some(64),
        height: Some(32),
        pages: None,
        duration: None,
        revert_to: None,
        source_time: None,
        source_actor: None,
    }
}

async fn append_upload(
    store: &mut PgLog<Client>,
    p: &Pipeline<PgBackend>,
    backend: &PgBackend,
    u: &Upload,
    revid: u64,
) {
    let d = draft(
        PAYLOAD_UPLOAD,
        &PAGE.to_string(),
        &u.to_json(),
        Some(PAGE),
        Some(revid),
    );
    store.append(PAGES, d).await.unwrap();
    p.catch_up(backend, store, PAGES, 2).await.unwrap();
}

async fn append_acl(
    store: &mut PgLog<Client>,
    p: &Pipeline<PgBackend>,
    backend: &PgBackend,
    target: &str,
    acl: serde_json::Value,
) {
    let d = draft(
        triplespace_projections::actors::payload::ACL,
        target,
        &acl,
        None,
        None,
    );
    store.append(TENANT_LOG, d).await.unwrap();
    p.catch_up(backend, store, TENANT_LOG, 2).await.unwrap();
}

async fn blob(client: &Client, byte: &str) -> (i32, i32, bool) {
    let b = q::blob(client, TENANT, &byte.repeat(32))
        .await
        .unwrap()
        .expect("the blob is counted");
    (b.refs, b.readable_refs, b.unreadable)
}

async fn snapshot(client: &Client) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT (v.*)::text FROM view.file_version v ORDER BY partition, \"offset\"",
        "SELECT (f.*)::text FROM view.file f ORDER BY tenant, page_id",
        "SELECT (scope, sha256, size, refs, readable_refs, state,
                 extract(epoch FROM unreadable_since))::text FROM view.blob ORDER BY scope, sha256",
    ] {
        for row in client.query(sql, &[]).await.unwrap() {
            out.push(row.get::<_, String>(0));
        }
    }
    out
}

// 0039 §20: `view.file`, `view.file_version` and `view.blob` from upload records; 0039 §2:
// the current version is the newest upload record, and a revert stores nothing; 0039 §9:
// deleted and hidden versions still count.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn uploads_project_to_versions_and_counts() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (client, backend) = fresh().await;
    let mut store = seed(client).await;
    let p = pipeline();
    let page = i64::try_from(PAGE).unwrap();

    // The first version.
    let first = upload(Action::Upload, "aa", 100);
    append_upload(&mut store, &p, &backend, &first, 2).await;
    let current = q::current(store.client(), TENANT, page)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.sha256.as_deref(), Some(first.sha256.as_str()));
    assert_eq!(current.action.as_deref(), Some("upload"));
    assert_eq!(
        (current.width, current.height, current.size),
        (Some(64), Some(32), Some(100))
    );
    assert_eq!(current.media_type.as_deref(), Some("BITMAP"));
    assert_eq!(blob(store.client(), "aa").await, (1, 1, false));
    let first_offset = current.offset;
    // The upload is the page's revision.
    let latest: (Option<i64>, Option<i64>) = {
        let r = store
            .client()
            .query_one(
                "SELECT latest_offset, latest_revid FROM view.page WHERE tenant = $1 AND page_id = $2",
                &[&TENANT, &page],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    assert_eq!(latest, (Some(first_offset), Some(2)));

    // A new version over it, then a revert to the first: the revert adds a reference to
    // the first version's bytes and stores nothing.
    append_upload(
        &mut store,
        &p,
        &backend,
        &upload(Action::Overwrite, "bb", 200),
        3,
    )
    .await;
    let mut back = upload(Action::Revert, "aa", 100);
    back.revert_to = Some(RevertTo {
        partition: "pages".into(),
        offset: u64::try_from(first_offset).unwrap(),
    });
    append_upload(&mut store, &p, &backend, &back, 4).await;
    let versions = q::versions(store.client(), TENANT, page).await.unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| v.action.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["revert", "overwrite", "upload"]
    );
    let current = q::current(store.client(), TENANT, page)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.revid, Some(4));
    assert_eq!(current.sha256.as_deref(), Some(first.sha256.as_str()));
    assert_eq!(blob(store.client(), "aa").await, (2, 2, false));
    assert_eq!(blob(store.client(), "bb").await, (1, 1, false));
    assert_eq!(
        q::by_sha256(store.client(), TENANT, &first.sha256)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        q::by_sha256(store.client(), "another", &first.sha256)
            .await
            .unwrap()
            .is_empty(),
        "duplicates name only the tenant's own files"
    );

    // Hiding the first version's content: it still counts, and is no longer readable.
    append_acl(
        &mut store,
        &p,
        &backend,
        &format!("acl:record:{PAGES}:{first_offset}"),
        json!({"target": format!("acl:record:{PAGES}:{first_offset}"),
               "restrictions": {"read": {"group": "sysop"}},
               "read_kind": "moderation", "parts": ["content"]}),
    )
    .await;
    let versions = q::versions(store.client(), TENANT, page).await.unwrap();
    assert_eq!(versions[2].visibility & 1, 1);
    assert_eq!(versions[0].visibility, 0);
    assert_eq!(blob(store.client(), "aa").await, (2, 1, false));
    // 0127 §2; 03 §10.5: hiding a version queues every tag an answer about it carries,
    // its bytes' and its file's with its record's and its page's. No route writes a
    // record's ACL on an upload record yet, so this is where that path is checked.
    let queued: Vec<String> = store
        .client()
        .query(
            "SELECT tag FROM ops.purge WHERE tenant = $1 AND reason = 'acl'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let version = triplespace_cache_control::Subject::FileVersion {
        tenant: TENANT.into(),
        page: PAGE,
        scope: triplespace_projections::files::scope_of(TENANT).into(),
        sha256: first.sha256.clone(),
        partition: PAGES,
        offset: u64::try_from(first_offset).unwrap(),
    };
    let carried: Vec<String> = version.tags().iter().map(ToString::to_string).collect();
    assert_eq!(carried.len(), 4, "{carried:?}");
    for tag in &carried {
        assert!(queued.contains(tag), "{tag} is not queued: {queued:?}");
    }

    // Deleting the page: every version counts and none is readable.
    append_acl(
        &mut store,
        &p,
        &backend,
        &format!("acl:page:{PAGE}"),
        json!({"target": format!("acl:page:{PAGE}"),
               "restrictions": {"read": {"group": "sysop"}}, "read_kind": "moderation"}),
    )
    .await;
    assert_eq!(blob(store.client(), "aa").await, (2, 0, true));
    assert_eq!(blob(store.client(), "bb").await, (1, 0, true));

    // A rebuild from the log reproduces the rows, `unreadable_since` included.
    let before = snapshot(store.client()).await;
    assert_eq!(before.len(), 3 + 1 + 2);
    p.rebuild(&backend, &store, &[CONFIG_PARTITION, PAGES, TENANT_LOG], 3)
        .await
        .unwrap();
    assert_eq!(snapshot(store.client()).await, before);
}
