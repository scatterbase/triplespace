//! Revisions whose author is hidden on that revision (`action=revisiondelete` of the user,
//! by itself or as a suppression), and what a rollback and a Nuke make of them (09 §6.7;
//! 21 §4.1): such a revision is nobody's, so it ends a run and is no one's to undo, and
//! its author is named neither in the summary the log keeps nor in an error.

use triplespace_api_ingest::rollback::{Rollback, RollbackError, Subject, goes_back_to, rollback};

use super::erasure::{drain, rebuilds_alike};
use super::moves::save;
use super::not_composed::records;
use super::put_back::{latest, roll_back, run_job, with_bob};
use super::rebuild::{ask, with_site};
use super::waits::waiting;
use super::*;

/// Hides the author of a revision, as a suppression or not.
async fn hide_author(c: &mut Client, token: &str, revid: u64, suppress: bool) {
    let r = c
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={revid}&hide=user&suppress={}&token={}",
            if suppress { "yes" } else { "no" },
            enc(token)
        ))
        .await;
    assert_eq!(
        r["revisiondelete"]["items"][0]["userhidden"], true,
        "{revid}: {r}"
    );
}

/// The newest revision's comment, as `c` is shown it.
async fn comment(c: &mut Client, title: &str) -> String {
    let r = c
        .api(&format!(
            "action=query&prop=revisions&titles={title}&rvprop=comment&rvlimit=1"
        ))
        .await;
    r["query"]["pages"][0]["revisions"][0]["comment"]
        .as_str()
        .unwrap_or_else(|| panic!("{title}: {r}"))
        .to_string()
}

/// `action=rollback` of the edits of an account, by its name.
async fn roll_back_of(c: &mut Client, title: &str, user: &str) -> Value {
    let t = c.api("action=query&meta=tokens&type=rollback").await;
    let token = enc(t["query"]["tokens"]["rollbacktoken"].as_str().unwrap());
    c.api_post(&format!(
        "action=rollback&title={title}&user={user}&token={token}"
    ))
    .await
}

