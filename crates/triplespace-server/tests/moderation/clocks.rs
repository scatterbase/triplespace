//! The times of an instance's records never go back (0013 §2, A136; 03 §6.1), so that a
//! rebuild, which replays its partitions by time, meets each record after what it rests on,
//! whichever machine wrote it and whatever that machine's clock said.

use super::erasure::rebuilds_alike;
use super::moves::{moderated, move_page, save};
use super::waits::{again, page_id, waiting, waits};
use super::*;
use scatter_ingest::Attestation;
use scatter_ingest::import::{Import, PAYLOAD_PAGE};
use scatter_ingest::store::IngestStore as _;
use scatter_ingest::write::{RawRecord, Request as Write, write_raw};
use scatter_log::cbor::Value as Cbor;
use scatter_projection::Backend as _;
use triplespace_api_ingest::PgIngest;
use triplespace_api_ingest::import::import_pages;
use triplespace_api_ingest::talk_import::Authors;
use triplespace_cli::common::now;
use triplespace_projections::PgCx;

const HOUR: u64 = 3_600_000_000;

/// Imports a page of one revision by `who`, on a machine whose clock says `at`.
async fn imported_at(database: &str, title: &str, who: &str, at: u64) {
    let mut revision = mwdump::Revision::default();
    revision.id = 1;
    revision.timestamp = "2005-01-01T00:00:00Z".into();
    revision.user_id = Some(7);
    revision.user_name = Some(who.into());
    revision.model = Some("wikitext".into());
    revision.text = format!("By {who}.");
    let mut header = mwdump::PageHeader::default();
    header.title = title.into();
    header.ns = 4;
    header.id = 1;
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(database, &farm).unwrap();
    let accounts = std::collections::BTreeMap::new();
    let (out, _) = import_pages(
        &store,
        &pipeline,
        TENANT,
        Attestation::by("local:1"),
        Import {
            source: "elsewhere".into(),
            version: None,
            history: true,
            summary: None,
            job_id: None,
            left_out: Vec::new(),
            keep_model: std::collections::BTreeSet::new(),
        },
        &Authors::Imported {
            issuer: None,
            accounts: &accounts,
            prefix: "elsewhere",
        },
        vec![mwdump::Page::new(header, vec![revision])],
        at,
    )
    .await
    .unwrap();
    assert_eq!((out.counts.created, out.counts.rejected), (1, 0));
}

async fn delete(c: &mut Client, token: &str, title: &str) {
    let r = c
        .api_post(&format!(
            "action=delete&title={}&token={}",
            enc(title),
            enc(token)
        ))
        .await;
    assert!(r["delete"].is_object(), "{r}");
}

/// 0013 §2 (A136); 03 §6.1: a page made at the title of a deleted one, by a machine whose
/// clock is behind the one that deleted it, is replayed after the deletion; and so are a
/// deletion that follows a page made by a clock that is ahead, and a page moved to the title
/// it leaves. The rebuild gives the views there were, where it stopped at the title that two
/// pages held.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_used_again_by_another_clock_is_rebuilt() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    for (name, clock) in [
        ("clockslow", (|| now() - HOUR) as fn() -> u64),
        ("clockfast", || now() + HOUR),
    ] {
        let (database, _app, mut alice, token, _) = moderated(name).await;
        save(&mut alice, &token, "Project:Again", "The first.").await;
        delete(&mut alice, &token, "Project:Again").await;
        imported_at(&database, "Project:Again", "Someone", clock()).await;
        save(&mut alice, &token, "Project:Again", "The second.").await;
        delete(&mut alice, &token, "Project:Again").await;
        imported_at(&database, "Project:Other", "Someone else", clock()).await;
        move_page(&mut alice, &token, "Project:Other", "Project:Again").await;
        imported_at(&database, "Project:Other", "A third", clock()).await;
        rebuilds_alike(&database).await;

        let db = direct(&database).await;
        let count = async |sql: &str| -> i64 { db.query_one(sql, &[]).await.unwrap().get(0) };
        let back = "SELECT count(*) FROM (SELECT appended_at,
                             lag(appended_at) OVER (PARTITION BY partition ORDER BY \"offset\") AS before
                        FROM log.record) r WHERE appended_at < before";
        assert_eq!(count(back).await, 0, "{name}");
        // None is dated past the clock of the database, however fast the writer's.
        let ahead = "SELECT count(*) FROM log.record
                      WHERE appended_at > extract(epoch FROM clock_timestamp()) * 1000000";
        assert_eq!(count(ahead).await, 0, "{name}");
    }
}

