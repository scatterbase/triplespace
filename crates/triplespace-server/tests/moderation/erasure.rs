//! Erasure through `POST /record/{partition}/{offset}/erase` (01 §5; 0006 §7, A38; 03
//! §9.6): the parts go from the log, the history keeps the revision with its flags, the
//! stored text goes, a change set's later states are folded without it, the caches are
//! told, and the erasure is a log event.

use super::battery::conditional;
use super::erasure_copies::{close, title_of};
use super::moves::{moderated, save};
use super::waits::page_id;
use super::*;

/// Runs the projection worker until no queued work is left: composition, resolution and
/// RDF follow an erasure there.
pub(super) async fn drain(database: &str) {
    triplespace_cli::worker::run(triplespace_cli::worker::WorkerCommand::Run(
        triplespace_cli::worker::Run {
            at: triplespace_cli::worker::At {
                database: database.to_string(),
            },
            workers: 1,
            until_idle: true,
            idle_ms: 10,
        },
    ))
    .await
    .expect("the worker runs until idle");
}

/// [`common::rebuilds_alike`] of the tenant these tests are at.
pub(super) async fn rebuilds_alike(database: &str) {
    common::rebuilds_alike(database, TENANT).await;
}

/// [`rebuilds_alike`], where a rebuild leaves work for the worker: it queues the
/// statements an inverse rule projects (06 §7.5), so the views are compared once the
/// worker has run.
pub(super) async fn rebuilds_alike_once_worked(database: &str) {
    let before = common::views(database, TENANT).await;
    common::rebuild(database).await;
    drain(database).await;
    common::alike(&before, &common::views(database, TENANT).await);
}

/// The record of a revision, as `rvprop=record` names it.
pub(super) async fn record_of(c: &mut Client, revid: u64) -> (u64, u64) {
    let r = c
        .api(&format!(
            "action=query&prop=revisions&revids={revid}&rvprop=ids|record"
        ))
        .await;
    let rec = &r["query"]["pages"][0]["revisions"][0]["record"];
    (
        rec["partition"].as_u64().unwrap_or_else(|| {
            rec["partition"]
                .as_str()
                .expect("a partition")
                .parse()
                .unwrap()
        }),
        rec["offset"].as_u64().expect("an offset"),
    )
}

/// The history of `Project:Erased`, oldest first.
async fn history(c: &mut Client) -> Value {
    c.api("action=query&prop=revisions&titles=Project:Erased&rvprop=ids|comment|user|flags&rvlimit=10&rvdir=newer")
        .await
}

pub(super) async fn erase(c: &mut Client, record: (u64, u64), body: Value) -> Reply {
    c.rest(
        "POST",
        &format!("/record/{}/{}/erase", record.0, record.1),
        Some(body),
    )
    .await
}

