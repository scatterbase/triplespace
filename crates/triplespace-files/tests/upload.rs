//! The upload pipeline (0039 §5; 03 §8) against a real database named by
//! `TRIPLESPACE_TEST_DATABASE_URL` and a blob store in a temporary directory; vacuous
//! without the database.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use futures::stream;
use scatter_blob::{BlobStore, Key, Scope, Sha256};
use scatter_files::{Action, FileName, MediaType};
use tokio_postgres::{Client, Config, NoTls};
use triplespace_files::{Files, Limits, Target, UploadError, Warning, finish, warnings};

static COUNTER: AtomicU32 = AtomicU32::new(0);

const TENANT: &str = "librarybase";
const ACTOR: &str = "local:1";
const ALLOWED: [&str; 3] = ["png", "svg", "gif"];

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh() -> Option<Client> {
    let Some(admin) = admin_config() else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return None;
    };
    let connect = |config: Config| async move {
        let (client, connection) = config.connect(NoTls).await.expect("connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
    };
    let name = format!(
        "tsupload_test_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    connect(admin.clone())
        .await
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(&name);
    let mut config = admin;
    config.dbname(&name);
    let mut client = connect(config).await;
    triplespace_db::migrator()
        .apply(&mut client)
        .await
        .expect("migrate");
    Some(client)
}

fn limits() -> Limits<'static> {
    Limits {
        max_size: 4096,
        stash_ttl: Duration::from_hours(1),
        allowed: &ALLOWED,
    }
}

fn png(fill: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend_from_slice(&[0, 0, 0, 32, 0, 0, 0, 16, 8, 6, 0, 0, 0]);
    b.extend_from_slice(&[fill; 40]);
    b
}

fn body(bytes: &[u8]) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + use<> {
    // Two chunks, so that the hash is taken across a boundary.
    let (a, b) = bytes.split_at(bytes.len() / 2);
    stream::iter(vec![
        Ok(Bytes::copy_from_slice(a)),
        Ok(Bytes::copy_from_slice(b)),
    ])
}

async fn objects(blobs: &BlobStore, scope: &Scope) -> usize {
    use futures::StreamExt;
    blobs
        .list(&scatter_blob::Prefix::scope(scope))
        .collect::<Vec<_>>()
        .await
        .len()
}

async fn stash_rows(db: &Client) -> i64 {
    db.query_one("SELECT count(*) FROM ops.upload_stash", &[])
        .await
        .unwrap()
        .get(0)
}

// 0039 §5: the stash holds an upload that has no record yet; 0039 §3: bytes first, the
// copy to the content address skipped when an object is there.
#[tokio::test]
async fn an_upload_is_stashed_checked_and_published() {
    let Some(db) = fresh().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let files = Files::new(BlobStore::filesystem(dir.path()).unwrap());
    let scope = Scope::tenant(TENANT).unwrap();
    let now = SystemTime::now();
    let name = FileName::normalize("Logo.png").unwrap();
    let bytes = png(1);

    let entry = files
        .receive(&db, TENANT, ACTOR, &name, body(&bytes), &limits(), now)
        .await
        .unwrap();
    assert_eq!(entry.sha256, Sha256::of(&bytes).hex());
    assert_eq!(entry.size, bytes.len() as u64);
    assert_eq!(entry.mime, "image/png");
    assert_eq!(entry.key.rsplit('.').next(), Some("png"));
    assert_eq!(stash_rows(&db).await, 1);
    let stash = Key::stash(scope.clone(), &entry.key).unwrap();
    assert!(files.blobs().exists(&stash).await.unwrap());

    // The entry is its actor's alone, and lapses.
    assert_eq!(
        files
            .entry(&db, TENANT, ACTOR, &entry.key, now)
            .await
            .unwrap(),
        entry
    );
    for (tenant, actor, at) in [
        (TENANT, "local:2", now),
        ("another", ACTOR, now),
        (TENANT, ACTOR, now + Duration::from_secs(3601)),
    ] {
        let e = files.entry(&db, tenant, actor, &entry.key, at).await;
        assert!(
            matches!(e, Err(UploadError::NoSuchEntry(_))),
            "{tenant} {actor}"
        );
    }

    // Publishing moves the bytes to their address and answers with the record's content.
    let upload = files
        .publish(&entry, &name, Action::Upload, &limits())
        .await
        .unwrap();
    assert_eq!(upload.validate(), Ok(()));
    assert_eq!(upload.sha256, entry.sha256);
    assert_eq!(upload.media_type, MediaType::Bitmap);
    assert_eq!((upload.width, upload.height), (Some(32), Some(16)));
    let address = Key::sha256(scope.clone(), Sha256::of(&bytes));
    assert_eq!(files.blobs().get(&address).await.unwrap(), bytes);
    assert!(!files.blobs().exists(&stash).await.unwrap());
    // A repeat, as after a crash before the record was appended, answers the same.
    let again = files
        .publish(&entry, &name, Action::Upload, &limits())
        .await
        .unwrap();
    assert_eq!(again, upload);
    finish(&db, &entry.key).await.unwrap();
    assert_eq!(stash_rows(&db).await, 0);

    // The same bytes again: stashed, and published onto the object already there.
    let second = files
        .receive(&db, TENANT, ACTOR, &name, body(&bytes), &limits(), now)
        .await
        .unwrap();
    assert_ne!(second.key, entry.key);
    files
        .publish(&second, &name, Action::Overwrite, &limits())
        .await
        .unwrap();
    finish(&db, &second.key).await.unwrap();
    assert_eq!(objects(files.blobs(), &scope).await, 1);
}