/// Makes whoever appends a record of `payload` wait right after it, its time settled and the
/// rest of its unit of work to come, until the transaction this begins on `holder` ends.
async fn stopped_after<'a>(
    holder: &'a mut tokio_postgres::Client,
    payload: &str,
) -> tokio_postgres::Transaction<'a> {
    holder
        .batch_execute(&format!(
            "CREATE FUNCTION public.stop() RETURNS trigger LANGUAGE plpgsql AS
               'BEGIN PERFORM pg_advisory_xact_lock_shared(136); RETURN NULL; END';
             CREATE TRIGGER stop AFTER INSERT ON log.record FOR EACH ROW
               WHEN (NEW.payload_type = '{payload}') EXECUTE FUNCTION public.stop()"
        ))
        .await
        .unwrap();
    let held = holder.transaction().await.unwrap();
    held.batch_execute("SELECT pg_advisory_xact_lock(136)")
        .await
        .unwrap();
    held
}

/// Runs `first` until it has appended a record of `payload`, then `second` until it is done
/// or waits for `first`, and lets `first` go on. Returns what `second` gives.
async fn between<T: Send + 'static>(
    database: &str,
    payload: &str,
    first: impl Future<Output = ()> + Send + 'static,
    second: impl Future<Output = T> + Send + 'static,
) -> T {
    let watch = direct(database).await;
    let mut holder = direct(database).await;
    let held = stopped_after(&mut holder, payload).await;
    let first = tokio::spawn(first);
    waiting(&watch, 1).await;
    let second = tokio::spawn(second);
    done_or_waits(&watch, &second, 2).await;
    held.commit().await.unwrap();
    first.await.unwrap();
    second.await.unwrap()
}

