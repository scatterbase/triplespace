//! What the copies of a log say of its erasures (01 §8.2, §8.3; 0006 §9.2, §9.3, A80, A81;
//! 0103 §1). The bundle anyone may have of a tenant holds what each `erase` record erased
//! and not why, and `triplespace verify` accounts for every part that is gone, whatever has
//! become of the page, the thread or the entity since. Of a record from before the basis had
//! a part it holds neither, and `verify` counts what such a record may have erased. The
//! operator's own backup holds both forms whole, and an instance comes back from it.

use std::path::{Path, PathBuf};

use scatter_log::body::{COMMENT, CONTENT};
use scatter_log::store::{LogStore as _, Slot};
use triplespace_cli::log_bundle;
use triplespace_projections::erasure::{Erase, Targets};

use super::erasure::{a_thread, drain, partition_named, record_of};
use super::erasure_basis::{
    AUTHORITY, ERASE, Form, Old, PUBLIC, REASON, a_setting, asked, erased_as_before, erased_by,
    erased_by_takedown, erasing, under,
};
use super::marker::{LOADED, loaded_source, png, upload};
use super::moves::save;
use super::waits::page_id;
use super::who_reads::signed;
use super::*;

/// One erasure: what it is of, where its `erase` record is and which form that has.
#[derive(Debug, Clone, Copy)]
struct Erasure {
    what: &'static str,
    at: (u64, u64),
    form: Form,
    /// Whether what it is of is confidential: its records and the erasure's are then their
    /// leaves alone to anyone outside.
    confidential: bool,
}

impl Erasure {
    fn of(what: &'static str, form: Form, at: (u64, u64)) -> Self {
        Self {
            what,
            at,
            form,
            confidential: false,
        }
    }
}

/// Deletes what `which` names: a page or a thread by `pageid=`, an entity by `title=`.
async fn delete(alice: &mut Client, token: &str, which: &str) {
    let r = alice
        .api_post(&format!("action=delete&{which}&token={}", enc(token)))
        .await;
    assert!(r["delete"]["logid"].is_u64(), "{r}");
}

