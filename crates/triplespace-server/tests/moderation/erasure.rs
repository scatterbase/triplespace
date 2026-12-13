//! Erasure through `POST /record/{partition}/{offset}/erase` (01 §5; 0006 §7, A38; 03
//! §9.6): the parts go from the log, the history keeps the revision with its flags, the
//! stored text goes, a change set's later states are folded without it, the caches are
//! told, and the erasure is a log event.

use super::*;

/// The record of a revision, as `rvprop=record` names it.
async fn record_of(c: &mut Client, revid: u64) -> (u64, u64) {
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

async fn erase(c: &mut Client, record: (u64, u64), body: Value) -> Reply {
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

    // The comment.
    let r = erase(
        &mut alice,
        first,
        json!({"parts": ["comment"], "reason": "privacy", "authority": "ticket:1",
               "comment": "personal data", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["parts"], json!(["comment"]));
    let erase_offset = r.body["erase"]["offset"].as_u64().unwrap();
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
    assert_eq!(tags, [format!("page:{page}")], "its tag is queued");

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
            "SELECT count(*) FROM view.entity_revision WHERE partition = $1 AND \"offset\" = $2",
            &[
                &triplespace_db::ids::partition_to_db(first.0),
                &i64::try_from(first.1).unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 0, "the revision's stored text goes");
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
    // keeps its title and all three revisions, and the pages partition's activity rows
    // are the same.
    let rows = || async {
        direct(&database)
            .await
            .query(
                "SELECT concat_ws('|', \"offset\", kind, target_id, actor_key, comment, visibility)
                 FROM view.activity a JOIN log.partition p USING (partition)
                 WHERE a.tenant = $1 AND p.name = 'pages' ORDER BY \"offset\"",
                &[&TENANT],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
    };
    let before = (rows().await, history(&mut alice).await);
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    triplespace_cli::status::rebuild_database(&database, &farm)
        .await
        .expect("the rebuild");
    let after = (rows().await, history(&mut alice).await);
    assert_eq!(after, before, "a rebuild derives the same views");
    assert_eq!(
        after.1["query"]["pages"][0]["revisions"]
            .as_array()
            .map(Vec::len),
        Some(3),
        "{}",
        after.1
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
    triplespace_cli::worker::run(triplespace_cli::worker::WorkerCommand::Run(
        triplespace_cli::worker::Run {
            at: triplespace_cli::worker::At {
                database: database.clone(),
            },
            workers: 1,
            until_idle: true,
            idle_ms: 10,
        },
    ))
    .await
    .expect("the worker runs until idle");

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

    // What the erasure wrote is what a rebuild derives from the log (01 §5.3): the local
    // partition's activity rows, stored states and graph state, rebuilt, are the same.
    let snapshot =
        || async {
            let db = direct(&database).await;
            let rows = |sql: &'static str| {
                let db = &db;
                async move {
                    db.query(sql, &[&TENANT])
                        .await
                        .unwrap()
                        .iter()
                        .map(|r| r.get::<_, String>(0))
                        .collect::<Vec<_>>()
                }
            };
            (
            rows("SELECT concat_ws('|', \"offset\", kind, target_id, actor_key, comment, visibility)
                  FROM view.activity a JOIN log.partition p USING (partition)
                  WHERE a.tenant = $1 AND p.name = 'local' ORDER BY \"offset\"")
            .await,
            rows("SELECT concat_ws('|', revid, \"offset\", encode(state, 'escape'))
                  FROM view.entity_revision WHERE tenant = $1 ORDER BY revid")
            .await,
            rows("SELECT concat_ws('|', entity_id, \"offset\", encode(state, 'escape'))
                  FROM view.graph_state WHERE tenant = $1 ORDER BY entity_id")
            .await,
        )
        };
    let before = snapshot().await;
    assert!(
        before.0.iter().any(|r| r.contains("erased")),
        "the erased row is there to compare: {before:?}"
    );
    let farm = triplespace_cli::common::farm_at(&database).await.unwrap();
    triplespace_cli::status::rebuild_database(&database, &farm)
        .await
        .expect("the rebuild");
    assert_eq!(snapshot().await, before, "a rebuild derives the same views");
}