/// 09 §6.7; 0117 A8: whoever rolls back, a revision whose author is hidden ends a run. The
/// latest being one, there is nothing to roll back, and the answer is the same whomever the
/// request names; in the middle, or by the author gone back to, it is what is gone back to,
/// and the summary leaves the name out. The account itself is shown as ever elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_author_ends_a_run_and_is_named_nowhere() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut bob, bobs, mut anon) = with_bob("harun").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;

    for (suppress, title) in [(false, "Project:Latest"), (true, "Project:Latest2")] {
        save(&mut alice, &token, title, "Good.").await;
        let bad = save(&mut bob, &bobs, title, "Bad.").await;
        hide_author(&mut alice, &token, bad, suppress).await;
        let before = records(&db).await;
        let mut said = Vec::new();
        for user in ["Bob", "Carol"] {
            let r = roll_back_of(&mut alice, title, user).await;
            assert_eq!(r["error"]["code"], "alreadyrolled", "{title}, {user}: {r}");
            assert_eq!(r["error"]["currentrevid"], bad, "{title}, {user}: {r}");
            let info = r["error"]["info"].as_str().unwrap();
            assert!(info.contains("is by a hidden user"), "{title}: {r}");
            said.push(info.replace(user, "NAMED"));
        }
        assert_eq!(said[0], said[1], "{title}: the answer tells who it was");
        assert_eq!(records(&db).await, before, "{title}: nothing is written");
    }

    // Between two of Bob's: the run is the one after it.
    save(&mut alice, &token, "Project:Middle", "Good.").await;
    save(&mut bob, &bobs, "Project:Middle", "Bad.").await;
    let hidden = save(&mut bob, &bobs, "Project:Middle", "Worse.").await;
    save(&mut bob, &bobs, "Project:Middle", "Worst.").await;
    hide_author(&mut alice, &token, hidden, false).await;
    // By another than Bob, before his.
    for (suppress, title) in [(false, "Project:Before"), (true, "Project:Before2")] {
        let good = save(&mut carol, &carols, title, "Good.").await;
        save(&mut bob, &bobs, title, "Bad.").await;
        hide_author(&mut alice, &token, good, suppress).await;
    }
    for (title, back) in [
        ("Project:Middle", "Worse."),
        ("Project:Before", "Good."),
        ("Project:Before2", "Good."),
    ] {
        let r = roll_back(&mut alice, title).await;
        assert!(r["error"].is_null(), "{title}: {r}");
        assert!(!r.to_string().contains("Carol"), "{title}: {r}");
        assert_eq!(latest(&mut anon, title).await.as_deref(), Some(back));
        assert_eq!(
            comment(&mut anon, title).await,
            "Reverted edits by [[Special:Contributions/Bob|Bob]] ([[User talk:Bob|talk]]) to the last revision by another user",
            "{title}"
        );
    }
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 09 §6.7; 0117 A8: an author hidden after the summary was written and before the
/// rollback has the partition is not named by it: the rollback is refused.
#[tokio::test(flavor = "multi_thread")]
async fn an_author_hidden_since_the_summary_is_not_named() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("harace").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;
    let good = save(&mut carol, &carols, "Project:Raced", "Good.").await;
    save(&mut bob, &bobs, "Project:Raced", "Bad.").await;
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
    let page = anon.api("action=query&titles=Project:Raced").await["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap();
    let subject = Subject::Page(page);
    let named = goes_back_to(&db, TENANT, &subject, &from).await.unwrap();
    assert_eq!(named.as_ref().and_then(|r| r.actor.as_ref()), Some(&author));

    hide_author(&mut alice, &token, good, false).await;
    let before = records(&db).await;
    let asked = Rollback {
        tenant: TENANT,
        actor: &by,
        subject: subject.clone(),
        from: &from,
        attestation: None,
        summary: Some("Reverted to the last by Carol"),
        names: named,
        tags: Vec::new(),
    };
    let r = rollback(
        app.store(),
        app.pipeline(),
        &asked,
        scatter_providers::Registry::default_registry(),
        triplespace_cli::common::now(),
    )
    .await;
    assert!(matches!(r, Err(RollbackError::Conflict)), "{r:?}");
    assert_eq!(records(&db).await, before, "nothing is written");
    let named = goes_back_to(&db, TENANT, &subject, &from).await.unwrap();
    assert_eq!(named.map(|r| (r.revid, r.actor)), Some((Some(good), None)));
}

/// 09 §6.7; 0117 A8: a hiding takes no lock that a rollback has. One that has not committed
/// when the rollback reads who wrote what is waited for, and what it hides is not named: of
/// the revision gone back to, or of the latest one.
#[tokio::test(flavor = "multi_thread")]
async fn a_hiding_that_commits_while_a_rollback_runs_is_seen() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("hacommit").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;
    save(&mut alice, &token, "Project:Other", "Other.").await;
    for (title, before) in [("Project:Back", true), ("Project:Newest", false)] {
        let good = save(&mut carol, &carols, title, "Good.").await;
        let bad = save(&mut bob, &bobs, title, "Bad.").await;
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
        let page =
            anon.api(&format!("action=query&titles={title}")).await["query"]["pages"][0]["pageid"]
                .as_u64()
                .unwrap();
        let subject = Subject::Page(page);
        let names = goes_back_to(&db, TENANT, &subject, &from).await.unwrap();
        assert!(names.as_ref().is_some_and(|r| r.actor.is_some()));
        let hidden = i64::try_from(if before { good } else { bad }).unwrap();

        // The row as a hiding of the author leaves it, not committed yet.
        let hiding = direct(&database).await;
        hiding.batch_execute("BEGIN").await.unwrap();
        hiding
            .execute(
                "UPDATE view.activity SET visibility = visibility | 4
                  WHERE tenant = $1 AND revid = $2",
                &[&TENANT, &hidden],
            )
            .await
            .unwrap();
        let written = records(&db).await;
        let run = {
            let app = app.clone();
            tokio::spawn(async move {
                let asked = Rollback {
                    tenant: TENANT,
                    actor: &by,
                    subject,
                    from: &from,
                    attestation: None,
                    summary: Some("Reverted to the last by Carol"),
                    names,
                    tags: Vec::new(),
                };
                rollback(
                    app.store(),
                    app.pipeline(),
                    &asked,
                    scatter_providers::Registry::default_registry(),
                    triplespace_cli::common::now(),
                )
                .await
            })
        };
        waiting(&db, 1).await;
        hiding.batch_execute("COMMIT").await.unwrap();
        let r = run.await.unwrap();
        assert!(
            matches!(
                (&r, before),
                (Err(RollbackError::Conflict), true)
                    | (
                        Err(RollbackError::AlreadyRolled { current: None, .. }),
                        false
                    )
            ),
            "{title}: {r:?}"
        );
        assert_eq!(records(&db).await, written, "{title}: nothing is written");
    }
}