/// Returns once `task` is done, or `n` connections wait for a lock, it among them.
async fn done_or_waits<T>(db: &tokio_postgres::Client, task: &tokio::task::JoinHandle<T>, n: i64) {
    while !task.is_finished() && waits(db).await < n {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Saves a page at a title that is free when it is asked for, and then moves it away or
/// deletes it. Returns the code of the refusal, where the title was taken by the time of
/// the write.
async fn passes_through(mut c: Client, token: String, title: &'static str, how: &str) -> Value {
    let r = c
        .api_post(&format!(
            "action=edit&createonly=1&title={}&text=Passing&token={}",
            enc(title),
            enc(&token)
        ))
        .await;
    if r["error"].is_null() {
        match how {
            "moves" => {
                move_page(&mut c, &token, title, "Project:Elsewhere").await;
            }
            _ => delete(&mut c, &token, title).await,
        }
    }
    r["error"]["code"].clone()
}

/// 03 §9.10; 0013 §2 (A137); 10 §6.4: an import holds the title it writes to before the
/// first author it makes dates it. A page made there and deleted in between would be dated
/// after the import's, and the rebuild would find two pages at the title.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_an_import_writes_to_is_held_before_its_authors_are_made() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, alice, token, _) = moderated("clockimport").await;
    let importing = {
        let database = database.clone();
        Box::pin(async move { imported_at(&database, "Project:Raced", "Someone", now()).await })
    };
    let passing = passes_through(again(&alice), token, "Project:Raced", "is deleted");
    let refused = between(&database, "scatter:v0/actor", importing, passing).await;
    rebuilds_alike(&database).await;
    assert_eq!(refused, "articleexists");
}

/// Converts the talk page of `who`, whom the tenant has not seen, as an import does.
async fn talk_imported(database: &str, who: &str) {
    use triplespace_api_ingest::talk_import::{TalkContext, Wiki, convert_all};
    let mut revision = mwdump::Revision::default();
    revision.id = 1;
    revision.timestamp = "2005-01-01T00:00:00Z".into();
    revision.user_id = Some(7);
    revision.user_name = Some(who.into());
    revision.model = Some("wikitext".into());
    revision.text =
        format!("== Hello ==\nWelcome. [[User:{who}|{who}]] 00:00, 1 January 2005 (UTC)");
    let mut header = mwdump::PageHeader::default();
    header.title = format!("User talk:{who}");
    header.ns = 3;
    header.id = 2;
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(database, &farm).unwrap();
    let accounts = std::collections::BTreeMap::new();
    let wiki = Wiki::english();
    let ctx = TalkContext {
        tenant: TENANT,
        source: "elsewhere",
        authors: Authors::Imported {
            issuer: None,
            accounts: &accounts,
            prefix: "elsewhere",
        },
        actor: "local:1",
        job: None,
        site: &wiki.site,
        options: &wiki.options,
    };
    let page = mwdump::Page::new(header, vec![revision]);
    let counts = convert_all(&store, &pipeline, &ctx, std::iter::once(page), now())
        .await
        .unwrap();
    assert_eq!((counts.pages, counts.threads), (1, 1), "{counts:?}");
}

/// 03 §9.10; 0013 §2 (A137): the conversion of a talk page holds `actors` and `pages` before
/// its first record, that of the user it is the talk page of among them, where nothing here
/// has seen the name. What is written to `pages` meanwhile would be dated after the threads
/// that follow it in the log.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_held_before_its_user_is_made() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, alice, token, _) = moderated("clocktalk").await;
    let converting = {
        let database = database.clone();
        Box::pin(async move { talk_imported(&database, "Someone").await })
    };
    let saving = {
        let mut c = again(&alice);
        async move { save(&mut c, &token, "Project:Beside", "Meanwhile.").await }
    };
    between(&database, "scatter:v0/actor", converting, saving).await;
    let back = "SELECT count(*) FROM (SELECT appended_at,
                         lag(appended_at) OVER (PARTITION BY partition ORDER BY \"offset\") AS before
                    FROM log.record) r WHERE appended_at < before";
    let db = direct(&database).await;
    let back: i64 = db.query_one(back, &[]).await.unwrap().get(0);
    assert_eq!(back, 0, "times that go back");
    rebuilds_alike(&database).await;
}

/// 03 §9.10; 0013 §2 (A137); 0104 §1: an undeletion that opens a batch holds the page's
/// title before the batch's record dates it.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_a_page_comes_back_to_is_held_before_its_batch_is_opened() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("clockbatch").await;
    save(&mut alice, &token, "Project:Raced", "The first.").await;
    delete(&mut alice, &token, "Project:Raced").await;
    let undeleting = {
        let (mut c, token) = (again(&alice), token.clone());
        async move {
            let r = c
                .api_post(&format!(
                    "action=undelete&title=Project:Raced&batch=back&token={}",
                    enc(&token)
                ))
                .await;
            assert!(r["undelete"].is_object(), "{r}");
        }
    };
    let passing = passes_through(again(&alice), token, "Project:Raced", "moves");
    let refused = between(&database, "scatter:v0/logevent", undeleting, passing).await;
    rebuilds_alike(&database).await;
    assert_eq!(refused, "articleexists");
}

/// A unit of work on another server that holds the tenant's `pages` and has its time.
async fn a_save_under_way(store: &PgIngest) -> PgCx {
    let mut cx = store.begin().await.unwrap();
    let pages = store.partition(&mut cx, TENANT, "pages").await.unwrap();
    store.lock_partition(&mut cx, pages.unwrap()).await.unwrap();
    scatter_log_postgres::log::time(&cx, now()).await.unwrap();
    cx
}

