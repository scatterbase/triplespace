//! A title reserved by create-protection (09 §4.8) is a row of `view.page` that an ACL in
//! the tenant's `log` made, so a rebuild empties it with the others and makes it again where
//! that ACL stands in the log (03 §6.1; 0013 A131): a page that held the title before it was
//! reserved, and was deleted or moved away, is replayed as it was written.

use super::erasure::{a_thread, drain, rebuilds_alike};
use super::imported_again::erase_page;
use super::moves::{moderated, move_page, save};
use super::waits::waiting;
use super::*;

/// `action=protect` of a title no page holds.
async fn reserve(c: &mut Client, token: &str, title: &str, protections: &str) -> Value {
    c.api_post(&format!(
        "action=protect&title={}&protections={}&token={}",
        enc(title),
        enc(protections),
        enc(token)
    ))
    .await
}

/// The ID a reservation of `title` holds.
pub(super) async fn reserved(c: &mut Client, token: &str, title: &str, protections: &str) -> u64 {
    let r = reserve(c, token, title, protections).await;
    r["protect"]["pageid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{r}"))
}

/// `action=delete` or `action=undelete`, answered as done.
async fn act(c: &mut Client, token: &str, action: &str, title: &str) {
    let r = c
        .api_post(&format!(
            "action={action}&title={}&token={}",
            enc(title),
            enc(token)
        ))
        .await;
    assert!(r[action].is_object(), "{r}");
}

