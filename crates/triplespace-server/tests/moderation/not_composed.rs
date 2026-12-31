//! Acts asked for while a record is in the log and has no row in `view.activity` yet: a
//! row is written after the record's transaction has committed (03 §6.2; 0083 A9), a moment
//! later, or as much later as the composition of its partition stays stopped at a record
//! (0083 A11). A rollback asks who wrote what of the log too, so it neither undoes such an
//! edit unseen nor passes over it (09 §6.7; 0117 §1); a job's revert and an undeletion that
//! names revisions, which take their lists from the rows, have them written first.

use triplespace_api_ingest::rollback::{Rollback, RollbackError, Subject, goes_back_to, rollback};

use super::erasure::{drain, rebuilds_alike};
use super::moves::{moderated, move_page, save};
use super::put_back::{again, ask_revert, latest, reverted, roll_back, run_job, with_bob};
use super::*;

/// The composition of one of the tenant's partitions, stopped: every row of
/// `view.activity` for a record of it is refused until [`Stopped::go_on`].
struct Stopped {
    db: tokio_postgres::Client,
    graph: &'static str,
}

impl Stopped {
    async fn at(database: &str, graph: &'static str) -> Self {
        let db = direct(database).await;
        let partition = partition(&db, graph).await;
        db.batch_execute(&format!(
            "CREATE FUNCTION view.stopped_{graph}() RETURNS trigger LANGUAGE plpgsql AS
               $$ BEGIN RAISE EXCEPTION 'stopped by the test'; END $$;
             CREATE TRIGGER stopped_{graph} BEFORE INSERT ON view.activity
               FOR EACH ROW WHEN (NEW.partition = {partition})
               EXECUTE FUNCTION view.stopped_{graph}();"
        ))
        .await
        .unwrap();
        Self { db, graph }
    }

    /// Removes what stopped it. Nothing is composed by that.
    async fn go_on(self) {
        let graph = self.graph;
        self.db
            .batch_execute(&format!(
                "DROP TRIGGER stopped_{graph} ON view.activity; DROP FUNCTION view.stopped_{graph}();"
            ))
            .await
            .unwrap();
    }
}

/// A partition of the tenant's, as the database names it.
pub(super) async fn partition(db: &tokio_postgres::Client, graph: &str) -> i64 {
    db.query_one(
        "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
        &[&TENANT, &graph],
    )
    .await
    .unwrap()
    .get(0)
}

/// Composes what the tenant's `pages` and `local` partitions hold uncomposed.
async fn compose(database: &str, app: &App) {
    let db = direct(database).await;
    for graph in ["pages", "local"] {
        let p = scatter_log_postgres::ids::partition_from_db(partition(&db, graph).await);
        app.store().compose(p).await.unwrap();
    }
}

/// How many records the tenant's `pages` and `local` partitions hold.
pub(super) async fn records(db: &tokio_postgres::Client) -> i64 {
    db.query_one(
        "SELECT sum(next_offset)::bigint FROM log.partition
         WHERE tenant = $1 AND name IN ('pages', 'local')",
        &[&TENANT],
    )
    .await
    .unwrap()
    .get(0)
}