/// 0006 §7 (A38); 01 §5.1–5.3; 09 §6.6; 03 §9.6 items 1, 3 and 5: an erasure of a page
/// revision's comment and then its text leaves the revision in the history, flagged
/// `commenthidden`, `texthidden` and `erased`, with neither comment nor text for anyone;
/// its stored text goes; the page's generation moves and its tag is queued; the log
/// shows the parts erased; the erasure is an `erase/erase` event; a rebuild derives the
/// same. A page record's `content`, its operation, is refused, and so are the text of the
/// page's latest revision and a caller without `ts-erase`.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erasure_leaves_the_revision_and_takes_its_parts() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasure").await;
    grant(&app, "Alice", "suppress").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let mut revids = Vec::new();
    let mut page = 0;
    for (text, summary) in [
        ("A libel.", "libellous summary"),
        ("Fixed.", "fix"),
        ("Fixed again.", "again"),
    ] {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:Erased&text={}&summary={}&token={t}",
                enc(text),
                enc(summary)
            ))
            .await;
        revids.push(e["edit"]["newrevid"].as_u64().expect("a revision"));
        page = e["edit"]["pageid"].as_u64().expect("a page");
    }
    let first = record_of(&mut alice, revids[0]).await;
    let latest = record_of(&mut alice, revids[2]).await;
    let db = direct(&database).await;
    let generation = || async {
        db.query_one(
            "SELECT generation FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&TENANT, &i64::try_from(page).unwrap()],
        )
        .await
        .unwrap()
        .get::<_, i32>(0)
    };
    let before = generation().await;

    // Without `ts-erase`, refused; with no reason, refused.
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let bt = bob.csrf().await;
    let r = erase(
        &mut bob,
        first,
        json!({"reason": "privacy", "authority": "ticket:1", "token": bt}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = erase(
        &mut alice,
        first,
        json!({"authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = erase(
        &mut alice,
        first,
        json!({"reason": "whim", "authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.body["code"], "ts-erase-reason", "{}", r.body);
    // 01 §5.1 (0006 A58, A61): each refusal answers its code.
    let ask = json!({"reason": "privacy", "authority": "ticket:1", "token": at});
    let r = erase(
        &mut alice,
        first,
        json!({"parts": ["nonsense"], "reason": "privacy", "authority": "ticket:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-part", "{}", r.body);
    let r = erase(&mut alice, (first.0, 999_999), ask.clone()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-no-record", "{}", r.body);
    // 0126 §2 (A29, A31): the route reaches the tenant's `local`, `pages`, `actors`, `log` and
    // `config`; any other partition, another tenant's included, is refused.
    let other: i64 = db
        .query_one(
            "SELECT partition FROM log.partition
             WHERE NOT (tenant = $1 AND name IN ('local', 'pages', 'actors', 'log', 'config'))
             ORDER BY partition LIMIT 1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let r = erase(
        &mut alice,
        (u64::from_ne_bytes(other.to_ne_bytes()), 0),
        ask.clone(),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-partition", "{}", r.body);
    // 01 §5.1: the `site` setting `erasure.reasons` adds a class beside the four.
    let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
    let set = alice
        .rest(
            "PATCH",
            "/settings",
            Some(json!({"set": {"erasure.reasons": ["retention"]}, "base": base, "token": at})),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);

    // The comment, under the class the site added.
    let r = erase(
        &mut alice,
        first,
        json!({"parts": ["comment"], "reason": "retention", "authority": "ticket:1",
               "comment": "personal data", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]));
    let erase_offset = r.body["erase"]["offset"].as_u64().unwrap();
    // An `erase` record is not a revision.
    let r = erase(&mut alice, (first.0, erase_offset), ask.clone()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-not-revision", "{}", r.body);
    let h = history(&mut bob).await;
    let revs = h["query"]["pages"][0]["revisions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(revs.len(), 3, "the revision stays in the history: {h}");
    assert_eq!(revs[0]["commenthidden"], true, "{h}");
    assert_eq!(revs[0]["erased"], true, "{h}");
    assert!(revs[0].get("comment").is_none(), "{h}");
    assert!(revs[1].get("erased").is_none(), "{h}");
    // Alice, who holds every right, does not read it either: it no longer exists.
    let h = history(&mut alice).await;
    assert!(
        !h.to_string().contains("libellous summary"),
        "gone for administrators too: {h}"
    );
    assert!(generation().await > before, "the page's generation moves");
    let tags: Vec<String> = db
        .query(
            "SELECT tag FROM ops.purge WHERE tenant = $1 AND reason = 'erase' AND \"offset\" = $2",
            &[&TENANT, &i64::try_from(erase_offset).unwrap()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    // 03 §9.6 steps 2 and 3: the page's tag, and the record's, by which L1 deletes the
    // record's `d:` keys and L2 the answers about it; the tenant's suggestion lists',
    // which an erasure that reaches a page queues as one that reaches an entity does
    // (0119 A15); and the tenant's own, for the answers about something else or about
    // nothing that held what was erased (0126 A54).
    let mut tags = tags;
    tags.sort();
    assert_eq!(
        tags,
        [
            format!("page:{page}"),
            format!("record:{}:{}", first.0, first.1),
            format!("suggest:{TENANT}"),
            format!("tenant:{TENANT}")
        ],
        "its tags are queued"
    );

    // A page record's content sets its title: refused.
    let r = erase(
        &mut alice,
        first,
        json!({"parts": ["content"], "reason": "legal", "authority": "notice:7", "token": at}),
    )
    .await;
    assert_eq!(r.body["code"], "ts-erase-structural", "{}", r.body);

    // The text: the stored text goes, and the history says so.
    let r = erase(
        &mut alice,
        first,
        json!({"parts": ["text"], "reason": "legal", "authority": "notice:7", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let c = alice
        .api(&format!(
            "action=query&prop=revisions&revids={}&rvprop=ids|content|flags&rvslots=main",
            revids[0]
        ))
        .await;
    let rev = &c["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["texthidden"], true, "{c}");
    assert_eq!(rev["erased"], true, "{c}");
    assert!(!c.to_string().contains("A libel."), "{c}");
    let stored: i64 = db
        .query_one(
            "SELECT count(state) FROM view.entity_revision WHERE partition = $1 AND \"offset\" = $2",
            &[
                &triplespace_db::ids::partition_to_db(first.0),
                &i64::try_from(first.1).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 0, "the revision's stored text goes");
    // 01 §5.3: the activity row carries each erased part's MediaWiki bit and its erased
    // bit beside it: the comment (2 | 32) and now the text (1 | 16), never the user's.
    let visibility: i16 = db
        .query_one(
            "SELECT visibility FROM view.activity WHERE partition = $1 AND \"offset\" = $2",
            &[
                &triplespace_db::ids::partition_to_db(first.0),
                &i64::try_from(first.1).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        visibility & (1 | 2 | 4 | 16 | 32 | 64),
        1 | 2 | 16 | 32,
        "{visibility:#b}"
    );
    let h = history(&mut bob).await;
    assert_eq!(
        h["query"]["pages"][0]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "still in the history: {h}"
    );
    // The record route shows both parts erased, and the page reads on.
    let rec = alice
        .rest("GET", &format!("/record/{}/{}", first.0, first.1), None)
        .await;
    assert_eq!(rec.status, StatusCode::OK, "{}", rec.body);
    let text = rec.body.to_string();
    assert!(text.contains("erased"), "{text}");
    let now = alice
        .api("action=query&prop=revisions&titles=Project:Erased&rvprop=content&rvslots=main")
        .await;
    assert!(now.to_string().contains("Fixed again."), "{now}");

    // The latest revision's text is the page's, and is refused; its comment is not.
    let r = erase(
        &mut alice,
        latest,
        json!({"parts": ["text"], "reason": "legal", "authority": "notice:7", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-current");
    let r = erase(
        &mut alice,
        latest,
        json!({"parts": ["comment"], "reason": "privacy", "authority": "ticket:2", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Each erasure is a log event everyone sees, without its reason class or authority.
    let log = bob.api("action=query&list=logevents&letype=erase").await;
    let events = log["query"]["logevents"].as_array().unwrap();
    assert_eq!(events.len(), 3, "{log}");
    assert!(events.iter().all(|e| e["action"] == "erase"), "{log}");
    let text = log.to_string();
    assert!(
        !text.contains("ticket:1") && !text.contains("notice:7"),
        "the authority is ts-viewerasures': {log}"
    );

    // What the erasures wrote is what a rebuild derives from the log (01 §5.3): the page
    // keeps its title and all three revisions.
    let before = history(&mut alice).await;
    rebuilds_alike(&database).await;
    let after = history(&mut alice).await;
    assert_eq!(after, before, "a rebuild keeps the history");
    assert_eq!(
        after["query"]["pages"][0]["revisions"]
            .as_array()
            .map(Vec::len),
        Some(3),
        "{after}"
    );
}

/// 0006 §7 (A38); 01 §5.3 "Later records": a change set's content erased takes what it
/// did out of every state after it, as a rebuild would fold them: an item's label set in
/// a revision that is erased goes back to the label before it, while a later revision's
/// description stays. The history keeps the revision, attributed to no one when its
/// attestation goes too.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erased_change_set_leaves_the_later_states() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasefold").await;
    grant(&app, "Alice", "suppress").await;
    let t = alice.csrf().await;
    let at = alice.csrf().await;
    let q = item(&mut alice, "Fine", &enc(&t)).await;
    let fine =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    set_label(&mut alice, &t, &q, "Libel").await;
    let libel =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    let desc = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Kept&token={}",
            enc(&t)
        ))
        .await;
    assert!(desc.get("error").is_none(), "{desc}");
    let record = record_of(&mut alice, libel).await;

    let r = erase(
        &mut alice,
        record,
        json!({"reason": "legal", "authority": "notice:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["content", "comment", "attestation"])
    );
    drain(&database).await;

    let got = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    let entity = &got["entities"][&q];
    assert_eq!(entity["labels"]["en"]["value"], "Fine", "{got}");
    assert_eq!(entity["descriptions"]["en"]["value"], "Kept", "{got}");
    assert!(!got.to_string().contains("Libel"), "{got}");

    let hist = alice
        .api(&format!(
            "action=query&prop=revisions&revids={libel}&rvprop=ids|user|comment|flags"
        ))
        .await;
    let rev = &hist["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["erased"], true, "{hist}");
    assert_eq!(rev["userhidden"], true, "{hist}");
    assert_eq!(rev["texthidden"], true, "{hist}");
    assert!(rev.get("user").is_none(), "{hist}");
    let db = direct(&database).await;
    // 01 §5.3: the attestation's bits in the activity row, the user's (4) and its erased
    // bit (64), not only the flag the API derives from them.
    let erased = record_of(&mut alice, libel).await;
    let visibility: i16 = db
        .query_one(
            "SELECT visibility FROM view.activity WHERE partition = $1 AND \"offset\" = $2",
            &[
                &triplespace_db::ids::partition_to_db(erased.0),
                &i64::try_from(erased.1).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(visibility & (4 | 64), 4 | 64, "{visibility:#b}");
    let states: i64 = db
        .query_one(
            "SELECT count(*) FROM view.entity_revision WHERE tenant = $1 AND entity_id = $2",
            &[&TENANT, &q],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(states, 2, "the erased revision has no state, the others do");
    let tags: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.purge WHERE tenant = $1 AND reason = 'erase' AND tag = $2",
            &[&TENANT, &format!("entity:{q}")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(tags, 1, "the entity's tag is queued");

    // 01 §7 (0006 A41): a write on a base before the erased change set cannot be patched,
    // since what that one touched can no longer be told, though a French description
    // touches nothing the English label and description did: an edit conflict.
    let stale = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=fr&value=Bien&baserevid={fine}&token={}",
            enc(&t)
        ))
        .await;
    assert_eq!(stale["error"]["code"], "editconflict", "{stale}");

    // What the erasure wrote is what a rebuild derives from the log (01 §5.3).
    rebuilds_alike(&database).await;
}

/// 0006 §7 (A38); 01 §5.3: erasing the content of an entity's newest change set takes the
/// entity back to the state before it, and the version cursor with it: the local graph's
/// `entity_source` row names the change set before, with that one's content hash, as a
/// rebuild derives it.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_newest_change_set_moves_the_cursor_back() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasenewest").await;
    grant(&app, "Alice", "suppress").await;
    let t = alice.csrf().await;
    let at = alice.csrf().await;
    let q = item(&mut alice, "Fine", &enc(&t)).await;
    set_label(&mut alice, &t, &q, "Newest libel").await;
    let newest =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    let record = record_of(&mut alice, newest).await;
    let r = erase(
        &mut alice,
        record,
        json!({"parts": ["content"], "reason": "legal", "authority": "notice:3", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    drain(&database).await;

    let got = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(
        got["entities"][&q]["labels"]["en"]["value"], "Fine",
        "{got}"
    );
    assert!(!got.to_string().contains("Newest libel"), "{got}");
    let cursor: i64 = direct(&database)
        .await
        .query_one(
            "SELECT \"offset\" FROM view.entity_source
             WHERE tenant = $1 AND entity_id = $2 AND graph = 'local'",
            &[&TENANT, &q],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        u64::try_from(cursor).unwrap() < record.1,
        "the cursor names the change set before the erased one"
    );
    rebuilds_alike(&database).await;
}

/// The `erase` route of an entity or a page, by subject.
async fn erase_subject(c: &mut Client, path: &str, body: Value) -> Reply {
    c.rest("POST", &format!("{path}/erase"), Some(body)).await
}

/// 0006 A39; 01 §5.1, §5.3: `POST /entity/{id}/erase` takes every change set of the
/// entity. Naming only comments leaves it standing with its summaries gone; naming
/// content without the rest is refused; naming nothing takes it all, so that the entity is
/// gone from every view, as a rebuild leaves it, while another entity stays. The `erase`
/// record names the key, carries none, and is the entity's log event.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_entity_erased_by_key_is_gone() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasekey").await;
    // 03 §9.6 step 2: with a Valkey, the entity is kept in L1 and its keys go with it.
    let l1 = super::l1::with_l1(&app, &database).await;
    let t = alice.csrf().await;
    let q = item(&mut alice, "Libellous item", &enc(&t)).await;
    let desc = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Defamatory&summary={}&token={}",
            enc("a doxxing summary"),
            enc(&t)
        ))
        .await;
    assert!(desc.get("error").is_none(), "{desc}");
    let kept = item(&mut alice, "Kept item", &enc(&t)).await;
    let path = format!("/entity/{q}");
    let body = |parts: Option<Value>, token: &str| {
        let mut b = json!({"reason": "privacy", "authority": "ticket:12", "token": token});
        if let Some(p) = parts {
            b["parts"] = p;
        }
        b
    };

    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let bt = bob.csrf().await;
    let r = erase_subject(&mut bob, &path, body(None, &bt)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let r = erase_subject(&mut alice, "/entity/Q999", body(None, &at)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    // An entity that is not here answers as on every route (0006 A61).
    assert_eq!(r.body["code"], "entity-not-found", "{}", r.body);
    // A keyed entity is not erased by subject yet (01 §5.1; 0006 A58).
    let r = erase_subject(
        &mut alice,
        "/entity/domain:en.wikipedia.org",
        body(None, &at),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-keyed", "{}", r.body);
    let r = erase_subject(&mut alice, &path, body(Some(json!(["content"])), &at)).await;
    assert_eq!(r.body["code"], "ts-erase-subject-parts", "{}", r.body);

    let hist_url =
        format!("action=query&prop=revisions&titles=Item:{q}&rvprop=ids|comment|flags&rvlimit=10");
    let before = alice.api(&hist_url).await;
    assert!(
        before.to_string().contains("doxxing"),
        "seen first: {before}"
    );

    // Summaries alone: the entity stands.
    let r = erase_subject(&mut alice, &path, body(Some(json!(["comment"])), &at)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]));
    let got = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(
        got["entities"][&q]["descriptions"]["en"]["value"], "Defamatory",
        "{got}"
    );
    let hist = alice.api(&hist_url).await;
    assert!(!hist.to_string().contains("doxxing"), "{hist}");
    // The entity is still edited at its latest revision: the `erase` record carries no
    // key, so it is no newer record for an edit's base to conflict with.
    let base = got["entities"][&q]["lastrevid"].as_u64().unwrap();
    let edit = alice
        .api_post(&format!(
            "action=wbsetdescription&id={q}&language=en&value=Still&baserevid={base}&token={}",
            enc(&t)
        ))
        .await;
    assert!(edit.get("error").is_none(), "{edit}");

    // Everything: the entity is gone.
    let kept_key = match &l1 {
        Some(l1) => {
            alice.api(&format!("action=wbgetentities&ids={q}")).await;
            let k = super::l1::e_key(l1, &database, &q).await;
            assert!(l1.get(&k).await.is_some(), "kept in L1 before the erasure");
            Some(k)
        }
        None => None,
    };
    let r = erase_subject(&mut alice, &path, body(None, &at)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["content", "comment", "attestation"])
    );
    drain(&database).await;
    let got = alice
        .api(&format!("action=wbgetentities&ids={q}|{kept}"))
        .await;
    assert!(got["entities"][&q].get("missing").is_some(), "{got}");
    assert_eq!(
        got["entities"][&kept]["labels"]["en"]["value"], "Kept item",
        "{got}"
    );
    let found = alice
        .api("action=wbsearchentities&search=Libellous&language=en&type=item")
        .await;
    assert!(!found.to_string().contains(&q), "{found}");
    let db = direct(&database).await;
    let keyless: i64 = db
        .query_one(
            "SELECT count(*) FROM log.record WHERE payload_type = 'scatter:v0/erase' AND key IS NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(keyless, 2, "neither `erase` record is filed under the key");
    // 01 §5.2: each target row records the `erase` record that erased it last, and its
    // `erased` mask every part either erasure took; nothing else is marked.
    let marked = db
        .query(
            "SELECT r.key, r.erased, r.erased_by, (SELECT max(e.\"offset\") FROM log.record e
               WHERE e.partition = r.partition AND e.payload_type = 'scatter:v0/erase')
             FROM log.record r
             WHERE r.payload_type = 'scatter:v0/changeset' AND r.erased_by IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    assert!(marked.len() >= 2, "the creation and the description edit");
    let first_key: String = marked[0].get(0);
    for row in &marked {
        assert_eq!(row.get::<_, String>(0), first_key, "only the erased entity");
        assert_eq!(
            row.get::<_, i16>(1),
            0b111,
            "content, comment and attestation"
        );
        assert_eq!(
            row.get::<_, Option<i64>>(2),
            row.get::<_, Option<i64>>(3),
            "erased_by is the last `erase` record"
        );
    }
    let log = alice.api("action=query&list=logevents&letype=erase").await;
    assert_eq!(
        log["query"]["logevents"].as_array().map(Vec::len),
        Some(2),
        "{log}"
    );
    let r = erase_subject(&mut alice, &path, body(None, &at)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "gone: {}", r.body);
    assert_eq!(r.body["code"], "entity-not-found", "{}", r.body);
    if let (Some(l1), Some(k)) = (&l1, &kept_key) {
        super::l1::purge_l1(&app, l1).await;
        assert!(
            l1.get(k).await.is_none(),
            "the erasure's purge deleted its key"
        );
    }
    rebuilds_alike(&database).await;
}

/// 0006 A39; 01 §5.1, §5.3: `POST /page/{id}/erase` takes every revision of the page, its
/// creation, which carries no key, included. Naming text without content is refused;
/// naming nothing takes the page: its title, links, categories and search text go, a
/// redirect to it no longer resolves, its title may be created again under a new page ID,
/// and a rebuild leaves the same.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_page_erased_by_key_is_gone() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasepage").await;
    grant(&app, "Alice", "suppress").await;
    let t = enc(&alice.csrf().await);
    let at = alice.csrf().await;
    let mut page = 0;
    for text in [
        "A libel. [[Project:Target]] [[Category:Libels]]",
        "A worse libel. [[Project:Target]] [[Category:Libels]]",
    ] {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:Gone&text={}&summary=libel&token={t}",
                enc(text)
            ))
            .await;
        page = e["edit"]["pageid"].as_u64().expect("a page");
    }
    for (title, text) in [
        ("Project:Pointer", "#REDIRECT [[Project:Gone]]"),
        ("Project:Stays", "Unrelated."),
    ] {
        let e = alice
            .api_post(&format!(
                "action=edit&title={title}&text={}&token={t}",
                enc(text)
            ))
            .await;
        assert!(e.get("error").is_none(), "{e}");
    }
    let path = format!("/page/{page}");
    let seen = (
        alice
            .api("action=query&list=categorymembers&cmtitle=Category:Libels")
            .await,
        alice
            .api("action=query&list=search&srsearch=libel&srnamespace=4")
            .await,
    );
    assert!(
        seen.0.to_string().contains("Gone") && seen.1.to_string().contains("Gone"),
        "seen first: {seen:?}"
    );
    let r = erase_subject(
        &mut alice,
        &path,
        json!({"parts": ["text"], "reason": "legal", "authority": "court:1", "token": at}),
    )
    .await;
    assert_eq!(r.body["code"], "ts-erase-subject-parts", "{}", r.body);

    let r = erase_subject(
        &mut alice,
        &path,
        json!({"reason": "legal", "authority": "court:1", "comment": "a court order", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["content", "text", "comment", "attestation"])
    );
    let gone = alice
        .api("action=query&titles=Project:Gone&prop=info|categories|links")
        .await;
    assert_eq!(gone["query"]["pages"][0]["missing"], true, "{gone}");
    let members = alice
        .api("action=query&list=categorymembers&cmtitle=Category:Libels")
        .await;
    assert!(!members.to_string().contains("Gone"), "{members}");
    let found = alice
        .api("action=query&list=search&srsearch=libel&srnamespace=4")
        .await;
    assert!(!found.to_string().contains("Gone"), "{found}");
    let stays = alice
        .api("action=query&titles=Project:Stays&prop=info")
        .await;
    assert!(
        stays["query"]["pages"][0].get("missing").is_none(),
        "{stays}"
    );
    let db = direct(&database).await;
    let broken: Option<i64> = db
        .query_one(
            "SELECT r.target_page_id FROM view.redirect r JOIN view.page p USING (tenant, page_id)
             WHERE r.tenant = $1 AND p.title = 'Pointer'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(broken, None, "the redirect no longer resolves");
    let log = alice
        .api("action=query&list=logevents&letype=erase&leprop=ids|type|comment|details")
        .await;
    assert!(log.to_string().contains("a court order"), "{log}");
    rebuilds_alike(&database).await;

    // The title is free again, under a new page ID.
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Gone&text={}&token={t}",
            enc("A fresh page.")
        ))
        .await;
    let again = e["edit"]["pageid"].as_u64().expect("a page");
    assert_ne!(again, page, "a page ID is never reused");
    let r = erase_subject(
        &mut alice,
        &path,
        json!({"reason": "legal", "authority": "court:1", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "gone: {}", r.body);
    // A page that is not here answers as on every route (09 §5.3; 0006 A61).
    assert_eq!(r.body["code"], "ts-no-page", "{}", r.body);
    rebuilds_alike(&database).await;
}

/// A page to talk on, a thread on it whose opening post links `Project:Target`, a reply
/// that links `Project:Libelled`, and a reply to that: the thread, its three posts'
/// revision IDs, and its talk page.
pub(super) async fn a_thread(alice: &mut Client, at: &str) -> (u64, [u64; 3], u64) {
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open.&token={}",
            enc(at)
        ))
        .await;
    let page = e["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": page}, "subject": "A subject",
                "text": "First post. [[Project:Target]]", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let first = r.body["revid"].as_u64().unwrap();
    let mut posts = [first, 0, 0];
    for (i, (parent, text)) in [(first, "A libel. [[Project:Libelled]]"), (0, "A reply.")]
        .into_iter()
        .enumerate()
    {
        let parent = if parent == 0 { posts[1] } else { parent };
        let r = alice
            .rest(
                "POST",
                &format!("/thread/{thread}/post"),
                Some(json!({"inReplyTo": parent, "text": text, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        posts[i + 1] = r.body["revid"].as_u64().unwrap();
    }
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    let talk = read.body["home"]["talk_page_id"].as_u64().unwrap();
    (thread, posts, talk)
}

/// The titles a thread's posts link, from `view.page_link`.
pub(super) async fn thread_links(database: &str, thread: u64) -> Vec<String> {
    direct(database)
        .await
        .query(
            "SELECT target_id FROM view.page_link
             WHERE tenant = $1 AND from_page = $2 ORDER BY 1",
            &[&TENANT, &i64::try_from(thread).unwrap()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect()
}

/// Each post's author in `view.post`, by revision ID.
async fn post_authors(database: &str, thread: u64) -> Vec<(u64, bool)> {
    direct(database)
        .await
        .query(
            "SELECT revid, actor IS NOT NULL FROM view.post
             WHERE tenant = $1 AND thread_id = $2 ORDER BY 1",
            &[&TENANT, &i64::try_from(thread).unwrap()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (u64::try_from(r.get::<_, i64>(0)).unwrap(), r.get(1)))
        .collect()
}

/// 14 §1.5; 16 §6.3; 01 §5.1 (0019 A43; 0006 A63): `POST /record/{partition}/{offset}/erase`
/// takes a post's text and leaves the post in its place, with its reply under it; the
/// links its text wrote go and the other posts' stay. A thread record's `content`, its
/// operation, is refused, and so is the attestation of the record that minted the
/// thread's title. With no parts named a post loses its text, summary and author, and the
/// opening record keeps its attestation. A rebuild derives the same.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_posts_text_is_erased_and_the_post_keeps_its_place() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasepost").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let (thread, [first, libel, reply], talk) = a_thread(&mut alice, &at).await;
    let body = |parts: Option<Value>| {
        let mut b = json!({"reason": "legal", "authority": "court:3", "token": at});
        if let Some(p) = parts {
            b["parts"] = p;
        }
        b
    };
    assert_eq!(
        thread_links(&database, thread).await.len(),
        2,
        "both posts' links"
    );

    let opening = record_of(&mut alice, first).await;
    let target = record_of(&mut alice, libel).await;
    let r = erase(&mut alice, target, body(Some(json!(["content"])))).await;
    assert_eq!(r.body["code"], "ts-erase-structural", "{}", r.body);
    let r = erase(&mut alice, opening, body(Some(json!(["attestation"])))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-structural", "{}", r.body);

    // The text alone.
    let talk_purges = || {
        let database = database.clone();
        async move {
            direct(&database)
                .await
                .query_one(
                    "SELECT count(*) FROM ops.purge
                      WHERE tenant = $1 AND reason = 'erase' AND tag = $2",
                    &[&TENANT, &format!("page:{talk}")],
                )
                .await
                .unwrap()
                .get::<_, i64>(0)
        }
    };
    assert_eq!(talk_purges().await, 0);
    let r = erase(&mut alice, target, body(Some(json!(["text"])))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["text"]), "{}", r.body);
    // 0019 A45: the talk page that lists the thread draws its posts, so its cached
    // answers go too.
    assert_eq!(talk_purges().await, 1, "the talk page's tag is queued");
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let shown = read.body.to_string();
    assert!(!shown.contains("A libel"), "the text is gone: {shown}");
    assert!(
        shown.contains("First post.") && shown.contains("A reply."),
        "{shown}"
    );
    assert!(
        shown.contains(&libel.to_string()),
        "the post keeps its place: {shown}"
    );
    // The page draws the post as removed, in its place (16 §6.1).
    let title = read.body["title"].as_str().unwrap().replace(' ', "_");
    let mut site = Client {
        router: alice
            .router
            .clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(alice.router.clone()),
            ))),
        cookie: alice.cookie.clone(),
    };
    let page = site
        .send("GET", &format!("/wiki/Thread:{title}"), None, None, &[])
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let html = page.body.as_str().unwrap_or_default();
    assert!(html.contains("(comment removed)"), "a tombstone: {html}");
    assert!(!html.contains("A libel"), "{html}");
    assert!(
        html.contains("First post.") && html.contains("A reply."),
        "{html}"
    );
    let links = thread_links(&database, thread).await;
    assert_eq!(links.len(), 1, "the erased text's link went: {links:?}");
    assert!(links[0].ends_with("Target"), "{links:?}");
    assert!(
        post_authors(&database, thread)
            .await
            .iter()
            .all(|(_, a)| *a),
        "every post still has its author"
    );

    // No parts named: the reply loses its author too; the opening record keeps the
    // attestation that holds the thread's title and talk page.
    let replied = record_of(&mut alice, reply).await;
    let r = erase(&mut alice, replied, body(None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["text", "comment", "attestation"]),
        "{}",
        r.body
    );
    let r = erase(&mut alice, opening, body(None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["text", "comment"]),
        "{}",
        r.body
    );
    assert_eq!(
        post_authors(&database, thread).await,
        [(first, true), (libel, true), (reply, false)]
    );
    assert!(thread_links(&database, thread).await.is_empty());
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["subject"], "A subject", "{}", read.body);
    assert!(
        !read.body.to_string().contains("First post."),
        "{}",
        read.body
    );
    let log = alice.api("action=query&list=logevents&letype=erase").await;
    assert_eq!(
        log["query"]["logevents"].as_array().map(Vec::len),
        Some(3),
        "{log}"
    );
    rebuilds_alike(&database).await;
}

/// 14 §1.6; 01 §5.3 (0019 A43): a post's text is its latest `edit`'s. Erasing that edit's
/// text leaves the post without text, not with what it said before, and the thread's
/// links are those of the text that is left. An `edit` mints nothing, so its attestation
/// goes too where no parts are named. A rebuild derives the same, before and after the
/// whole thread is erased.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_edit_leaves_its_post_without_text() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("eraseedit").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let (thread, [_, libel, _], _) = a_thread(&mut alice, &at).await;
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    let base = read.body["base"].as_u64().expect("a base");
    let r = alice
        .rest(
            "PUT",
            &format!("/thread/{thread}/post/{libel}"),
            Some(
                json!({"text": "A worse libel. [[Project:Worse]]", "base": base,
                "summary": "sharper", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let edit = r.body["revid"].as_u64().expect("the edit's revision");
    let links = thread_links(&database, thread).await;
    assert_eq!(links.len(), 2, "{links:?}");
    assert!(links.iter().any(|l| l.ends_with("Worse")), "{links:?}");
    assert!(!links.iter().any(|l| l.ends_with("Libelled")), "{links:?}");

    let record = record_of(&mut alice, edit).await;
    let r = erase(
        &mut alice,
        record,
        json!({"reason": "legal", "authority": "court:4", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["text", "comment", "attestation"]),
        "{}",
        r.body
    );
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let shown = read.body.to_string();
    assert!(!shown.contains("A worse libel"), "{shown}");
    assert!(
        !shown.contains("A libel."),
        "the post does not go back to what it said before: {shown}"
    );
    assert!(
        shown.contains("First post.") && shown.contains("A reply."),
        "{shown}"
    );
    let links = thread_links(&database, thread).await;
    assert_eq!(links.len(), 1, "{links:?}");
    assert!(links[0].ends_with("Target"), "{links:?}");
    rebuilds_alike(&database).await;

    let r = erase_subject(
        &mut alice,
        &format!("/page/{thread}"),
        json!({"reason": "legal", "authority": "court:4", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(thread_links(&database, thread).await.is_empty());
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.body["subject"], "A subject", "{}", read.body);
    assert!(
        !read.body.to_string().contains("First post."),
        "{}",
        read.body
    );
    rebuilds_alike(&database).await;
}

/// 01 §5.1; 14 §1.5 (0019 A43; 0006 A63): `POST /page/{id}/erase` on a thread takes what
/// its posts said, their summaries and their authors, and leaves its shell: the subject,
/// the tree, and its place on its talk page. The record that minted its title keeps its
/// attestation. Naming its `content`, which would leave no shell, is refused. One `erase`
/// record does it, and a rebuild derives the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_erased_by_subject_keeps_its_shell() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasethread").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let (thread, [first, libel, reply], talk) = a_thread(&mut alice, &at).await;
    // 03 §9.6 step 2: with a Valkey, the thread is kept in L1 and its keys go with the text.
    let l1 = super::l1::with_l1(&app, &database).await;
    let kept = match &l1 {
        Some(l1) => {
            alice.rest("GET", &format!("/thread/{thread}"), None).await;
            let keys = l1
                .keys_matching(&format!("c{}:{TENANT}:th:{thread}:*", l1.epoch()))
                .await
                .unwrap();
            assert!(!keys.is_empty(), "the thread was kept");
            keys
        }
        None => Vec::new(),
    };
    let path = format!("/page/{thread}");
    let body = |parts: Option<Value>| {
        let mut b = json!({"reason": "privacy", "authority": "ticket:9", "token": at});
        if let Some(p) = parts {
            b["parts"] = p;
        }
        b
    };

    // A thread's `content` goes only with the rest of it (0006 A64).
    for parts in [json!(["content"]), json!(["content", "text", "comment"])] {
        let r = erase_subject(&mut alice, &path, body(Some(parts))).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(r.body["code"], "ts-erase-subject-parts", "{}", r.body);
    }
    let r = erase_subject(&mut alice, &path, body(Some(json!(["title"])))).await;
    assert_eq!(r.body["code"], "ts-erase-part", "{}", r.body);

    let r = erase_subject(&mut alice, &path, body(None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["text", "comment", "attestation"]),
        "{}",
        r.body
    );
    if let Some(l1) = &l1 {
        super::l1::purge_l1(&app, l1).await;
        for k in &kept {
            assert!(l1.get(k).await.is_none(), "the erasure's purge deleted {k}");
        }
    }

    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["subject"], "A subject", "{}", read.body);
    assert_eq!(read.body["home"]["talk_page_id"], talk, "{}", read.body);
    let shown = read.body.to_string();
    for text in ["First post.", "A libel", "A reply."] {
        assert!(!shown.contains(text), "{text} is gone: {shown}");
    }
    for post in [libel, reply] {
        assert!(shown.contains(&post.to_string()), "the tree stays: {shown}");
    }
    let listing = alice
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await;
    assert_eq!(listing.body["threads"][0]["id"], thread, "{}", listing.body);
    assert_eq!(listing.body["threads"][0]["posts"], 3, "{}", listing.body);
    assert_eq!(
        post_authors(&database, thread).await,
        [(first, true), (libel, false), (reply, false)],
        "the replies lose their authors; the record that minted the title keeps its own"
    );
    assert!(thread_links(&database, thread).await.is_empty());
    let log = alice.api("action=query&list=logevents&letype=erase").await;
    assert_eq!(
        log["query"]["logevents"].as_array().map(Vec::len),
        Some(1),
        "{log}"
    );
    rebuilds_alike(&database).await;
}

/// The talk page's row in `view.page`, as its latest revision ID, and whether it has a
/// `view.talk_page` row.
async fn talk_rows(database: &str, talk: u64) -> (Option<i64>, bool) {
    let db = direct(database).await;
    let id = i64::try_from(talk).unwrap();
    let page = db
        .query_opt(
            "SELECT latest_revid FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&TENANT, &id],
        )
        .await
        .unwrap()
        .and_then(|r| r.get::<_, Option<i64>>(0));
    let talk_page = db
        .query_opt(
            "SELECT 1 FROM view.talk_page WHERE tenant = $1 AND page_id = $2",
            &[&TENANT, &id],
        )
        .await
        .unwrap()
        .is_some();
    (page, talk_page)
}

/// 01 §5.1, §5.3; 14 §1.5; 03 §4.8 (0006 A64; 0019 A44): `POST /page/{id}/erase` on a
/// thread, with `content` named beside `text`, `comment` and `attestation`, takes the
/// thread whole: every part of every record, the attestation that minted its title
/// included. The thread is gone from every view, its subject line too; it is not read,
/// listed or posted to. The talk page it was on is set back to the newest record of the
/// thread that is left, and goes with the last thread whose records named it; a thread
/// begun there afterwards mints a talk page again. A rebuild derives the same each time.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_erased_whole_is_gone() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasethreadgone").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let (thread, [first, ..], talk) = a_thread(&mut alice, &at).await;
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open+still.&token={}",
            enc(&at)
        ))
        .await;
    let page = e["edit"]["pageid"]
        .as_u64()
        .unwrap_or_else(|| panic!("the page's ID: {e}"));
    let begin = |subject: &'static str| {
        json!({"target": {"kind": "page", "id": page}, "subject": subject,
               "text": "Another. [[Project:Elsewhere]]", "token": at})
    };
    let r = alice.rest("POST", "/thread", Some(begin("A second"))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let second = r.body["thread"].as_u64().unwrap();
    let second_rev = r.body["revid"].as_u64().unwrap();
    // The first thread's reply is now the talk page's latest revision.
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first, "text": "The newest.", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let newest = r.body["revid"].as_u64().unwrap();
    assert_eq!(
        talk_rows(&database, talk).await,
        (Some(i64::try_from(newest).unwrap()), true)
    );

    let whole = json!({"reason": "privacy", "authority": "ticket:11", "token": at,
        "parts": ["attestation", "content", "comment", "text"]});
    let r = erase_subject(&mut alice, &format!("/page/{thread}"), whole.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["content", "text", "comment", "attestation"]),
        "{}",
        r.body
    );

    // It is gone: not read, not listed, not posted to, and its links went with it.
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);
    let listing = alice
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await;
    let listed: Vec<u64> = listing.body["threads"]
        .as_array()
        .expect("a listing")
        .iter()
        .filter_map(|t| t["id"].as_u64())
        .collect();
    assert_eq!(listed, [second], "{}", listing.body);
    assert!(!listing.body.to_string().contains("A subject"));
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first, "text": "Too late.", "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert!(thread_links(&database, thread).await.is_empty());
    assert!(post_authors(&database, thread).await.is_empty());
    assert_eq!(talk_rows(&database, thread).await.0, None, "its page row");
    // The talk page is set back to the thread that is left.
    assert_eq!(
        talk_rows(&database, talk).await,
        (Some(i64::try_from(second_rev).unwrap()), true)
    );
    rebuilds_alike(&database).await;

    // A second erasure of it finds nothing to take.
    let r = erase_subject(&mut alice, &format!("/page/{thread}"), whole.clone()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // With the last thread whose records named it, the talk page goes too.
    let r = erase_subject(&mut alice, &format!("/page/{second}"), whole).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(talk_rows(&database, talk).await, (None, false));
    rebuilds_alike(&database).await;

    // A thread begun there afterwards mints a talk page again.
    let r = alice.rest("POST", "/thread", Some(begin("A third"))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let third = r.body["thread"].as_u64().unwrap();
    let read = alice.rest("GET", &format!("/thread/{third}"), None).await;
    let again = read.body["home"]["talk_page_id"].as_u64().unwrap();
    assert_ne!(again, talk, "an erasure frees no ID");
    assert!(talk_rows(&database, again).await.1);
    rebuilds_alike(&database).await;
}

/// 09 §6.6; 16 §6.1 (0006 A81): the records of a thread erased whole are told of as those of
/// a page are. A feed says that each is erased and whose it was, the thread by its ID, and
/// no more; a thread closed to outsiders by a restriction of its own is in no feed they
/// read, and each of its records is its leaf alone. No answer has the thread's title, its
/// text or its authors, and the lists of the Action API leave its records out.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_threads_records_are_told_of_as_a_pages() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, _app, mut alice, token, mut anon) = moderated("erasethreadtold").await;
    let parts = json!(["content", "text", "comment", "attestation"]);
    let whole = json!({"reason": "privacy", "authority": "ticket:12", "token": token,
        "parts": parts});
    for text in ["One.", "Two.", "Three."] {
        save(&mut alice, &token, "Project:Told", text).await;
    }
    let page = page_id(&mut alice, "Project:Told").await;
    let (open, posts, _) = a_thread(&mut alice, &token).await;
    let (closed, closed_posts, _) = a_thread(&mut alice, &token).await;
    let title = title_of(&mut alice, closed).await;
    close(&mut alice, &token, &title).await;
    let mut closed_at = Vec::new();
    for revid in closed_posts {
        closed_at.push(record_of(&mut alice, revid).await);
    }
    for id in [page, open, closed] {
        let r = erase_subject(&mut alice, &format!("/page/{id}"), whole.clone()).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }

    let secret = |answer: &Value, what: &str| {
        for word in ["A subject", "First post", "A libel", "A reply"] {
            assert!(!answer.to_string().contains(word), "{what}: {answer}");
        }
    };
    // Each erased row of a target, but for what is its own.
    let told = async |c: &mut Client, id: u64| -> Vec<Value> {
        let feed = c
            .rest("GET", &format!("/activity?target=page:{id}"), None)
            .await;
        assert_eq!(feed.status, StatusCode::OK, "{}", feed.body);
        secret(&feed.body, "its rows");
        let rows = feed.body["rows"].as_array().expect("rows").iter();
        let erased = rows.filter(|r| r["kind"] == "erased").map(|r| {
            assert_eq!(r["target"], json!({"kind": "page", "id": id.to_string()}));
            let mut r = r.clone();
            for own in ["record", "revid", "target", "time"] {
                r.as_object_mut().unwrap().remove(own);
            }
            r
        });
        erased.collect()
    };
    let of_page = told(&mut anon, page).await;
    assert_eq!(of_page.len(), 3);
    assert_eq!(told(&mut anon, open).await, of_page);
    assert_eq!(told(&mut anon, closed).await, Vec::<Value>::new());
    assert_eq!(told(&mut alice, closed).await, of_page);

    let feed = anon.rest("GET", "/activity?limit=100", None).await.body;
    secret(&feed, "the tenant's feed");
    let listed: Vec<u64> = feed["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .filter_map(|r| r["revid"].as_u64())
        .collect();
    assert!(posts.iter().all(|p| listed.contains(p)), "{listed:?}");
    assert!(
        closed_posts.iter().all(|p| !listed.contains(p)),
        "{listed:?}"
    );
    for (partition, offset) in closed_at {
        let r = anon
            .rest("GET", &format!("/record/{partition}/{offset}"), None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert!(r.body["leaf"].is_string(), "{}", r.body);
        assert!(r.body["header"].is_null(), "{}", r.body);
    }
    for (list, ask) in [
        ("recentchanges", "rclimit=max&rcprop=ids%7Ctitle%7Cuser"),
        ("usercontribs", "uclimit=max&ucuser=Alice"),
        ("logevents", "lelimit=max"),
    ] {
        let r = anon.api(&format!("action=query&list={list}&{ask}")).await;
        secret(&r, list);
        let entries = r["query"][list].as_array().expect("a list");
        assert!(!entries.is_empty(), "{r}");
        for entry in entries {
            let of = entry["revid"].as_u64().unwrap_or_default();
            assert!(!posts.contains(&of) && !closed_posts.contains(&of), "{r}");
        }
    }
    for id in [open, closed] {
        for path in ["/page/{id}", "/page/{id}/history", "/thread/{id}"] {
            let r = anon
                .rest("GET", &path.replace("{id}", &id.to_string()), None)
                .await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.body);
        }
    }
}

/// 03 §4.8; 01 §5.3 (0019 A44; 0006 A64): a talk page stands while any thread's record
/// names it, a thread that has since moved away included. With the only thread still on
/// it erased whole, the talk page lists nothing and keeps its row, set back to the newest
/// record the moved thread wrote while it was there, as a rebuild derives it.
#[tokio::test(flavor = "multi_thread")]
async fn a_talk_page_stands_while_a_thread_that_left_names_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasethreadleft").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let (thread, _, talk) = a_thread(&mut alice, &at).await;
    let mut ids = [0u64; 2];
    for (i, (title, text)) in [("Porch", "Open+still."), ("Yard", "Open.")]
        .into_iter()
        .enumerate()
    {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:{title}&text={text}&token={}",
                enc(&at)
            ))
            .await;
        ids[i] = e["edit"]["pageid"]
            .as_u64()
            .unwrap_or_else(|| panic!("the page's ID: {e}"));
    }
    let [porch, yard] = ids;
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": porch}, "subject": "Leaving",
                        "text": "Soon elsewhere.", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let leaving = r.body["thread"].as_u64().unwrap();
    let began = r.body["revid"].as_u64().unwrap();
    let base = alice
        .rest("GET", &format!("/thread/{leaving}"), None)
        .await
        .body["base"]
        .as_u64()
        .unwrap();
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{leaving}/move"),
            Some(json!({"target": {"kind": "page", "id": yard}, "base": base, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let r = erase_subject(
        &mut alice,
        &format!("/page/{thread}"),
        json!({"reason": "privacy", "authority": "ticket:12", "token": at,
               "parts": ["content", "text", "comment", "attestation"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        talk_rows(&database, talk).await,
        (Some(i64::try_from(began).unwrap()), true),
        "the talk page stands, at the moved thread's last record there"
    );
    let listing = alice
        .rest("GET", &format!("/page/{talk}/threads"), None)
        .await;
    assert_eq!(listing.body["threads"], json!([]), "{}", listing.body);
    rebuilds_alike(&database).await;
}

/// 01 §5.1 (0006 A58, A61): a subject that is here and has no revisions to erase answers
/// `ts-erase-no-revisions`. A talk page is one: it is a page that lists its threads and
/// has no record of its own, and each thread on it is an erasure of its own. The refusal
/// writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_no_revisions_of_its_own_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasenorevs").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let (thread, _, talk) = a_thread(&mut alice, &at).await;

    let r = erase_subject(
        &mut alice,
        &format!("/page/{talk}"),
        json!({"reason": "privacy", "authority": "ticket:7", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-no-revisions", "{}", r.body);

    // Nothing was erased or logged.
    let read = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert!(
        read.body.to_string().contains("First post."),
        "{}",
        read.body
    );
    let log = alice.api("action=query&list=logevents&letype=erase").await;
    assert_eq!(
        log["query"]["logevents"].as_array().map(Vec::len),
        Some(0),
        "{log}"
    );
    rebuilds_alike(&database).await;
}

/// 03 §9.6 step 2; 0014 §5: an erasure deletes the erased record's `d:` keys from L1, so
/// the erased diff leaves memory rather than wait out the 24-hour TTL of 03 §12.1. The
/// erasure queued only the entity's tag, which deletes no `d:` key, so the diff stayed
/// kept, reachable under any entity whose generations its key named.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_deletes_the_records_kept_diff() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasel1").await;
    let Some(l1) = super::l1::with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    grant(&app, "Alice", "suppress").await;
    let t = alice.csrf().await;
    let at = alice.csrf().await;
    let q = item(&mut alice, "Fine", &enc(&t)).await;
    set_label(&mut alice, &t, &q, "Libel").await;
    let libel =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    let (partition, offset) = record_of(&mut alice, libel).await;

    // The change read once is kept under its `d:` key.
    let read = alice
        .rest(
            "GET",
            &format!("/entity/{q}/changes/{partition}/{offset}"),
            None,
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let e = l1.epoch();
    let pattern = format!("c{e}:{TENANT}:d:{partition}:{offset}:*");
    assert_eq!(l1.keys_matching(&pattern).await.unwrap().len(), 1);

    let r = erase(
        &mut alice,
        (partition, offset),
        json!({"reason": "legal", "authority": "notice:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    drain(&database).await;
    super::l1::purge_l1(&app, &l1).await;
    assert!(
        l1.keys_matching(&pattern).await.unwrap().is_empty(),
        "the erased record's diff is deleted from L1"
    );
}

/// 03 §9.6 steps 1 and 2; 03 §9.1 principle 4: an erasure of an entity's terms leaves no
/// kept suggestion list that answers with them. A list's key names the tenant's L0 epoch,
/// which the erasure moves in its unit of work, so the list is asked for no longer when the
/// erasure answers, before L1's consumer has run (0126 A56; 0119 A17); and the consumer
/// deletes the tenant's `sug:` keys, so that the bytes leave before the 60 seconds of
/// 03 §12.1.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_deletes_the_kept_suggestions() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasesug").await;
    let Some(l1) = super::l1::with_l1(&app, &database).await else {
        eprintln!("TRIPLESPACE_TEST_VALKEY_URL is not set; skipping");
        return;
    };
    grant(&app, "Alice", "suppress").await;
    let t = alice.csrf().await;
    let at = alice.csrf().await;
    let q = item(&mut alice, "Fine", &enc(&t)).await;
    set_label(&mut alice, &t, &q, "Libellous").await;
    let libel =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    let (partition, offset) = record_of(&mut alice, libel).await;
    drain(&database).await;

    // The suggestion is read once and kept under a `sug:` key.
    let suggested = |r: &Reply| r.body.to_string().contains(&format!("\"id\":\"{q}\""));
    let s = alice
        .rest("GET", "/suggest?q=Libellous&language=en", None)
        .await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.body);
    assert!(suggested(&s), "suggested before the erasure: {}", s.body);
    let pattern = format!("c{}:{TENANT}:sug:*", l1.epoch());
    assert!(!l1.keys_matching(&pattern).await.unwrap().is_empty());

    let r = erase(
        &mut alice,
        (partition, offset),
        json!({"reason": "legal", "authority": "notice:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        !l1.keys_matching(&pattern).await.unwrap().is_empty(),
        "the kept list is still in L1 when the erasure answers"
    );
    let s = alice
        .rest("GET", "/suggest?q=Libellous&language=en", None)
        .await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.body);
    assert!(
        !suggested(&s),
        "the erased label is suggested from L1 when the erasure answers: {}",
        s.body
    );
    drain(&database).await;
    super::l1::purge_l1(&app, &l1).await;
    assert!(
        l1.keys_matching(&pattern).await.unwrap().is_empty(),
        "the tenant's suggestion lists are deleted from L1"
    );
    let s = alice
        .rest("GET", "/suggest?q=Libellous&language=en", None)
        .await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.body);
    assert!(
        !suggested(&s),
        "the erased label is not suggested: {}",
        s.body
    );
}

/// 0126 §2, A4; 0119 A13; 03 §9.10: the erasure composes the entity in its own unit of
/// work, so the erased label is in no term and is not suggested once the erasure answers,
/// before the worker has run.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_label_is_gone_when_the_erasure_answers() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasenow").await;
    grant(&app, "Alice", "suppress").await;
    let t = alice.csrf().await;
    let at = alice.csrf().await;
    let q = item(&mut alice, "Fine", &enc(&t)).await;
    set_label(&mut alice, &t, &q, "Libellous").await;
    let libel =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .unwrap();
    let (partition, offset) = record_of(&mut alice, libel).await;
    drain(&database).await;
    let shown = async || {
        let views = common::views(&database, TENANT).await;
        let rows: Vec<String> = views.into_iter().flat_map(|(_, rows)| rows).collect();
        rows.join("\n")
    };
    assert!(shown().await.contains("Libellous"));

    let r = erase(
        &mut alice,
        (partition, offset),
        json!({"reason": "legal", "authority": "notice:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // No worker has run since the erasure.
    let after = shown().await;
    assert!(!after.contains("Libellous"), "{after}");
    assert!(
        after.contains("Fine"),
        "the label before it stands: {after}"
    );
    let s = alice
        .rest("GET", "/suggest?q=Libellous&language=en", None)
        .await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.body);
    assert!(
        !s.body.to_string().contains(&format!("\"id\":\"{q}\"")),
        "the erased label is not suggested: {}",
        s.body
    );
    rebuilds_alike(&database).await;
}

/// The tables queued for the erasure worker, in order.
async fn vacuum_queue(db: &tokio_postgres::Client) -> Vec<String> {
    db.query(
        "SELECT DISTINCT relation FROM ops.erase_vacuum ORDER BY 1",
        &[],
    )
    .await
    .expect("the queue")
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// How many times `table` has been vacuumed.
async fn vacuums(db: &tokio_postgres::Client, table: &str) -> i64 {
    db.query_one(
        "SELECT vacuum_count FROM pg_stat_all_tables WHERE relid = $1::text::regclass",
        &[&table],
    )
    .await
    .unwrap_or_else(|e| panic!("{table}: {e}"))
    .get(0)
}

/// 01 §5.2 (0013 §3, A121, A122, A130): the erasure's own transaction queues the tables
/// it left old row versions in, the partition's record table and the views it rewrote,
/// and a table of `private` the transaction wrote to, here the caller's session; the
/// workers vacuum each once no transaction as old as the erasure is still running, the
/// public API's role those of `log` and `view` and the accounts service's those of
/// `private`.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_queues_its_tables_and_the_worker_vacuums_them() {
    use triplespace_projections::vacuum::{PRIVATE, PUBLIC, pass};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasevacuum").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let at = alice.csrf().await;
    let (_, [_, libel, _], _) = a_thread(&mut alice, &at).await;
    let db = direct(&database).await;
    assert!(vacuum_queue(&db).await.is_empty(), "nothing erased yet");

    // A transaction that began before the erasure and is still running.
    let older = direct(&database).await;
    older
        .batch_execute("BEGIN; SELECT pg_current_xact_id();")
        .await
        .expect("an older transaction");

    let record = record_of(&mut alice, libel).await;
    let r = erase(
        &mut alice,
        record,
        json!({"reason": "privacy", "authority": "request:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let table = scatter_log_postgres::ids::record_table(record.0);
    let queued = vacuum_queue(&db).await;
    assert!(queued.contains(&table), "the record table: {queued:?}");
    assert!(
        queued.contains(&"view.post".to_string()),
        "a view the erasure rewrote: {queued:?}"
    );
    assert!(
        queued
            .iter()
            .all(|t| t.starts_with("log.") || t.starts_with("view.") || t.starts_with("private.")),
        "{queued:?}"
    );
    // Each role may vacuum its own schemas' tables, and the public API's none of `private`.
    let (may, crossed): (bool, bool) = db
        .query_one(
            "SELECT bool_and(has_table_privilege(
                        CASE WHEN t LIKE 'private.%' THEN 'ts_accounts' ELSE 'ts_server' END,
                        t::regclass, 'MAINTAIN')),
                    coalesce(bool_or(has_table_privilege('ts_server', t::regclass, 'MAINTAIN'))
                             FILTER (WHERE t LIKE 'private.%'), false)
             FROM unnest($1::text[]) t",
            &[&queued],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .expect("the privilege");
    assert!(may, "its role may vacuum each of {queued:?}");
    assert!(!crossed, "ts_server may vacuum no table of `private`");

    let before = vacuums(&db, &table).await;

    // While the older transaction runs, a vacuum could not remove what the erasure left.
    let n = pass(app.pool(), PUBLIC).await.expect("a pass")
        + pass(app.accounts_pool(), PRIVATE).await.expect("a pass");
    assert_eq!(n, 0, "nothing can be reclaimed yet");
    assert_eq!(vacuum_queue(&db).await, queued, "the rows wait");

    // Once it ends the tables are vacuumed, each once: in the pass that finds no older
    // transaction anywhere in the cluster, which other tests' databases share.
    older.batch_execute("COMMIT").await.expect("it ends");
    let mut n = 0;
    for _ in 0..600 {
        n += pass(app.pool(), PUBLIC).await.expect("a pass");
        n += pass(app.accounts_pool(), PRIVATE).await.expect("a pass");
        if vacuum_queue(&db).await.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(vacuum_queue(&db).await.is_empty(), "the queue is drained");
    assert_eq!(n, queued.len(), "each table once");
    assert!(
        vacuums(&db, &table).await > before,
        "the record table was vacuumed"
    );
    let n = pass(app.pool(), PUBLIC).await.expect("a pass")
        + pass(app.accounts_pool(), PRIVATE).await.expect("a pass");
    assert_eq!(n, 0, "and not again");
}

/// A dump of the `internetdomains` provider: two items with no domain, which stay under
/// their foreign IDs (`XDQ21`, `XDQ22`), at the revisions given.
pub(super) fn mirror_dump(first_label: &str, first_revid: u64) -> String {
    let item = |id: &str, label: &str, revid: u64| {
        json!({"type": "item", "id": id, "labels": {"en": {"language": "en", "value": label}},
            "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {},
            "lastrevid": revid, "modified": "2026-10-01T00:00:00Z"})
        .to_string()
    };
    format!(
        "[\n{},\n{}\n]\n",
        item("Q21", first_label, first_revid),
        item("Q22", "Kept upstream", 72)
    )
}

/// A dump load of the provider's mirror, which is a reload for the update stream.
pub(super) async fn mirror_sync(database: &str, version: &str, dump: String, first: bool) {
    mirror_load(database, version, dump, first, false).await;
}

/// [`mirror_sync`]; `keep` leaves the update stream on, so that the load's changes are
/// deltas (0032 A19).
async fn mirror_load(database: &str, version: &str, dump: String, first: bool, keep: bool) {
    let dir = std::env::temp_dir().join(format!("tsmoderation-{}-mirror", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("internetdomains-{version}.json"));
    std::fs::write(&file, dump).unwrap();
    triplespace_cli::sync::run(triplespace_cli::sync::Sync {
        job_id: None,
        database: database.into(),
        provider: Some("internetdomains".into()),
        tenant: None,
        source: None,
        dump: Some(file),
        version: Some(version.into()),
        snapshot: false,
        threshold: 1000,
        batch: 200,
        rejects: None,
        no_bootstrap: !first,
        writers: triplespace_cli::sync::WRITERS,
        no_gap_check: true,
        keep_stream: keep,
        subsidiary: None,
    })
    .await
    .expect("sync");
}

/// Every row of every `view` table, one string per row, so that a rebuild can be compared
/// with what a takedown in a mirror wrote: the shared rows and each tenant's.
async fn mirror_views(database: &str) -> Vec<Vec<String>> {
    let db = direct(database).await;
    let tables: Vec<String> = db
        .query(
            "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'view' AND c.relkind = 'r' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut out = Vec::new();
    for table in tables {
        // What a rebuild numbers anew is left out: a composition's version, the count of
        // the times a state was folded (`version`), a generation, which only ever counts
        // up, and the IDs a row is given as written.
        let q = format!(
            "SELECT '{table}|' || (row_to_json(t)::jsonb - 'resolved_version' - 'version'
                    - 'generation' - 'logid' - 'resolved_at' - 'updated_at')::text
             FROM view.\"{table}\" t ORDER BY 1"
        );
        out.push(
            db.query(&q, &[])
                .await
                .unwrap_or_else(|e| panic!("{q}: {e}"))
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect(),
        );
    }
    out
}

/// [`rebuilds_alike`], over the rows a takedown in a mirror reaches.
async fn mirror_rebuilds_alike(database: &str) {
    let before = mirror_views(database).await;
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    triplespace_cli::status::rebuild_database(database, &farm)
        .await
        .expect("the rebuild");
    drain(database).await;
    let after = mirror_views(database).await;
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert_eq!(a, b, "view {i}: a rebuild derives what the takedown wrote");
    }
}

/// The English and French labels of an entity, as `wbgetentities` gives them.
pub(super) async fn labels_of(c: &mut Client, id: &str) -> (Option<String>, Option<String>) {
    let r = c
        .api(&format!("action=wbgetentities&ids={id}&props=labels"))
        .await;
    let l = |lang: &str| {
        r["entities"][id]["labels"][lang]["value"]
            .as_str()
            .map(str::to_string)
    };
    (l("en"), l("fr"))
}

/// The records under `key` in the mirror: each one's offset, with whether every part of
/// it is erased.
async fn mirror_records(database: &str, key: &str) -> Vec<(i64, bool)> {
    direct(database)
        .await
        .query(
            "SELECT r.\"offset\", r.erased = 7 FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.name = 'mirror/internetdomains' AND r.key = $1 ORDER BY 1",
            &[&key],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The tenant's partition of a name.
pub(super) async fn partition_named(db: &tokio_postgres::Client, name: &str) -> u64 {
    let p: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = $2",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .get(0);
    u64::from_ne_bytes(p.to_ne_bytes())
}

/// One entry of the tenant's `site` kind: the offset of the record it is drawn from, and
/// its settings. With no code, the entry written last and its code.
async fn site_entry(
    db: &tokio_postgres::Client,
    code: Option<&str>,
) -> Option<(String, i64, Value)> {
    db.query_opt(
        "SELECT code, \"offset\", config FROM view.registry
         WHERE tenant = $1 AND kind = 'site' AND ($2::text IS NULL OR code = $2)
         ORDER BY \"offset\" DESC LIMIT 1",
        &[&TENANT, &code],
    )
    .await
    .unwrap()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
}

/// The name an upstream account has in the export this imports, and the address of an
/// edit made with none.
const UPSTREAM: &str = "Upstreamname9261";
const UPSTREAM_IP: &str = "198.51.100.161";

/// An export of a page whose one revision `UPSTREAM` made, or `UPSTREAM_IP`.
fn upstream_page(title: &str, by_address: bool) -> String {
    let page = super::export_page(
        title,
        4,
        "2021-03-04T05:06:07Z",
        UPSTREAM,
        None,
        "Upstream.",
    );
    if by_address {
        page.replace(
            &format!("<username>{UPSTREAM}</username><id>1</id>"),
            &format!("<ip>{UPSTREAM_IP}</ip>"),
        )
    } else {
        page
    }
}

/// The surrogate that made the one revision of `Project:{title}`, and the page's ID.
async fn author_of(db: &tokio_postgres::Client, title: &str) -> (String, u64) {
    let r = db
        .query_one(
            "SELECT a.actor_key, p.page_id FROM view.page p
               JOIN view.activity a ON a.tenant = p.tenant AND a.target_kind = $3
                                   AND a.target_id = p.page_id::text AND a.revid IS NOT NULL
              WHERE p.tenant = $1 AND p.ns = 4 AND p.title = $2",
            &[
                &TENANT,
                &title,
                &triplespace_projections::common::target_kind::PAGE,
            ],
        )
        .await
        .unwrap();
    (r.get(0), u64::try_from(r.get::<_, i64>(1)).unwrap())
}

/// Every file under `dir`, each unpacked where it is compressed, as text.
fn files_of(dir: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    use std::io::Read as _;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files_of(&path));
            continue;
        }
        let mut bytes = std::fs::read(&path).unwrap();
        if path.extension().is_some_and(|e| e == "gz") {
            let mut plain = Vec::new();
            flate2::read::MultiGzDecoder::new(bytes.as_slice())
                .read_to_end(&mut plain)
                .unwrap();
            bytes = plain;
        }
        out.push((path, String::from_utf8_lossy(&bytes).into_owned()));
    }
    out
}

/// `POST /export` of the pages in MediaWiki's XML, read with no account.
async fn exported_xml(router: &axum::Router, pages: &[&str]) -> String {
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri("/w/rest.php/triplespace/v0/export")
        .header(axum::http::header::HOST, super::HOST)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({"pages": pages, "history": true}).to_string(),
        ))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [203, 0, 113, 9],
            50000,
        ))));
    let resp = tower::ServiceExt::oneshot(router.clone(), req)
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// 0103 §6 (A23); 07 §1.4: MediaWiki's XML names the author of an imported revision, and
/// gives the address of one made with no account, as the page's history shows them. What a
/// restriction hides from the history is in no export, whoever asks for one: the author of
/// a revision whose user is hidden, or a page that is restricted to a group.
#[tokio::test(flavor = "multi_thread")]
async fn an_xml_export_names_an_imported_author_unless_a_restriction_hides_them() {
    use super::moves::exported;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("xmlauthors").await;
    for group in ["suppress", "sysop"] {
        grant(&app, "Alice", group).await;
    }
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let r = super::import_file(
        &mut alice,
        &at,
        false,
        &super::export_of(&[
            upstream_page("Project:Named", false),
            upstream_page("Project:Named again", false),
            upstream_page("Project:Addressed", true),
        ]),
    )
    .await;
    assert!(r.get("error").is_none(), "{r}");
    drain(&database).await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let named = format!("<username>imported&gt;{UPSTREAM}</username>");
    let addressed = format!("<ip>{UPSTREAM_IP}</ip>");
    for (title, author) in [
        ("Project:Named", &named),
        ("Project:Named again", &named),
        ("Project:Addressed", &addressed),
    ] {
        let xml = exported(&mut anon, title).await;
        assert!(xml.contains(author.as_str()), "{title}: {xml}");
    }

    // The user of two revisions is hidden; the third is still the author's.
    for (title, value) in [("Named", UPSTREAM), ("Addressed", UPSTREAM_IP)] {
        let title = format!("Project:{title}");
        let history =
            format!("action=query&prop=revisions&titles={title}&rvprop=ids%7Cuser&rvlimit=5");
        let r = alice.api(&history).await;
        let revid = r["query"]["pages"][0]["revisions"][0]["revid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{r}"));
        let r = alice
            .api_post(&format!(
                "action=revisiondelete&type=revision&ids={revid}&hide=user&token={}",
                enc(&at)
            ))
            .await;
        assert!(r.get("error").is_none(), "{r}");
        let shown = anon.api(&history).await.to_string();
        assert!(!shown.contains(value), "the history: {shown}");
        for c in [&mut anon, &mut alice] {
            let xml = exported(c, &title).await;
            assert!(
                !xml.contains(value) && xml.contains("<contributor deleted=\"deleted\""),
                "{title}: {xml}"
            );
        }
    }
    let again = exported(&mut anon, "Project:Named again").await;
    assert!(again.contains(&named), "{again}");

    // The page of the third is put behind a group.
    let (_, page) = author_of(&db, "Named again").await;
    let r = alice
        .rest(
            "PUT",
            &format!("/acl/page/{page}"),
            Some(json!({"restrictions": {"read": {"group": "suppress"}}, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = anon
        .rest(
            "POST",
            "/export",
            Some(json!({"format": "xml", "pages": ["Project:Named again"], "history": true})),
        )
        .await;
    assert!(!r.body.to_string().contains(UPSTREAM), "{}", r.body);
}

/// 0126 §2 (A61); 03 §9.10; 07 §1.4: the erase route takes the raw value of a surrogate,
/// the name of an upstream author who is no account here and the address of an edit made
/// with none. The surrogate stays as an opaque actor: its revisions stay grouped under its
/// key, and `list=users`, a page's history, the surrogate's contributions and the XML
/// export give the key where they gave the value, live and after a rebuild. The
/// surrogate's tag and the tenant's are queued, the tenant's kept export files are void
/// and a waiting job's file is gone. A dump never held the name, and stays. An import of
/// the same name afterwards mints another surrogate, and the erased one stays opaque.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_surrogates_raw_value_is_erased_and_its_revisions_stay_grouped() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasesurrogate").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "sysop").await;
    let dumps = std::env::temp_dir().join(format!("ts-erasesurrogate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let import = async |c: &mut Client, pages: &[String]| {
        let r = super::import_file(c, &at, false, &super::export_of(pages)).await;
        assert!(r.get("error").is_none(), "{r}");
        r
    };
    import(
        &mut alice,
        &[
            upstream_page("Project:Named", false),
            upstream_page("Project:Named again", false),
            upstream_page("Project:Addressed", true),
        ],
    )
    .await;
    drain(&database).await;
    let (author, named) = author_of(&db, "Named").await;
    assert_eq!(author_of(&db, "Named again").await.0, author, "one author");
    let (address, addressed) = author_of(&db, "Addressed").await;
    assert!(author.starts_with("actor:") && address.starts_with("actor:") && author != address);

    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.clone(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: Some(7),
    })
    .await
    .expect("the dump");
    // A dump is named by the second it shows.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;

    // Everything that names the two, read with no account.
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let reads = |key: &str, page: u64| {
        [
            format!("/w/api.php?action=query&list=users&ususers={key}&format=json&formatversion=2"),
            format!(
                "/w/api.php?action=query&prop=revisions&pageids={page}&rvprop=ids%7Cuser%7Cuserid&format=json&formatversion=2"
            ),
            format!(
                "/w/api.php?action=query&list=usercontribs&ucuser={key}&ucprop=ids%7Ctitle&format=json&formatversion=2"
            ),
            format!("/w/rest.php/triplespace/v0/activity?target=page:{page}"),
        ]
    };
    let told = async |c: &mut Client, key: &str, page: u64| {
        let mut out = Vec::new();
        for uri in reads(key, page) {
            let r = c.send("GET", &uri, None, None, &[]).await;
            assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
            out.push(r.body.to_string());
        }
        out
    };
    let pages = ["Project:Named", "Project:Named again", "Project:Addressed"];
    for (key, page, value) in [
        (&author, named, UPSTREAM),
        (&address, addressed, UPSTREAM_IP),
    ] {
        for (said, uri) in told(&mut anon, key, page)
            .await
            .iter()
            .zip(reads(key, page))
        {
            // The page's feed names a surrogate by its key and its kind, never its value.
            let feed = uri.contains("/activity?");
            assert_eq!(said.contains(value), !feed, "{uri}: {said}");
        }
    }
    let xml = exported_xml(&alice.router, &pages).await;
    assert!(
        xml.contains(&format!("<username>imported&gt;{UPSTREAM}</username>"))
            && xml.contains(&format!("<ip>{UPSTREAM_IP}</ip>")),
        "{xml}"
    );

    // A job that waits holds a file with the name in it.
    super::marker::set_setting(&database, "import.sync_pages", "0").await;
    let waits = import(&mut alice, &[upstream_page("Project:Waiting", false)]).await;
    assert_eq!(waits["job"]["status"], "queued", "{waits}");
    let files = async || -> i64 {
        db.query_one(
            "SELECT count(*) FROM ops.job_queue WHERE payload IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0)
    };
    assert_eq!(files().await, 1);

    // Where each surrogate's record is, told to one who may erase it and to nobody else.
    let place = async |c: &mut Client, key: &str| {
        let r = c
            .api(&format!(
                "action=query&list=users&ususers={key}&usprop=record"
            ))
            .await;
        let record = r["query"]["users"][0]["record"].clone();
        record["partition"].as_u64().zip(record["offset"].as_u64())
    };
    let actors = partition_named(&db, "actors").await;
    assert_eq!(place(&mut anon, &author).await, None);
    let author_record = place(&mut alice, &author)
        .await
        .expect("the author's record");
    let address_record = place(&mut alice, &address).await.expect("the address's");
    assert_eq!((author_record.0, address_record.0), (actors, actors));
    let own = alice.api("action=query&meta=userinfo").await["query"]["userinfo"]["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        place(&mut alice, &own).await,
        None,
        "an account's record is not the erase route's to take"
    );

    // The attestation says who imported it, and stands.
    let body = |parts: Value| json!({"reason": "privacy", "authority": "ticket:9", "parts": parts, "token": at});
    let r = erase(&mut alice, author_record, body(json!(["attestation"]))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);

    let epoch = triplespace_projections::export_epoch::current(&db, TENANT)
        .await
        .unwrap();
    let since = super::battery::purge_mark(&db).await;
    // With no part named, what goes is the raw value, and a comment if there is one.
    let r = erase(
        &mut alice,
        author_record,
        json!({"reason": "privacy", "authority": "ticket:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["erased"]["parts"],
        json!(["content", "comment"]),
        "{}",
        r.body
    );
    let r = erase(&mut alice, address_record, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    let queued = super::battery::queued_since(&db, since).await;
    for tag in [
        format!("tenant:{TENANT}"),
        format!("actor:{author}"),
        format!("actor:{address}"),
    ] {
        assert!(queued.contains(&tag), "{tag} is not queued: {queued:?}");
    }
    assert_eq!(
        triplespace_projections::export_epoch::current(&db, TENANT)
            .await
            .unwrap(),
        epoch + 2,
        "each erasure voids the tenant's kept export files, which hold the names"
    );
    assert_eq!(files().await, 0, "a waiting job's file held the name");
    assert_eq!(
        super::battery::held(&database, &[UPSTREAM, UPSTREAM_IP]).await,
        std::collections::BTreeMap::new(),
        "the names are in no column of any table"
    );

    // Each read names the key, and the author's two revisions are still one author's.
    let opaque = async |c: &mut Client, when: &str| {
        for (key, page, value) in [
            (&author, named, UPSTREAM),
            (&address, addressed, UPSTREAM_IP),
        ] {
            for (said, uri) in told(c, key, page).await.iter().zip(reads(key, page)) {
                assert!(
                    said.contains(key.as_str()) && !said.contains(value),
                    "{when}: {uri}: {said}"
                );
            }
        }
        let own = c
            .api(&format!(
                "action=query&list=usercontribs&ucuser={author}&ucprop=ids"
            ))
            .await;
        assert_eq!(
            own["query"]["usercontribs"].as_array().unwrap().len(),
            2,
            "{when}: {own}"
        );
    };
    opaque(&mut anon, "live").await;
    let xml = exported_xml(&alice.router, &pages).await;
    assert!(
        xml.contains(&format!("<username>{author}</username>"))
            && xml.contains(&format!("<username>{address}</username>"))
            && !xml.contains("<ip>")
            && !xml.contains(UPSTREAM),
        "an erased address is no address: {xml}"
    );
    rebuilds_alike_once_worked(&database).await;
    opaque(&mut anon, "after a rebuild").await;

    // A dump holds the records of `local` alone, which name an author by its key: none of
    // its files holds either value, and the erasure withdraws none (0118 A26).
    let files = files_of(&dumps);
    assert!(files.len() > 1, "a dump with a manifest and its graphs");
    for (path, text) in files {
        assert!(
            !text.contains(UPSTREAM) && !text.contains(UPSTREAM_IP),
            "{}",
            path.display()
        );
    }
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(
        listed.body["dumps"].as_array().map(Vec::len),
        Some(1),
        "{}",
        listed.body
    );

    // The same name seen again is another author: the erased one's name does not come back.
    super::marker::set_setting(&database, "import.sync_pages", "100").await;
    import(&mut alice, &[upstream_page("Project:Named later", false)]).await;
    drain(&database).await;
    let (later, _) = author_of(&db, "Named later").await;
    assert_ne!(
        later, author,
        "a new surrogate for a name seen after its erasure"
    );
    opaque(&mut anon, "after a later import").await;
    let u = anon
        .api(&format!("action=query&list=users&ususers={later}"))
        .await;
    assert_eq!(
        u["query"]["users"][0]["name"],
        format!("imported>{UPSTREAM}"),
        "{u}"
    );
    let _ = std::fs::remove_dir_all(&dumps);
}

/// The tenant's one block event: its record, its comment and visibility, and how many
/// blocks stand.
async fn block_row(db: &tokio_postgres::Client) -> (i64, i64, Option<String>, i16, i64) {
    let r = db
        .query_one(
            "SELECT a.partition, a.\"offset\", a.comment, a.visibility,
                    (SELECT count(*) FROM view.block b WHERE b.tenant = a.tenant)
             FROM view.activity a WHERE a.tenant = $1 AND a.log_type = 'block'",
            &[&TENANT],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
}

/// 0126 §2 (A29, A31); 03 §9.10: what the erase route takes of the records that are not
/// revisions. An account's record is refused whole (`ts-erase-actor`). A block stands: its
/// content and its attestation are refused (`ts-erase-act`), its comment is erased, and
/// the account is still blocked, live and after a rebuild. A setting's record loses its
/// content, and the entry falls back to the record before it, live and after a rebuild;
/// its attestation alone is refused.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_act_keeps_all_but_its_comment_and_a_setting_falls_back() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("eraseacts").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "sysop").await;
    let _bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let body = |parts: Value| json!({"reason": "privacy", "authority": "ticket:9", "parts": parts, "token": at});

    // An account's record.
    let actors = partition_named(&db, "actors").await;
    let actor: i64 = db
        .query_one(
            "SELECT \"offset\" FROM view.actor WHERE tenant = $1 AND name = 'Bob'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let actor = u64::try_from(actor).unwrap();
    for parts in [json!(["comment"]), json!(["content"])] {
        let r = erase(&mut alice, (actors, actor), body(parts)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(r.body["code"], "ts-erase-actor", "{}", r.body);
    }

    // A block, with a reason.
    let r = alice
        .api_post(&format!(
            "action=block&user=Bob&reason=A%20private%20reason&token={}",
            enc(&at)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let (p, o, comment, _, blocks) = block_row(&db).await;
    assert_eq!(comment.as_deref(), Some("A private reason"));
    assert_eq!(blocks, 1);
    let record = (
        u64::from_ne_bytes(p.to_ne_bytes()),
        u64::try_from(o).unwrap(),
    );
    assert_eq!(
        record.0, actors,
        "a block is a record of the actors partition"
    );
    for parts in [
        json!(["content"]),
        json!(["attestation"]),
        json!(["comment", "content"]),
    ] {
        let r = erase(&mut alice, record, body(parts)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    }
    // With no part named, the comment is what goes.
    let r = erase(
        &mut alice,
        record,
        json!({"reason": "privacy", "authority": "ticket:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]), "{}", r.body);
    let (_, _, comment, visibility, blocks) = block_row(&db).await;
    assert_eq!(comment, None, "the block's reason is gone from the log");
    assert_eq!(
        visibility & 32,
        32,
        "and its row says its comment was erased"
    );
    assert_eq!(blocks, 1, "the account is still blocked");

    // A setting, set and then changed.
    let config = partition_named(&db, "config").await;
    let mut offsets = Vec::new();
    for value in [true, false] {
        let base = alice.rest("GET", "/settings", None).await.body["base"].clone();
        let r = alice
            .rest(
                "PATCH",
                "/settings",
                Some(json!({"set": {"signing.require_for_bot": value}, "base": base, "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        offsets.push(site_entry(&db, None).await.expect("the site entry"));
    }
    let (first, second) = (offsets[0].clone(), offsets[1].clone());
    assert_eq!(first.0, second.0, "both records are of one entry");
    assert_ne!(first.2, second.2, "the second record changed the settings");
    let code = first.0.clone();
    let newest = (config, u64::try_from(second.1).unwrap());
    let r = erase(&mut alice, newest, body(json!(["attestation"]))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    let r = erase(&mut alice, newest, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        site_entry(&db, Some(&code)).await,
        Some(first.clone()),
        "the entry is the newest record that still has its content"
    );

    // A rebuild derives the same: the block without its comment, the entry as it fell back.
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    triplespace_cli::status::rebuild_database(&database, &farm)
        .await
        .expect("the rebuild");
    let db = direct(&database).await;
    let (_, _, comment, visibility, blocks) = block_row(&db).await;
    assert_eq!((comment, visibility & 32, blocks), (None, 32, 1));
    assert_eq!(site_entry(&db, Some(&code)).await, Some(first));
}

// 01 §5.4 (0006 A66): an operator's takedown of a mirrored entity erases every record
// under its key in the mirror partition and holds the key. The shared rows go, a tenant's
// overlay keeps only what the tenant itself said, no sync writes the key while it is
// held, a rebuild derives the same rows, and a release lets the next sync write it again.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_mirrored_entity_is_taken_down_and_held() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("erasemirror", None, vec!["internetdomains".into()]).await;
    mirror_sync(
        &database,
        "20261001",
        mirror_dump("Defamatory label", 71),
        true,
    )
    .await;
    app.work_until_idle(100_000).await.unwrap();
    let t = alice.csrf().await;
    // The tenant says something of its own about the entity: an overlay.
    let out = alice
        .api_post(&format!(
            "action=wbeditentity&id=XDQ21&data={}&token={}",
            enc(r#"{"labels":{"fr":{"language":"fr","value":"Le nôtre"}}}"#),
            enc(&t)
        ))
        .await;
    assert_eq!(out["success"], 1, "{out}");
    drain(&database).await;
    assert_eq!(
        labels_of(&mut alice, "XDQ21").await,
        (Some("Defamatory label".into()), Some("Le nôtre".into()))
    );
    let before = mirror_records(&database, "XDQ21").await;
    assert!(!before.is_empty() && before.iter().all(|(_, erased)| !erased));
    // 09 §9.7; 0118 A25: a dump taken now holds the mirrored entity.
    let dumps = std::env::temp_dir().join(format!("ts-takedown-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.clone(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: Some(7),
    })
    .await
    .unwrap();
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(
        listed.body["dumps"].as_array().map(Vec::len),
        Some(1),
        "{}",
        listed.body
    );

    let body = |token: &str| json!({"reason": "legal", "authority": "notice:7", "comment": "taken down", "token": token});
    // Without `ts-erase`, refused.
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let bt = bob.csrf().await;
    let r = bob
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(body(&bt)))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    // Parts are not a takedown's to choose; a local entity is no mirror's; a release of
    // a key that is not held is refused.
    let mut some = body(&t);
    some["parts"] = json!(["comment"]);
    let r = alice
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(some))
        .await;
    assert_eq!(r.body["code"], "ts-erase-subject-parts", "{}", r.body);
    let r = alice
        .rest("POST", "/entity/Q1/mirror/erase", Some(body(&t)))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-not-mirrored", "{}", r.body);
    let r = alice
        .rest(
            "POST",
            "/entity/XDQ21/mirror/release",
            Some(json!({"token": t})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["code"], "ts-not-held", "{}", r.body);

    // 0126 A54, A55: what a reader with no account keeps of the entity, by its `ETag`, and
    // the lists the tenant serves of it.
    let uri = "/w/api.php?action=wbgetentities&ids=XDQ21&format=json";
    app.l0().forget_versions(TENANT, &["XDQ21".into()]).await;
    let (status, etag) = conditional(&alice.router, uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = conditional(&alice.router, uri, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::NOT_MODIFIED,
        "current before the takedown"
    );

    // The takedown. 0126 §3; 03 §9.11 step 3: what upstream said is in some column before
    // it, and in none of any table when it answers.
    common::held_first(&database, &["Defamatory label"]).await;
    let r = alice
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(body(&t)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["entity"], "XDQ21", "{}", r.body);
    let (status, _) = conditional(&alice.router, uri, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the `ETag` from before the takedown"
    );
    let queued: i64 = direct(&database)
        .await
        .query_one(
            "SELECT count(*) FROM ops.purge
              WHERE reason = 'erase' AND tenant = $1 AND tag = 'tenant:' || $1",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(queued, 1, "the takedown queues the tenant's tag");
    common::held_only(
        &database,
        &["Defamatory label"],
        &[],
        "when the takedown answers",
    )
    .await;
    assert!(r.body["erase"]["offset"].is_u64(), "{}", r.body);
    // The takedown withdraws the dump, which every tenant's could hold.
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    assert!(r.body["hold"]["offset"].is_u64(), "{}", r.body);
    drain(&database).await;
    common::held_only(
        &database,
        &["Defamatory label"],
        &[],
        "after the worker ran",
    )
    .await;
    let after = mirror_records(&database, "XDQ21").await;
    assert_eq!(
        after.len(),
        before.len(),
        "no record is under the key but those erased"
    );
    assert!(after.iter().all(|(_, erased)| *erased), "{after:?}");
    // What upstream said is gone; what the tenant said stays; the other entity stands.
    assert_eq!(
        labels_of(&mut alice, "XDQ21").await,
        (None, Some("Le nôtre".into()))
    );
    assert_eq!(
        labels_of(&mut alice, "XDQ22").await.0.as_deref(),
        Some("Kept upstream")
    );
    let db = direct(&database).await;
    let shared: i64 = db
        .query_one(
            "SELECT count(*) FROM view.entity WHERE tenant = '' AND id = 'XDQ21'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(shared, 0, "no shared row is left");
    let held: i64 = db
        .query_one(
            "SELECT count(*) FROM view.mirror_hold WHERE entity_id = 'XDQ21'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(held, 1);
    mirror_rebuilds_alike(&database).await;

    // A takedown again changes nothing a reader sees, and one of an entity the mirror
    // has never held holds its key before the first sync brings it.
    let r = alice
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(body(&t)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = alice
        .rest("POST", "/entity/XDQ23/mirror/erase", Some(body(&t)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["erase"].is_null(), "{}", r.body);
    assert!(r.body["hold"]["offset"].is_u64(), "{}", r.body);
    drain(&database).await;
    assert_eq!(mirror_records(&database, "XDQ21").await, after);
    mirror_rebuilds_alike(&database).await;

    // Upstream changes the entity and adds the other held one: the sync skips both keys.
    let mut dump = mirror_dump("Defamatory again", 81);
    dump = dump.replacen(
        "[\n",
        &format!(
            "[\n{},\n",
            json!({"type": "item", "id": "Q23", "labels": {"en": {"language": "en", "value": "Held early"}},
                "descriptions": {}, "aliases": {}, "claims": {}, "sitelinks": {},
                "lastrevid": 82, "modified": "2026-10-01T00:00:00Z"})
        ),
        1,
    );
    mirror_sync(&database, "20261002", dump, false).await;
    drain(&database).await;
    assert_eq!(mirror_records(&database, "XDQ21").await, after);
    assert!(mirror_records(&database, "XDQ23").await.is_empty());
    assert_eq!(
        labels_of(&mut alice, "XDQ21").await,
        (None, Some("Le nôtre".into()))
    );
    mirror_rebuilds_alike(&database).await;

    // Compaction leaves a held key as it is erased: nothing of the entity comes back,
    // and the hold, which is under no key, stays.
    triplespace_cli::compact::run(triplespace_cli::compact::Compact {
        database: database.clone(),
        provider: "internetdomains".into(),
        from: 0,
        to: None,
        window: 10_000,
    })
    .await
    .expect("compact");
    let compacted = mirror_records(&database, "XDQ21").await;
    assert!(compacted.iter().all(|(_, erased)| *erased), "{compacted:?}");
    let after = compacted;
    mirror_rebuilds_alike(&database).await;

    // Released, the next sync writes it again; nothing erased comes back by itself.
    let r = alice
        .rest(
            "POST",
            "/entity/XDQ21/mirror/release",
            Some(json!({"comment": "the notice was withdrawn", "token": t})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["released"]["entity"], "XDQ21", "{}", r.body);
    // The release brings no dump back: what was erased is still in it.
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    let _ = std::fs::remove_dir_all(&dumps);
    assert_eq!(mirror_records(&database, "XDQ21").await, after);
    mirror_sync(
        &database,
        "20261003",
        mirror_dump("Corrected label", 91),
        false,
    )
    .await;
    drain(&database).await;
    assert_eq!(
        labels_of(&mut alice, "XDQ21").await,
        (Some("Corrected label".into()), Some("Le nôtre".into()))
    );
    let now = mirror_records(&database, "XDQ21").await;
    assert_eq!(now.len(), after.len() + 1, "{now:?}");
    assert!(!now.last().unwrap().1, "the new state is not erased");
    mirror_rebuilds_alike(&database).await;
}

/// The records under `key` in the source `lb` of `tenant`: each one's offset, with whether
/// every part of it is erased.
async fn source_records(database: &str, tenant: &str, key: &str) -> Vec<(i64, bool)> {
    direct(database)
        .await
        .query(
            "SELECT r.\"offset\", r.erased = 7 FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = 'source/lb' AND r.key = $2 ORDER BY 1",
            &[&tenant, &key],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// Makes the row of a follower hold one change refused today, for a reason that quotes
/// `text` (03 §9.9).
async fn follower_refused(
    db: &tokio_postgres::Client,
    tenant: &str,
    kind: &str,
    name: &str,
    text: &str,
) {
    let open = json!({"open": {"id": 1, "day": 20_000, "batches": 1, "rows": 1, "late": 0,
        "stale": 0, "counts": {"created": 0, "merged": 0, "unchanged": 0, "rejected": 1},
        "rejected_total": 1, "rejects": [{"line": 1, "reason": format!("bad: {text}")}]}});
    db.execute(
        "INSERT INTO ops.repo_cursor (tenant, kind, name, job) VALUES ($1, $2, $3, $4)
         ON CONFLICT (tenant, kind, name) DO UPDATE SET job = EXCLUDED.job",
        &[&tenant, &kind, &name, &open],
    )
    .await
    .unwrap();
}

/// What the row of a follower holds of its day's jobs, as text.
async fn refused_today(db: &tokio_postgres::Client, tenant: &str, name: &str) -> String {
    db.query_one(
        "SELECT coalesce(job::text, '') FROM ops.repo_cursor WHERE tenant = $1 AND name = $2",
        &[&tenant, &name],
    )
    .await
    .unwrap()
    .get(0)
}

/// The tenant's entities whose composed body holds `text`.
async fn composed_with(database: &str, text: &str) -> Vec<String> {
    direct(database)
        .await
        .query(
            "SELECT id FROM view.entity WHERE tenant = $1
                AND encode(resolved, 'escape') LIKE '%' || $2 || '%' ORDER BY id",
            &[&TENANT, &text],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The IDs `action=wbsearchentities` answers for a text.
async fn found_by(c: &mut Client, text: &str) -> Vec<String> {
    let r = c
        .api(&format!(
            "action=wbsearchentities&search={}&language=en&type=item",
            enc(text)
        ))
        .await;
    r["search"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect()
}

/// 02 §6.3; 01 §5.4; 0032 §5 (A23): a takedown in a mirror takes the entity out of every
/// stream that showed it: the shared stream, and that of a tenant that overlays it, whose
/// own deltas hold what upstream said with what the tenant said. When the takedown
/// answers, no row of either holds what was erased and a reader is sent patterns; the
/// worker then brings back what the tenant itself says, and nothing of an entity the
/// tenant said nothing about.
#[tokio::test]
async fn a_takedown_in_a_mirror_reaches_every_stream_that_showed_the_entity() {
    // What upstream says of each entity, first and later: both are in the delta between.
    const OVERLAID: [&str; 2] = ["Overlaidfirst9141", "Overlaidlater9142"];
    const SHARED: [&str; 2] = ["Sharedfirst9143", "Sharedlater9144"];
    const OWN: &str = "Ownwords9145";
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) =
        instance_mirroring("erasestream", None, vec!["internetdomains".into()]).await;
    let db = direct(&database).await;
    let dump = |at: usize, revid: u64| {
        mirror_dump(OVERLAID[at], revid).replace("Kept upstream", SHARED[at])
    };
    mirror_sync(&database, "20261001", dump(0, 71), true).await;
    drain(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    drain(&database).await;
    let t = alice.csrf().await;
    let out = alice
        .api_post(&format!(
            "action=wbeditentity&id=XDQ21&data={}&token={}",
            enc(&json!({"labels": {"fr": {"language": "fr", "value": OWN}}}).to_string()),
            enc(&t)
        ))
        .await;
    assert_eq!(out["success"], 1, "{out}");
    drain(&database).await;
    let later = dump(1, 81).replace("\"lastrevid\":72", "\"lastrevid\":82");
    mirror_load(&database, "20261002", later, false, true).await;
    drain(&database).await;

    // The streams' rows that hold a text, each as its table and its tenant.
    let rows = async |text: &str| -> Vec<String> {
        db.query(
            "SELECT DISTINCT t || ':' || tenant FROM (
               SELECT 'delta' AS t, tenant, deleted || inserted || coalesce(retracted, '') AS b
                 FROM view.rdf_delta
               UNION ALL SELECT 'shown', tenant, triples FROM view.rdf_shown) x
              WHERE position(convert_to($1, 'UTF8') IN b) > 0 ORDER BY 1",
            &[&text],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
    };
    let own = [format!("delta:{TENANT}"), format!("shown:{TENANT}")];
    assert_eq!(rows(OVERLAID[0]).await, ["delta:", own[0].as_str()]);
    assert_eq!(
        rows(OVERLAID[1]).await,
        ["delta:", own[0].as_str(), "shown:", own[1].as_str()]
    );
    assert_eq!(rows(SHARED[0]).await, ["delta:"]);
    assert_eq!(rows(SHARED[1]).await, ["delta:", "shown:"]);

    // The tenant's stream from the beginning of its epoch, as a reader with no account is
    // sent it, in lower case.
    let cursor = alice.rest("GET", "/updates/cursor", None).await.body;
    let uri = format!(
        "/w/rest.php/triplespace/v0/updates?from={}%3A{}&limit=1000",
        cursor["epoch"], cursor["horizon"]
    );
    let router = alice.router.clone();
    let stream = async || {
        let got = super::marker::ask(&router, None, "GET", &uri, None).await;
        assert_eq!(got.status, 200, "{}", got.text);
        got.text
    };
    let before = stream().await;
    for said in [OVERLAID[1], SHARED[0], SHARED[1]] {
        assert!(before.contains(&said.to_lowercase()), "{said}: {before}");
    }

    for (id, said, worked) in [
        ("XDQ21", OVERLAID, own.to_vec()),
        ("XDQ22", SHARED, Vec::new()),
    ] {
        let r = alice
            .rest(
                "POST",
                &format!("/entity/{id}/mirror/erase"),
                Some(json!({"reason": "legal", "authority": "notice:7", "token": t})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        for when in ["when the takedown answers", "after the worker ran"] {
            if when == "after the worker ran" {
                drain(&database).await;
            }
            let sent = stream().await;
            for text in said {
                assert!(rows(text).await.is_empty(), "{id}, {when}: `{text}`");
                assert!(!sent.contains(&text.to_lowercase()), "{id}, {when}: {sent}");
            }
            assert!(
                sent.contains(&format!("/entity/{}> ?p ?o .", &id[2..]).to_lowercase()),
                "{id}, {when}: {sent}"
            );
        }
        // What the tenant itself says of the first is in its stream again.
        if !worked.is_empty() {
            assert_eq!(rows(OWN).await, worked);
            assert!(stream().await.contains(&OWN.to_lowercase()));
        }
    }
    assert_eq!(rows(OWN).await, own, "the other takedown left it alone");
}

// 01 §5.4; 0078 §4; 0126 A64: a takedown at the tenant that holds `ts-erase` erases every
// record of an item of one of its entity sources and holds its ID in the source's
// partition. What the source said is then in no column of any table, in no answer, in no
// partner of its cluster and in no dump that is served; what the tenant itself says of
// the item stays; a load skips the ID while it is held; a rebuild derives the same rows,
// the hold among them; and a release lets the next load write it again.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_item_of_a_source_is_taken_down_and_held() {
    use super::marker::{LOADED, LOADED_LABEL, LOADED_OPEN};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasesource").await;
    let db = direct(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    super::marker::loaded_source(&database).await;
    drain(&database).await;
    let t = alice.csrf().await;
    // The tenant says something of its own about the item, and an item of its own is the
    // same thing: a cluster, whose bodies hold what the source said (05 §6.6).
    let out = alice
        .api_post(&format!(
            "action=wbeditentity&id={LOADED}&data={}&token={}",
            enc(r#"{"labels":{"fr":{"language":"fr","value":"Le nôtre"}}}"#),
            enc(&t)
        ))
        .await;
    assert_eq!(out["success"], 1, "{out}");
    let out = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&ts-sameas={LOADED}&token={}",
            enc(r#"{"labels":{"de":{"language":"de","value":"Partner"}}}"#),
            enc(&t)
        ))
        .await;
    let partner = out["entity"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{out}"))
        .to_string();
    drain(&database).await;
    assert_eq!(
        labels_of(&mut alice, LOADED).await,
        (Some(LOADED_LABEL.into()), Some("Le nôtre".into()))
    );
    assert!(
        composed_with(&database, LOADED_LABEL)
            .await
            .contains(&partner),
        "the partner's body holds what the source said"
    );
    assert!(!found_by(&mut alice, LOADED_LABEL).await.is_empty());
    let before = source_records(&database, TENANT, LOADED).await;
    assert!(!before.is_empty() && before.iter().all(|(_, erased)| !erased));
    // 09 §9.7; 0118 A25: a dump taken now holds the item.
    let dumps = std::env::temp_dir().join(format!("ts-takedown-source-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.clone(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: Some(7),
    })
    .await
    .unwrap();
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(
        listed.body["dumps"].as_array().map(Vec::len),
        Some(1),
        "{}",
        listed.body
    );

    let body = |token: &str| json!({"reason": "legal", "authority": "notice:7", "comment": "taken down", "token": token});
    let takedown = |id: &str| format!("/entity/{id}/mirror/erase");
    // Without `ts-erase`, refused.
    let mut bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let bt = bob.csrf().await;
    let r = bob.rest("POST", &takedown(LOADED), Some(body(&bt))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    // Parts are not a takedown's to choose; an ID of a source the tenant does not have is
    // no mirrored entity's; a keyed provider's entity is refused as before (0006 A66); and
    // so is the release of an ID that is not held.
    let mut some = body(&t);
    some["parts"] = json!(["comment"]);
    let r = alice.rest("POST", &takedown(LOADED), Some(some)).await;
    assert_eq!(r.body["code"], "ts-erase-subject-parts", "{}", r.body);
    let r = alice.rest("POST", &takedown("zz:Q1"), Some(body(&t))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-not-mirrored", "{}", r.body);
    let r = alice
        .rest("POST", &takedown("domain:example.org"), Some(body(&t)))
        .await;
    assert_eq!(r.body["code"], "ts-erase-keyed", "{}", r.body);
    let release = format!("/entity/{LOADED}/mirror/release");
    let r = alice
        .rest("POST", &release, Some(json!({"token": t})))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["code"], "ts-not-held", "{}", r.body);

    // 03 §9.9; 0126 A57, A58: what the source's follower refused today, and the error a row
    // of a work queue keeps, quote what the source said. So does what another tenant's
    // follower refused, and a provider's, which the takedown is no matter of.
    follower_refused(&db, TENANT, "source", "lb", LOADED_LABEL).await;
    follower_refused(&db, "", "provider", "wikidata", "Zzprovider").await;
    follower_refused(&db, "elsewhere", "source", "lb", "Zzelsewhere").await;
    let failing = "INSERT INTO ops.projection_work
             (projection, tenant, partition, \"offset\", key, attempts, failed_at, last_error)
         VALUES ('entity', $1, 0, 0, 'Q1', 100, now(), $2)";
    db.execute(
        failing,
        &[&TENANT, &format!("bad label \"{LOADED_LABEL}\"")],
    )
    .await
    .unwrap();
    // 03 §9.3; 0126 A55: an answer of before the takedown is current under its `ETag`.
    let uri = format!("/w/api.php?action=wbgetentities&ids={LOADED}&format=json");
    let (status, etag) = conditional(&alice.router, &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = conditional(&alice.router, &uri, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::NOT_MODIFIED,
        "current before the takedown"
    );

    // The takedown. 0126 §3; 03 §9.11 step 3: what the source said is in some column
    // before it, and in none of any table when it answers.
    common::held_first(&database, &[LOADED_LABEL]).await;
    let since = super::battery::purge_mark(&db).await;
    let epoch = triplespace_projections::export_epoch::current(&db, TENANT)
        .await
        .unwrap();
    let l0 = triplespace_projections::common::l0_epoch(&db, TENANT)
        .await
        .unwrap();
    let r = alice.rest("POST", &takedown(LOADED), Some(body(&t))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["entity"], LOADED, "{}", r.body);
    assert!(r.body["erase"]["offset"].is_u64(), "{}", r.body);
    assert!(r.body["hold"]["offset"].is_u64(), "{}", r.body);
    common::held_only(&database, &[LOADED_LABEL], &[], "when the takedown answers").await;
    // 03 §9.6: the item's tag and its partner's reach the answers that held it, and the
    // tenant's own those that name neither (0126 A54).
    let queued = super::battery::queued_since(&db, since).await;
    for tag in [
        format!("entity:{LOADED}"),
        format!("entity:{partner}"),
        format!("tenant:{TENANT}"),
        format!("suggest:{TENANT}"),
    ] {
        assert!(queued.contains(&tag), "`{tag}` is queued: {queued:?}");
    }
    // 03 §9.3, §12.2: the tenant's L0 epoch moved, so that no process answers from what it
    // kept, nor takes the `ETag` for current.
    assert!(
        triplespace_projections::common::l0_epoch(&db, TENANT)
            .await
            .unwrap()
            > l0,
        "the tenant's L0 epoch moved"
    );
    let (status, _) = conditional(&alice.router, &uri, Some(&etag)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the `ETag` from before the takedown"
    );
    // The follower's row lost its rejects and kept its counts; the row that failed says so
    // still; and the others' are theirs.
    let refused = refused_today(&db, TENANT, "lb").await;
    assert!(!refused.contains(LOADED_LABEL), "{refused}");
    assert!(refused.contains("\"rejected_total\": 1"), "{refused}");
    for (tenant, name, text) in [
        ("", "wikidata", "Zzprovider"),
        ("elsewhere", "lb", "Zzelsewhere"),
    ] {
        let refused = refused_today(&db, tenant, name).await;
        assert!(refused.contains(text), "{refused}");
    }
    let failed = db
        .execute(
            "DELETE FROM ops.projection_work
             WHERE projection = 'entity' AND tenant = $1 AND attempts = 100
               AND last_error IS NOT NULL",
            &[&TENANT],
        )
        .await
        .unwrap();
    assert_eq!(failed, 1, "that the row failed stands");
    // 03 §9.9: the files of the tenant's export jobs go with it.
    assert_ne!(
        triplespace_projections::export_epoch::current(&db, TENANT)
            .await
            .unwrap(),
        epoch,
        "the tenant's export epoch moved"
    );
    // The takedown withdraws the dump.
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    let _ = std::fs::remove_dir_all(&dumps);
    drain(&database).await;
    common::held_only(&database, &[LOADED_LABEL], &[], "after the worker ran").await;
    let after = source_records(&database, TENANT, LOADED).await;
    assert_eq!(after.len(), before.len());
    assert!(after.iter().all(|(_, erased)| *erased), "{after:?}");
    // What the source said is gone; what the tenant said stays; the other item stands.
    assert_eq!(
        labels_of(&mut alice, LOADED).await,
        (None, Some("Le nôtre".into()))
    );
    assert_eq!(
        labels_of(&mut alice, LOADED_OPEN).await.0.as_deref(),
        Some("An open loaded item")
    );
    assert!(found_by(&mut alice, LOADED_LABEL).await.is_empty());
    let held = |id: &'static str| {
        let database = database.clone();
        async move {
            direct(&database)
                .await
                .query_one(
                    "SELECT count(*) FROM view.mirror_hold h JOIN log.partition p USING (partition)
                     WHERE p.tenant = $1 AND p.name = 'source/lb' AND h.entity_id = $2",
                    &[&TENANT, &id],
                )
                .await
                .unwrap()
                .get::<_, i64>(0)
        }
    };
    assert_eq!(held(LOADED).await, 1);
    // The recent changes and the item's history are read with the erased records and the
    // hold in the source's partition.
    alice
        .api("action=query&list=recentchanges&rcprop=ids|title|comment|user&rclimit=50")
        .await;
    mirror_rebuilds_alike(&database).await;

    // A write that names the held ID is refused, as one into a mirror is.
    {
        use scatter_ingest::IngestError;
        use scatter_ingest::write::{Attestation, Request, write_operation};
        use scatter_projection::Backend as _;
        let registry = app.registry_for(&db, TENANT).await.unwrap();
        let request = Request::new(
            TENANT,
            Attestation::by("local:7"),
            triplespace_api_action::edit::now_micros(),
        );
        let op = serde_json::from_value(json!({"op": "put", "id": LOADED,
            "upstream": {"revid": 9}, "size": 90,
            "entity": {"type": "item", "id": LOADED, "claims": {},
                       "labels": {"en": {"language": "en", "value": "Defamatory again"}}}}))
        .unwrap();
        let store = app.store();
        let mut cx = store.begin().await.unwrap();
        let refused = write_operation(store, app.pipeline(), &mut cx, &request, &op, registry)
            .await
            .expect_err("the ID is held");
        assert!(
            matches!(&refused, IngestError::Held(id) if id == LOADED),
            "{refused}"
        );
        store.rollback(cx).await.unwrap();
    }

    // An item the source has never held is held before the first load that brings it.
    // What the source's follower refused of it today goes all the same, and what another
    // source's did stays: nothing was erased in the tenant.
    let early = "lb:Q73000003";
    follower_refused(&db, TENANT, "source", "lb", "Zzearly").await;
    follower_refused(&db, TENANT, "source", "other", "Zzother").await;
    let r = alice.rest("POST", &takedown(early), Some(body(&t))).await;
    let refused = refused_today(&db, TENANT, "lb").await;
    assert!(!refused.contains("Zzearly"), "{refused}");
    let refused = refused_today(&db, TENANT, "other").await;
    assert!(refused.contains("Zzother"), "{refused}");
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body["erase"].is_null(), "{}", r.body);
    assert!(r.body["hold"]["offset"].is_u64(), "{}", r.body);
    assert_eq!(held(early).await, 1);

    // The source says both again: the load skips the two held IDs and writes the third.
    super::marker::load_source(
        &database,
        TENANT,
        "again",
        &[
            (LOADED, "Defamatory again"),
            (LOADED_OPEN, "An open item, renamed"),
            (early, "Held early"),
        ],
    )
    .await;
    drain(&database).await;
    assert_eq!(source_records(&database, TENANT, LOADED).await, after);
    assert!(source_records(&database, TENANT, early).await.is_empty());
    common::held_only(
        &database,
        &["Defamatory again", "Held early"],
        &[],
        "after a load",
    )
    .await;
    assert_eq!(
        labels_of(&mut alice, LOADED_OPEN).await.0.as_deref(),
        Some("An open item, renamed")
    );
    mirror_rebuilds_alike(&database).await;

    // Released, the next load writes it again; nothing erased comes back by itself.
    let r = alice
        .rest(
            "POST",
            &release,
            Some(json!({"comment": "the notice was withdrawn", "token": t})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["released"]["entity"], LOADED, "{}", r.body);
    assert_eq!(source_records(&database, TENANT, LOADED).await, after);
    super::marker::load_source(
        &database,
        TENANT,
        "third",
        &[
            (LOADED, "Corrected label"),
            (LOADED_OPEN, "An open item, renamed"),
        ],
    )
    .await;
    drain(&database).await;
    assert_eq!(
        labels_of(&mut alice, LOADED).await,
        (Some("Corrected label".into()), Some("Le nôtre".into()))
    );
    mirror_rebuilds_alike(&database).await;
}

const BETA: &str = "beta";
const BETA_HOST: &str = "beta.example";

/// Another tenant of the instance, `beta`, with an owner of its own, and that owner's
/// session at the tenant's host.
pub(super) async fn second_tenant(database: &str, name: &str) -> Client {
    use triplespace_cli::tenant;
    const AUTH: &str = "https://auth.example";
    let pw = std::env::temp_dir().join(format!(
        "tsmoderation-{}-{name}-beta.pw",
        std::process::id()
    ));
    std::fs::write(&pw, "beta-secret-1234\n").unwrap();
    tenant::run(tenant::TenantCommand::Create(tenant::Create {
        database: database.to_string(),
        key_file: key_file(database),
        tenant: BETA.into(),
        base: format!("https://{BETA_HOST}"),
        name: None,
        adopt: None,
        owner: None,
        owner_name: "Berta".into(),
        owner_password_file: Some(pw.clone()),
        operator: None,
        auth_base: Some(AUTH.into()),
        owner_login_of: None,
        new_use: false,
    }))
    .await
    .expect("tenant create");
    let _ = std::fs::remove_file(pw);
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&[7u8; 32]),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm: triplespace_cli::common::farm_at(database).await.unwrap(),
            auth_base: Some(AUTH.into()),
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    // The client names the first tenant's host in every request; this router's requests
    // are to the second's.
    let router = router_with(app, triplespace_api_rest::routes()).layer(
        axum::middleware::map_request(|mut r: Request<Body>| async move {
            r.headers_mut()
                .insert(header::HOST, BETA_HOST.parse().unwrap());
            r
        }),
    );
    let mut berta = Client {
        router,
        cookie: None,
    };
    let login =
        berta.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
    let r = berta
        .api_post(&format!(
            "action=clientlogin&username=Berta&password=beta-secret-1234&logintoken={}&loginreturnurl=https://{BETA_HOST}/",
            enc(&login)
        ))
        .await;
    assert_eq!(r["clientlogin"]["status"], "PASS", "{r}");
    berta
}

// 01 §5.4; 0126 A64: an entity source is its tenant's, so its takedown is asked at that
// tenant, whether or not it is the primary one, and reaches that tenant's copy alone. A
// mirror is the instance's: its takedown stays the primary tenant's.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_source_is_taken_down_at_its_own_tenant() {
    use super::marker::{LOADED, declare_source, load_source};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) =
        instance_mirroring("erasebeta", None, vec!["internetdomains".into()]).await;
    let mut berta = second_tenant(&database, "erasebeta").await;
    for (tenant, label) in [(TENANT, "Said to the first"), (BETA, "Said to the second")] {
        declare_source(&database, tenant).await;
        load_source(&database, tenant, "one", &[(LOADED, label)]).await;
    }
    drain(&database).await;
    let db = direct(&database).await;
    let body = |token: &str| json!({"reason": "legal", "authority": "notice:7", "token": token});
    let bt = berta.csrf().await;
    let path = format!("/entity/{LOADED}/mirror/erase");

    // The mirror's data is the instance's, and so is an ID that names no source of the
    // tenant's.
    let r = berta
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(body(&bt)))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["code"], "permissiondenied", "{}", r.body);
    let r = berta
        .rest("POST", "/entity/zz:Q1/mirror/erase", Some(body(&bt)))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-not-mirrored", "{}", r.body);

    // What reaches everything a tenant serves reaches the second's, and nothing of the
    // first's (0126 A54, A55, A58, A64).
    for (tenant, text) in [(TENANT, "Zzfirst"), (BETA, "Zzsecond")] {
        follower_refused(&db, tenant, "source", "lb", text).await;
    }
    let l0 = |tenant: &'static str| {
        let db = &db;
        async move {
            triplespace_projections::common::l0_epoch(db, tenant)
                .await
                .unwrap()
        }
    };
    let (first, second) = (l0(TENANT).await, l0(BETA).await);
    let since = super::battery::purge_mark(&db).await;
    let r = berta.rest("POST", &path, Some(body(&bt))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let tags: Vec<(String, String)> = db
        .query(
            "SELECT DISTINCT tenant, tag FROM ops.purge WHERE id > $1 ORDER BY 1, 2",
            &[&since],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert!(tags.iter().all(|(tenant, _)| tenant == BETA), "{tags:?}");
    for tag in [format!("entity:{LOADED}"), format!("tenant:{BETA}")] {
        assert!(tags.iter().any(|(_, t)| *t == tag), "`{tag}`: {tags:?}");
    }
    assert_eq!(l0(TENANT).await, first, "the first tenant's L0 epoch");
    assert!(l0(BETA).await > second, "the second tenant's L0 epoch");
    assert!(
        refused_today(&db, TENANT, "lb").await.contains("Zzfirst"),
        "the first tenant's follower"
    );
    assert!(
        !refused_today(&db, BETA, "lb").await.contains("Zzsecond"),
        "the second tenant's follower"
    );
    common::held_only(
        &database,
        &["Said to the second"],
        &[],
        "when the takedown answers",
    )
    .await;
    drain(&database).await;
    let erased = |records: Vec<(i64, bool)>| records.iter().map(|(_, e)| *e).collect::<Vec<_>>();
    assert_eq!(
        erased(source_records(&database, BETA, LOADED).await),
        [true]
    );
    assert_eq!(
        erased(source_records(&database, TENANT, LOADED).await),
        [false]
    );
    assert_eq!(
        labels_of(&mut alice, LOADED).await.0.as_deref(),
        Some("Said to the first")
    );
    mirror_rebuilds_alike(&database).await;

    // The hold is the second tenant's: a load of the first tenant's source writes the ID,
    // and the second tenant's skips it until it is released there.
    for tenant in [TENANT, BETA] {
        load_source(&database, tenant, "two", &[(LOADED, "Said again")]).await;
    }
    assert_eq!(
        erased(source_records(&database, TENANT, LOADED).await),
        [false, false]
    );
    assert_eq!(
        erased(source_records(&database, BETA, LOADED).await),
        [true]
    );
    let t = alice.csrf().await;
    let release = format!("/entity/{LOADED}/mirror/release");
    let r = alice
        .rest("POST", &release, Some(json!({"token": t})))
        .await;
    assert_eq!(r.body["code"], "ts-not-held", "{}", r.body);
    let r = berta
        .rest("POST", &release, Some(json!({"token": bt})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

// 01 §5.3; 0009 §7; 0078 §2; 0126 A64: an ID with a colon is a keyed entity's, whose change
// sets are filed under its surrogate (`domain#3`), or a source's item's, whose own are
// filed under the ID. A change set of the tenant's about either, once its content is
// erased, leaves the entity's later states, as one of a local item does.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_change_set_of_an_id_with_a_colon_leaves_the_later_states() {
    use super::marker::LOADED_OPEN;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) = instance("erasecolon").await;
    super::marker::loaded_source(&database).await;
    drain(&database).await;
    let t = alice.csrf().await;
    for (id, first, second) in [
        (
            "domain:example.org",
            "Libel of a domain",
            "The domain's own",
        ),
        (LOADED_OPEN, "Libel of an item", "The item's own"),
    ] {
        let mut revids = Vec::new();
        // The first says a label the second does not touch.
        for (field, text) in [("labels", first), ("descriptions", second)] {
            let r = alice
                .api_post(&format!(
                    "action=wbeditentity&id={}&data={}&token={}",
                    enc(id),
                    enc(&json!({field: {"fr": {"language": "fr", "value": text}}}).to_string()),
                    enc(&t)
                ))
                .await;
            assert!(r.get("error").is_none(), "{id}: {r}");
            revids.push(r["entity"]["lastrevid"].as_u64().expect("a revision"));
        }
        drain(&database).await;
        common::held_first(&database, &[first]).await;
        let record = record_of(&mut alice, revids[0]).await;
        let r = erase(
            &mut alice,
            record,
            json!({"parts": ["content"], "reason": "legal", "authority": "notice:3", "token": t}),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.body);
        common::held_only(&database, &[first], &[], "when the erasure answers").await;
        drain(&database).await;
        common::held_only(&database, &[first], &[], "after the worker ran").await;
        let got = alice
            .api(&format!("action=wbgetentities&ids={}", enc(id)))
            .await;
        assert_eq!(
            got["entities"][id]["descriptions"]["fr"]["value"], second,
            "{got}"
        );
    }
    mirror_rebuilds_alike(&database).await;
}

/// Runs `erase` while `edit`, a write already appended in a unit of work, is not committed
/// yet: the erasure waits for it. Then commits the edit and gives the erasure's answer.
async fn erase_during(
    alice: &Client,
    store: &triplespace_api_ingest::PgIngest,
    edit: triplespace_projections::PgCx,
    path: String,
    token: &str,
) -> Reply {
    use scatter_projection::Backend as _;
    let mut other = Client {
        router: alice.router.clone(),
        cookie: alice.cookie.clone(),
    };
    let body = json!({"reason": "privacy", "authority": "ticket:1", "token": token});
    let erase = tokio::spawn(async move { erase_subject(&mut other, &path, body).await });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert!(!erase.is_finished(), "the erasure waits for the edit");
    store.commit(edit).await.unwrap();
    erase.await.unwrap()
}

/// The parts still held of every record of `graph` under `key` or page ID, but for
/// `erase` records.
async fn parts_left(database: &str, graph: &str, key: &str) -> Vec<(i64, i16)> {
    direct(database)
        .await
        .query(
            "SELECT r.\"offset\", r.erased FROM log.record r JOIN log.partition p USING (partition)
             WHERE p.tenant = $1 AND p.name = $2 AND r.payload_type <> 'scatter:v0/erase'
               AND (r.key = $3 OR r.page_id::text = $3) ORDER BY 1",
            &[&TENANT, &graph, &key],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// `verify` over a backup of the whole instance finds nothing wrong (01 §8.3).
async fn backup_is_clean(database: &str, name: &str) {
    use triplespace_cli::log_bundle;
    let out = std::env::temp_dir().join(format!("tserasure-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    log_bundle::export(&log_bundle::Export {
        database: database.into(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: out.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .unwrap();
    let reports = log_bundle::verify(&log_bundle::Verify {
        bundle: out.clone(),
        level: log_bundle::VerifyLevel::Bodies,
        records: false,
        keys: None,
        blobs: triplespace_cli::blobs::Depth::Presence,
        blob_dir: None,
    })
    .await
    .unwrap();
    for (p, r) in &reports {
        assert!(r.is_clean(), "{}: {:?}", p.origin, r.problems);
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// 01 §5.1; 0006 A71: an erasure by subject waits for an edit in progress and erases what
/// it wrote too, so that no revision before the `erase` record is left.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_in_progress_is_erased_with_its_entity() {
    use scatter_ingest::write::{Attestation, Request, write_operation};
    use scatter_projection::Backend as _;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("eraserace").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"A libel"}}}"#);
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={data}&token={}",
            enc(&at)
        ))
        .await;
    let id = made["entity"]["id"].as_str().expect("an item").to_string();
    let store = app.store();
    let mut cx = store.begin().await.unwrap();
    let request = Request::new(
        TENANT,
        Attestation::by("local:7"),
        triplespace_api_action::edit::now_micros(),
    );
    let op = serde_json::from_value(
        json!({"op": "add", "id": id, "labels": {"de": "Eine Verleumdung"}}),
    )
    .unwrap();
    let registry = scatter_providers::Registry::default_registry();
    write_operation(store, app.pipeline(), &mut cx, &request, &op, registry)
        .await
        .unwrap();
    let r = erase_during(&alice, store, cx, format!("/entity/{id}"), &at).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let left = parts_left(&database, "local", &id).await;
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().all(|(_, erased)| *erased == 7), "{left:?}");
    drain(&database).await;
    let gone = alice
        .api(&format!("action=wbgetentities&ids={id}&props=labels"))
        .await;
    assert!(!gone.to_string().contains("Verleumdung"), "{gone}");
    backup_is_clean(&database, "race").await;
}

/// 01 §5.1, §7; 0006 A71: the same for a page, whose `text` part `verify` finds erased by
/// name (01 §8.3); and an edit that waited while the page was erased is an edit
/// conflict, rather than putting text back under an erased page.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_in_progress_is_erased_with_its_page() {
    use scatter_ingest::IngestError;
    use scatter_ingest::write::{Attestation, RawRecord, Request, write_raw};
    use scatter_log::cbor::Value as Cbor;
    use scatter_projection::Backend as _;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("eraserpage").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let made = alice
        .api_post(&format!(
            "action=edit&title=Project:Gone&text=A+libel&token={}",
            enc(&at)
        ))
        .await;
    let page = made["edit"]["pageid"].as_u64().expect("a page");
    let store = app.store();
    let request = |base| {
        let mut r = Request::new(
            TENANT,
            Attestation::by("local:7"),
            triplespace_api_action::edit::now_micros(),
        );
        r.base_offset = base;
        r
    };
    let edit = |text: &str| RawRecord {
        graph: "pages".into(),
        payload_type: "scatter:v0/page".into(),
        key: Some(page.to_string()),
        page_id: Some(page),
        content: Cbor::from_json(&json!({"op": "edit"})),
        extra: vec![Cbor::text(text)],
    };
    let mut cx = store.begin().await.unwrap();
    let written = write_raw(
        store,
        app.pipeline(),
        &mut cx,
        &request(None),
        edit("A worse libel"),
    )
    .await
    .unwrap();
    let base = written.offset();
    let r = erase_during(&alice, store, cx, format!("/page/{page}"), &at).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let left = parts_left(&database, "pages", &page.to_string()).await;
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().all(|(_, erased)| *erased == 15), "{left:?}");

    // An edit that read the page before the erasure and reaches the log after it.
    let mut cx = store.begin().await.unwrap();
    let late = write_raw(
        store,
        app.pipeline(),
        &mut cx,
        &request(Some(base)),
        edit("The libel again"),
    )
    .await;
    store.rollback(cx).await.unwrap();
    assert!(
        matches!(late, Err(IngestError::Conflict { .. })),
        "{:?}",
        late.map(|w| w.offset())
    );
    drain(&database).await;
    let gone = alice
        .api("action=query&titles=Project:Gone&prop=revisions&rvprop=content&rvslots=main")
        .await;
    assert_eq!(gone["query"]["pages"][0]["missing"], true, "{gone}");
    backup_is_clean(&database, "racepage").await;
}

/// 01 §5.1, §7; 0006 A71, over HTTP: a page's edit and move and a thread's post, sent while
/// the page and the thread are being erased, wait for the erasure and are refused: none
/// writes under what is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_waited_for_an_erasure_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasewait").await;
    grant(&app, "Alice", "suppress").await;
    let at = alice.csrf().await;
    let (thread, [first, ..], _) = a_thread(&mut alice, &at).await;
    let made = alice
        .api_post(&format!(
            "action=edit&title=Project:Gone&text=A+libel&token={}",
            enc(&at)
        ))
        .await;
    let page = made["edit"]["pageid"].as_u64().expect("a page");
    let another = || Client {
        router: alice.router.clone(),
        cookie: alice.cookie.clone(),
    };
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(500));
    let whole = json!({"reason": "privacy", "authority": "ticket:1", "token": at,
        "parts": ["attestation", "content", "comment", "text"]});
    for (path, is_thread) in [
        (format!("/page/{page}"), false),
        (format!("/page/{thread}"), true),
    ] {
        // Another write holds the partition; the erasure waits for it, then the edit.
        let mut holder = database
            .parse::<Config>()
            .unwrap()
            .connect(NoTls)
            .await
            .unwrap();
        tokio::spawn(holder.1);
        let held = holder.0.transaction().await.unwrap();
        held.execute(
            "SELECT 1 FROM log.partition WHERE tenant = $1 AND name = 'pages' FOR UPDATE",
            &[&TENANT],
        )
        .await
        .unwrap();
        let (mut eraser, mut writer) = (another(), another());
        let body = if is_thread {
            whole.clone()
        } else {
            json!({"reason": "privacy", "authority": "ticket:1", "token": at})
        };
        let erase = tokio::spawn(async move { erase_subject(&mut eraser, &path, body).await });
        pause().await;
        let token = at.clone();
        let write = tokio::spawn(async move {
            if is_thread {
                let post = json!({"inReplyTo": first, "text": "SECRET again", "token": token});
                let r = writer
                    .rest("POST", &format!("/thread/{thread}/post"), Some(post))
                    .await;
                assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
            } else {
                // A move names no base, and is refused as the edit is.
                let mut mover = Client {
                    router: writer.router.clone(),
                    cookie: writer.cookie.clone(),
                };
                let token = enc(&token);
                let (edit, to) = (
                    format!("action=edit&title=Project:Gone&text=SECRET+again&token={token}"),
                    format!("action=move&from=Project:Gone&to=Project:There&token={token}"),
                );
                let (e, m) = tokio::join!(writer.api_post(&edit), mover.api_post(&to));
                for r in [e, m] {
                    assert_eq!(r["error"]["code"], "editconflict", "{r}");
                }
            }
        });
        pause().await;
        assert!(!erase.is_finished() && !write.is_finished(), "both wait");
        held.commit().await.unwrap();
        let r = erase.await.unwrap();
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        write.await.unwrap();
    }
    for key in [page, thread] {
        let left = parts_left(&database, "pages", &key.to_string()).await;
        assert!(
            !left.is_empty() && left.iter().all(|(_, erased)| *erased == 15),
            "{key}: {left:?}"
        );
    }
    rebuilds_alike(&database).await;
}

/// 09 §9.7; 0118 A13, A24, A26 (0126 A20): an erasure withdraws the dumps that could hold
/// its record, as a suppression does; one of a record written after a dump leaves it,
/// and so does one of a page's revision, which no dump holds; an ACL record that puts a
/// page behind a confidential restriction withdraws the dumps taken before it, and
/// writing the same restriction again withdraws none; a deletion withdraws none.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_erasure_and_a_confidential_restriction_withdraw_dumps() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasedumps").await;
    let dumps = std::env::temp_dir().join(format!("ts-erasedumps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    grant(&app, "Alice", "sysop").await;
    grant(&app, "Alice", "suppress").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let at = alice.csrf().await;
    let t = enc(&at);
    let dump = || async {
        triplespace_cli::dump::run(triplespace_cli::dump::Dump {
            database: database.clone(),
            replica: None,
            tenant: TENANT.into(),
            dir: dumps.clone(),
            keep: Some(7),
        })
        .await
        .unwrap();
    };
    // A dump is named by the second it shows, so the steps are a second apart.
    let tick = || tokio::time::sleep(std::time::Duration::from_millis(1100));
    let edit = async |c: &mut Client, title: &str, text: &str| -> u64 {
        let e = c
            .api_post(&format!(
                "action=edit&title={title}&text={}&token={t}",
                enc(text)
            ))
            .await;
        e["edit"]["newrevid"]
            .as_u64()
            .unwrap_or_else(|| panic!("{e}"))
    };
    let names = async |c: &mut Client| -> Vec<String> {
        let listed = c.send("GET", "/dumps/", None, None, &[]).await;
        listed.body["dumps"]
            .as_array()
            .unwrap_or_else(|| panic!("{}", listed.body))
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect()
    };
    let last = async |c: &mut Client, id: &str| -> u64 {
        c.api(&format!("action=wbgetentities&ids={id}")).await["entities"][id]["lastrevid"]
            .as_u64()
            .expect("a revision")
    };
    let page_libel = edit(&mut alice, "Project:Erased", "A libel.").await;
    edit(&mut alice, "Project:Erased", "Fixed.").await;
    edit(&mut alice, "Project:Gone", "Routine.").await;
    edit(&mut alice, "Project:Secret", "Minutes.").await;
    // An item's change sets are in the `local` partition, whose records a dump holds.
    let fine = item(&mut alice, "Fine", &t).await;
    set_label(&mut alice, &at, &fine, "A libel").await;
    let libel = last(&mut alice, &fine).await;
    set_label(&mut alice, &at, &fine, "Fixed").await;
    tick().await;
    dump().await;
    let first = names(&mut anon).await;
    assert_eq!(first.len(), 1);
    tick().await;
    set_label(&mut alice, &at, &fine, "Later").await;
    let later = last(&mut alice, &fine).await;
    set_label(&mut alice, &at, &fine, "Latest").await;
    tick().await;

    // A deletion withdraws none (0118 A6).
    let d = alice
        .api_post(&format!(
            "action=delete&title=Project:Gone&reason=Routine&token={t}"
        ))
        .await;
    assert!(d.get("error").is_none(), "{d}");
    assert_eq!(names(&mut anon).await, first);

    // 0118 A26: a page's revision is in no dump, so its erasure withdraws none, though
    // the dump was taken while the revision was public.
    let ask = json!({"reason": "privacy", "authority": "ticket:1", "token": at});
    let record = record_of(&mut alice, page_libel).await;
    let r = erase(&mut alice, record, ask.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(names(&mut anon).await, first);

    // The dump was taken before this change set was written, and stays.
    let record = record_of(&mut alice, later).await;
    let r = erase(&mut alice, record, ask.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(names(&mut anon).await, first);

    // It was taken while this one was public, and is withdrawn.
    let record = record_of(&mut alice, libel).await;
    let r = erase(&mut alice, record, ask.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(names(&mut anon).await, Vec::<String>::new());
    let r = anon
        .send(
            "GET",
            &format!("/dumps/{}/manifest.json", first[0]),
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Withdrawing started no dump; the next one is served, and writing it deleted the
    // withdrawn one.
    tick().await;
    dump().await;
    let second = names(&mut anon).await;
    assert_eq!(second.len(), 1);
    assert_ne!(second, first);
    assert!(!dumps.join(TENANT).join(&first[0]).exists(), "deleted");

    // A confidential restriction withdraws the dumps taken before it.
    tick().await;
    let protect = async |c: &mut Client| {
        let p = c
            .api_post(&format!(
                "action=protect&title=Project:Secret&protections=read%3Downer&token={t}"
            ))
            .await;
        assert!(p.get("error").is_none(), "{p}");
    };
    protect(&mut alice).await;
    assert_eq!(names(&mut anon).await, Vec::<String>::new());

    // The same restriction written again puts nothing new behind it: a dump taken under
    // it holds none of the page, and stays.
    tick().await;
    dump().await;
    let third = names(&mut anon).await;
    assert_eq!(third.len(), 1);
    tick().await;
    protect(&mut alice).await;
    assert_eq!(names(&mut anon).await, third);
    let _ = std::fs::remove_dir_all(&dumps);
}

/// 09 §9.7; 0118 A26: a dump is held against an erasure by what its snapshot saw of the
/// log, not by the clock. An erasure whose record is written, and timed, before a dump is
/// taken, and committed after it, is one the dump did not see: the dump holds the erased
/// label, and is withdrawn though it is named after the erasure's second.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_dump_that_did_not_see_an_erasure_is_withdrawn_by_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasedumprace").await;
    let dumps = std::env::temp_dir().join(format!("ts-erasedumprace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dumps);
    app.set_dumps_dir(dumps.clone());
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let at = alice.csrf().await;
    let t = enc(&at);
    let q = item(&mut alice, "Fine", &t).await;
    set_label(&mut alice, &at, &q, "A libel").await;
    let libel =
        alice.api(&format!("action=wbgetentities&ids={q}")).await["entities"][&q]["lastrevid"]
            .as_u64()
            .expect("a revision");
    set_label(&mut alice, &at, &q, "Fixed").await;
    let (partition, offset) = record_of(&mut alice, libel).await;
    let actor: String = direct(&database)
        .await
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Alice'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);

    // The erasure is begun, and its record written with its time, before the dump.
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    let (ingest, pipeline) = triplespace_cli::common::store(&database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&ingest).await.unwrap();
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros(),
    )
    .unwrap();
    let erased = triplespace_api_ingest::erasure::erase(
        &ingest,
        &pipeline,
        &mut cx,
        TENANT,
        partition,
        &triplespace_projections::erasure::Erase {
            targets: triplespace_projections::erasure::Targets::Offsets(vec![offset]),
            parts: None,
            reason: "privacy".into(),
            authority: "ticket:2".into(),
            stood: Vec::new(),
        },
        None,
        &actor,
        now,
    )
    .await
    .expect("the change set is erased");

    // The dump is taken a second later, while the erasure has not committed: its
    // snapshot holds the label, and it is served.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.clone(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: Some(7),
    })
    .await
    .unwrap();
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    let name = listed.body["dumps"][0]["name"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", listed.body))
        .to_string();
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(dumps.join(TENANT).join(&name).join("manifest.json")).unwrap(),
    )
    .unwrap();
    let saw = manifest["seen"][partition.to_string()]
        .as_u64()
        .unwrap_or_else(|| panic!("{manifest}"));
    assert!(
        offset < saw && saw <= erased.offset,
        "the dump saw the change set at {offset} and not its erasure at {}: {saw}",
        erased.offset
    );

    // 0118 §8 (A28); 0127 §1 (A10): a file of the dump carries the dump's tag, and with
    // no purge address set a proxy keeps it no longer than any other answer; a client
    // keeps it a day. Nothing is queued for a dump that is served.
    let file = manifest["files"][0]["name"].as_str().unwrap().to_string();
    let served = anon
        .send("GET", &format!("/dumps/{name}/{file}"), None, None, &[])
        .await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(
        served.headers[header::CACHE_CONTROL],
        "public, max-age=86400, s-maxage=60"
    );
    let tag = format!("dump:{TENANT}:{name}");
    let tags = served.headers["cache-tag"].to_str().unwrap().to_string();
    assert!(tags.split(", ").any(|t| t == tag), "{tags}");
    assert_eq!(
        triplespace_api_action::dump_worker::pass(&app)
            .await
            .unwrap(),
        vec![]
    );

    // The erasure commits, and the dump is withdrawn: its tag is queued, once.
    scatter_projection::Backend::commit(&ingest, cx)
        .await
        .unwrap();
    assert_eq!(
        triplespace_api_action::dump_worker::pass(&app)
            .await
            .unwrap(),
        vec![(TENANT.to_string(), vec![name.clone()])]
    );
    assert_eq!(
        triplespace_api_action::dump_worker::pass(&app)
            .await
            .unwrap(),
        vec![]
    );
    let queued: i64 = direct(&database)
        .await
        .query_one(
            "SELECT count(*) FROM ops.purge WHERE tenant = $1 AND reason = 'withdraw' AND tag = $2",
            &[&TENANT, &tag],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(queued, 1);
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    let r = anon
        .send(
            "GET",
            &format!("/dumps/{name}/manifest.json"),
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // 0118 §8 (A31): the next dump deletes the withdrawn one, and queues its purge itself
    // where the server's pass had not met it, since no pass finds a directory that is gone.
    let db = direct(&database).await;
    db.execute(
        "DELETE FROM ops.dump_withdrawn WHERE tenant = $1",
        &[&TENANT],
    )
    .await
    .unwrap();
    db.execute(
        "DELETE FROM ops.purge WHERE tenant = $1 AND reason = 'withdraw'",
        &[&TENANT],
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    triplespace_cli::dump::run(triplespace_cli::dump::Dump {
        database: database.clone(),
        replica: None,
        tenant: TENANT.into(),
        dir: dumps.clone(),
        keep: Some(7),
    })
    .await
    .unwrap();
    assert!(!dumps.join(TENANT).join(&name).exists());
    let queued: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.purge WHERE tenant = $1 AND reason = 'withdraw' AND tag = $2",
            &[&TENANT, &tag],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        queued, 1,
        "the dump writer queued the withdrawn dump's purge"
    );
    let _ = std::fs::remove_dir_all(&dumps);
}

// 0126 §1 (A28); 03 §9.9; 09 §9.8 rule 1: every handler a registry entry names is one the
// erasure and the moderation projection have, and every handler is named. The three of
// the crates above the projections are modules of those crates.
#[test]
fn the_registries_name_handlers_that_exist() {
    #[allow(unused_imports)]
    use triplespace_accounts::{bindings as _, logins as _};
    #[allow(unused_imports)]
    use triplespace_rdf::updates as _;
    triplespace_projections::erasure::check_handlers().unwrap();
    let above: Vec<(&str, &str)> = triplespace_projections::erasure::handlers()
        .filter(|h| h.krate != "triplespace-projections")
        .map(|h| (h.krate, h.name))
        .collect();
    assert_eq!(
        above,
        [
            ("triplespace-accounts", "bindings"),
            ("triplespace-accounts", "logins"),
            ("triplespace-rdf", "updates"),
        ]
    );
}

/// A job's row: its status, whether it has counts, and how many rejected lines it shows.
pub(super) async fn job_row(db: &tokio_postgres::Client, job: i64) -> (String, bool, i64) {
    let r = db
        .query_one(
            "SELECT j.status, j.counts IS NOT NULL,
                    (SELECT count(*) FROM view.job_reject r
                     WHERE r.tenant = j.tenant AND r.job_id = j.job_id)
             FROM view.job j WHERE j.tenant = $1 AND j.job_id = $2",
            &[&TENANT, &job],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2))
}

/// The record of a job's event of an action.
pub(super) async fn job_event(db: &tokio_postgres::Client, job: i64, action: &str) -> (u64, u64) {
    let r = db
        .query_one(
            "SELECT partition, \"offset\" FROM view.activity
             WHERE tenant = $1 AND log_type = 'job' AND log_action = $2 AND target_id = $3",
            &[&TENANT, &action, &job.to_string()],
        )
        .await
        .unwrap();
    let (p, o): (i64, i64) = (r.get(0), r.get(1));
    (
        u64::from_ne_bytes(p.to_ne_bytes()),
        u64::try_from(o).unwrap(),
    )
}

/// Appends a job event to the tenant's `log` partition, as a job writes one.
pub(super) async fn job_event_as_it_was(
    app: &App,
    actor: &str,
    job: u64,
    action: &str,
    params: Value,
) {
    use scatter_ingest::store::{IngestStore as _, Sequence};
    use scatter_projection::Backend as _;
    let store = app.store();
    let mut cx = store.begin().await.unwrap();
    let log = store
        .partition(&mut cx, TENANT, "log")
        .await
        .unwrap()
        .unwrap();
    let now = triplespace_api_action::edit::now_micros();
    let mut d = triplespace_cli::common::draft(
        "scatter:v0/logevent",
        &job.to_string(),
        &json!({
            "type": "job", "action": action, "time": now,
            "target": {"kind": "job", "id": job},
            "params": params,
        }),
        actor,
        None,
        now,
    )
    .unwrap();
    d.logid = Some(
        store
            .next_id(&mut cx, TENANT, &Sequence::Log)
            .await
            .unwrap(),
    );
    scatter_ingest::write::append_projected(
        store,
        app.pipeline(),
        &mut cx,
        log,
        d,
        scatter_projection::Budget::NONE,
    )
    .await
    .unwrap();
    store.commit(cx).await.unwrap();
}

/// 0126 §2 (A29, A32, A33); 03 §9.10; 16 §2.2: a job writes its rejected lines in a
/// `job/rejected-lines` record before its finish. An erasure takes that record's content,
/// and the lines leave the job's page while its status and counts stand; the finish's
/// content and the lines' attestation are refused (`ts-erase-act`). A finish written
/// before that record existed holds the lines, and erasing its content leaves the job
/// closed as `erased`, with no counts and no lines. A rebuild derives both.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_jobs_rejected_lines_are_erased_and_its_finish_stands() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("erasejobs").await;
    grant(&app, "Alice", "suppress").await;
    let _bob = account(&alice.router, "Bob", "bob-password-1234").await;
    let at = alice.csrf().await;
    let db = direct(&database).await;
    let body = |parts: Value| json!({"reason": "privacy", "authority": "ticket:9", "parts": parts, "token": at});

    // A job as one is recorded now: its rejected lines in a record of their own, before
    // its finish (the writer is `scatter-ingest`'s, whose tests hold it to this).
    let actor: String = db
        .query_one(
            "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = 'Bob'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let reject = json!([{"line": 317, "match": {"orcid": "0000-0002-1825-0097"}, "reason": "no such property"}]);
    let new = 9_000_000_u64;
    let job = i64::try_from(new).unwrap();
    let begun = json!({"source": "file", "graph": "local", "mode": "import"});
    job_event_as_it_was(&app, &actor, new, "start", begun.clone()).await;
    job_event_as_it_was(
        &app,
        &actor,
        new,
        "rejected-lines",
        json!({"rejects": reject}),
    )
    .await;
    job_event_as_it_was(
        &app,
        &actor,
        new,
        "finish",
        json!({"counts": {"created": 1, "rejected": 1}}),
    )
    .await;
    assert_eq!(job_row(&db, job).await, ("finished".into(), true, 1));

    // The finish stands; the lines' record loses its content and nothing else.
    let finish = job_event(&db, job, "finish").await;
    let lines = job_event(&db, job, "rejected-lines").await;
    assert!(
        lines.1 < finish.1,
        "the lines are written before the finish"
    );
    let r = erase(&mut alice, finish, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    let r = erase(&mut alice, lines, body(json!(["attestation"]))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    let r = erase(&mut alice, lines, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(job_row(&db, job).await, ("finished".into(), true, 0));

    // A job as one was recorded before: its finish holds the lines with its counts.
    let old = 9_000_001_u64;
    let old_id = i64::try_from(old).unwrap();
    job_event_as_it_was(&app, &actor, old, "start", begun).await;
    job_event_as_it_was(
        &app,
        &actor,
        old,
        "finish",
        json!({
            "counts": {"created": 1, "rejected": 1},
            "rejects": reject,
        }),
    )
    .await;
    assert_eq!(job_row(&db, old_id).await, ("finished".into(), true, 1));
    // 0118 §6 (A32): the feed is public, so its row of a job's event holds the counts and
    // none of the job's parameters or rejected lines, erased or not.
    let fed: Vec<(String, Option<Value>)> = db
        .query(
            "SELECT log_action, params FROM view.activity
             WHERE tenant = $1 AND log_type = 'job' AND target_id = $2 ORDER BY \"offset\"",
            &[&TENANT, &old_id.to_string()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        fed,
        vec![
            ("start".to_string(), Some(json!({}))),
            (
                "finish".to_string(),
                Some(json!({"counts": {"created": 1, "rejected": 1}}))
            ),
        ]
    );
    let finish = job_event(&db, old_id, "finish").await;
    let start = job_event(&db, old_id, "start").await;
    let r = erase(&mut alice, start, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-erase-act", "{}", r.body);
    let r = erase(&mut alice, finish, body(json!(["content"]))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(job_row(&db, old_id).await, ("erased".into(), false, 0));
    let gone: i64 = db
        .query_one(
            "SELECT count(*) FROM view.activity WHERE tenant = $1 AND params::text LIKE '%0000-0002-1825-0097%'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(gone, 0, "the feed's copy of the lines goes with the record");

    // The job's page answers for both, and a rebuild derives the same rows.
    let r = alice.rest("GET", &format!("/jobs/{old}"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["status"], "erased", "{}", r.body);
    rebuilds_alike(&database).await;
    assert_eq!(job_row(&db, job).await, ("finished".into(), true, 0));
    assert_eq!(job_row(&db, old_id).await, ("erased".into(), false, 0));
}