/// The rows under a title, a deleted page's and a reservation's among them: each page's ID,
/// whether it is deleted, and whether it is only reserved.
async fn rows(db: &tokio_postgres::Client, title: &str) -> Vec<(i64, bool, bool)> {
    db.query(
        "SELECT page_id, deleted, reserved FROM view.page
          WHERE tenant = $1 AND title = $2 ORDER BY page_id",
        &[&TENANT, &title],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

/// 03 §6.1 (0013 A131); 09 §4.8: an instance on which a title was reserved after the page
/// that held it was deleted, or was moved away, is rebuilt as it was, and so is one whose
/// reservation was filled, lifted, or filled and then deleted and reserved again.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_reserved_after_its_page_is_gone_is_rebuilt() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("reservedrebuilt").await;
    let db = direct(&database).await;

    // Deleted, then reserved: what stopped every rebuild of the instance.
    save(&mut alice, &token, "Project:Spam", "Buy now.").await;
    act(&mut alice, &token, "delete", "Project:Spam").await;
    let spam = reserved(&mut alice, &token, "Project:Spam", "create=sysop").await;
    // Moved away without a redirect, then reserved.
    save(&mut alice, &token, "Project:Before", "A text.").await;
    move_page(&mut alice, &token, "Project:Before", "Project:After").await;
    let before = reserved(&mut alice, &token, "Project:Before", "create=sysop").await;
    // Reserved, filled by someone the reservation admits, deleted, and reserved again.
    let filled = reserved(&mut alice, &token, "Project:Filled", "create=owner").await;
    save(&mut alice, &token, "Project:Filled", "Admitted.").await;
    act(&mut alice, &token, "delete", "Project:Filled").await;
    let again = reserved(&mut alice, &token, "Project:Filled", "create=owner").await;
    assert_ne!(filled, again);
    // Deleted, reserved, the reservation lifted, and the page put back.
    save(&mut alice, &token, "Project:Back", "Kept.").await;
    act(&mut alice, &token, "delete", "Project:Back").await;
    reserved(&mut alice, &token, "Project:Back", "create=sysop").await;
    let r = reserve(&mut alice, &token, "Project:Back", "create=all").await;
    assert!(r.get("error").is_none(), "{r}");
    act(&mut alice, &token, "undelete", "Project:Back").await;
    // Deleted, reserved, the reservation lifted, and another page made there.
    save(&mut alice, &token, "Project:Remade", "The first.").await;
    act(&mut alice, &token, "delete", "Project:Remade").await;
    reserved(&mut alice, &token, "Project:Remade", "create=sysop").await;
    let r = reserve(&mut alice, &token, "Project:Remade", "create=all").await;
    assert!(r.get("error").is_none(), "{r}");
    save(&mut alice, &token, "Project:Remade", "The second.").await;
    // Deleted and reserved, and the reservation filled.
    save(&mut alice, &token, "Project:Anew", "The first.").await;
    act(&mut alice, &token, "delete", "Project:Anew").await;
    let anew = reserved(&mut alice, &token, "Project:Anew", "create=owner").await;
    save(&mut alice, &token, "Project:Anew", "The second.").await;

    let held = |id: u64| i64::try_from(id).unwrap();
    let titles = ["Spam", "Before", "Filled", "Back", "Anew", "Remade"];
    let mut live = Vec::new();
    for title in titles {
        live.push(rows(&db, title).await);
    }
    assert_eq!(live[0].last(), Some(&(held(spam), false, true)));
    assert_eq!(live[1], [(held(before), false, true)]);
    assert_eq!(
        live[2],
        [(held(filled), true, false), (held(again), false, true)]
    );
    assert!(matches!(live[3][..], [(_, false, false)]), "{:?}", live[3]);
    assert_eq!(live[4].last(), Some(&(held(anew), false, false)));
    assert!(
        matches!(live[5][..], [(_, true, false), (_, false, false)]),
        "{:?}",
        live[5]
    );

    // Twice, since what stood in the way was a row the rebuild before had left.
    for _ in 0..2 {
        rebuilds_alike(&database).await;
        for (title, live) in titles.iter().zip(&live) {
            assert_eq!(&rows(&db, title).await, live, "{title}");
        }
    }

    // The titles are held as they were: for whom the ACL says, under the ID it says.
    let r = anon
        .api("action=query&prop=info&inprop=protection&titles=Project:Spam")
        .await;
    let p = &r["query"]["pages"][0];
    assert_eq!(p["missing"], true, "{r}");
    assert_eq!(p["protection"][0]["type"], "create", "{r}");
    let r = alice
        .api_post(&format!(
            "action=undelete&title=Project:Spam&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-title-taken", "{r}");
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Filled&text=Third.&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["edit"]["pageid"], again, "{r}");
}

/// 03 §6.1 (0013 A131): a title that a move took is rebuilt too: once it was a deleted
/// page's, once its reservation was lifted, and where the page that had filled a reservation
/// left it; and so is a page that filled a reservation and was deleted and put back. A move
/// takes no title that is reserved, whoever moves the page (09 §4.8).
#[tokio::test(flavor = "multi_thread")]
async fn a_title_a_move_took_is_rebuilt_beside_its_reservations() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("reservedmoves").await;
    let db = direct(&database).await;

    // Deleted, taken by a move, deleted again, and reserved.
    save(&mut alice, &token, "Project:Ad", "Buy now.").await;
    act(&mut alice, &token, "delete", "Project:Ad").await;
    save(&mut alice, &token, "Project:Draft", "A text.").await;
    move_page(&mut alice, &token, "Project:Draft", "Project:Ad").await;
    act(&mut alice, &token, "delete", "Project:Ad").await;
    reserved(&mut alice, &token, "Project:Ad", "create=sysop").await;
    // Deleted and reserved: refused to a move by someone the reservation admits, and taken
    // by one once it is lifted.
    save(&mut alice, &token, "Project:Lifted", "The first.").await;
    act(&mut alice, &token, "delete", "Project:Lifted").await;
    reserved(&mut alice, &token, "Project:Lifted", "create=owner").await;
    save(&mut alice, &token, "Project:Other", "The second.").await;
    let r = alice
        .api_post(&format!(
            "action=move&from=Project:Other&to=Project:Lifted&noredirect=1&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["error"]["code"], "ts-restricted-title", "{r}");
    let r = reserve(&mut alice, &token, "Project:Lifted", "create=all").await;
    assert!(r.get("error").is_none(), "{r}");
    move_page(&mut alice, &token, "Project:Other", "Project:Lifted").await;
    // Reserved and filled, moved away, and the title taken by a move.
    reserved(&mut alice, &token, "Project:Left", "create=owner").await;
    save(&mut alice, &token, "Project:Left", "Admitted.").await;
    move_page(&mut alice, &token, "Project:Left", "Project:Gone").await;
    save(&mut alice, &token, "Project:Next", "The next.").await;
    move_page(&mut alice, &token, "Project:Next", "Project:Left").await;
    // Reserved and filled, deleted, and put back.
    let filled = reserved(&mut alice, &token, "Project:Filled", "create=owner").await;
    save(&mut alice, &token, "Project:Filled", "Admitted.").await;
    act(&mut alice, &token, "delete", "Project:Filled").await;
    act(&mut alice, &token, "undelete", "Project:Filled").await;

    let titles = ["Ad", "Lifted", "Left", "Gone", "Filled"];
    let mut live = Vec::new();
    for title in titles {
        live.push(rows(&db, title).await);
    }
    assert!(
        matches!(
            live[0][..],
            [(_, true, false), (_, true, false), (_, false, true)]
        ),
        "{:?}",
        live[0]
    );
    assert!(
        matches!(live[1][..], [(_, true, false), (_, false, false)]),
        "{:?}",
        live[1]
    );
    assert!(matches!(live[2][..], [(_, false, false)]), "{:?}", live[2]);
    assert!(matches!(live[3][..], [(_, false, false)]), "{:?}", live[3]);
    assert_eq!(live[4], [(i64::try_from(filled).unwrap(), false, false)]);
    for _ in 0..2 {
        rebuilds_alike(&database).await;
        for (title, live) in titles.iter().zip(&live) {
            assert_eq!(&rows(&db, title).await, live, "{title}");
        }
    }
}

/// 03 §6.1 (0013 A131): an instance that an earlier version's rebuild left stuck is finished
/// by running `triplespace rebuild`. That rebuild emptied every row of `view.page` but the
/// reservations, and stopped at the record of the page that had held the title, with its
/// mark on the views.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_that_a_reservation_stopped_is_finished_by_another() {
    use triplespace_cli::status::{Rebuild, rebuild};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("reservedstuck").await;
    let db = direct(&database).await;
    save(&mut alice, &token, "Project:Spam", "Buy now.").await;
    act(&mut alice, &token, "delete", "Project:Spam").await;
    let spam = reserved(&mut alice, &token, "Project:Spam", "create=sysop").await;
    let live = common::views(&database, TENANT).await;
    let run = || {
        rebuild(Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
    };

    // What it left: the views as far as the page's record, and the reservation beside them.
    db.batch_execute(
        "CREATE TABLE public.kept AS SELECT * FROM view.page WHERE reserved;
         ALTER TABLE view.page ADD CONSTRAINT stops CHECK (title <> 'Spam') NOT VALID",
    )
    .await
    .unwrap();
    run().await.expect_err("the replay stops at the page");
    db.batch_execute(
        "ALTER TABLE view.page DROP CONSTRAINT stops;
         DELETE FROM view.page WHERE reserved;
         INSERT INTO view.page SELECT * FROM public.kept",
    )
    .await
    .unwrap();
    let held = [(i64::try_from(spam).unwrap(), false, true)];
    assert_eq!(rows(&db, "Spam").await, held);
    let api = "/w/api.php?action=query&meta=siteinfo&format=json";
    let r = alice.send("GET", api, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);

    run().await.expect("run again, it comes to its end");
    common::alike(&live, &common::views(&database, TENANT).await);
    let r = alice.send("GET", api, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// 03 §6.1 (0013 A131): a talk page's title is reserved as another's is, and a rebuild
/// makes it and the threads under it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_reserved_talk_title_is_rebuilt() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("reservedtalk").await;
    reserved(&mut alice, &token, "Project talk:Porch", "create=owner").await;
    a_thread(&mut alice, &token).await;
    rebuilds_alike(&database).await;
    // And once the subject is deleted, with its talk page, and its own title reserved.
    act(&mut alice, &token, "delete", "Project:Porch").await;
    reserved(&mut alice, &token, "Project:Porch", "create=sysop").await;
    rebuilds_alike(&database).await;
}

/// 09 §4.8 (0023 A33): a title taken by a page between a protection's reading of it and
/// its writing is not reserved: the protection is refused and writes nothing. The log would
/// otherwise say, by the times its records carry, that the title was reserved when the page
/// was made there, which no rebuild can repeat.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_taken_while_it_is_being_reserved_is_refused() {
    use scatter_log_postgres::log::lock_partition;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("reservedrace").await;
    let watch = direct(&database).await;
    let partition: i64 = watch
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'log'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let size = || async {
        watch
            .query_one(
                "SELECT count(*) FROM log.record WHERE partition = $1",
                &[&partition],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
    };
    let before = size().await;
    // The protection has read that the title is free, and waits to append.
    let mut holder = direct(&database).await;
    let held = holder.transaction().await.unwrap();
    lock_partition(
        &held,
        scatter_log_postgres::ids::partition_from_db(partition),
    )
    .await
    .unwrap();
    let protection = tokio::spawn({
        let mut alice = super::waits::again(&alice);
        let token = token.clone();
        async move { reserve(&mut alice, &token, "Project:Contested", "create=sysop").await }
    });
    waiting(&watch, 1).await;
    save(&mut alice, &token, "Project:Contested", "First.").await;
    held.commit().await.unwrap();
    let r = protection.await.unwrap();
    assert_eq!(r["error"]["code"], "editconflict", "{r}");
    assert_eq!(size().await, before, "a refused protection wrote");
    rebuilds_alike(&database).await;
    let r = reserve(&mut alice, &token, "Project:Contested", "create=sysop").await;
    assert_eq!(r["error"]["code"], "create-titleexists", "{r}");
}

/// 09 §4.8 (0023 A34); 01 §5.3: a page made at a reserved title and erased whole leaves the
/// title free, and a rebuild leaves it so, though the ACL that reserved it stands in the
/// log. A page made there since, or at the title the erased one had moved away from, is
/// replayed as it was written.
#[tokio::test(flavor = "multi_thread")]
async fn a_reservation_ends_with_its_page_erased_whole() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("reservederased").await;
    let db = direct(&database).await;
    let held = |id: u64| i64::try_from(id).unwrap();
    let mut erased = Vec::new();
    for title in ["Gone", "Taken", "Left", "Kept"] {
        let title = format!("Project:{title}");
        let id = reserved(&mut alice, &token, &title, "create=owner").await;
        save(&mut alice, &token, &title, "The first.").await;
        erased.push(held(id));
    }
    // One of them is erased where it was moved to, and one is not erased.
    move_page(&mut alice, &token, "Project:Left", "Project:Moved").await;
    let kept = erased.pop().unwrap();
    for id in erased {
        erase_page(&mut alice, &token, id, None).await;
    }
    drain(&database).await;
    // Another page takes two of the titles, under an ID of its own.
    save(&mut alice, &token, "Project:Taken", "The second.").await;
    save(&mut alice, &token, "Project:Left", "The second.").await;

    let titles = ["Gone", "Taken", "Left", "Moved", "Kept"];
    let mut live = Vec::new();
    for title in titles {
        live.push(rows(&db, title).await);
    }
    assert!(live[0].is_empty(), "{:?}", live[0]);
    assert!(matches!(live[1][..], [(_, false, false)]), "{:?}", live[1]);
    assert!(matches!(live[2][..], [(_, false, false)]), "{:?}", live[2]);
    assert!(live[3].is_empty(), "{:?}", live[3]);
    assert_eq!(live[4], [(kept, false, false)]);
    for _ in 0..2 {
        rebuilds_alike(&database).await;
        for (title, live) in titles.iter().zip(&live) {
            assert_eq!(&rows(&db, title).await, live, "{title}");
        }
    }
    // The title is anyone's who may make a page, and is reserved again as any other is.
    let again = reserved(&mut alice, &token, "Project:Gone", "create=sysop").await;
    assert_eq!(rows(&db, "Gone").await, [(held(again), false, true)]);
    rebuilds_alike(&database).await;
    assert_eq!(rows(&db, "Gone").await, [(held(again), false, true)]);
}