/// Creates a page in the unit of work, for a caller that found the title free before it.
async fn created_in(
    store: &PgIngest,
    pipeline: &scatter_projection::Pipeline<PgIngest>,
    cx: &mut PgCx,
    title: &str,
) -> Result<(), scatter_ingest::IngestError> {
    let op = json!({"op": "create", "ns": 4, "title": title, "model": "wikitext"});
    let raw = RawRecord {
        graph: "pages".into(),
        payload_type: PAYLOAD_PAGE.into(),
        key: None,
        page_id: None,
        content: Cbor::from_json(&op),
        extra: vec![Cbor::text("The second.")],
    };
    let request = Write::new(TENANT, Attestation::by("local:1"), now());
    write_raw(store, pipeline, cx, &request, raw)
        .await
        .map(|_| ())
}

/// 03 §9.10; 0013 §2 (A137): a deletion and a write to `pages` are not under way at once,
/// so no page is made at the title a deletion frees and dated before it; and an undeletion
/// whose title went to a page meanwhile is told so (09 §4.3).
#[tokio::test(flavor = "multi_thread")]
async fn a_title_is_freed_and_taken_by_one_write_at_a_time() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("clocktitle").await;
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let watch = direct(&database).await;
    save(&mut alice, &token, "Project:Raced", "The first.").await;
    let first = page_id(&mut alice, "Project:Raced").await;

    // The save read the title before the page was made there.
    let mut cx = a_save_under_way(&store).await;
    let deleting = {
        let (mut c, token) = (again(&alice), token.clone());
        tokio::spawn(async move { delete(&mut c, &token, "Project:Raced").await })
    };
    done_or_waits(&watch, &deleting, 1).await;
    let made = created_in(&store, &pipeline, &mut cx, "Raced").await;
    if made.is_ok() {
        store.commit(cx).await.unwrap();
    } else {
        store.rollback(cx).await.unwrap();
    }
    deleting.await.unwrap();
    rebuilds_alike(&database).await;
    assert!(made.unwrap_err().to_string().contains("page_title"));

    // And here the deletion was over, and the page is to come back as the save takes it.
    let mut cx = a_save_under_way(&store).await;
    created_in(&store, &pipeline, &mut cx, "Raced")
        .await
        .unwrap();
    let undeleting = {
        let (mut c, token) = (again(&alice), token.clone());
        tokio::spawn(async move {
            c.api_post(&format!(
                "action=undelete&title=Project:Raced&token={}",
                enc(&token)
            ))
            .await
        })
    };
    done_or_waits(&watch, &undeleting, 1).await;
    store.commit(cx).await.unwrap();
    let r = undeleting.await.unwrap();
    assert_eq!(r["error"]["code"], "ts-title-taken", "{r}");
    assert_ne!(page_id(&mut alice, "Project:Raced").await, first);
    rebuilds_alike(&database).await;
}

/// Dates the log an hour ahead of every clock, as a restore from a machine whose clock was
/// leaves it (03 §2.1), and returns the time, a whole second, so that what a test writes next
/// is in that second.
async fn ahead(db: &tokio_postgres::Client) -> u64 {
    let at = (now() + HOUR) / 1_000_000 * 1_000_000;
    db.execute(
        "UPDATE log.partition SET newest_at = $1 WHERE partition = 0",
        &[&i64::try_from(at).unwrap()],
    )
    .await
    .unwrap();
    at
}

/// Saves `text` over the page as `base` read it (`baserevid=…` or `basetimestamp=…`), and
/// gives the answer.
async fn save_over(c: &mut Client, token: &str, title: &str, text: &str, base: &str) -> Value {
    c.api_post(&format!(
        "action=edit&title={}&text={}&{base}&token={}",
        enc(title),
        enc(text),
        enc(token)
    ))
    .await
}

