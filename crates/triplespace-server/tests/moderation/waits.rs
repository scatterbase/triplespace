//! An erasure, a restriction and a move that meet on one page or entity wait for each other
//! in one order (03 §9.10; 0126 A74), so that each is answered and none is told of a
//! deadlock: the partitions they write, then the row of the tenant's epochs, then the rows
//! of the views. Each case stops the first of the two at a row that another connection
//! holds, sends the second, and lets both go once both wait.

use super::erasure::{
    a_thread, drain, erase, mirror_dump, mirror_sync, partition_named, rebuilds_alike, record_of,
    second_tenant,
};
use super::moves::{moderated, save, text_of_revision};
use super::*;

/// Another client of the same person.
pub(super) fn again(c: &Client) -> Client {
    Client {
        router: c.router.clone(),
        cookie: c.cookie.clone(),
    }
}

/// How many connections to the database wait for a lock.
pub(super) async fn waits(db: &tokio_postgres::Client) -> i64 {
    db.query_one(
        "SELECT count(*) FROM pg_stat_activity
          WHERE datname = current_database() AND wait_event_type = 'Lock'",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

/// Waits until `n` connections to the database wait for a lock.
pub(super) async fn waiting(db: &tokio_postgres::Client, n: i64) {
    for _ in 0..200 {
        if waits(db).await == n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{n} connections wait for a lock");
}

/// Runs `first` until it waits for what `lock` locks, then `second` until it waits too, and
/// then lets go. Each asserts what it is answered.
pub(super) async fn crossed(
    database: &str,
    lock: String,
    first: impl Future<Output = ()> + Send + 'static,
    second: impl Future<Output = ()> + Send + 'static,
) {
    let watch = direct(database).await;
    let mut holder = direct(database).await;
    let held = holder.transaction().await.unwrap();
    held.batch_execute(&lock).await.unwrap();
    let first = tokio::spawn(first);
    waiting(&watch, 1).await;
    let second = tokio::spawn(second);
    waiting(&watch, 2).await;
    held.commit().await.unwrap();
    first.await.unwrap();
    second.await.unwrap();
}

/// The lock of a record's row in the change lists.
fn activity(record: (u64, u64)) -> String {
    let partition = scatter_log_postgres::ids::partition_to_db(record.0);
    format!(
        "SELECT 1 FROM view.activity WHERE tenant = '{TENANT}' AND partition = {partition} AND \"offset\" = {} FOR UPDATE",
        record.1
    )
}

/// Erases the text of `record`, and is answered that it did.
pub(super) async fn erased(mut c: Client, record: (u64, u64), token: String) {
    let body =
        json!({"parts": ["text"], "reason": "privacy", "authority": "ticket:1", "token": token});
    let r = erase(&mut c, record, body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// An instance with a page of five revisions: its database, Alice, who may erase, her token
/// and the revisions, oldest first, each with its record.
async fn a_page(name: &str) -> (String, Client, String, Vec<(u64, (u64, u64))>) {
    let (database, _app, mut alice, token, _) = moderated(name).await;
    let mut old = Vec::new();
    for text in ["One.", "Two.", "Three.", "Four.", "Five."] {
        let revid = save(&mut alice, &token, "Project:Crossed", text).await;
        old.push((revid, record_of(&mut alice, revid).await));
    }
    (database, alice, token, old)
}

/// The form of a move of `from` to `to`.
pub(super) fn goes(from: &str, to: &str, token: &str) -> String {
    format!("action=move&from={from}&to={to}&token={}", enc(token))
}

/// The page ID of `title`.
pub(super) async fn page_id(c: &mut Client, title: &str) -> u64 {
    let r = c
        .api(&format!("action=query&prop=info&titles={}", enc(title)))
        .await;
    r["query"]["pages"][0]["pageid"]
        .as_u64()
        .unwrap_or_else(|| panic!("{r}"))
}

/// 03 §9.10; 0126 A74: an erasure of one revision of a page and a hiding of another are
/// both answered, whichever came first. Each writes its own record's row and then the
/// page's.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_and_a_hiding_on_one_page_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, alice, token, old) = a_page("waitshide").await;
    let hide = |revid: u64| {
        let (mut c, token) = (again(&alice), token.clone());
        async move { text_of_revision(&mut c, &token, "hide", revid).await }
    };
    let erasing = erased(again(&alice), old[0].1, token.clone());
    crossed(&database, activity(old[1].1), hide(old[1].0), erasing).await;
    let erasing = erased(again(&alice), old[2].1, token.clone());
    crossed(&database, activity(old[2].1), erasing, hide(old[3].0)).await;
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 03 §9.10; 0126 A74: a set that takes a page in writes the page's row with its members,
/// before any other step of its record, and it and an erasure on the page are both answered.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_and_a_set_that_takes_the_page_in_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, mut alice, token, old) = a_page("waitsset").await;
    let page = page_id(&mut alice, "Project:Crossed").await;
    let erasing = erased(again(&alice), old[0].1, token.clone());
    let set = async move {
        let body = json!({
            "name": "Papers", "restrictions": {"read": {"group": "suppress"}},
            "members": [{"kind": "page", "id": page}], "reason": "Papers", "token": token,
        });
        let r = alice.rest("POST", "/acl/set", Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    };
    crossed(&database, activity(old[0].1), erasing, set).await;
}

/// 10 §2.5; 03 §9.10; 0126 A74: a move over a redirect restricts the redirect and then
/// writes the page, whose partition an erasure of another page's text has: both are
/// answered.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_and_a_move_over_a_redirect_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, mut alice, token, old) = a_page("waitsmove").await;
    save(&mut alice, &token, "Project:Moved", "Moved.").await;
    let r = alice
        .api_post(&goes("Project:Moved", "Project:There", &token))
        .await;
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    let redirect = page_id(&mut alice, "Project:Moved").await;
    let (mut c, back) = (
        again(&alice),
        goes("Project:There", "Project:Moved", &token),
    );
    crossed(
        &database,
        format!(
            "SELECT 1 FROM view.page WHERE tenant = '{TENANT}' AND page_id = {redirect} FOR UPDATE"
        ),
        async move {
            let r = c.api_post(&back).await;
            assert_eq!(r["move"]["moveoverredirect"], true, "{r}");
        },
        erased(again(&alice), old[0].1, token.clone()),
    )
    .await;
}

/// 10 §2.5; 03 §9.10; 0126 A80: a write that opens a batch appends the batch's start to the
/// tenant's `log` and then writes its page. A move over a redirect takes the two partitions
/// in that order, and both are answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_opens_a_batch_and_a_move_over_a_redirect_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, mut alice, token, _) = a_page("waitsbatch").await;
    save(&mut alice, &token, "Project:Moved", "Moved.").await;
    let r = alice
        .api_post(&goes("Project:Moved", "Project:There", &token))
        .await;
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    let (mut c, back) = (
        again(&alice),
        goes("Project:There", "Project:Moved", &token),
    );
    let edit = format!(
        "action=edit&title=Project:Crossed&text=Six.&batch=run-1&token={}",
        enc(&token)
    );
    crossed(
        &database,
        "LOCK TABLE view.job IN SHARE MODE".to_owned(),
        async move {
            let r = alice.api_post(&edit).await;
            assert_eq!(r["edit"]["result"], "Success", "{r}");
        },
        async move {
            let r = c.api_post(&back).await;
            assert_eq!(r["move"]["moveoverredirect"], true, "{r}");
        },
    )
    .await;
}

/// 10 §2.5; 03 §9.10; 0126 A80: a move with subpages, of which one displaces a redirect,
/// takes its partitions and the epoch before it writes the page's own row, for which a
/// deletion of the page waits with the epoch's: both are answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_and_a_move_with_subpages_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, mut alice, token, _) = a_page("waitssub").await;
    save(&mut alice, &token, "Project:Goal/Sub", "Sub.").await;
    let r = alice
        .api_post(&goes("Project:Goal/Sub", "Project:Crossed/Sub", &token))
        .await;
    assert_eq!(r["move"]["redirectcreated"], true, "{r}");
    // The epoch has its row once something of the tenant was hidden.
    save(&mut alice, &token, "Project:Other", "Other.").await;
    let delete = |title: &str| format!("action=delete&title={title}&token={}", enc(&token));
    let r = alice.api_post(&delete("Project:Other")).await;
    assert!(r.get("error").is_none(), "{r}");
    let (mut c, form) = (again(&alice), delete("Project:Crossed"));
    let whole = format!(
        "{}&movesubpages=1",
        goes("Project:Crossed", "Project:Goal", &token)
    );
    crossed(
        &database,
        format!("SELECT 1 FROM ops.visibility_epoch WHERE tenant = '{TENANT}' FOR UPDATE"),
        async move {
            let r = c.api_post(&form).await;
            assert!(r.get("error").is_none(), "{r}");
        },
        async move {
            let r = alice.api_post(&whole).await;
            assert_eq!(r["move"]["to"], "Library Base:Goal", "{r}");
            assert_eq!(
                r["move"]["subpages"][0]["to"], "Library Base:Goal/Sub",
                "{r}"
            );
        },
    )
    .await;
}

/// 03 §9.10; 0126 A80: the worker that writes the links of threads again (0126 A76) holds
/// the reports' waiting rows while it waits for a thread's row, and an erasure in a thread
/// takes some of those rows. It takes them before it writes the thread's, so the worker's
/// pass does not fail.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_and_the_worker_that_links_its_thread_again_both_end() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _) = moderated("waitsthread").await;
    let (first, _, _) = a_thread(&mut alice, &token).await;
    let (second, [_, libel, _], _) = a_thread(&mut alice, &token).await;
    let libel = record_of(&mut alice, libel).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .unwrap();
    drain(&database).await;
    let db = direct(&database).await;
    // As migration `0099_hidden_posts` leaves the queue, with an edit's work in it.
    db.execute(
        "INSERT INTO ops.projection_work (projection, tenant, partition, \"offset\", key, restricts)
         SELECT 'report', $1, 0, 0, key, key LIKE 'thread:%'
         FROM unnest($2::text[]) WITH ORDINALITY AS k(key, n) ORDER BY n",
        &[
            &TENANT,
            &vec![
                format!("thread:{first}"),
                format!("thread:{second}"),
                "title:4:Edited".to_owned(),
            ],
        ],
    )
    .await
    .unwrap();
    crossed(
        &database,
        format!(
            "SELECT 1 FROM view.page WHERE tenant = '{TENANT}' AND page_id = {first} FOR UPDATE"
        ),
        Box::pin(async move {
            app.work_once().await.unwrap();
            let failed: Vec<Option<String>> = db
                .query(
                    "SELECT last_error FROM ops.projection_work WHERE attempts > 0",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(failed, [], "the worker's pass");
        }),
        erased(alice, libel, token),
    )
    .await;
    drain(&database).await;
    rebuilds_alike(&database).await;
}

/// 01 §5.4; 03 §9.6, §9.10; 0126 A74, A76: a restriction of a message of the primary wiki
/// moves that wiki's epoch and then every other's, and a takedown in a mirror, which every
/// wiki serves, moves them in the same order before it writes a row: both are answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_takedown_and_a_restriction_of_a_message_are_both_answered() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("waitsmirror", None, vec!["internetdomains".into()]).await;
    let dump = mirror_dump("Defamatory label", 71);
    mirror_sync(&database, "20261001", dump, true).await;
    app.work_until_idle(100_000).await.unwrap();
    let token = alice.csrf().await;
    save(&mut alice, &token, "Interface:Ts-new", "New here.").await;
    second_tenant(&database, "waitsmirror").await;
    drain(&database).await;
    let message = page_id(&mut alice, "Interface:Ts-new").await;
    let mut c = again(&alice);
    let form = format!("action=delete&title=Interface:Ts-new&token={}", enc(&token));
    crossed(
        &database,
        format!(
            "SELECT 1 FROM view.page WHERE tenant = '{TENANT}' AND page_id = {message} FOR UPDATE"
        ),
        async move {
            let r = c.api_post(&form).await;
            assert!(r.get("error").is_none(), "{r}");
        },
        async move {
            let body = json!({"reason": "legal", "authority": "notice:7", "token": token});
            let r = alice
                .rest("POST", "/entity/XDQ21/mirror/erase", Some(body))
                .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        },
    )
    .await;
}

/// 03 §6.2, §9.10; 0126 A82: an erasure that comes to a partition while the edit before it is
/// still composed waits for the composition, which writes the entity's or the page's rows and
/// then the edit's own in the change lists, before it writes them in the other order. The
/// composition stops here between the two. Both are answered, the edit is composed, and a
/// rebuild gives the same; an item and a page are erased whole and by one revision.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_waits_for_the_composition_of_the_edit_before_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("waitscompose").await;
    let t = enc(&token);
    let db = direct(&database).await;
    for (whole, page) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = format!("whole: {whole}, page: {page}");
        let title = format!("Project:Composed {}", u8::from(whole));
        let (edit, subject, first) = if page {
            let first = save(&mut alice, &token, &title, "One.").await;
            let subject = format!("/page/{}", page_id(&mut alice, &title).await);
            let edit = format!("action=edit&title={}&text=Two.&token={t}", enc(&title));
            (edit, subject, record_of(&mut alice, first).await)
        } else {
            let id = item(&mut alice, "One", &t).await;
            let r = db
                .query_one(
                    "SELECT partition, \"offset\" FROM log.record WHERE key = $1",
                    &[&id],
                )
                .await
                .unwrap();
            let partition = scatter_log_postgres::ids::partition_from_db(r.get(0));
            let offset: i64 = r.get(1);
            let edit = format!("action=wbsetlabel&id={id}&language=de&value=Zwei&token={t}");
            let first = (partition, offset.try_into().unwrap());
            (edit, format!("/entity/{id}"), first)
        };
        db.batch_execute(
            "CREATE OR REPLACE FUNCTION public.stop() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               -- The first to come alone.
               IF NOT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                                 AND (classid, objid, objsubid) = (82, 82, 2)) THEN
                 PERFORM pg_advisory_lock(82, 82), pg_advisory_unlock(82, 82);
               END IF;
               RETURN NEW;
             END $$;
             CREATE OR REPLACE TRIGGER stop BEFORE INSERT ON view.activity
               FOR EACH ROW EXECUTE FUNCTION public.stop();",
        )
        .await
        .unwrap();
        let (mut editor, mut eraser) = (again(&alice), again(&alice));
        let body = json!({"reason": "privacy", "authority": "ticket:1", "token": token});
        let path = if whole {
            format!("{subject}/erase")
        } else {
            format!("/record/{}/{}/erase", first.0, first.1)
        };
        let (its_edit, its_erasure) = (case.clone(), case.clone());
        crossed(
            &database,
            "SELECT pg_advisory_xact_lock(82, 82)".into(),
            async move {
                let r = editor.api_post(&edit).await;
                assert!(r.get("error").is_none(), "{its_edit}: {r}");
            },
            async move {
                let mut body = body;
                if !whole {
                    let part = if page { "text" } else { "content" };
                    body["parts"] = json!([part]);
                }
                let r = eraser.rest("POST", &path, Some(body)).await;
                assert_eq!(r.status, StatusCode::OK, "{its_erasure}: {}", r.body);
            },
        )
        .await;
        db.batch_execute("DROP TRIGGER stop ON view.activity")
            .await
            .unwrap();
        let failed: i64 = db
            .query_one("SELECT count(*) FROM ops.composition_failure", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(failed, 0, "{case}: the edit is composed");
        drain(&database).await;
        rebuilds_alike(&database).await;
    }
}