// 0039 §5 checks 1 to 3: a refused file leaves nothing behind.
#[tokio::test]
async fn a_refused_file_leaves_nothing() {
    let Some(db) = fresh().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let files = Files::new(BlobStore::filesystem(dir.path()).unwrap());
    let scope = Scope::tenant(TENANT).unwrap();
    let now = SystemTime::now();
    let hostile = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let mut scripted = png(2);
    scripted[29..37].copy_from_slice(b"<script>");
    let cases: [(&str, Vec<u8>, &str); 6] = [
        ("Page.html", b"<html>".to_vec(), "filetype-banned"),
        ("Photo.jpg", png(2), "filetype-banned"),
        ("Logo.gif", png(2), "filetype-mime-mismatch"),
        ("Logo.png", scripted, "verification-error"),
        ("Logo.svg", hostile.to_vec(), "uploaded-script-svg"),
        ("Logo.png", vec![0; 5000], "file-too-large"),
    ];
    for (name, bytes, code) in cases {
        let name = FileName::normalize(name).unwrap();
        let e = files
            .receive(&db, TENANT, ACTOR, &name, body(&bytes), &limits(), now)
            .await
            .unwrap_err();
        assert_eq!(e.code(), code, "{name}");
    }
    let name = FileName::normalize("Logo.png").unwrap();
    let e = files
        .receive(&db, TENANT, ACTOR, &name, body(b""), &limits(), now)
        .await
        .unwrap_err();
    assert_eq!(e.code(), "empty-file");
    assert_eq!(stash_rows(&db).await, 0);
    assert_eq!(objects(files.blobs(), &scope).await, 0);

    // A file stashed under one name is checked again under the name it is published as.
    let entry = files
        .receive(&db, TENANT, ACTOR, &name, body(&png(3)), &limits(), now)
        .await
        .unwrap();
    let other = FileName::normalize("Logo.gif").unwrap();
    let e = files
        .publish(&entry, &other, Action::Upload, &limits())
        .await
        .unwrap_err();
    assert_eq!(e.code(), "filetype-mime-mismatch");
}

// 0039 §5: a stash entry expires (`files.stash_ttl`).
#[tokio::test]
async fn lapsed_entries_are_swept_and_an_entry_can_be_discarded() {
    let Some(db) = fresh().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let files = Files::new(BlobStore::filesystem(dir.path()).unwrap());
    let scope = Scope::tenant(TENANT).unwrap();
    let now = SystemTime::now();
    let name = FileName::normalize("Logo.png").unwrap();
    let old = files
        .receive(&db, TENANT, ACTOR, &name, body(&png(4)), &limits(), now)
        .await
        .unwrap();
    let later = now + Duration::from_mins(30);
    let new = files
        .receive(&db, TENANT, ACTOR, &name, body(&png(5)), &limits(), later)
        .await
        .unwrap();
    assert_eq!(files.sweep(&db, later).await.unwrap(), 0);
    assert_eq!(
        files
            .sweep(&db, now + Duration::from_hours(1))
            .await
            .unwrap(),
        1
    );
    assert!(
        files
            .entry(&db, TENANT, ACTOR, &old.key, now)
            .await
            .is_err()
    );
    assert_eq!(objects(files.blobs(), &scope).await, 1);

    let e = files.discard(&db, TENANT, "local:2", &new.key, later).await;
    assert!(matches!(e, Err(UploadError::NoSuchEntry(_))));
    files
        .discard(&db, TENANT, ACTOR, &new.key, later)
        .await
        .unwrap();
    assert_eq!(stash_rows(&db).await, 0);
    assert_eq!(objects(files.blobs(), &scope).await, 0);
}