/// 0117 §1 (A8); 09 §6.7: a rollback is refused where someone else's edit, move or change
/// set is the latest in the log, though its row in the activity table is still to come.
/// The refusal names that revision and its author, and nothing is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_undoes_no_edit_that_is_not_composed() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("ncrefused").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    grant(&app, "Carol", "sysop").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;
    for title in ["Project:Edited", "Project:Left", "Project:Waited"] {
        save(&mut alice, &token, title, "Good.").await;
        save(&mut bob, &bobs, title, "Bad.").await;
    }
    let q = item(&mut alice, "Good", &enc(&token)).await;
    set_label(&mut bob, &bobs, &q, "Bad").await;

    let stopped = [
        Stopped::at(&database, "pages").await,
        Stopped::at(&database, "local").await,
    ];
    let edited = save(&mut carol, &carols, "Project:Edited", "Careful.").await;
    move_page(&mut carol, &carols, "Project:Left", "Project:Moved").await;
    // The move's answer has no revision ID, and no list of revisions has the move yet.
    let moved: i64 = db
        .query_one(
            "SELECT max(revid) FROM log.record WHERE partition = $1",
            &[&partition(&db, "pages").await],
        )
        .await
        .unwrap()
        .get(0);
    let moved = u64::try_from(moved).unwrap();
    set_label(&mut carol, &carols, &q, "Careful").await;
    let before = records(&db).await;
    let entity = format!("Item:{q}");
    let refused = async |alice: &mut Client, when: &str| {
        for (title, revid) in [
            ("Project:Edited", Some(edited)),
            ("Project:Moved", Some(moved)),
            (entity.as_str(), None),
        ] {
            let r = roll_back(alice, title).await;
            assert_eq!(r["error"]["code"], "alreadyrolled", "{when}, {title}: {r}");
            let said = r["error"]["info"].as_str().unwrap_or_default();
            assert!(said.contains("is by Carol"), "{when}, {title}: {r}");
            if revid.is_some() {
                assert_eq!(r["error"]["currentrevid"].as_u64(), revid, "{when}: {r}");
            }
        }
    };
    refused(&mut alice, "not composed").await;
    assert_eq!(records(&db).await, before, "nothing is written");
    for s in stopped {
        s.go_on().await;
    }
    compose(&database, &app).await;
    refused(&mut alice, "composed").await;
    assert_eq!(records(&db).await, before, "nothing is written");
    assert_eq!(
        latest(&mut anon, "Project:Edited").await.as_deref(),
        Some("Careful.")
    );
    let e = anon.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(e["entities"][&q]["labels"]["en"]["value"], "Careful", "{e}");

    // An edit that has committed and waits for its turn to be composed. The rollback does
    // not wait for that: it asks the log.
    let composing = direct(&database).await;
    composing.batch_execute("BEGIN").await.unwrap();
    composing
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext('composition'), hashtext($1))",
            &[
                &scatter_log_postgres::ids::partition_from_db(partition(&db, "pages").await)
                    .to_string(),
            ],
        )
        .await
        .unwrap();
    let mut editor = again(&carol);
    let edit =
        tokio::spawn(async move { save(&mut editor, &carols, "Project:Waited", "Careful.").await });
    while records(&db).await == before {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        roll_back(&mut alice, "Project:Waited"),
    )
    .await
    .expect("the refusal waits for no composition");
    assert_eq!(r["error"]["code"], "alreadyrolled", "{r}");
    assert!(!edit.is_finished(), "the edit waits to be composed");
    composing.batch_execute("COMMIT").await.unwrap();
    edit.await.unwrap();
    assert_eq!(records(&db).await, before + 1);
    assert_eq!(
        latest(&mut anon, "Project:Waited").await.as_deref(),
        Some("Careful.")
    );
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 0117 §1 (A8); 09 §6.7: a rollback goes back to the latest revision by another actor and
/// undoes every one since, wherever the rows of the activity table end: before the page's
/// first record, inside the run, or between it and what it goes back to. The summary names
/// the author restored to, and once composed the rows of the run are marked.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_goes_back_to_what_the_log_says() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("ncdone").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let first = save(&mut alice, &token, "Project:Run", "Good.").await;
    save(&mut bob, &bobs, "Project:Run", "Bad.").await;
    save(&mut alice, &token, "Project:Between", "Good.").await;
    save(&mut bob, &bobs, "Project:Between", "Bad.").await;
    let q = item(&mut alice, "Good", &enc(&token)).await;
    set_label(&mut bob, &bobs, &q, "Bad").await;

    let stopped = [
        Stopped::at(&database, "pages").await,
        Stopped::at(&database, "local").await,
    ];
    let new = save(&mut alice, &token, "Project:New", "Good.").await;
    save(&mut bob, &bobs, "Project:New", "Bad.").await;
    let new_top = save(&mut bob, &bobs, "Project:New", "Worse.").await;
    let run_top = save(&mut bob, &bobs, "Project:Run", "Worse.").await;
    let between = save(&mut carol, &carols, "Project:Between", "Careful.").await;
    let between_top = save(&mut bob, &bobs, "Project:Between", "Worse.").await;
    set_label(&mut carol, &carols, &q, "Careful").await;
    set_label(&mut bob, &bobs, &q, "Worse").await;

    for (title, top, last, author) in [
        ("Project:New", new_top, new, "Alice"),
        ("Project:Run", run_top, first, "Alice"),
        ("Project:Between", between_top, between, "Carol"),
    ] {
        let r = roll_back(&mut alice, title).await;
        let done = &r["rollback"];
        assert_eq!(done["old_revid"], top, "{title}: {r}");
        assert_eq!(done["last_revid"], last, "{title}: {r}");
        assert_eq!(done["records"], 1, "{title}: {r}");
        assert!(
            done["summary"]
                .as_str()
                .is_some_and(|s| s.ends_with(&format!("by [[User:{author}|{author}]]"))),
            "{title}: {r}"
        );
    }
    let r = roll_back(&mut alice, &format!("Item:{q}")).await;
    assert_eq!(r["rollback"]["records"], 1, "{r}");
    for s in stopped {
        s.go_on().await;
    }
    compose(&database, &app).await;

    for (title, text) in [
        ("Project:New", "Good."),
        ("Project:Run", "Good."),
        ("Project:Between", "Careful."),
    ] {
        assert_eq!(
            latest(&mut anon, title).await.as_deref(),
            Some(text),
            "{title}"
        );
    }
    let e = anon.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(e["entities"][&q]["labels"]["en"]["value"], "Careful", "{e}");
    let mut marked = std::collections::BTreeMap::new();
    for title in ["Project:New", "Project:Run", "Project:Between"] {
        let r = anon
            .api(&format!(
                "action=query&prop=revisions&titles={}&rvprop=ids|tags&rvlimit=20",
                enc(title)
            ))
            .await;
        let of = r["query"]["pages"][0]["revisions"].as_array().unwrap();
        let of = of.iter().filter(|r| {
            let tags = r["tags"].as_array();
            tags.is_some_and(|t| t.iter().any(|t| t == "mw-reverted"))
        });
        marked.insert(title, of.count());
    }
    assert_eq!(
        marked.into_iter().collect::<Vec<_>>(),
        [
            ("Project:Between", 1),
            ("Project:New", 2),
            ("Project:Run", 2)
        ]
    );
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 0117 §1 (A8); 09 §6.7: an uploaded version of a file is a record under its page's key
/// and no revision of the page's text: whoever uploaded it, it does not stand in the way of
/// a rollback of the text, and the file keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_is_not_in_a_rollbacks_way() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("ncupload").await;
    let files = std::env::temp_dir().join(format!("ts-ncupload-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&files);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&files).unwrap());
    let name = "Rolled back.png";
    let r = marker::upload(&mut alice, &token, name, "one", "Good.", &marker::png(91)).await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    save(&mut bob, &bobs, "File:Rolled back.png", "Bad.").await;
    let r = marker::upload(&mut alice, &token, name, "two", "", &marker::png(92)).await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let version = r["upload"]["imageinfo"]["sha256"].clone();

    let r = roll_back(&mut alice, "File:Rolled back.png").await;
    assert_eq!(r["rollback"]["records"], 1, "{r}");
    assert_eq!(
        latest(&mut anon, "File:Rolled back.png").await.as_deref(),
        Some("Good.")
    );
    let r = anon
        .api("action=query&prop=imageinfo&titles=File:Rolled+back.png&iiprop=sha256&iilimit=5")
        .await;
    let versions = r["query"]["pages"][0]["imageinfo"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{r}");
    assert_eq!(versions[0]["sha256"], version, "{r}");
    let _ = std::fs::remove_dir_all(&files);
}

/// 0117 §1 (A8); 09 §6.7: the summary, which the log keeps, says who wrote the revision
/// gone back to. It is written before the rollback, which is refused where another
/// revision has become the one since.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_whose_summary_names_another_author_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("ncnames").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;
    save(&mut alice, &token, "Project:Named", "Good.").await;
    save(&mut bob, &bobs, "Project:Named", "Bad.").await;
    let key = async |name: &str| -> String {
        db.query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .get(0)
    };
    let (by, from, author) = (key("Alice").await, [key("Bob").await], key("Carol").await);
    let page = anon.api("action=query&titles=Project:Named").await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let subject = Subject::Page(page);
    let registry = scatter_providers::Registry::default_registry();
    let undo = async |names| {
        let asked = Rollback {
            tenant: TENANT,
            actor: &by,
            subject: subject.clone(),
            from: &from,
            attestation: None,
            summary: Some("Back to the last by its author"),
            names,
            tags: Vec::new(),
        };
        let now = triplespace_cli::common::now();
        rollback(app.store(), app.pipeline(), &asked, registry, now).await
    };
    let names = goes_back_to(&db, TENANT, &subject, &from).await.unwrap();
    assert_eq!(names.as_ref().and_then(|r| r.actor.as_ref()), Some(&by));
    save(&mut carol, &carols, "Project:Named", "Careful.").await;
    save(&mut bob, &bobs, "Project:Named", "Worse.").await;
    let before = records(&db).await;
    let r = undo(names).await;
    assert!(matches!(r, Err(RollbackError::Conflict)), "{r:?}");
    assert_eq!(records(&db).await, before, "nothing is written");

    let names = goes_back_to(&db, TENANT, &subject, &from).await.unwrap();
    let r = undo(names).await.unwrap();
    assert_eq!(r.last_actor, Some(author));
    assert_eq!(
        latest(&mut anon, "Project:Named").await.as_deref(),
        Some("Careful.")
    );
}

/// 0104 §3 (A8 of 0117); 05 §3.3: a revert takes back every record its job wrote. One that
/// is not composed yet is composed first; where composition is stopped at a record, the
/// revert fails and says so, rather than take back the rest as if that were all.
#[tokio::test(flavor = "multi_thread")]
async fn a_revert_takes_back_what_was_not_composed() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("ncrevert").await;
    grant(&app, "Bob", "sysop").await;
    for title in ["Project:First", "Project:Second"] {
        save(&mut alice, &token, title, "Good.").await;
    }
    let mut sweep = async |title: &str| {
        let r = bob
            .api_post(&format!(
                "action=edit&title={title}&text=Swept.&batch=sweep&token={}",
                enc(&bobs)
            ))
            .await;
        r["batch"].as_u64().unwrap_or_else(|| panic!("{r}"))
    };
    sweep("Project:First").await;
    let stopped = Stopped::at(&database, "pages").await;
    let batch = sweep("Project:Second").await;

    ask_revert(&mut bob, &bobs, batch).await;
    let ran = triplespace_api_ingest::jobs::run_once(
        app.store(),
        app.pipeline(),
        &triplespace_api_ingest::jobs::Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited");
    assert!(
        ran.error
            .as_deref()
            .is_some_and(|e| e.contains("stopped by the test")),
        "{:?}",
        ran.error
    );
    assert_eq!(
        latest(&mut anon, "Project:First").await.as_deref(),
        Some("Swept.")
    );

    stopped.go_on().await;
    let revert = ask_revert(&mut bob, &bobs, batch).await;
    run_job(&app).await;
    assert_eq!(reverted(&mut bob, revert).await, (2, Vec::new()));
    for title in ["Project:First", "Project:Second"] {
        assert_eq!(
            latest(&mut anon, title).await.as_deref(),
            Some("Good."),
            "{title}"
        );
    }
}

/// 09 §4.3: an undeletion that names revisions keeps every other one back, one that is not
/// composed yet among them, and does not leave out an entity's latest unseen; where
/// composition is stopped, so that the list is not whole, it is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_undeletion_keeps_back_what_was_not_composed() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("ncundelete").await;
    grant(&app, "Alice", "sysop").await;
    let t = enc(&token);
    let good = save(&mut alice, &token, "Project:Kept", "Good.").await;
    let q = item(&mut alice, "Good", &t).await;
    let e = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    let first = e["entities"][&q]["lastrevid"].as_u64().unwrap();
    let stopped = [
        Stopped::at(&database, "pages").await,
        Stopped::at(&database, "local").await,
    ];
    let bad = save(&mut alice, &token, "Project:Kept", "Libel.").await;
    set_label(&mut alice, &token, &q, "Libel").await;
    let entity = format!("Item:{q}");
    for title in ["Project:Kept", entity.as_str()] {
        let r = alice
            .api_post(&format!("action=delete&title={title}&token={t}"))
            .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    let undelete = async |alice: &mut Client, title: &str, revid: u64| {
        alice
            .api_post(&format!(
                "action=undelete&title={title}&revisions={revid}&token={t}"
            ))
            .await
    };
    for (title, revid) in [("Project:Kept", good), (entity.as_str(), first)] {
        let r = undelete(&mut alice, title, revid).await;
        assert_eq!(r["error"]["code"], "internal_api_error", "{title}: {r}");
        assert!(r.to_string().contains("stopped by the test"), "{r}");
    }
    for s in stopped {
        s.go_on().await;
    }

    let r = undelete(&mut alice, "Project:Kept", good).await;
    assert_eq!(r["undelete"]["ts-kept"], json!([bad]), "{r}");
    assert_eq!(latest(&mut anon, "Project:Kept").await, None);
    let r = undelete(&mut alice, &entity, first).await;
    assert_eq!(r["error"]["code"], "cantundelete", "{r}");
    let e = anon.api(&format!("action=wbgetentities&ids={q}")).await;
    assert!(!e.to_string().contains("Libel"), "{e}");
}
