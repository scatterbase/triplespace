//! An adoption run again writes nothing back that was erased here, and does not fail
//! because of it (0035 §3, A17): not a page or an entity erased whole, whatever the dump
//! has of it since; not one revision of either; not a talk page's threads; and not where
//! the erasure lands while the adoption runs. What was not erased is brought all the same:
//! the later revisions of an entity that lost one, and the talk pages of a wiki where the
//! thread that was erased was no adoption's. And the wiki's own writes go on beside it.

use super::erasure::{drain, erase, rebuilds_alike_once_worked};
use super::imported_again::{LIBEL, erase_page, erase_surrogate, surrogates, threads, told};
use super::moves::{ask, history};
use super::waits::{again, waiting, waits};
use super::*;

/// One revision of a dump: its ID, who made it, and its text.
struct Rev<'a> {
    id: u64,
    by: &'a str,
    comment: &'a str,
    text: String,
}

/// A page of a dump, with its IDs as the source gave them. An author with a dot is an IP
/// address; another is the source's user 8.
fn page_of(id: u64, ns: i32, title: &str, model: &str, revisions: &[Rev<'_>]) -> String {
    let revisions: Vec<String> = revisions
        .iter()
        .map(|r| {
            let who = if r.by.contains('.') {
                format!("<ip>{}</ip>", r.by)
            } else {
                format!("<username>{}</username><id>8</id>", r.by)
            };
            let format = if model == "wikitext" {
                "text/x-wiki"
            } else {
                "application/json"
            };
            format!(
                "<revision><id>{}</id><timestamp>2026-01-01T00:00:{:02}Z</timestamp>\
                 <contributor>{who}</contributor><comment>{}</comment><model>{model}</model>\
                 <format>{format}</format><text xml:space=\"preserve\">{}</text></revision>",
                r.id,
                r.id % 60,
                r.comment,
                r.text
            )
        })
        .collect();
    format!(
        "<page><title>{title}</title><ns>{ns}</ns><id>{id}</id>{}</page>",
        revisions.concat()
    )
}

/// A document page.
fn document(id: u64, ns: i32, title: &str, revisions: &[(u64, &str, &str)]) -> String {
    let revisions: Vec<Rev<'_>> = revisions
        .iter()
        .map(|(id, by, text)| Rev {
            id: *id,
            by,
            comment: "",
            text: (*text).to_string(),
        })
        .collect();
    page_of(id, ns, title, "wikitext", &revisions)
}

/// An item's page, each revision with its label.
fn item_page(id: u64, item: &str, revisions: &[(u64, &str, &str)]) -> String {
    let revisions: Vec<Rev<'_>> = revisions
        .iter()
        .map(|(id, by, label)| Rev {
            id: *id,
            by,
            comment: "",
            text: json!({"type": "item", "id": item,
                "labels": {"en": {"language": "en", "value": label}},
                "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {}})
            .to_string(),
        })
        .collect();
    page_of(
        id,
        120,
        &format!("Item:{item}"),
        "wikibase-item",
        &revisions,
    )
}

/// Runs the adoption of `pages` as an operator does, by the command.
async fn adopted(database: &str, pages: &[String], current_only: bool) -> anyhow::Result<()> {
    adopted_with(database, pages, current_only, false).await
}

/// [`adopted`], with the talk pages left for a later run where `skip_talk` is set.
async fn adopted_with(
    database: &str,
    pages: &[String],
    current_only: bool,
    skip_talk: bool,
) -> anyhow::Result<()> {
    let name = database.rsplit('/').next().unwrap_or_default();
    let dump = std::env::temp_dir().join(format!("ts-adopted-{name}-{}.xml", std::process::id()));
    std::fs::write(&dump, export_of(pages)).unwrap();
    let r = adopt::run(adopt::Adopt {
        job_id: None,
        database: database.to_string(),
        tenant: TENANT.into(),
        dump: dump.clone(),
        source: format!("https://{HOST}/"),
        version: Some("test".into()),
        frozen: true,
        current_only,
        counters: Some("item=100,property=100".into()),
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 3,
        skip_talk,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await;
    let _ = std::fs::remove_file(&dump);
    r
}

/// What the newest adoption came to, as its job says: `(adopted, unchanged, erased,
/// rejected)`.
async fn came_to(database: &str) -> (u64, u64, u64, u64) {
    let counts: Value = direct(database)
        .await
        .query_one(
            "SELECT counts::text FROM view.job WHERE tenant = $1 AND mode = 'adopt'
              ORDER BY job_id DESC LIMIT 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get::<_, String>(0)
        .parse()
        .unwrap();
    let n = |k: &str| counts[k].as_u64().unwrap_or_default();
    (n("adopted"), n("unchanged"), n("erased"), n("rejected"))
}

/// Every record of the partitions an adoption writes what it adopts to: its partition's
/// name, its offset and which parts are erased.
async fn records(database: &str) -> Vec<(String, i64, i16)> {
    direct(database)
        .await
        .query(
            "SELECT p.name, r.\"offset\", r.erased
               FROM log.record r JOIN log.partition p USING (partition)
              WHERE p.tenant = $1 AND p.name IN ('local', 'pages', 'actors') ORDER BY 1, 2",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// The record of the newest revision under `key`, or of `revid`.
async fn record_under(database: &str, key: &str, revid: Option<i64>) -> (u64, u64) {
    let row = direct(database)
        .await
        .query_one(
            "SELECT r.partition, r.\"offset\" FROM log.record r JOIN log.partition p USING (partition)
              WHERE p.tenant = $1 AND p.name IN ('local', 'pages') AND r.key = $2
                AND ($3::bigint IS NULL OR r.revid = $3)
              ORDER BY r.\"offset\" DESC LIMIT 1",
            &[&TENANT, &key, &revid],
        )
        .await
        .unwrap();
    (
        scatter_log_postgres::ids::partition_from_db(row.get(0)),
        u64::try_from(row.get::<_, i64>(1)).unwrap(),
    )
}

/// Erases `parts` of a record.
async fn erase_parts(c: &mut Client, token: &str, record: (u64, u64), parts: &[&str]) {
    let mut body = ask(token);
    body["parts"] = json!(parts);
    let r = erase(c, record, body).await;
    assert_eq!(r.status, StatusCode::OK, "{parts:?}: {}", r.body);
}

/// An instance made to adopt the wiki, with an owner who may erase.
async fn adopting(name: &str) -> (String, App, Client, String) {
    let (database, app, mut alice) = instance_with(name, Some(format!("https://{HOST}/"))).await;
    grant(&app, "Alice", "suppress").await;
    let token = alice.csrf().await;
    (database, app, alice, token)
}

/// 0035 §3 (A17); 0126 §2 (A61, A67): of an adopted wiki, a page and an item are erased
/// whole, another item loses its newest change set, and a page that stands loses an older
/// text, a summary and an author, and the address of an author it keeps. The adoption run
/// again writes nothing: what was erased is passed over, and its job says how much. A newer
/// dump brings what stands its new revisions, and what was erased none: an address the
/// dump has for it alone is not written either.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_adoption_run_again_brings_nothing_back_that_was_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (told_ip, new_ip) = ("192.0.2.7", "192.0.2.99");
    let libel = format!("A {LIBEL}.");
    for (name, current) in [("adoptagain", false), ("adoptagaincur", true)] {
        let (database, _app, mut alice, token) = adopting(name).await;
        let summary = format!("said {LIBEL}");
        let kept = |more: &[Rev<'_>]| {
            let mut revisions = vec![
                Rev {
                    id: 112,
                    by: told_ip,
                    comment: "",
                    text: libel.clone(),
                },
                Rev {
                    id: 113,
                    by: "Someone",
                    comment: &summary,
                    text: "Kept.".into(),
                },
            ];
            revisions.extend(more.iter().map(|r| Rev {
                text: r.text.clone(),
                ..*r
            }));
            page_of(31, 4, "Project:Kept", "wikitext", &revisions)
        };
        let six = [(101, told_ip, "Six"), (102, "Someone", libel.as_str())];
        let seven = [(103, "Someone", "Seven"), (104, "Someone", libel.as_str())];
        let gone = [(110, "Someone", libel.as_str()), (111, told_ip, &libel)];
        let dump = [
            item_page(20, "Q6", &six),
            item_page(21, "Q7", &seven),
            item_page(22, "Q8", &[(105, "Someone", "Eight")]),
            document(30, 4, "Project:Libel", &gone),
            kept(&[]),
        ];
        adopted(&database, &dump, current).await.expect("adopted");
        let n = if current { 5 } else { 9 };
        assert_eq!(came_to(&database).await, (n, 0, 0, 0));
        adopted(&database, &dump, current).await.expect("again");
        assert_eq!(came_to(&database).await, (0, n, 0, 0));

        erase_page(&mut alice, &token, 30, None).await;
        let r = alice
            .rest("POST", "/entity/Q6/erase", Some(ask(&token)))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        let newest = record_under(&database, "Q7", None).await;
        erase_parts(&mut alice, &token, newest, &["content"]).await;
        let newest = record_under(&database, "31", None).await;
        erase_parts(&mut alice, &token, newest, &["comment", "attestation"]).await;
        if !current {
            let older = record_under(&database, "31", Some(112)).await;
            erase_parts(&mut alice, &token, older, &["text"]).await;
            erase_surrogate(&mut alice, &database, &token, "actor:1").await;
        }
        drain(&database).await;
        assert_eq!(told(&database).await, 0);

        let (before, known) = (records(&database).await, surrogates(&database).await);
        adopted(&database, &dump, current)
            .await
            .expect("again, after the erasures");
        assert_eq!(told(&database).await, 0, "erased text is written again");
        assert_eq!(records(&database).await, before, "a record was written");
        assert_eq!(surrogates(&database).await, known, "an author was minted");
        let erased = if current { 3 } else { 5 };
        assert_eq!(came_to(&database).await, (0, n, erased, 0));

        // The dump goes on: each has a revision more.
        let six = [&six[..], &[(120, new_ip, libel.as_str())]].concat();
        let seven = [&seven[..], &[(121, told_ip, "Seven, mended")]].concat();
        let gone = [&gone[..], &[(122, new_ip, libel.as_str())]].concat();
        let newer = [
            item_page(20, "Q6", &six),
            item_page(21, "Q7", &seven),
            item_page(22, "Q8", &[(105, "Someone", "Eight")]),
            document(30, 4, "Project:Libel", &gone),
            kept(&[Rev {
                id: 123,
                by: "Someone",
                comment: "",
                text: "Kept on.".into(),
            }]),
        ];
        adopted(&database, &newer, current).await.expect("newer");
        assert_eq!(told(&database).await, 0, "erased text is written again");
        if current {
            // The current state alone: which of the source's revisions an item's erased
            // change set was went with its content, so the item is left as it is, and the
            // page that stands was adopted already.
            assert_eq!(came_to(&database).await, (0, 5, 3, 0));
            assert_eq!(records(&database).await, before);
        } else {
            assert_eq!(came_to(&database).await, (2, 11, 7, 0));
            assert_eq!(records(&database).await.len(), before.len() + 3);
            // A revision that is written has its author, though the address was erased of
            // an earlier one (0126 A61); one that is passed over has none.
            assert_eq!(surrogates(&database).await, known + 1);
            let h = history(&mut alice, "Project:Kept").await;
            assert_eq!(h.len(), 3, "{h:?}");
        }
        let minted: i64 = direct(&database)
            .await
            .query_one(
                "SELECT count(*) FROM log.record WHERE position(convert_to($1, 'UTF8') IN body) > 0",
                &[&new_ip],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(minted, 0, "an address of what was erased is written");
        let gone = alice
            .api("action=query&titles=Project:Libel&prop=revisions")
            .await;
        assert_eq!(gone["query"]["pages"][0]["missing"], true, "{gone}");
        let gone = alice
            .api("action=wbgetentities&ids=Q6%7CQ8&props=labels")
            .await;
        assert!(gone["entities"]["Q6"].get("labels").is_none(), "{gone}");
        assert_eq!(gone["entities"]["Q8"]["labels"]["en"]["value"], "Eight");
        drain(&database).await;
        rebuilds_alike_once_worked(&database).await;
    }
}

/// 0035 §3 (A17); 0006 §7 (A39): an item had one change set here, as after a run that
/// stopped or from an older dump, and it was erased by its offset. The item is not erased,
/// and an adoption run again brings the revisions after that one. Erased by its key it is
/// gone, from the moment the erasure is committed, whatever the change lists have read, and
/// after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_run_again_goes_on_after_an_items_only_change_set_was_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token) = adopting("adoptonly").await;
    let libel = format!("A {LIBEL}.");
    let six = [
        (101, "Someone", libel.as_str()),
        (102, "Someone", "Six"),
        (103, "Someone", "Six, mended"),
        (104, "Someone", "Six, and more"),
    ];
    let dump = |revisions: usize| [item_page(20, "Q6", &six[..revisions])];
    let shown = async |alice: &mut Client| {
        let r = alice.api("action=wbgetentities&ids=Q6&props=labels").await;
        r["entities"]["Q6"]["labels"]["en"]["value"].clone()
    };
    adopted(&database, &dump(1), false).await.expect("adopted");
    // One that names the item and keeps its content is no erasure of the item either.
    let mut body = ask(&token);
    body["parts"] = json!(["comment"]);
    let r = alice.rest("POST", "/entity/Q6/erase", Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let only = record_under(&database, "Q6", None).await;
    erase_parts(&mut alice, &token, only, &["content"]).await;
    drain(&database).await;
    adopted(&database, &dump(1), false).await.expect("again");
    assert_eq!(came_to(&database).await, (0, 1, 1, 0));
    adopted(&database, &dump(3), false).await.expect("newer");
    assert_eq!(came_to(&database).await, (2, 1, 1, 0));
    assert_eq!(shown(&mut alice).await, "Six, mended");
    assert_eq!(told(&database).await, 0, "erased text is written again");

    let r = alice
        .rest("POST", "/entity/Q6/erase", Some(ask(&token)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    drain(&database).await;
    let before = records(&database).await;
    let gone = async |when: &str| {
        adopted(&database, &dump(4), false).await.expect(when);
        assert_eq!(came_to(&database).await, (0, 4, 4, 0), "{when}");
        assert_eq!(records(&database).await, before, "{when}");
    };
    gone("once the change lists have read it").await;
    drain(&database).await;
    rebuilds_alike_once_worked(&database).await;
    gone("after a rebuild").await;
    // As the change lists stand until they have read the erasure (0083 A9).
    let set_back = direct(&database)
        .await
        .execute(
            "WITH erasure AS (DELETE FROM view.activity a USING log.partition p
                               WHERE a.partition = p.partition AND p.tenant = $1
                                 AND p.name = 'local' AND a.params ->> 'key' = 'Q6'
                              RETURNING a.partition, a.\"offset\")
             UPDATE ops.projection_state s SET applied_offset = erasure.\"offset\"
               FROM erasure WHERE s.partition = erasure.partition AND s.projection = 'activity'",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(set_back, 1);
    gone("before the change lists have read it").await;
    assert_eq!(shown(&mut alice).await, Value::Null);
}

/// 0035 §5 (A17); 07 §3.2: an account that vanished since it was adopted keeps its key and
/// shows a placeholder. The adoption is not refused over that name, and writes neither the
/// account nor its old name again.
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_run_again_leaves_a_vanished_account() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, _alice, _token) = adopting("adoptvanish").await;
    let dump = [document(
        31,
        4,
        "Project:Kept",
        &[(113, "Someone", "Kept.")],
    )];
    adopted(&database, &dump, false).await.expect("adopted");
    // What vanishing leaves of an account; no route does it yet.
    let vanished = direct(&database)
        .await
        .execute(
            "UPDATE view.actor SET name = 'Vanished user 1', status = 'vanished'
              WHERE tenant = $1 AND name = 'Someone'",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(vanished, 1);
    let before = records(&database).await;
    adopted(&database, &dump, false).await.expect("again");
    assert_eq!(came_to(&database).await, (0, 1, 0, 0));
    assert_eq!(records(&database).await, before);
}

/// 0035 §3 (A17); 0006 §8 (A71): a page of a file that was uploaded to here has the version
/// as its newest record, which has no revision ID. Its revisions are present all the same;
/// erased whole with its versions, it stays gone, to the adoption and to an edit that read
/// it before.
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_run_again_leaves_a_page_with_a_file() {
    use scatter_ingest::IngestError;
    use scatter_ingest::write::{Attestation, RawRecord, Request, write_raw};
    use scatter_log::cbor::Value as Cbor;
    use scatter_projection::Backend as _;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token) = adopting("adoptfile").await;
    let blobs = std::env::temp_dir().join(format!("ts-adoptfile-blobs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&blobs);
    app.set_blobs(scatter_blob::BlobStore::filesystem(&blobs).unwrap());
    let libel = format!("A {LIBEL}.");
    let revisions = [(112, "Someone", "A map."), (113, "Someone", libel.as_str())];
    let dump = [document(31, 6, "File:Map.png", &revisions)];
    adopted(&database, &dump, false).await.expect("adopted");
    assert_eq!(came_to(&database).await, (2, 0, 0, 0));
    let r = marker::upload(
        &mut alice,
        &token,
        "Map.png",
        "a version",
        "",
        &marker::png(0x31),
    )
    .await;
    assert_eq!(r["upload"]["result"], "Success", "{r}");
    let before = records(&database).await;
    adopted(&database, &dump, false).await.expect("again");
    assert_eq!(came_to(&database).await, (0, 2, 0, 0));
    assert_eq!(records(&database).await, before);

    let version = record_under(&database, "31", None).await;
    erase_page(&mut alice, &token, 31, None).await;
    drain(&database).await;
    let before = records(&database).await;
    adopted(&database, &dump, false).await.expect("again");
    assert_eq!(told(&database).await, 0, "erased text is written again");
    assert_eq!(came_to(&database).await, (0, 2, 2, 0));
    assert_eq!(records(&database).await, before);

    let store = app.store();
    let mut request = Request::new(
        TENANT,
        Attestation::by("local:7"),
        triplespace_api_action::edit::now_micros(),
    );
    request.base_offset = Some(version.1);
    let edit = RawRecord {
        graph: "pages".into(),
        payload_type: "scatter:v0/page".into(),
        key: Some("31".into()),
        page_id: Some(31),
        content: Cbor::from_json(&json!({"op": "edit"})),
        extra: vec![Cbor::text(&libel)],
    };
    let mut cx = store.begin().await.unwrap();
    let late = write_raw(store, app.pipeline(), &mut cx, &request, edit).await;
    store.rollback(cx).await.unwrap();
    assert!(
        matches!(late, Err(IngestError::Conflict { .. })),
        "{:?}",
        late.map(|w| w.offset())
    );
    let _ = std::fs::remove_dir_all(&blobs);
}

/// 0035 §3 (A17); 0090 §8; 0126 §2 (A67): a talk page is converted once. A thread erased
/// whole does not say which page it was made of, so once one of an adoption was, one run
/// again leaves the talk pages it does not know, after a rebuild as before it. One whose
/// thread kept its shell is known, and so is one that was left alone; and before any thread
/// is erased, a run that completes an adoption converts what it lacks.
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_run_again_converts_no_talk_page_whose_thread_was_erased() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token) = adopting("adopttalk").await;
    // The source's highest numbers, which keep the threads' own above every page of it.
    let mut dump = vec![document(90, 4, "Project:Top", &[(900, "Someone", "Top.")])];
    let subjects = ["Whole", "Shell", "Left", "Later", "Last"];
    for (n, subject) in (0..).zip(subjects) {
        let said = format!(
            "== {subject} ==\nA {LIBEL}. [[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)"
        );
        dump.push(document(
            40 + 2 * n,
            4,
            &format!("Project:{subject}"),
            &[(200 + 2 * n, "Someone", "Subject.")],
        ));
        dump.push(document(
            41 + 2 * n,
            5,
            &format!("Project talk:{subject}"),
            &[(201 + 2 * n, "Someone", &said)],
        ));
    }
    // Three subjects with their talk pages, then a run over one more, as after a run that
    // did not get to the end.
    for (pages, known) in [(7, 3), (7, 3), (9, 4)] {
        adopted(&database, &dump[..pages], false)
            .await
            .expect("adopted");
        assert_eq!(threads(&database).await.len(), known);
    }
    let made = threads(&database).await;
    erase_page(&mut alice, &token, made[1].0, None).await;
    drain(&database).await;
    adopted(&database, &dump[..9], false).await.expect("again");
    assert_eq!(threads(&database).await.len(), 4, "the shell is there");

    let whole = ["content", "text", "comment", "attestation"];
    erase_page(&mut alice, &token, made[0].0, Some(&whole)).await;
    drain(&database).await;
    let (before, left) = (records(&database).await, told(&database).await);
    adopted(&database, &dump[..9], false).await.expect("again");
    assert_eq!(told(&database).await, left, "an erased comment is back");
    assert_eq!(records(&database).await, before);

    // A talk page of a newer dump cannot be told from the erased one's, and is left too.
    // When the earlier adoptions ran is read from their jobs, which a rebuild makes again.
    for _ in 0..2 {
        adopted(&database, &dump, false).await.expect("newer");
        assert_eq!(told(&database).await, left);
        assert_eq!(threads(&database).await.len(), 3);
        drain(&database).await;
        rebuilds_alike_once_worked(&database).await;
    }
}

/// 0035 §3 (A17): a thread that was begun here and erased whole was no adoption's, and
/// holds no talk page of the source back: not from a first adoption, not from one that
/// comes for the talk pages after a run that left them, and not from a later one.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_thread_of_the_wikis_own_leaves_the_talk_pages_to_an_adoption() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let whole = ["content", "text", "comment", "attestation"];
    let own = async |database: &str, alice: &mut Client, token: &str| {
        let key: String = direct(database)
            .await
            .query_one(
                "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Alice'",
                &[&TENANT],
            )
            .await
            .unwrap()
            .get(0);
        let body = json!({"target": {"kind": "actor", "id": key}, "subject": "A test",
            "text": "Only a test.", "token": token});
        let r = alice.rest("POST", "/thread", Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        let thread = r.body["thread"].as_i64().unwrap();
        erase_page(alice, token, thread, Some(&whole)).await;
        drain(database).await;
        assert_eq!(threads(database).await.iter().find(|t| t.0 == thread), None);
    };
    // The subjects' pages, then their talk pages one by one.
    let mut dump: Vec<String> = (0..3)
        .map(|n| {
            let title = format!("Project:Subject {n}");
            document(940 + n, 4, &title, &[(900 + n, "Someone", "Subject.")])
        })
        .collect();
    dump.extend((0..3).map(|n| {
        let said =
            format!("== {n} ==\nHello. [[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)");
        let title = format!("Project talk:Subject {n}");
        document(950 + n, 5, &title, &[(910 + n, "Someone", &said)])
    }));
    for (name, skip) in [("adoptown", false), ("adoptownskip", true)] {
        let (database, _app, mut alice, token) = adopting(name).await;
        own(&database, &mut alice, &token).await;
        if skip {
            adopted_with(&database, &dump[..5], false, true)
                .await
                .expect("without the talk pages");
            assert_eq!(threads(&database).await.len(), 0);
            own(&database, &mut alice, &token).await;
        }
        adopted(&database, &dump[..5], false)
            .await
            .expect("adopted");
        assert_eq!(threads(&database).await.len(), 2);
        own(&database, &mut alice, &token).await;
        adopted(&database, &dump, false).await.expect("newer");
        assert_eq!(threads(&database).await.len(), 3);
    }
}

/// Writes an export file of `pages`, and gives it to `then`.
async fn with_file<T>(
    database: &str,
    pages: &[String],
    then: impl AsyncFnOnce(std::path::PathBuf) -> T,
) -> T {
    let name = database.rsplit('/').next().unwrap_or_default();
    let file = std::env::temp_dir().join(format!("ts-brought-{name}-{}.xml", std::process::id()));
    std::fs::write(&file, export_of(pages)).unwrap();
    let r = then(file.clone()).await;
    let _ = std::fs::remove_file(&file);
    r
}

/// Runs `triplespace import` of `pages`, with their talk pages.
async fn imported(database: &str, pages: &[String]) -> anyhow::Result<()> {
    with_file(database, pages, async |file| {
        import_of(database, file).await
    })
    .await
}

/// [`imported`], of an export file.
async fn import_of(database: &str, file: std::path::PathBuf) -> anyhow::Result<()> {
    triplespace_cli::import_pages::run(triplespace_cli::import_pages::Import {
        database: database.to_owned(),
        tenant: TENANT.into(),
        file,
        source: "elsewhere".into(),
        issuer: None,
        subsidiary: None,
        census_only: false,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
    })
    .await
}

/// 0035 §3 (A17); 10 §6.6: a talk page that an adoption left and an import then brought
/// was converted by the import, and its thread erased whole is not converted again by the
/// adoption that comes for the talk pages.
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_run_again_leaves_a_talk_page_that_an_import_brought() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token) = adopting("adoptimported").await;
    let said =
        format!("== One ==\nA {LIBEL}. [[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)");
    let dump = [
        document(40, 4, "Project:One", &[(200, "Someone", "Subject.")]),
        document(41, 5, "Project talk:One", &[(201, "Someone", &said)]),
    ];
    adopted_with(&database, &dump, false, true)
        .await
        .expect("without the talk pages");
    imported(&database, &dump[1..]).await.expect("imported");
    let made = threads(&database).await;
    assert_eq!(made.len(), 1);
    let whole = ["content", "text", "comment", "attestation"];
    erase_page(&mut alice, &token, made[0].0, Some(&whole)).await;
    drain(&database).await;
    let left = told(&database).await;
    adopted(&database, &dump, false).await.expect("again");
    assert_eq!(told(&database).await, left, "an erased comment is back");
    assert_eq!(threads(&database).await.len(), 0);
}

/// 03 §9.10; 0126 A81: a talk page's conversion takes `actors` before `pages`, also where
/// its first comment is by an author who is here and a later one by one who is not, so it
/// does not lock itself out with what holds `actors` and goes on to `pages`; and it asks
/// whether the page was converted once it has both, so that of two that convert one page at
/// once, one does.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_converted_under_the_locks_in_their_order() {
    use scatter_log_postgres::log::lock_partition;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, _alice, _token) = adopting("adoptorder").await;
    let watch = direct(&database).await;
    let partition = async |name: &str| {
        let row = watch
            .query_one(
                "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
                &[&TENANT, &name],
            )
            .await
            .unwrap();
        scatter_log_postgres::ids::partition_from_db(row.get(0))
    };
    let (actors, pages) = (partition("actors").await, partition("pages").await);
    let said = "== Hello ==\nHello. [[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)\n\
                :Hi. [[User:Somebody new|Somebody new]] 14:05, 2 January 2005 (UTC)";
    let dump = [
        document(30, 4, "Project:One", &[(110, "Someone", "One.")]),
        document(90, 5, "Project talk:One", &[(190, "Someone", said)]),
    ];
    adopted_with(&database, &dump, false, true)
        .await
        .expect("without the talk pages");

    let holder = direct(&database).await;
    holder.batch_execute("BEGIN").await.unwrap();
    lock_partition(&holder, actors).await.unwrap();
    let again = with_file(&database, &dump[1..], async |file| {
        // The same file twice at once, as by two operators.
        let import = || import_of(&database, file.clone());
        let (one, two, ()) = tokio::join!(import(), import(), async {
            // Both wait, and neither has `pages`.
            waiting(&watch, 2).await;
            lock_partition(&holder, pages)
                .await
                .expect("nothing holds it that waits for `actors`");
            holder.batch_execute("COMMIT").await.unwrap();
        });
        one.and(two)
    })
    .await;
    again.expect("imported");
    assert_eq!(threads(&database).await.len(), 1, "it was converted once");
}

/// The status of each adoption job, in the order they were started.
async fn jobs(database: &str) -> Vec<String> {
    direct(database)
        .await
        .query(
            "SELECT status FROM view.job WHERE tenant = $1 AND mode = 'adopt' ORDER BY job_id",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// 03 §9.10; 0035 §3 (A17, A18); 0126 A81: an adoption writes its finish record once its
/// revisions are committed and its talk pages converted, and holds neither `local` nor
/// `pages` while it waits for the `log`. A write that has the `log` and then takes them, as
/// one that opens a batch does, is let through. A run whose process dies between the two
/// leaves every revision and thread written and its job running; one run again passes the
/// revisions over, finishes a job of its own and converts nothing twice. A rebuild meets
/// what the three jobs wrote in the order they wrote it (0013 A137).
#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_holds_no_page_while_it_waits_for_the_log() {
    use scatter_log_postgres::log::lock_partition;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, _alice, _token) = adopting("adoptlog").await;
    let watch = direct(&database).await;
    let partition = async |name: &str| {
        let row = watch
            .query_one(
                "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
                &[&TENANT, &name],
            )
            .await
            .unwrap();
        scatter_log_postgres::ids::partition_from_db(row.get(0))
    };
    let (local, pages, log) = (
        partition("local").await,
        partition("pages").await,
        partition("log").await,
    );
    let said = "== Hello ==\nHello. [[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)";
    let dump = [
        item_page(20, "Q6", &[(101, "Someone", "Six")]),
        document(30, 4, "Project:One", &[(110, "Someone", "One.")]),
        document(90, 5, "Project talk:One", &[(190, "Someone", said)]),
        document(31, 4, "Project:Two", &[(111, "Someone", "Two.")]),
        document(91, 5, "Project talk:Two", &[(191, "Someone", said)]),
    ];
    // Waits until a connection waits for what `client` holds.
    let waited_for = async |client: &tokio_postgres::Client| {
        let pid: i32 = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        for _ in 0..400 {
            let waiting: i64 = watch
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity
                      WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))",
                    &[&pid],
                )
                .await
                .unwrap()
                .get(0);
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("nothing waits for it");
    };
    // What holds a partition, and lets it go when its transaction ends.
    let holding = async |partition: u64| {
        let client = direct(&database).await;
        client.batch_execute("BEGIN").await.unwrap();
        lock_partition(&client, partition).await.unwrap();
        client
    };
    // Has the job, which `first` stops at its first unit of revisions with its start record
    // written, go on until it waits for the `log`.
    let at_its_end = async |first: tokio_postgres::Client| {
        waited_for(&first).await;
        let holder = holding(log).await;
        first.batch_execute("COMMIT").await.unwrap();
        waited_for(&holder).await;
        holder
    };
    // The one that has the `log` takes the partitions of the job's revisions.
    let first = holding(pages).await;
    let (done, ()) = tokio::join!(adopted(&database, &dump[..3], false), async {
        let holder = at_its_end(first).await;
        for partition in [pages, local] {
            lock_partition(&holder, partition)
                .await
                .expect("nothing holds it that waits for the log");
        }
        holder.batch_execute("COMMIT").await.unwrap();
    });
    done.expect("the adoption finishes");
    assert_eq!(came_to(&database).await, (2, 0, 0, 0));
    assert_eq!(threads(&database).await.len(), 1);

    // The process dies where it waits for the `log`.
    let first = holding(pages).await;
    tokio::select! {
        done = adopted(&database, &dump, false) => panic!("it waits for the log: {done:?}"),
        holder = at_its_end(first) => holder.batch_execute("ROLLBACK").await.unwrap(),
    }
    assert_eq!(jobs(&database).await, ["finished", "running"]);
    assert_eq!(record_under(&database, "31", Some(111)).await.0, pages);
    assert_eq!(threads(&database).await.len(), 2);
    adopted(&database, &dump, false).await.expect("again");
    assert_eq!(came_to(&database).await, (0, 3, 0, 0));
    assert_eq!(jobs(&database).await, ["finished", "running", "finished"]);
    assert_eq!(threads(&database).await.len(), 2);
    rebuilds_alike_once_worked(&database).await;
}

/// 0035 §3 (A17); 0006 §8 (A71); 03 §9.10: an erasure of a page or an entity that lands
/// while an adoption is on its revisions is not written over. One that lands between two
/// units of work, while the source is read, waits for nothing, and the next unit reads that
/// the page is gone. One that lands within a unit, once that has read what stands, waits for
/// it, and takes what it wrote.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erasure_that_lands_while_the_adoption_runs_stands() {
    use scatter_ingest::Attestation;
    use scatter_ingest::adopt::{
        Adopted, AdoptedItem, AdoptedPage, Adoption, Author, Floors, run_adoption,
    };
    /// Revisions a unit of work, enough for them to be written as a block (0013 A91).
    const UNIT: usize = 12;
    /// How long an erasure that nothing holds up may take.
    const SOON: std::time::Duration = std::time::Duration::from_secs(20);
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, alice, token) = adopting("adoptrace").await;
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let owner: String = direct(&database)
        .await
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Alice'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let libel = format!("A {LIBEL}.");
    let item = |id: u64, revid: u64| -> AdoptedItem {
        let entity = json!({"type": "item", "id": format!("Q{id}"),
            "labels": {"en": {"language": "en", "value": format!("{libel} {revid}")}},
            "claims": {}});
        let mut a = Adopted::current(
            scatter_wikibase_model::entity::Entity::from_value(entity)
                .unwrap()
                .entity,
            revid,
            "2026-01-01T00:00:00Z",
            10 + id,
        );
        a.author = Author::Actor(owner.clone());
        a.into()
    };
    let page = |id: u64, revid: u64| -> AdoptedItem {
        let op = if revid % 100 == 1 {
            json!({"op": "create", "ns": 4, "title": format!("Libel {id}"), "model": "wikitext"})
        } else {
            json!({"op": "edit"})
        };
        AdoptedPage {
            page_id: id,
            payload_type: "scatter:v0/page".into(),
            content: op,
            extra: vec![scatter_log::cbor::Value::text(&format!("{libel} {revid}"))],
            source_revid: revid,
            comment: None,
            author: Author::Actor(owner.clone()),
        }
        .into()
    };
    let run = async |items: Box<dyn Iterator<Item = AdoptedItem>>, unit: usize| {
        run_adoption(
            &store,
            &pipeline,
            TENANT,
            Attestation::by(&owner),
            Adoption {
                issuer: TENANT.into(),
                source: format!("https://{HOST}/"),
                version: "test".into(),
                adapter_version: None,
                frozen: true,
                history: true,
                current_state_dump: false,
                floors: Floors {
                    page: 100,
                    revision: 1000,
                    ..Floors::default()
                },
                accounts: Vec::new(),
                property_types: std::collections::BTreeMap::new(),
                job_id: None,
                fail_on_hash_mismatch: false,
            },
            items,
            scatter_providers::Registry::default_registry(),
            triplespace_api_action::edit::now_micros(),
            unit,
        )
        .await
        .expect("the adoption runs to its end")
    };
    let erasure = |path: &str| {
        let (mut eraser, path, body) = (again(&alice), format!("{path}/erase"), ask(&token));
        async move {
            let r = eraser.rest("POST", &path, Some(body)).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        }
    };
    for (path, of) in [
        (
            "/page/30",
            (201..225).map(|r| page(30, r)).collect::<Vec<_>>(),
        ),
        ("/entity/Q6", (101..125).map(|r| item(6, r)).collect()),
    ] {
        let first = run(Box::new(of.clone().into_iter().take(UNIT)), UNIT).await;
        assert_eq!(first.counts.adopted, 12, "{:?}", first.rejects);
        assert_ne!(told(&database).await, 0);
        // Sent as the job asks its source for the first revision of its second unit, and
        // answered before it is given one.
        let handle = tokio::runtime::Handle::current();
        let mut sent = Some(erasure(path));
        let items = of.into_iter().enumerate().map(move |(n, item)| {
            if n == UNIT
                && let Some(erasure) = sent.take()
            {
                tokio::task::block_in_place(|| {
                    handle.block_on(async {
                        tokio::time::timeout(SOON, erasure)
                            .await
                            .expect("the erasure waits while the source is read");
                    });
                });
            }
            item
        });
        let out = run(Box::new(items), UNIT).await;
        assert_eq!(told(&database).await, 0, "{path}: written over the erasure");
        assert_eq!(
            (out.counts.adopted, out.counts.unchanged, out.counts.erased),
            (0, 24, 12),
            "{path}: {:?}",
            out.rejects
        );
    }

    let watch = direct(&database).await;
    for (n, path, mut of) in [
        (
            1_u8,
            "/page/31",
            (301..325).map(|r| page(31, r)).collect::<Vec<_>>(),
        ),
        (2, "/entity/Q7", (401..425).map(|r| item(7, r)).collect()),
    ] {
        let first = run(Box::new(of.clone().into_iter().take(UNIT)), UNIT).await;
        assert_eq!(first.counts.adopted, 12, "{:?}", first.rejects);
        // The last revision of the one unit has an author to mint. The job is held there,
        // once it has read what stands of the page and before it writes, by whoever has the
        // sequence it takes the author's number from.
        match of.last_mut().unwrap() {
            AdoptedItem::Entity(Adopted { author, .. })
            | AdoptedItem::Page(AdoptedPage { author, .. }) => {
                *author = Author::Surrogate {
                    kind: "anonymous".into(),
                    raw: format!("192.0.2.{n}"),
                };
            }
        }
        let holder = direct(&database).await;
        holder
            .batch_execute(&format!(
                "BEGIN; ALTER SEQUENCE log.\"{TENANT}.actor_surrogate\" CACHE 1"
            ))
            .await
            .unwrap();
        let (out, ()) = tokio::join!(run(Box::new(of.into_iter()), 2 * UNIT), async {
            waiting(&watch, 1).await;
            let erasure = tokio::spawn(erasure(path));
            while !erasure.is_finished() && waits(&watch).await < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            holder.batch_execute("COMMIT").await.unwrap();
            erasure.await.expect("the erasure is answered");
        });
        assert_eq!(told(&database).await, 0, "{path}: written over the erasure");
        assert_eq!(
            (out.counts.adopted, out.counts.unchanged, out.counts.erased),
            (12, 12, 0),
            "{path}: {:?}",
            out.rejects
        );
    }
    drain(&database).await;
    rebuilds_alike_once_worked(&database).await;
}