/// The newest revision of a page: its ID and its time as shown.
async fn newest(c: &mut Client, title: &str) -> (u64, String) {
    let r = c
        .api(&format!(
            "action=query&prop=revisions&rvprop=ids|timestamp&titles={}",
            enc(title)
        ))
        .await;
    let r = &r["query"]["pages"][0]["revisions"][0];
    (
        r["revid"].as_u64().unwrap(),
        r["timestamp"].as_str().unwrap().to_string(),
    )
}

/// 10 §3.2; 0013 §2 (A137): `basetimestamp` tells whether another has written since, though
/// times are shown to the second: where a server's clock is behind and the edit it takes
/// comes after one the log holds, and where the log is ahead of the clock and everything
/// written falls into one second. One's own saves do not conflict with each other.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_by_another_is_a_conflict_whatever_the_clocks_say() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("clockbase").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    let title = "Project:Shared";
    save(&mut alice, &token, title, "One line.").await;
    let (_, read) = newest(&mut alice, title).await;
    // The second is over when the other server, an hour behind, takes an edit.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = store.begin().await.unwrap();
    let page = page_id(&mut alice, title).await;
    let raw = RawRecord {
        graph: "pages".into(),
        payload_type: PAYLOAD_PAGE.into(),
        key: Some(page.to_string()),
        page_id: Some(page),
        content: Cbor::from_json(&json!({"op": "edit"})),
        extra: vec![Cbor::text("One line, and another's.")],
    };
    let request = Write::new(TENANT, Attestation::by("local:1"), now() - HOUR);
    write_raw(&store, &pipeline, &mut cx, &request, raw)
        .await
        .unwrap();
    store.commit(cx).await.unwrap();
    let base = |at: &str| format!("basetimestamp={}", enc(at));
    let r = save_over(&mut alice, &token, title, "One line!", &base(&read)).await;
    assert_eq!(r["error"]["code"], "editconflict", "{r}");
    let (_, read) = newest(&mut alice, title).await;
    let r = save_over(&mut alice, &token, title, "One line!", &base(&read)).await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");

    ahead(&direct(&database).await).await;
    let mut read = String::new();
    for text in ["The first.", "The second.", "The third."] {
        let (revid, at) = newest(&mut alice, title).await;
        let base = if read.is_empty() {
            format!("baserevid={revid}")
        } else {
            base(&at)
        };
        let r = save_over(&mut alice, &token, title, text, &base).await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
        read = newest(&mut alice, title).await.1;
        assert_eq!(r["edit"]["newtimestamp"], read.as_str(), "{r}");
    }
    save(&mut bob, &bobs, title, "The third, and Bob's.").await;
    let (revid, at) = newest(&mut alice, title).await;
    assert_eq!(at, read, "all in one second");
    let r = save_over(&mut alice, &token, title, "The fourth.", &base(&read)).await;
    assert_eq!(r["error"]["code"], "editconflict", "{r}");
    let by_id = format!("baserevid={revid}");
    let r = save_over(&mut alice, &token, title, "The fourth.", &by_id).await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
}

