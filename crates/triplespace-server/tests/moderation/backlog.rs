//! What a store that composes inline, a command's or a job runner's, does beside a
//! composition: it composes what is behind before its units of work, in batches that each
//! commit, rather than all of it while it holds the partition; and it takes the right to
//! compose with the partition, before it locks a row that a composition may write
//! (03 §6.2; 0083 A9).

use triplespace_api_ingest::composition::catch_up;
use triplespace_api_ingest::jobs::{Runner, run_once};
use triplespace_api_ingest::rollback::{Rollback, Subject, rollback};

use super::moves::save;
use super::not_composed::partition;
use super::put_back::{latest, with_bob};
use super::*;

/// A page of 210 revisions, more than one batch of a composition.
const REVISIONS: usize = 210;

/// An export of one page with `revisions` revisions.
fn export(title: &str, revisions: usize) -> String {
    use std::fmt::Write as _;
    let mut out = format!(
        "<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\" version=\"0.11\" \
         xml:lang=\"en\"><siteinfo><sitename>S</sitename><dbname>s</dbname>\
         <base>https://s.example/wiki/Main</base><case>first-letter</case><namespaces>\
         <namespace key=\"0\" case=\"first-letter\"/><namespace key=\"4\" \
         case=\"first-letter\">Project</namespace></namespaces></siteinfo>\
         <page><title>Project:{title}</title><ns>4</ns><id>1</id>"
    );
    for n in 0..revisions {
        write!(
            out,
            "<revision><id>{}</id><timestamp>2020-01-01T00:{:02}:{:02}Z</timestamp><contributor>\
             <username>Src</username><id>1</id></contributor><model>wikitext</model>\
             <format>text/x-wiki</format><text xml:space=\"preserve\">{title}, {n}.</text></revision>",
            n + 1,
            n / 60,
            n % 60
        )
        .unwrap();
    }
    out + "</page></mediawiki>"
}

/// `triplespace import` of [`export`].
async fn import(database: &str, title: &str, revisions: usize) {
    let file = std::env::temp_dir().join(format!("tsbacklog-{}-{title}.xml", std::process::id()));
    std::fs::write(&file, export(title, revisions)).unwrap();
    triplespace_cli::import_pages::run(triplespace_cli::import_pages::Import {
        database: database.to_owned(),
        tenant: TENANT.into(),
        file: file.clone(),
        source: "enwiki".into(),
        issuer: None,
        subsidiary: None,
        census_only: false,
        skip_talk: true,
        wiki: triplespace_cli::common::WikiArgs::default(),
    })
    .await
    .expect("import");
    std::fs::remove_file(&file).unwrap();
}

/// Puts the tenant's `pages` back to where none of its records is composed, as they are
/// while its composition is stopped at the first; the number of them.
async fn leave_behind(db: &tokio_postgres::Client, app: &App) -> i64 {
    let pages = partition(db, "pages").await;
    let composed: Vec<String> = app
        .pipeline()
        .projections()
        .iter()
        .filter(|p| p.step().is_synchronous() && !p.in_lock())
        .map(|p| p.name().to_string())
        .collect();
    db.execute(
        "UPDATE ops.projection_state SET applied_offset = 0
         WHERE partition = $1 AND projection = ANY($2)",
        &[&pages, &composed],
    )
    .await
    .unwrap();
    db.execute("DELETE FROM view.activity WHERE partition = $1", &[&pages])
        .await
        .unwrap();
    db.query_one(
        "SELECT next_offset FROM log.partition WHERE partition = $1",
        &[&pages],
    )
    .await
    .unwrap()
    .get(0)
}