/// 0117 §5 (A8); 19 §6.3: the site's form offers no rollback of a latest revision whose
/// author is hidden, which would be refused, though a moderator is shown the name.
#[tokio::test(flavor = "multi_thread")]
async fn the_form_offers_no_rollback_of_a_hidden_author() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice, token, mut bob, bobs, _anon) = with_bob("haform").await;
    save(&mut alice, &token, "Project:Form", "Good.").await;
    let bad = save(&mut bob, &bobs, "Project:Form", "Bad.").await;
    let site = with_site(&app);
    let said = "Rolling back undoes every edit Bob made";
    let hidden = "The author of the latest revision is hidden";
    for (from, hide) in [("&from=Bob", false), ("&from=Bob", true), ("", true)] {
        if hide && !from.is_empty() {
            hide_author(&mut alice, &token, bad, false).await;
        }
        let path = format!("/w/index.php?title=Project:Form&action=rollback{from}");
        let r = ask(&site, alice.cookie.as_deref(), "GET", &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_eq!(r.body.contains(said), !hide, "{path}, {hide}: {}", r.body);
        assert_eq!(r.body.contains(hidden), hide, "{path}, {hide}: {}", r.body);
    }
}

/// 21 §4.1; 09 §6.7: a Nuke of an account lists and undoes nothing on the strength of a
/// record whose author is hidden: a page whose only record of the account's is one is not
/// among its contributions, and neither is a page it is the first record of; where one is
/// the latest, the page is edited since.
#[tokio::test(flavor = "multi_thread")]
async fn a_nuke_takes_no_revision_whose_author_is_hidden() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("hanuke").await;
    for title in ["Project:Shown", "Project:Hidden", "Project:Since"] {
        save(&mut alice, &token, title, "Good.").await;
        let bad = save(&mut bob, &bobs, title, "Bad.").await;
        if title == "Project:Hidden" {
            hide_author(&mut alice, &token, bad, false).await;
        }
    }
    let since = save(&mut bob, &bobs, "Project:Since", "Worse.").await;
    hide_author(&mut alice, &token, since, true).await;
    let made = save(&mut bob, &bobs, "Project:Made", "Bad.").await;
    hide_author(&mut alice, &token, made, false).await;

    let r = alice.rest("GET", "/nuke/preview?target=Bob", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let mut listed: Vec<(String, u64, Value)> = r.body["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", r.body))
        .iter()
        .map(|c| {
            (
                c["title"].as_str().unwrap().to_string(),
                c["records"].as_u64().unwrap(),
                c["left"].clone(),
            )
        })
        .collect();
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    let title = |t: &str| format!("Library Base:{t}");
    assert_eq!(
        listed,
        [
            (title("Shown"), 1, Value::Null),
            (title("Since"), 1, json!("edited since by someone else")),
        ],
        "{}",
        r.body
    );
    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "reason": "Spam", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    run_job(&app).await;
    for (title, text) in [
        ("Project:Shown", "Good."),
        ("Project:Hidden", "Bad."),
        ("Project:Since", "Worse."),
        ("Project:Made", "Bad."),
    ] {
        assert_eq!(
            latest(&mut anon, title).await.as_deref(),
            Some(text),
            "{title}"
        );
    }
    drain(&database).await;
}