/// 10 §3.2; 0013 §2 (A137): a whole second names the records of the page's own partition. A
/// protection in the same second as the edit that was read is in the tenant's `log`, whose
/// offsets run on their own, and is no base: another's edit after it is a conflict still.
#[tokio::test(flavor = "multi_thread")]
async fn a_protection_in_the_second_of_an_edit_is_not_its_base() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("clockprotect").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    let db = direct(&database).await;
    let protect = async |c: &mut Client, title: &str, protections: &str| {
        let r = c
            .api_post(&format!(
                "action=protect&title={}&protections={}&expiry=infinite&token={}",
                enc(title),
                enc(protections),
                enc(&token)
            ))
            .await;
        assert!(r["protect"].is_object(), "{r}");
    };
    // The `log` is longer than `pages` will be.
    for n in 0..30 {
        protect(&mut alice, &format!("Project:Held{n}"), "create=sysop").await;
    }
    for protected_first in [true, false] {
        // Both in one second, which a slow machine may take a few tries at.
        let mut title = String::new();
        for n in 0..20 {
            title = format!("Project:Page{n}{protected_first}");
            save(&mut alice, &token, &title, "One.").await;
            let into = now() % 1_000_000;
            tokio::time::sleep(std::time::Duration::from_micros(1_010_000 - into)).await;
            if protected_first {
                protect(&mut alice, &title, "move=sysop").await;
            }
            save(&mut alice, &token, &title, "Two.").await;
            if !protected_first {
                protect(&mut alice, &title, "move=sysop").await;
            }
            let page = page_id(&mut alice, &title).await.to_string();
            let sql = "SELECT count(DISTINCT date_trunc('second', time))
                         FROM (SELECT time FROM view.activity
                                WHERE tenant = $1 AND target_kind = 2 AND target_id = $2
                                ORDER BY time DESC LIMIT 2) a";
            let row = db.query_one(sql, &[&TENANT, &page]).await.unwrap();
            if row.get::<_, i64>(0) == 1 {
                break;
            }
            assert!(n < 19, "never both in one second");
        }
        let (_, read) = newest(&mut alice, &title).await;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        save(&mut bob, &bobs, &title, "Two, and Bob's.").await;
        let base = format!("basetimestamp={}", enc(&read));
        let r = save_over(&mut alice, &token, &title, "Three.", &base).await;
        assert_eq!(r["error"]["code"], "editconflict", "{r}");
        let (_, read) = newest(&mut alice, &title).await;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let base = format!("basetimestamp={}", enc(&read));
        let r = save_over(&mut alice, &token, &title, "Three.", &base).await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
    }
}

/// 0013 §2 (A137): what goes by the time of the newest record goes by the log's times and
/// not by a clock's: what a watch's holder has seen (16 §4.3) and the end of a Nuke's window
/// (21 §4.1). And the operator is told that the log is ahead of the clock (03 §2.1).
#[tokio::test(flavor = "multi_thread")]
async fn what_was_just_written_is_seen_where_the_log_is_ahead_of_the_clock() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _) = moderated("clockahead").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let bobs = bob.csrf().await;
    let db = direct(&database).await;
    let warning = triplespace_cli::common::ahead_of_clock(&db).await.unwrap();
    assert_eq!(warning, None);
    ahead(&db).await;
    let warning = triplespace_cli::common::ahead_of_clock(&db).await.unwrap();
    assert!(warning.unwrap().contains("ahead of this database's clock"));

    save(&mut bob, &bobs, "Project:Watched", "One.").await;
    let page = page_id(&mut alice, "Project:Watched").await;
    let r = alice.rest("GET", "/nuke/preview?target=Bob", None).await;
    let found = r.body["candidates"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{}", r.body);

    let watching = Some(json!({"expires": "infinite", "token": token}));
    let r = alice
        .rest("PUT", &format!("/watchlist/page/{page}"), watching)
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let seen = async |c: &mut Client| {
        let r = c
            .rest("POST", "/watchlist/seen", Some(json!({"token": token})))
            .await;
        assert_eq!(r.body["marked"], 1, "{}", r.body);
    };
    let unseen = async |c: &mut Client| -> bool {
        let r = c.rest("GET", "/watchlist", None).await;
        !r.body["watches"][0]["unseen"].is_null()
    };
    seen(&mut alice).await;
    assert!(!unseen(&mut alice).await, "looked at");
    save(&mut bob, &bobs, "Project:Watched", "Two.").await;
    assert!(unseen(&mut alice).await, "changed since");
    seen(&mut alice).await;
    assert!(!unseen(&mut alice).await, "looked at again");
    // Neither behind the newest record nor ahead of it, as a server's clock may be.
    let sql = "SELECT (extract(epoch FROM max(seen)) * 1000000)::bigint
                      = (SELECT max(newest_at) FROM log.partition)
                 FROM private.watch";
    let is_newest: bool = db.query_one(sql, &[]).await.unwrap().get(0);
    assert!(is_newest);
}
