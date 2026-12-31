//! A file imported again writes nothing twice, and no erased text at all (0008 §9.4; 0126
//! §2, A67): not after one of its revisions was erased here, nor where the page is the
//! wiki's own and the file its own export, nor a talk page whose threads were erased or
//! homed elsewhere since.

use super::erasure::{drain, erase, record_of};
use super::moves::{ask, exported, history, moderated, move_page, save, text_of_revision};
use super::*;

/// What the erased and hidden texts of these tests say, in a word no other text has.
pub(super) const LIBEL: &str = "zz9again";

/// A page of an export with several revisions, each its time, author and text.
fn page_of(title: &str, ns: i32, revisions: &[(&str, &str, &str)]) -> String {
    let revisions: String = revisions
        .iter()
        .enumerate()
        .map(|(i, (at, who, text))| {
            format!(
                "<revision><id>{}</id><timestamp>{at}</timestamp><contributor>\
                 <username>{who}</username><id>1</id></contributor><model>wikitext</model>\
                 <format>text/x-wiki</format><text xml:space=\"preserve\">{text}</text></revision>",
                i + 1
            )
        })
        .collect::<Vec<_>>()
        .concat();
    format!("<page><title>{title}</title><ns>{ns}</ns><id>1</id>{revisions}</page>")
}

/// How many records of the tenant's log hold the libel.
pub(super) async fn told(database: &str) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM log.record
             WHERE position(convert_to($1, 'UTF8') IN body) > 0",
            &[&LIBEL],
        )
        .await
        .unwrap()
        .get(0)
}

/// What an import came to: pages created, revisions written, those present, those of them
/// whose text is erased here, and restoring edits; with nothing rejected.
#[track_caller]
fn came_to(r: &Value) -> (u64, u64, u64, u64, u64) {
    assert_eq!(r["job"]["rejects"], json!([]), "{r}");
    counted(r)
}

/// [`came_to`], whatever was rejected.
fn counted(r: &Value) -> (u64, u64, u64, u64, u64) {
    let n = |k: &str| r["job"]["counts"][k].as_u64().unwrap_or_default();
    (
        n("created"),
        n("revisions"),
        n("present"),
        n("erased"),
        n("restored"),
    )
}

/// The ID of the live page a title names, by its number and its title there.
async fn page_id(database: &str, ns: i32, title: &str) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT page_id FROM view.page WHERE tenant = $1 AND ns = $2 AND title = $3
               AND NOT deleted",
            &[&TENANT, &ns, &title],
        )
        .await
        .unwrap()
        .get(0)
}