/// 05 §7.4; 0035 §4 (A21, A23): a create under a reserved ID gives its reservation up once it
/// holds the lock of `local`, which an adoption that starts holds as it counts the
/// reservations that have not lapsed. So one that lapses while its create waits for that lock
/// is none, as it was for the adoption, and the create is refused; one that has not is used.
#[tokio::test(flavor = "multi_thread")]
async fn a_reservation_that_lapses_while_its_create_waits_is_none() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("lapses").await;
    let db = direct(&database).await;
    let local = partition_named(&db, "local").await;
    for lapses in [true, false] {
        let body = json!({"type": "item", "token": token});
        let r = alice.rest("POST", "/entities/reserve", Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let id = r.body["ids"][0].as_str().expect("an ID").to_owned();
        let mut holder = direct(&database).await;
        let held = holder.transaction().await.unwrap();
        scatter_log_postgres::log::lock_partition(&held, local)
            .await
            .unwrap();
        // It has not lapsed when the create asks whether it is there.
        if lapses {
            db.execute(
                "UPDATE ops.entity_reservation
                    SET expires = clock_timestamp() + interval '3 seconds' WHERE entity_id = $1",
                &[&id],
            )
            .await
            .unwrap();
        }
        let (mut c, form) = (
            again(&alice),
            format!(
                "action=wbeditentity&new=item&id={id}&data={}&token={}",
                enc(r#"{"labels":{"en":{"language":"en","value":"Kept"}}}"#),
                enc(&token)
            ),
        );
        let create = tokio::spawn(async move { c.api_post(&form).await });
        waiting(&direct(&database).await, 1).await;
        if lapses {
            db.query_one(
                "SELECT pg_sleep(greatest(0, extract(epoch FROM expires - clock_timestamp())) + 0.1)
                 FROM ops.entity_reservation WHERE entity_id = $1",
                &[&id],
            )
            .await
            .unwrap();
        }
        held.commit().await.unwrap();
        let made = create.await.unwrap();
        if lapses {
            assert_eq!(made["error"]["code"], "ts-id-not-reserved", "{made}");
        } else {
            assert_eq!(made["entity"]["id"], id.as_str(), "{made}");
        }
    }
}