// 0039 §5: the warnings that stop an upload until the uploader confirms.
#[tokio::test]
async fn warnings_name_what_the_uploader_must_confirm() {
    let Some(db) = fresh().await else { return };
    let (a, b, c) = ("aa".repeat(32), "bb".repeat(32), "cc".repeat(32));
    // Three file pages as the projections leave them: `Logo.png` holding `a`, `Old.png`,
    // deleted, holding `b`, and `Copy.png` holding `a` as well.
    db.batch_execute(&format!(
        "INSERT INTO view.page (tenant, page_id, ns, title, content_model, deleted) VALUES
           ('{TENANT}', 1, 6, 'Logo.png', 'wikitext', false),
           ('{TENANT}', 2, 6, 'Old.png', 'wikitext', true),
           ('{TENANT}', 3, 6, 'Copy.png', 'wikitext', false),
           ('another', 4, 6, 'Theirs.png', 'wikitext', false);
         INSERT INTO view.file_version (tenant, page_id, partition, \"offset\", sha256) VALUES
           ('{TENANT}', 1, 10, 1, '{a}'), ('{TENANT}', 2, 10, 2, '{b}'),
           ('{TENANT}', 3, 10, 3, '{a}'), ('another', 4, 11, 1, '{c}');
         INSERT INTO view.file (tenant, page_id, current_partition, current_offset, sha256) VALUES
           ('{TENANT}', 1, 10, 1, '{a}'), ('{TENANT}', 2, 10, 2, '{b}'),
           ('{TENANT}', 3, 10, 3, '{a}'), ('another', 4, 11, 1, '{c}');"
    ))
    .await
    .unwrap();
    let name = |n: &str| FileName::normalize(n).unwrap();
    let on = |page_id| Target {
        page_id,
        was_deleted: false,
    };
    let codes = |w: Vec<Warning>| w.iter().map(Warning::code).collect::<Vec<_>>();

    // A new title with new bytes raises nothing.
    let w = warnings(&db, TENANT, "New.png", &name("New.png"), on(None), &c).await;
    assert!(
        w.unwrap().is_empty(),
        "another tenant's file is no duplicate"
    );
    // A name that normalization changed.
    let w = warnings(
        &db,
        TENANT,
        "new file.png",
        &name("new file.png"),
        on(None),
        &c,
    )
    .await;
    assert_eq!(w.unwrap(), [Warning::BadFilename("New file.png".into())]);
    // Over an existing file: new bytes, then the same bytes.
    let w = warnings(&db, TENANT, "Logo.png", &name("Logo.png"), on(Some(1)), &c).await;
    assert_eq!(codes(w.unwrap()), ["exists"]);
    let w = warnings(&db, TENANT, "Logo.png", &name("Logo.png"), on(Some(1)), &a).await;
    assert_eq!(
        w.unwrap(),
        [
            Warning::NoChange,
            Warning::Duplicate(vec!["Copy.png".into()])
        ]
    );
    // Bytes another file holds, and bytes a deleted file held.
    let w = warnings(&db, TENANT, "New.png", &name("New.png"), on(None), &a).await;
    assert_eq!(
        w.unwrap(),
        [Warning::Duplicate(vec![
            "Copy.png".into(),
            "Logo.png".into()
        ])]
    );
    let w = warnings(&db, TENANT, "New.png", &name("New.png"), on(None), &b).await;
    assert_eq!(w.unwrap(), [Warning::DuplicateArchive("Old.png".into())]);
    // A title that was deleted.
    let gone = Target {
        page_id: None,
        was_deleted: true,
    };
    let w = warnings(&db, TENANT, "Old.png", &name("Old.png"), gone, &c).await;
    assert_eq!(codes(w.unwrap()), ["was-deleted"]);
}