/// Erases the parts named of a page or a thread, by its ID.
pub(super) async fn erase_page(c: &mut Client, token: &str, id: i64, parts: Option<&[&str]>) {
    let mut body = ask(token);
    if let Some(parts) = parts {
        body["parts"] = json!(parts);
    }
    let r = c
        .rest("POST", &format!("/page/{id}/erase"), Some(body))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// 0008 §9.4 (A60; 0126 A67): a file imported again after an erasure takes back nothing
/// that was erased: a revision of the file is present where the page holds one of that
/// second whose text is erased, which says nothing else of what it was, and the job's
/// report counts it. It is so for one revision, for every revision of the page, and for
/// the pages deleted under the title, whose other revisions the file brings as a new page.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_file_imported_again_brings_no_erased_text() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("againerased").await;
    let libel = format!("A {LIBEL}.");
    let file = export_of(&[page_of(
        "Project:Again",
        4,
        &[
            ("2005-01-01T00:00:00Z", "Someone", &libel),
            ("2006-01-01T00:00:00Z", "Someone", "Fixed."),
            ("2007-01-01T00:00:00Z", "Another", "Now."),
        ],
    )]);
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(came_to(&r), (1, 3, 0, 0, 0), "{r}");
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(came_to(&r), (0, 0, 3, 0, 0), "{r}");
    assert!(r["job"]["counts"].get("erased").is_none(), "{r}");
    assert_eq!(told(&database).await, 1);

    let first = history(&mut alice, "Project:Again").await[0]["revid"]
        .as_u64()
        .unwrap();
    let record = record_of(&mut alice, first).await;
    let r = erase(&mut alice, record, ask(&token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(told(&database).await, 0);
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(told(&database).await, 0, "the erased text is written again");
    assert_eq!(came_to(&r), (0, 0, 3, 1, 0), "{r}");
    assert_eq!(r["import"][0]["erased"], 1, "{r}");
    assert_eq!(history(&mut anon, "Project:Again").await.len(), 3);
    // The job's own record says it, not only the answer.
    let job = r["job"]["id"].as_u64().unwrap();
    let j = alice.rest("GET", &format!("/jobs/{job}"), None).await;
    assert_eq!(j.body["counts"]["import"]["erased"], 1, "{}", j.body);

    // An author is minted for a revision that is written, so one whose name was erased is
    // not for those the page holds (0126 A61).
    let known = surrogates(&database).await;
    assert_eq!(known, 2);
    for key in ["actor:1", "actor:2"] {
        erase_surrogate(&mut alice, &database, &token, key).await;
    }
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(came_to(&r), (0, 0, 3, 1, 0), "{r}");
    assert_eq!(surrogates(&database).await, known, "a second surrogate");

    // Every text of the file, under one the page has had since: the latest is not erased
    // from under a page (01 §5.1).
    save(&mut alice, &token, "Project:Again", "Ours.").await;
    for r in &history(&mut alice, "Project:Again").await[1..3] {
        let record = record_of(&mut alice, r["revid"].as_u64().unwrap()).await;
        let r = erase(&mut alice, record, ask(&token)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(came_to(&r), (0, 0, 3, 3, 0), "{r}");
    assert_eq!(history(&mut anon, "Project:Again").await.len(), 4);

    // A page deleted, and then erased in part: its title is free, and what is left of the
    // file is a new page.
    let other = file.replace("Project:Again", "Project:Gone");
    let r = import_file(&mut alice, &token, false, &other).await;
    assert_eq!(came_to(&r), (1, 3, 0, 0, 0), "{r}");
    let first = history(&mut alice, "Project:Gone").await[0]["revid"]
        .as_u64()
        .unwrap();
    let record = record_of(&mut alice, first).await;
    let gone = page_id(&database, 4, "Gone").await;
    let r = alice
        .api_post(&format!(
            "action=delete&pageid={gone}&reason=x&token={}",
            enc(&token)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = erase(&mut alice, record, ask(&token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = import_file(&mut alice, &token, false, &other).await;
    assert_eq!(told(&database).await, 0, "the erased text is written again");
    assert_eq!(came_to(&r), (1, 2, 1, 1, 0), "{r}");
    let texts: Vec<Value> = history(&mut anon, "Project:Gone")
        .await
        .iter()
        .map(|r| r["slots"]["main"]["content"].clone())
        .collect();
    assert_eq!(texts, [json!("Fixed."), json!("Now.")]);
    let r = import_file(&mut alice, &token, false, &other).await;
    assert_eq!(came_to(&r), (0, 0, 3, 1, 0), "{r}");

    // A file with nothing but that brings no page, and is listed.
    let gone = page_id(&database, 4, "Gone").await;
    let r = alice
        .api_post(&format!(
            "action=delete&pageid={gone}&reason=x&token={}",
            enc(&token)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let alone = export_of(&[page_of(
        "Project:Gone",
        4,
        &[("2005-01-01T00:00:00Z", "Someone", &libel)],
    )]);
    let r = import_file(&mut alice, &token, false, &alone).await;
    assert_eq!(counted(&r), (0, 0, 0, 0, 0), "{r}");
    let reason = r["job"]["rejects"][0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.starts_with("`Gone` (ns 4)") && reason.contains("erased"),
        "{r}"
    );

    // One erased whole, its title with it, left nothing that says the file is its own.
    let id = page_id(&database, 4, "Again").await;
    erase_page(&mut alice, &token, id, None).await;
    let r = import_file(&mut alice, &token, false, &file).await;
    assert_eq!(came_to(&r), (1, 3, 0, 0, 0), "{r}");
}

/// 0008 §9.4 (A60): a file writes a time to the second, so a revision saved here is told
/// from the file's by its second and its text: the wiki's own export, imported onto the
/// page, writes nothing, a hidden or an erased text least of all, and neither do the
/// moves it writes as revisions. Two revisions of one second with one text count as one
/// where they are looked for, and are both written where the page has neither.
#[tokio::test(flavor = "multi_thread")]
async fn the_wikis_own_export_writes_nothing_again() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("againown").await;
    let held = save(&mut alice, &token, "Project:Own", &format!("A {LIBEL}.")).await;
    move_page(&mut alice, &token, "Project:Own", "Project:Own moved").await;
    save(&mut alice, &token, "Project:Own moved", "Fixed.").await;
    save(&mut alice, &token, "Project:Own moved", "Now.").await;
    let own = exported(&mut alice, "Project:Own moved").await;
    assert_eq!(own.matches(LIBEL).count(), 2, "{own}");
    let r = import_file(&mut alice, &token, false, &own).await;
    assert_eq!(came_to(&r), (0, 0, 4, 0, 0), "{r}");

    text_of_revision(&mut alice, &token, "hide", held).await;
    let r = import_file(&mut alice, &token, false, &own).await;
    assert_eq!(told(&database).await, 1, "the hidden text is written again");
    assert_eq!(came_to(&r), (0, 0, 4, 0, 0), "{r}");
    // An export that hides it has no text to compare, and its second says enough.
    let hiding = exported(&mut anon, "Project:Own moved").await;
    assert!(!hiding.contains(LIBEL), "{hiding}");
    let r = import_file(&mut alice, &token, false, &hiding).await;
    assert_eq!(came_to(&r), (0, 0, 4, 0, 0), "{r}");

    let record = record_of(&mut alice, held).await;
    let r = erase(&mut alice, record, ask(&token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = import_file(&mut alice, &token, false, &own).await;
    assert_eq!(told(&database).await, 0, "the erased text is written again");
    // The edit, and the move that showed its text.
    assert_eq!(came_to(&r), (0, 0, 4, 2, 0), "{r}");
    assert_eq!(history(&mut anon, "Project:Own moved").await.len(), 4);

    let twice = export_of(&[page_of(
        "Project:Twice",
        4,
        &[
            ("2005-01-01T00:00:00Z", "Someone", "Same."),
            ("2005-01-01T00:00:00Z", "Someone", "Same."),
        ],
    )]);
    let r = import_file(&mut alice, &token, false, &twice).await;
    assert_eq!(came_to(&r), (1, 2, 0, 0, 0), "{r}");
    let r = import_file(&mut alice, &token, false, &twice).await;
    assert_eq!(came_to(&r), (0, 0, 2, 0, 0), "{r}");
}

/// How many surrogates the tenant has.
pub(super) async fn surrogates(database: &str) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM view.actor WHERE tenant = $1 AND actor_key LIKE 'actor:%'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0)
}

/// Erases the raw value of the surrogate `key`.
pub(super) async fn erase_surrogate(c: &mut Client, database: &str, token: &str, key: &str) {
    let row = direct(database)
        .await
        .query_one(
            "SELECT r.partition, r.\"offset\" FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'actors' AND r.key = $2",
            &[&TENANT, &key],
        )
        .await
        .unwrap();
    let record = (
        u64::from_ne_bytes(row.get::<_, i64>(0).to_ne_bytes()),
        u64::try_from(row.get::<_, i64>(1)).unwrap(),
    );
    let r = erase(c, record, ask(token)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

/// Every thread, by its page ID and home.
pub(super) async fn threads(database: &str) -> Vec<(i64, i16, String)> {
    direct(database)
        .await
        .query(
            "SELECT page_id, target_kind, target_id FROM view.thread WHERE tenant = $1 ORDER BY 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// The talk pages an import converted, and those it found converted.
#[track_caller]
fn converted(r: &Value) -> (u64, u64) {
    let n = |k: &str| {
        r["job"]["talk"][k]
            .as_u64()
            .unwrap_or_else(|| panic!("{r}"))
    };
    (n("pages"), n("present"))
}

/// 10 §6.6 (0008 A60; 0090 §8; 0126 A67): a talk page of a file is converted once,
/// wherever its threads are now and whatever was erased of them: erased with its shell
/// left, moved to another page's talk page, or homed on a user whose name was erased,
/// for whom no second surrogate is minted. A thread erased whole left nothing to tell it
/// by.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_is_converted_once() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("againtalk").await;
    let signed = "[[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)";
    let talk = |title: &str, ns: i32, text: &str| {
        export_of(&[page_of(
            title,
            ns,
            &[("2005-01-02T14:02:00Z", "Someone", text)],
        )])
    };
    for subject in ["Shell", "Moved", "Whole", "Elsewhere"] {
        save(
            &mut alice,
            &token,
            &format!("Project:{subject}"),
            "Subject.",
        )
        .await;
    }
    let of = |subject: &str| {
        talk(
            &format!("Project talk:{subject}"),
            5,
            &format!("== {subject} ==\nA {LIBEL}. {signed}"),
        )
    };
    for subject in ["Shell", "Moved", "Whole"] {
        let r = import_file(&mut alice, &token, false, &of(subject)).await;
        assert_eq!(converted(&r), (1, 0), "{r}");
    }
    let made = threads(&database).await;
    assert_eq!(made.len(), 3);

    erase_page(&mut alice, &token, made[0].0, None).await;
    let r = import_file(&mut alice, &token, false, &of("Shell")).await;
    assert_eq!(converted(&r), (0, 1), "{r}");

    let to = page_id(&database, 4, "Elsewhere").await;
    let base: i64 = direct(&database)
        .await
        .query_one(
            "SELECT max(\"offset\") FROM log.record WHERE key = $1",
            &[&made[1].0.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{}/move", made[1].0),
            Some(json!({"target": {"kind": "page", "id": to}, "base": base, "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(threads(&database).await[1].2, to.to_string());
    let r = import_file(&mut alice, &token, false, &of("Moved")).await;
    assert_eq!(converted(&r), (0, 1), "{r}");
    assert_eq!(threads(&database).await.len(), 3);

    // A user's talk page, with a section no one signed: it has no comment's name.
    let user = talk(
        "User talk:Someone",
        3,
        &format!("== Unsigned ==\nA {LIBEL} of nobody's."),
    );
    let r = import_file(&mut alice, &token, false, &user).await;
    assert_eq!(converted(&r), (1, 0), "{r}");
    let home = threads(&database).await[3].2.clone();
    erase_surrogate(&mut alice, &database, &token, &home).await;
    let before = told(&database).await;
    let known = surrogates(&database).await;
    let r = import_file(&mut alice, &token, false, &user).await;
    assert_eq!(converted(&r), (0, 1), "{r}");
    assert_eq!(threads(&database).await.len(), 4);
    assert_eq!(told(&database).await, before);
    assert_eq!(surrogates(&database).await, known, "a second surrogate");

    erase_page(
        &mut alice,
        &token,
        made[2].0,
        Some(&["content", "text", "comment", "attestation"]),
    )
    .await;
    drain(&database).await;
    let r = import_file(&mut alice, &token, false, &of("Whole")).await;
    assert_eq!(converted(&r), (1, 0), "{r}");
}

/// 10 §6.6 (0008 A60; 0126 A77): a talk page's threads are looked for by whose talk page
/// they were made on, and not by a comment's name alone. A page that was deleted with its
/// talk page, or taken back with its import, is no page to an import, so its discussion
/// comes back with it; not where that would write an erased comment again, which the job
/// says. Where the talk page was left, or the page moved to another title since, the
/// discussion is still read there, and is not written a second time. And another wiki's
/// user of the same name has a talk page of their own, though one message was sent to both.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_talk_page_is_looked_for_where_it_was_made() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, mut anon) = moderated("whosetalk").await;
    let signed = "[[User:Someone|Someone]] 14:02, 2 January 2005 (UTC)";
    let at = "2005-01-02T14:02:00Z";
    let with_talk = |subject: &str| {
        let said = format!("== {subject} ==\nA {LIBEL}. {signed}");
        export_of(&[
            page_of(
                &format!("Project:{subject}"),
                4,
                &[(at, "Someone", "Subject.")],
            ),
            page_of(
                &format!("Project talk:{subject}"),
                5,
                &[(at, "Someone", said.as_str())],
            ),
        ])
    };

    // Deleted by hand with its talk page, and taken back with its job.
    for (subject, by_revert) in [("Deleted", false), ("Reverted", true)] {
        let r = import_file(&mut alice, &token, false, &with_talk(subject)).await;
        assert_eq!(converted(&r), (1, 0), "{subject}: {r}");
        let first = page_id(&database, 4, subject).await;
        if by_revert {
            let job = r["job"]["id"].as_u64().unwrap_or_else(|| panic!("{r}"));
            let r = alice
                .rest(
                    "POST",
                    &format!("/jobs/{job}/revert"),
                    Some(json!({"token": token})),
                )
                .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            super::put_back::run_job(&app).await;
        } else {
            let r = alice
                .api_post(&format!(
                    "action=delete&title=Project:{subject}&deletetalk=1&token={}",
                    enc(&token)
                ))
                .await;
            assert_eq!(r["error"], Value::Null, "{r}");
        }
        let r = import_file(&mut alice, &token, false, &with_talk(subject)).await;
        assert_eq!(converted(&r), (1, 0), "{subject}, again: {r}");
        let second = page_id(&database, 4, subject).await;
        assert_ne!(first, second, "{subject}");
        assert!(
            threads(&database)
                .await
                .iter()
                .any(|(_, _, home)| *home == second.to_string()),
            "{subject}: the discussion is on the new page"
        );
        // And once more: it is there now.
        let r = import_file(&mut alice, &token, false, &with_talk(subject)).await;
        assert_eq!(converted(&r), (0, 1), "{subject}, a third time: {r}");
    }

    // Deleted without its talk page, which is there for everyone still.
    let r = import_file(&mut alice, &token, false, &with_talk("Alone")).await;
    assert_eq!(converted(&r), (1, 0), "{r}");
    let r = alice
        .api_post(&format!(
            "action=delete&title=Project:Alone&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["error"], Value::Null, "{r}");
    let known = threads(&database).await;
    let left = known.last().expect("a thread").0;
    let r = anon.rest("GET", &format!("/thread/{left}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = import_file(&mut alice, &token, false, &with_talk("Alone")).await;
    assert_eq!(converted(&r), (0, 1), "{r}");
    assert_eq!(threads(&database).await, known, "written a second time");

    // A comment erased before the page was deleted.
    let r = import_file(&mut alice, &token, false, &with_talk("Erased")).await;
    assert_eq!(converted(&r), (1, 0), "{r}");
    let thread = threads(&database).await.last().expect("a thread").0;
    erase_page(&mut alice, &token, thread, None).await;
    let r = alice
        .api_post(&format!(
            "action=delete&title=Project:Erased&deletetalk=1&token={}",
            enc(&token)
        ))
        .await;
    assert_eq!(r["error"], Value::Null, "{r}");
    let before = told(&database).await;
    let r = import_file(&mut alice, &token, false, &with_talk("Erased")).await;
    assert_eq!(converted(&r), (0, 0), "{r}");
    assert!(
        r["job"]["talk"]["deferred"]
            .to_string()
            .contains("was erased here"),
        "{r}"
    );
    assert_eq!(told(&database).await, before, "an erased comment is back");

    // The page goes to another title, with its discussion, and leaves a redirect.
    let r = import_file(&mut alice, &token, false, &with_talk("Leaving")).await;
    assert_eq!(converted(&r), (1, 0), "{r}");
    move_page(&mut alice, &token, "Project:Leaving", "Project:Left").await;
    let known = threads(&database).await.len();
    let r = import_file(&mut alice, &token, false, &with_talk("Leaving")).await;
    assert_eq!(converted(&r), (0, 1), "{r}");
    assert_eq!(threads(&database).await.len(), known);

    // One message sent to the users of one name on two wikis, in one minute.
    let kim = |more: &str| {
        let said = format!("== News ==\nThe news. {signed}{more}");
        export_of(&[page_of(
            "User talk:Kim",
            3,
            &[(at, "Someone", said.as_str())],
        )])
    };
    let r = import_file_with(
        &mut alice,
        &token,
        &[("interwikiprefix", "enwiki")],
        &kim(""),
    )
    .await;
    assert_eq!(converted(&r), (1, 0), "{r}");
    let r = import_file_with(
        &mut alice,
        &token,
        &[("interwikiprefix", "dewiki")],
        &kim(&format!("\n\n== Hallo ==\nNur hier gesagt. {signed}")),
    )
    .await;
    assert_eq!(converted(&r), (1, 0), "another wiki's Kim: {r}");
}
