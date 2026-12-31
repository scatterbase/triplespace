//! An activity view that is short of the log: it has read past a record and has no row of
//! it. A command or a job of a release that composed at most 200 of the records behind,
//! before its own, left an instance so (0083 A9); only a rebuild writes the rows. A
//! rollback and a Nuke refuse to act on such a history (09 §6.7; 0117 A8).

use super::erasure::drain;
use super::moves::save;
use super::not_composed::{partition, records};
use super::put_back::{latest, roll_back, run_job, with_bob};
use super::*;

/// Takes the activity row of a revision of the tenant's `pages` away, the positions of
/// the projections left where they are.
async fn forget(db: &tokio_postgres::Client, revid: u64) {
    let n = db
        .execute(
            "DELETE FROM view.activity WHERE partition = $1 AND revid = $2",
            &[
                &partition(db, "pages").await,
                &i64::try_from(revid).unwrap(),
            ],
        )
        .await
        .unwrap();
    assert_eq!(n, 1, "the row of {revid}");
}

/// 09 §6.7; 0117 A8: a rollback is refused, and says that the activity view is short of the
/// log and that `triplespace rebuild` repairs it, where the view has no row of the latest
/// revision, of one inside the run, or of the only one by someone else; a Nuke leaves the
/// page and says the same. Nothing is written. Once rebuilt, each has its true answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_is_refused_where_the_view_is_short_of_the_log() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut bob, bobs, mut anon) = with_bob("shortview").await;
    let mut carol = account(&alice.router, "Carol", "carol-secret-1234").await;
    let carols = carol.csrf().await;
    let db = direct(&database).await;
    for title in ["Project:Newest", "Project:Inside", "Project:Whole"] {
        save(&mut alice, &token, title, "Good.").await;
    }
    save(&mut bob, &bobs, "Project:Newest", "Bad.").await;
    let newest = save(&mut carol, &carols, "Project:Newest", "Careful.").await;
    let inside = save(&mut carol, &carols, "Project:Inside", "Careful.").await;
    save(&mut bob, &bobs, "Project:Inside", "Bad.").await;
    let first = save(&mut carol, &carols, "Project:Only", "Careful.").await;
    save(&mut bob, &bobs, "Project:Only", "Bad.").await;
    save(&mut bob, &bobs, "Project:Whole", "Bad.").await;
    for revid in [newest, inside, first] {
        forget(&db, revid).await;
    }

    let before = records(&db).await;
    for title in ["Project:Newest", "Project:Inside", "Project:Only"] {
        let r = roll_back(&mut alice, title).await;
        assert_eq!(r["error"]["code"], "failed-save", "{title}: {r}");
        let said = r["error"]["info"].as_str().unwrap();
        assert!(
            said.contains("the activity view is short of the log")
                && said.contains("`triplespace rebuild` repairs"),
            "{title}: {r}"
        );
    }
    assert_eq!(records(&db).await, before, "nothing is written");

    let r = alice.rest("GET", "/nuke/preview?target=Bob", None).await;
    let select: Vec<&str> = r.body["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", r.body))
        .iter()
        .filter(|c| {
            let title = c["title"].as_str().unwrap();
            title.ends_with(":Inside") || title.ends_with(":Whole")
        })
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(select.len(), 2, "{}", r.body);
    let r = alice
        .rest(
            "POST",
            "/nuke",
            Some(json!({"target": "Bob", "select": select, "reason": "Spam", "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let job = r.body["job"].as_u64().unwrap();
    run_job(&app).await;
    let r = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    let did = &r.body["counts"]["nuke"];
    let left: Vec<&str> = did["left"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", r.body))
        .iter()
        .map(|l| l["reason"].as_str().unwrap())
        .collect();
    assert!(
        matches!(left[..], [why] if why.contains("short of the log")),
        "{}",
        r.body
    );
    assert_eq!(
        latest(&mut anon, "Project:Inside").await.as_deref(),
        Some("Bad.")
    );
    // A page whose rows are whole is rolled back.
    assert_eq!(
        latest(&mut anon, "Project:Whole").await.as_deref(),
        Some("Good.")
    );

    common::rebuild(&database).await;
    drain(&database).await;
    let r = roll_back(&mut alice, "Project:Newest").await;
    assert_eq!(r["error"]["code"], "alreadyrolled", "{r}");
    for title in ["Project:Inside", "Project:Only"] {
        let r = roll_back(&mut alice, title).await;
        assert!(r["error"].is_null(), "{title}: {r}");
        assert_eq!(
            latest(&mut anon, title).await.as_deref(),
            Some("Careful."),
            "{title}"
        );
    }
}