/// Of the rows of the first `behind` records of `pages`: how many there are, how many
/// transactions wrote them, and how many were written by one that appended to `pages`
/// itself, holding it while it did.
async fn composed_by(db: &tokio_postgres::Client, behind: i64) -> (i64, i64, i64) {
    let r = db
        .query_one(
            "SELECT count(*), count(DISTINCT a.xmin::text),
                    count(*) FILTER (WHERE a.xmin::text IN
                      (SELECT r.xmin::text FROM log.record r
                       WHERE r.partition = $1 AND r.\"offset\" >= $2))
             FROM view.activity a WHERE a.partition = $1 AND a.\"offset\" < $2",
            &[&partition(db, "pages").await, &behind],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2))
}

/// 03 §6.2 (0083 A9): what is behind when a command or a job starts is composed in
/// batches that each commit, by units of work that write nothing to the partition, so that
/// no other write to it waits for the backlog. The unit of work that then writes composes
/// none of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_and_a_job_compose_what_is_behind_before_they_hold_the_partition() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("backlog").await;
    let db = direct(&database).await;
    save(&mut alice, &token, "Project:Good", "Good.").await;
    save(&mut bob, &bobs, "Project:Good", "Bad.").await;
    import(&database, "Long", REVISIONS).await;

    let behind = leave_behind(&db, &app).await;
    assert!(behind > 200, "more than one batch: {behind}");
    // As after a composition that stopped and whose cause is gone: the server waits to try
    // it again, and the first write to the partition would not (0083 A11).
    db.execute(
        "INSERT INTO ops.composition_failure (partition, projection, \"offset\", error, next_attempt)
         VALUES ($1, 'activity', 0, 'it stopped', now() + interval '5 minutes')",
        &[&partition(&db, "pages").await],
    )
    .await
    .unwrap();
    // What is behind elsewhere is not a command's to wait for.
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    for tenant in [None, Some("another")] {
        catch_up(&store, &pipeline, tenant).await.unwrap();
        assert_eq!(composed_by(&db, behind).await.0, 0, "{tenant:?}");
    }
    import(&database, "Next", 1).await;
    let (rows, writers, holding) = composed_by(&db, behind).await;
    assert_eq!(rows, behind, "every record has its row");
    assert_eq!(holding, 0, "a unit of work that held the partition");
    assert!(writers > 1, "one unit of work composed them all");

    // A Nuke, whose one act in `pages` is a rollback, by the runner the server has: its
    // store composes inline.
    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "reason": "Spam", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let behind = leave_behind(&db, &app).await;
    let ran = run_once(
        &store,
        &pipeline,
        &Runner::new("runner test"),
        triplespace_cli::common::now,
    )
    .await
    .expect("the pass")
    .expect("a job waited");
    assert_eq!(ran.error, None);
    assert_eq!(
        latest(&mut anon, "Project:Good").await.as_deref(),
        Some("Good.")
    );
    let (rows, writers, holding) = composed_by(&db, behind).await;
    assert_eq!(rows, behind, "every record has its row");
    assert_eq!(
        holding, 1,
        "the row the rollback marks reverted, and no other"
    );
    assert!(writers > 2, "one unit of work composed them all");
}

/// 03 §6.2: a unit of work that composes inline takes the right to compose with the
/// partition, so a composition that holds the right and goes on to write the row of a
/// revision the unit of work reads is waited for, and the two do not lock each other out.
#[tokio::test(flavor = "multi_thread")]
async fn a_unit_of_work_that_composes_inline_waits_for_a_composition_before_it_reads() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut bob, bobs, mut anon) = with_bob("inlineorder").await;
    let db = direct(&database).await;
    let good = save(&mut alice, &token, "Project:Good", "Good.").await;
    save(&mut bob, &bobs, "Project:Good", "Bad.").await;
    let pages = partition(&db, "pages").await;
    let key = async |name: &str| -> String {
        db.query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .get(0)
    };
    let (by, from) = (key("Alice").await, [key("Bob").await]);
    let page = anon.api("action=query&titles=Project:Good").await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();

    let composing = direct(&database).await;
    composing.batch_execute("BEGIN").await.unwrap();
    composing
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext('composition'), hashtext($1))",
            &[&scatter_log_postgres::ids::partition_from_db(pages).to_string()],
        )
        .await
        .unwrap();
    let undo = tokio::spawn(async move {
        let asked = Rollback {
            tenant: TENANT,
            actor: &by,
            subject: Subject::Page(page),
            from: &from,
            attestation: None,
            summary: Some("Back"),
            names: None,
            tags: Vec::new(),
        };
        rollback(
            &store,
            &pipeline,
            &asked,
            scatter_providers::Registry::default_registry(),
            triplespace_cli::common::now(),
        )
        .await
    });
    let waits = async || -> bool {
        db.query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
            &[],
        )
        .await
        .unwrap()
        .get(0)
    };
    while !waits().await {
        assert!(!undo.is_finished(), "it waits for the composition");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    composing
        .execute(
            "UPDATE view.activity SET patrolled = patrolled WHERE partition = $1 AND revid = $2",
            &[&pages, &i64::try_from(good).unwrap()],
        )
        .await
        .expect("the composition writes the row the rollback goes back to");
    composing.batch_execute("COMMIT").await.unwrap();
    undo.await.unwrap().expect("the rollback");
    assert_eq!(
        latest(&mut anon, "Project:Good").await.as_deref(),
        Some("Good.")
    );
}