/// Keeps a page or a thread to its owners.
pub(super) async fn close(alice: &mut Client, token: &str, title: &str) {
    let r = alice
        .api_post(&format!(
            "action=protect&title={}&protections=read%3Downer&expiry=infinite&token={}",
            enc(title),
            enc(token)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
}

/// The title of a page or a thread.
pub(super) async fn title_of(alice: &mut Client, page: u64) -> String {
    let r = alice
        .api(&format!("action=query&prop=info&pageids={page}"))
        .await;
    let title = r["query"]["pages"][0]["title"].as_str();
    title.unwrap_or_else(|| panic!("{r}")).to_string()
}

/// A page of two revisions, which every case here erases one or both of: its ID and where
/// the two are.
async fn page(alice: &mut Client, token: &str, title: &str) -> (u64, [(u64, u64); 2]) {
    let mut at = [(0, 0); 2];
    for (n, at) in at.iter_mut().enumerate() {
        let revid = save(alice, token, title, &format!("{title}, text {n}.")).await;
        *at = record_of(alice, revid).await;
    }
    (page_id(alice, title).await, at)
}

/// Every part of a page's record, and of an entity's change set.
const PAGE_WHOLE: [&str; 4] = ["content", "text", "comment", "attestation"];
const ENTITY_WHOLE: [&str; 3] = ["content", "comment", "attestation"];

/// What the log says an erasure took: each target's offset, with its erased parts.
async fn targets_of(db: &tokio_postgres::Client, e: &Erasure) -> Vec<(u64, Vec<usize>)> {
    let (partition, at) = e.at;
    let slot = scatter_log_postgres::log::read(db, partition, at)
        .await
        .unwrap();
    let record = slot.record().expect("the erase record");
    assert_eq!(
        record.body().parts().len(),
        3 + usize::from(e.form == Form::Now)
    );
    let targets = match Erase::read(record).unwrap().expect("its content").targets {
        Targets::Offsets(offsets) => offsets,
        Targets::Key(key) => under(db, partition, &key)
            .await
            .into_iter()
            .filter(|o| *o < at)
            .collect(),
    };
    let mut out = Vec::new();
    for offset in targets {
        let slot = scatter_log_postgres::log::read(db, partition, offset)
            .await
            .unwrap();
        let gone = erased_in(&slot);
        assert!(!gone.is_empty(), "{}: nothing of {offset} went", e.what);
        out.push((offset, gone));
    }
    assert!(!out.is_empty(), "{}: it names nothing", e.what);
    out
}

/// The parts of a record that are not there.
fn erased_in(slot: &Slot) -> Vec<usize> {
    let record = slot.record().expect("a record");
    let parts = record.body().parts().iter().enumerate();
    parts
        .filter(|(_, p)| p.is_erased())
        .map(|(i, _)| i)
        .collect()
}

/// A bundle of the instance, or of its tenant for an export.
pub(super) async fn bundle(database: &str, scope: log_bundle::Scope, out: PathBuf) -> PathBuf {
    let tenant = (scope == log_bundle::Scope::Export).then(|| TENANT.to_string());
    log_bundle::export(&log_bundle::Export {
        database: database.to_string(),
        scope,
        tenant,
        out: out.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{scope:?}: {e:#}"));
    out
}

/// What `triplespace verify` counts in a bundle, over its partitions, having found nothing
/// wrong.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Counted {
    pub(super) erased: u64,
    pub(super) withheld: u64,
    pub(super) opaque: u64,
    pub(super) unaccounted: u64,
}

pub(super) async fn verified(bundle: &Path) -> Counted {
    counted(bundle, None).await
}

/// The same of one partition.
async fn verified_in(bundle: &Path, name: &str) -> Counted {
    counted(bundle, Some(name)).await
}

async fn counted(bundle: &Path, name: Option<&str>) -> Counted {
    let mut out = Counted::default();
    let check = || log_bundle::Verify {
        bundle: bundle.to_path_buf(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    };
    // Nor in what a backup holds beside the log, and what is erased or withheld is not
    // taken for lost (0006 A82).
    log_bundle::run_verify(check()).await.unwrap();
    for (p, r) in log_bundle::verify(&check()).await.unwrap() {
        assert!(r.is_clean(), "{}: {:?}", p.origin, r.problems);
        assert_eq!(r.unjudged, 0, "{}", p.origin);
        // An entity source's heads are not signed, only its full segments (01 §1.2).
        assert!(
            r.checkpoints > 0 || r.size == 0 || p.name.starts_with("source/"),
            "{}: nothing signed it",
            p.origin
        );
        if name.is_some_and(|name| name != p.name) {
            continue;
        }
        out.erased += r.erased;
        out.withheld += r.withheld;
        out.opaque += r.opaque;
        out.unaccounted += r.unaccounted;
    }
    out
}

/// Every file under `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The files under `dir` that hold `word`, by their paths in it.
pub(super) fn files_with(dir: &Path, word: &str) -> Vec<String> {
    let files = files(dir);
    assert!(files.len() > 3, "{}: {files:?}", dir.display());
    files
        .iter()
        .filter(|path| {
            std::fs::read(path)
                .unwrap()
                .windows(word.len())
                .any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
        })
        .map(|path| path.strip_prefix(dir).unwrap().display().to_string())
        .collect()
}

/// The directory of a bundle that holds a partition.
fn directory(partition: u64) -> String {
    format!("{partition:016x}/")
}

/// Fails unless the bundle anyone may have holds each of `erasures` as it should: the
/// record with its basis kept out and listed, and no other part of it; its targets with the
/// parts it took gone and not listed; and for a confidential page the leaves alone. The
/// authority is in no file, and the reason class in none but the settings', which name it
/// as one the tenant has.
async fn says_what_and_not_why(database: &str, erasures: &[Erasure], dir: &Path) {
    let db = direct(database).await;
    let opened = scatter_integrity::bundle::Bundle::open(dir).unwrap();
    for e in erasures {
        let (partition, at) = e.at;
        let what = format!("{}, {:?}", e.what, e.form);
        let listed = opened.withheld().get(&partition);
        let listed = |offset: u64| listed.and_then(|l| l.get(&offset));
        let read = async |offset: u64| opened.store().read(partition, offset).await.unwrap();
        let targets = targets_of(&db, e).await;
        if e.confidential {
            for offset in targets.iter().map(|(o, _)| *o).chain([at]) {
                assert_eq!(listed(offset), Some(&None), "{what}: {offset}");
                assert!(read(offset).await.record().is_none(), "{what}: {offset}");
            }
            continue;
        }
        let basis = e.form.basis();
        assert_eq!(listed(at), Some(&Some(vec![basis])), "{what}");
        let slot = read(at).await;
        assert_eq!(erased_in(&slot), [basis], "{what}");
        let record = slot.record().unwrap();
        assert_eq!(record.header().payload_type, ERASE, "{what}");
        let comment = record.body().part(COMMENT).unwrap().value().unwrap();
        assert_eq!(
            comment.as_ref().and_then(|c| c.as_text()),
            Some(PUBLIC),
            "{what}"
        );
        if e.form == Form::Now {
            let said = Erase::read(record).unwrap().expect("what it erased");
            assert!(said.reason.is_empty() && said.authority.is_empty());
        }
        for (offset, gone) in targets {
            let mut missing = erased_in(&read(offset).await);
            if let Some(kept_out) = listed(offset) {
                let kept_out = kept_out.as_ref().expect("a record, not its leaf");
                missing.retain(|part| !kept_out.contains(part));
            }
            assert_eq!(missing, gone, "{what}: the parts gone from {offset}");
        }
    }
    assert_eq!(files_with(dir, AUTHORITY), Vec::<String>::new());
    let config = directory(partition_named(&db, "config").await);
    let elsewhere: Vec<String> = files_with(dir, REASON)
        .into_iter()
        .filter(|f| !f.starts_with(&config))
        .collect();
    assert_eq!(elsewhere, Vec::<String>::new());
}

/// Fails unless the bundle of `local` in the tenant's dump, which anyone may fetch (17
/// §1.1), says no more than the tenant's own: the authority is in no file of it, and
/// `verify` counts in it what it counts of `local` there.
async fn a_dump_says_no_more(database: &str, dir: &Path, export: &Path) {
    let dumps = dir.join("dumps");
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.to_string(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: None,
    })
    .await
    .expect("a dump");
    assert_eq!(files_with(&dumps, AUTHORITY), Vec::<String>::new());
    let files = files(&dumps);
    let manifest = files
        .iter()
        .find(|f| f.ends_with("bundle.cbor"))
        .expect("the bundle of `local`");
    let bundle = manifest.parent().unwrap();
    let dumped = verified_in(bundle, "local").await;
    assert!(dumped.erased > 0);
    assert_eq!(dumped, verified_in(export, "local").await);
}

/// Fails unless a backup of the instance verifies with nothing withheld and holds why each
/// of `erasures` was made, and what is restored from it is the same instance: the same log
/// and views, the same basis in each record, and a public bundle that `verify` counts as
/// `public`.
async fn a_backup_holds_why(
    name: &str,
    database: &str,
    erasures: &[Erasure],
    dir: &Path,
    public: &Counted,
) {
    let backup = bundle(database, log_bundle::Scope::Backup, dir.join("backup")).await;
    let counted = verified(&backup).await;
    assert_eq!(
        (counted.withheld, counted.opaque, counted.unaccounted),
        (0, 0, 0)
    );
    assert!(counted.erased > 0);
    let held = files_with(&backup, AUTHORITY);
    let opened = scatter_integrity::bundle::Bundle::open(&backup).unwrap();
    assert!(opened.withheld().is_empty());
    let why = |record: &scatter_log::record::Record, what: &str| {
        let said = Erase::read(record).unwrap().expect("what it erased");
        assert_eq!(said.authority, AUTHORITY, "{what}");
        assert!([REASON, "legal"].contains(&said.reason.as_str()), "{what}");
    };
    for e in erasures {
        let (partition, at) = e.at;
        let slot = opened.store().read(partition, at).await.unwrap();
        why(slot.record().unwrap(), e.what);
        let directory = directory(partition);
        assert!(
            held.iter().any(|f| f.starts_with(&directory)),
            "{}: nothing says why in its partition, of {held:?}",
            e.what
        );
    }

    let restored = fresh_database(&format!("{name}_restored")).await;
    triplespace_cli::restore::restore(&triplespace_cli::restore::Restore {
        database: restored.clone(),
        bundle: backup,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .expect("the restore");
    drain(&restored).await;
    let log = async |database: &str| -> Vec<(i64, i64, Vec<u8>, i16)> {
        direct(database)
            .await
            .query(
                "SELECT partition, \"offset\", leaf, erased FROM log.record ORDER BY 1, 2",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    };
    assert!(log(database).await == log(&restored).await, "the same log");
    common::alike(
        &common::views(database, TENANT).await,
        &common::views(&restored, TENANT).await,
    );
    let db = direct(&restored).await;
    for e in erasures {
        let slot = scatter_log_postgres::log::read(&db, e.at.0, e.at.1)
            .await
            .unwrap();
        why(slot.record().unwrap(), e.what);
    }
    let again = bundle(&restored, log_bundle::Scope::Export, dir.join("again")).await;
    assert_eq!(&verified(&again).await, public, "of the restored instance");
    says_what_and_not_why(&restored, erasures, &again).await;
}

/// A directory of this test's own.
pub(super) fn directory_of(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 01 §8.3; 0006 §9.2, §9.3 (A80, A81); 09 §6.6: a tenant that has erased in each of the
/// ways there are, and whose pages, threads and entities have since gone as they do: erased
/// whole, or erased in part and then deleted, or deleted first, or kept to a group. The
/// bundle anyone may have of it verifies with every part accounted for, since each `erase`
/// record still names what it took, and says of none why. The operator's backup says why of
/// each, and an instance restored from it is the same and is exported the same.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_export_accounts_for_every_erasure() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = erasing("erasecopies").await;
    let dir = directory_of("erasecopies");
    app.set_blobs(scatter_blob::BlobStore::filesystem(dir.join("blobs")).unwrap());
    let db = direct(&database).await;
    loaded_source(&database).await;
    drain(&database).await;
    let pages = partition_named(&db, "pages").await;
    let local = partition_named(&db, "local").await;
    let comments = || asked(&token, Some(json!(["comment"])));
    let mut erasures = Vec::new();
    let mut made = |what, at| erasures.push(Erasure::of(what, Form::Now, at));

    // A page erased whole.
    let (whole, _) = page(&mut alice, &token, "Project:Whole").await;
    let path = format!("/page/{whole}/erase");
    let at = erased_by(&mut alice, pages, &path, asked(&token, None)).await;
    made("a page", at);

    // A thread erased whole, and one that keeps its place without its texts and is deleted.
    let (thread, ..) = a_thread(&mut alice, &token).await;
    let path = format!("/page/{thread}/erase");
    let every = asked(&token, Some(json!(PAGE_WHOLE)));
    let at = erased_by(&mut alice, pages, &path, every).await;
    made("a thread", at);
    let (thread, ..) = a_thread(&mut alice, &token).await;
    let path = format!("/page/{thread}/erase");
    let at = erased_by(&mut alice, pages, &path, asked(&token, None)).await;
    delete(&mut alice, &token, &format!("pageid={thread}")).await;
    made("a thread's posts, and the thread deleted", at);

    // A file's page erased whole, its two versions with it, which only two reasons may.
    for fill in [31, 32] {
        let bytes = png(fill);
        let r = upload(
            &mut alice,
            &token,
            "Copied.png",
            "a version",
            "A file.",
            &bytes,
        )
        .await;
        assert_eq!(r["upload"]["result"], "Success", "{r}");
    }
    let file = page_id(&mut alice, "File:Copied.png").await;
    let mut legal = asked(&token, None);
    legal["reason"] = json!("legal");
    let path = format!("/page/{file}/erase");
    let at = erased_by(&mut alice, pages, &path, legal).await;
    made("a file's page", at);

    // An entity erased whole, and one that was deleted before.
    for (what, label, deleted) in [
        ("an entity", "Copied item", false),
        ("a deleted entity", "Copied and deleted", true),
    ] {
        let id = item(&mut alice, label, &enc(&token)).await;
        if deleted {
            delete(&mut alice, &token, &format!("title=Item:{id}")).await;
        }
        let path = format!("/entity/{id}/erase");
        let at = erased_by(&mut alice, local, &path, asked(&token, None)).await;
        made(what, at);
    }

    // One revision by its offset, and a page's comments by subject; both pages then deleted.
    let (deleted, [first, _]) = page(&mut alice, &token, "Project:One revision").await;
    let path = format!("/record/{}/{}/erase", first.0, first.1);
    let at = erased_by(&mut alice, pages, &path, asked(&token, None)).await;
    delete(&mut alice, &token, &format!("pageid={deleted}")).await;
    made("a revision of a page that was then deleted", at);
    let (deleted, _) = page(&mut alice, &token, "Project:Comments").await;
    let path = format!("/page/{deleted}/erase");
    let at = erased_by(&mut alice, pages, &path, comments()).await;
    delete(&mut alice, &token, &format!("pageid={deleted}")).await;
    made("a page's comments, and the page deleted", at);

    // The same of a page that is restricted, as a moderator hides one, and not deleted.
    let (restricted, _) = page(&mut alice, &token, "Project:Restricted").await;
    let path = format!("/page/{restricted}/erase");
    let at = erased_by(&mut alice, pages, &path, comments()).await;
    made("a restricted page's comments", at);

    // Records of the two partitions whose erasures the feed does not list.
    let setting = a_setting(&mut alice, &db, &token).await;
    let path = format!("/record/{}/{}/erase", setting.0, setting.1);
    let content = asked(&token, Some(json!(["content"])));
    let at = erased_by(&mut alice, setting.0, &path, content).await;
    made("a setting", at);
    let source = partition_named(&db, "source/lb").await;
    erased_by_takedown(&mut alice, &token, LOADED).await;
    let takedown: i64 = db
        .query_one(
            "SELECT \"offset\" FROM log.record WHERE partition = $1 AND payload_type = $2",
            &[&scatter_log_postgres::ids::partition_to_db(source), &ERASE],
        )
        .await
        .unwrap()
        .get(0);
    made(
        "a source's item",
        (source, u64::try_from(takedown).unwrap()),
    );

    // A confidential page's comments, a confidential page whole, and a confidential thread.
    for (what, title, parts) in [
        ("a closed page's comments", "Project:Closed", comments()),
        ("a closed page", "Project:Closed whole", asked(&token, None)),
    ] {
        let (closed, _) = page(&mut alice, &token, title).await;
        close(&mut alice, &token, title).await;
        let path = format!("/page/{closed}/erase");
        let at = erased_by(&mut alice, pages, &path, parts).await;
        erasures.push(Erasure {
            confidential: true,
            ..Erasure::of(what, Form::Now, at)
        });
    }
    let (closed, ..) = a_thread(&mut alice, &token).await;
    let title = title_of(&mut alice, closed).await;
    close(&mut alice, &token, &title).await;
    let path = format!("/page/{closed}/erase");
    let every = asked(&token, Some(json!(PAGE_WHOLE)));
    let at = erased_by(&mut alice, pages, &path, every).await;
    erasures.push(Erasure {
        confidential: true,
        ..Erasure::of("a closed thread", Form::Now, at)
    });
    drain(&database).await;
    signed(&database).await;

    let target = format!("acl:page:{restricted}");
    common::write_acl(&db, TENANT, &target, "sysop", "moderation", None).await;
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("export")).await;
    let hidden = verified(&export).await;
    assert_eq!((hidden.opaque, hidden.unaccounted), (0, 0));
    let mut records = 0;
    for e in erasures.iter().filter(|e| !e.confidential) {
        records += targets_of(&db, e).await.len() as u64;
    }
    assert_eq!(hidden.erased, records, "each record it took a part of");
    says_what_and_not_why(&database, &erasures, &export).await;
    // The restriction is written past the log, as no record can write one yet, so it is not
    // in what is restored.
    common::remove_acl(&db, TENANT, &target).await;
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("open")).await;
    let public = verified(&export).await;
    assert_eq!(public.erased, hidden.erased);
    assert!(public.withheld < hidden.withheld);
    a_dump_says_no_more(&database, &dir, &export).await;

    a_backup_holds_why("erasecopies", &database, &erasures, &dir, &public).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §8.3; 0006 §9.2, §9.3 (A80, A81): the same of `erase` records from before the basis
/// had a part. Their content is kept out of the bundle with what they erased, so `verify`
/// cannot match those parts: it finds nothing wrong, and counts the records and the parts.
/// An erasure whose record it can read is matched as ever, though it stands among them. A
/// backup holds them whole.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_counts_what_an_older_erasure_took() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = erasing("erasecopiesold").await;
    let dir = directory_of("erasecopiesold");
    let db = direct(&database).await;
    let pages = partition_named(&db, "pages").await;
    let local = partition_named(&db, "local").await;
    let mut erasures = Vec::new();

    // By its offset first: that record's header names no page, so it may account for any
    // part before it, and each of the others only for its own page's.
    let (deleted, [first, _]) = page(&mut alice, &token, "Project:One revision").await;
    let old = Old {
        partition: pages,
        offsets: &[first.1],
        key: None,
        parts: &["text", "comment", "attestation"],
        page_id: None,
    };
    let at = erased_as_before(&database, &app, old).await;
    delete(&mut alice, &token, &format!("pageid={deleted}")).await;
    let what = "a revision of a page that was then deleted";
    erasures.push(Erasure::of(what, Form::Before, at));

    for (what, title, parts, deleted) in [
        ("a page", "Project:Whole", &PAGE_WHOLE[..], false),
        (
            "a page's comments, and the page deleted",
            "Project:Comments",
            &["comment"][..],
            true,
        ),
    ] {
        // One of each form, and the one written now in between is matched by what it says.
        for form in [Form::Before, Form::Now] {
            let title = format!("{title} {form:?}");
            let (id, at) = page(&mut alice, &token, &title).await;
            let at = if form == Form::Now {
                let path = format!("/page/{id}/erase");
                let parts = asked(&token, Some(json!(parts)));
                erased_by(&mut alice, pages, &path, parts).await
            } else {
                let old = Old {
                    partition: pages,
                    offsets: &at.map(|(_, offset)| offset),
                    key: None,
                    parts,
                    page_id: Some(id),
                };
                erased_as_before(&database, &app, old).await
            };
            if deleted {
                delete(&mut alice, &token, &format!("pageid={id}")).await;
            }
            erasures.push(Erasure::of(what, form, at));
        }
    }

    let id = item(&mut alice, "Copied item", &enc(&token)).await;
    let old = Old {
        partition: local,
        offsets: &under(&db, local, &id).await,
        key: Some(&id),
        parts: &ENTITY_WHOLE,
        page_id: None,
    };
    let at = erased_as_before(&database, &app, old).await;
    erasures.push(Erasure::of("an entity", Form::Before, at));
    drain(&database).await;
    signed(&database).await;

    let mut expected = Counted::default();
    for e in &erasures {
        let targets = targets_of(&db, e).await;
        expected.erased += targets.len() as u64;
        if e.form == Form::Before {
            expected.opaque += 1;
            expected.unaccounted += targets.iter().map(|(_, p)| p.len() as u64).sum::<u64>();
        }
    }
    assert_eq!(expected.opaque, 4);
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("export")).await;
    let public = verified(&export).await;
    assert_eq!(
        public,
        Counted {
            withheld: public.withheld,
            ..expected
        }
    );
    says_what_and_not_why(&database, &erasures, &export).await;
    a_dump_says_no_more(&database, &dir, &export).await;
    a_backup_holds_why("erasecopiesold", &database, &erasures, &dir, &public).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 01 §8.3; 0006 §9.3 (A81); 09 §6.3: an erasure whose record was itself hidden, its content
/// with it, says no more to anyone than one from before the basis had a part, and `verify`
/// counts what it may have erased in the same way. The erasures beside it are matched.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_counts_what_a_hidden_erasure_took() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = erasing("erasecopieshidden").await;
    let dir = directory_of("erasecopieshidden");
    let db = direct(&database).await;
    let pages = partition_named(&db, "pages").await;
    let mut at = Vec::new();
    for title in ["Project:Told", "Project:Hidden"] {
        let (id, _) = page(&mut alice, &token, title).await;
        let path = format!("/page/{id}/erase");
        at.push(erased_by(&mut alice, pages, &path, asked(&token, None)).await);
    }
    drain(&database).await;
    signed(&database).await;
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("told")).await;
    let told = verified(&export).await;
    assert_eq!(
        told,
        Counted {
            erased: 4,
            withheld: 2,
            ..Counted::default()
        }
    );

    let event: i64 = db
        .query_one(
            "SELECT logid FROM view.activity
              WHERE tenant = $1 AND partition = $2 AND \"offset\" = $3",
            &[
                &TENANT,
                &scatter_log_postgres::ids::partition_to_db(pages),
                &i64::try_from(at[1].1).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=logging&ids={event}&hide=content&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["revisiondelete"]["items"][0]["status"], "Success", "{r}");
    drain(&database).await;
    signed(&database).await;
    let export = bundle(&database, log_bundle::Scope::Export, dir.join("hidden")).await;
    assert_eq!(
        verified(&export).await,
        Counted {
            opaque: 1,
            unaccounted: 8,
            ..told
        },
        "two revisions of four parts"
    );
    let opened = scatter_integrity::bundle::Bundle::open(&export).unwrap();
    let listed = |at: (u64, u64)| opened.withheld()[&pages][&at.1].clone();
    assert_eq!(listed(at[0]), Some(vec![Form::Now.basis()]));
    assert_eq!(listed(at[1]), Some(vec![CONTENT, Form::Now.basis()]));
    assert_eq!(files_with(&export, AUTHORITY), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&dir);
}
