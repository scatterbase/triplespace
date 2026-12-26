//! Erasure through `POST /record/{partition}/{offset}/erase` (01 §5; 0006 §7, A38; 03
//! §9.6): the parts go from the log, the history keeps the revision with its flags, the
//! stored text goes, a change set's later states are folded without it, the caches are
//! told, and the erasure is a log event.

use super::*;

/// Runs the projection worker until no queued work is left: composition, resolution and
/// RDF follow an erasure there.
async fn drain(database: &str) {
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

/// The tenant's rows in every view an erasure of local revisions reaches, one string per
/// row, so a rebuild can be compared with what the erasure wrote (01 §5.3).
async fn views(database: &str) -> Vec<Vec<String>> {
    const QUERIES: [&str; 17] = [
        "SELECT concat_ws('|', p.name, \"offset\", kind, target_kind, target_id, actor_key, comment,
                visibility, log_type, log_action)
         FROM view.activity a JOIN log.partition p USING (partition)
         WHERE a.tenant = $1 AND p.name IN ('local', 'pages') ORDER BY 1",
        "SELECT concat_ws('|', entity_id, revid, \"offset\", md5(state))
         FROM view.entity_revision WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, \"offset\", md5(state))
         FROM view.graph_state WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, graph, \"offset\", upstream_version, encode(content_hash, 'hex'), size)
         FROM view.entity_source WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', id, page_id, local_offset, local_revid, md5(coalesce(resolved, ''::bytea)))
         FROM view.entity WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id, kind, lang, ordinal, text)
         FROM view.term WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, ns, title, content_model, latest_offset, latest_revid, is_redirect)
         FROM view.page WHERE tenant = $1 AND NOT reserved ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_page_id) FROM view.redirect WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, md5(row(t.*)::text)) FROM view.page_text t WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', from_page, target_kind, target_id, from_render)
         FROM view.page_link WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, category, from_render)
         FROM view.page_category WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', entity_id) FROM view.identifier WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_kind, target_id, talk_page_id, subject, status, post_count)
         FROM view.thread WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', revid, thread_id, coalesce(parent_revid::text, '-'),
                coalesce(actor, '-'), latest_offset)
         FROM view.post WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', thread_id, talk_page_id, home, attached_revid)
         FROM view.thread_attachment WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', page_id, target_kind, target_id)
         FROM view.talk_page WHERE tenant = $1 ORDER BY 1",
        "SELECT concat_ws('|', talk_page_id, thread_id, latest_offset, latest_revid)
         FROM view.talk_page_thread WHERE tenant = $1 ORDER BY 1",
    ];
    let db = direct(database).await;
    let mut out = Vec::new();
    for q in QUERIES {
        out.push(
            db.query(q, &[&TENANT])
                .await
                .unwrap_or_else(|e| panic!("{q}: {e}"))
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect(),
        );
    }
    out
}

/// Rebuilds the database from its log and asserts that every view an erasure reaches
/// comes out as the erasure left it (01 §5.3: a rebuild needs nothing more).
async fn rebuilds_alike(database: &str) {
    let before = views(database).await;
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    triplespace_cli::status::rebuild_database(database, &farm)
        .await
        .expect("the rebuild");
    let after = views(database).await;
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert_eq!(a, b, "view {i}: a rebuild derives what the erasure wrote");
    }
}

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
    let config: i64 = db
        .query_one(
            "SELECT partition FROM log.partition WHERE tenant = $1 AND name = 'config'",
            &[&TENANT],
        )
        .await
        .unwrap()
        .get(0);
    let r = erase(
        &mut alice,
        (u64::from_ne_bytes(config.to_ne_bytes()), 0),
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
    // record's `d:` keys and L2 the answers about it.
    let mut tags = tags;
    tags.sort();
    assert_eq!(
        tags,
        [
            format!("page:{page}"),
            format!("record:{}:{}", first.0, first.1)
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
async fn a_thread(alice: &mut Client, at: &str) -> (u64, [u64; 3], u64) {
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
async fn thread_links(database: &str, thread: u64) -> Vec<String> {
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

/// 03 §9.6 step 2; 03 §9.1 principle 4: an erasure of an entity's terms deletes the
/// tenant's `sug:` keys, so an erased label is not suggested from L1 for the rest of the
/// 60-second TTL of 03 §12.1. A suggestion list's key names the reader's index and no
/// entity, so nothing the erasure moved made the list unreachable, and it was kept.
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
    let terms = |views: Vec<Vec<String>>| views.concat().join("\n");
    assert!(terms(views(&database).await).contains("Libellous"));

    let r = erase(
        &mut alice,
        (partition, offset),
        json!({"reason": "legal", "authority": "notice:9", "token": at}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    // No worker has run since the erasure.
    let after = terms(views(&database).await);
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

/// 01 §5.2 (0013 §3, A121, A122): the erasure's own transaction queues the tables it
/// left old row versions in, the partition's record table and the views it rewrote; the
/// worker vacuums each once no transaction as old as the erasure is still running, and
/// the public API's role may vacuum them all.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_queues_its_tables_and_the_worker_vacuums_them() {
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
            .all(|t| t.starts_with("log.") || t.starts_with("view.")),
        "{queued:?}"
    );
    let may: bool = db
        .query_one(
            "SELECT bool_and(has_table_privilege('ts_server', t::regclass, 'MAINTAIN'))
             FROM unnest($1::text[]) t",
            &[&queued],
        )
        .await
        .expect("the privilege")
        .get(0);
    assert!(may, "ts_server may vacuum each of {queued:?}");

    let before = vacuums(&db, &table).await;

    // While the older transaction runs, a vacuum could not remove what the erasure left.
    let n = triplespace_projections::vacuum::pass(app.pool())
        .await
        .expect("a pass");
    assert_eq!(n, 0, "nothing can be reclaimed yet");
    assert_eq!(vacuum_queue(&db).await, queued, "the rows wait");

    // Once it ends the tables are vacuumed, each once: in the pass that finds no older
    // transaction anywhere in the cluster, which other tests' databases share.
    older.batch_execute("COMMIT").await.expect("it ends");
    let mut n = 0;
    for _ in 0..600 {
        n += triplespace_projections::vacuum::pass(app.pool())
            .await
            .expect("a pass");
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
    let n = triplespace_projections::vacuum::pass(app.pool())
        .await
        .expect("a pass");
    assert_eq!(n, 0, "and not again");
}

/// A dump of the `internetdomains` provider: two items with no domain, which stay under
/// their foreign IDs (`XDQ21`, `XDQ22`), at the revisions given.
fn mirror_dump(first_label: &str, first_revid: u64) -> String {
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

/// A dump load of the provider's mirror.
async fn mirror_sync(database: &str, version: &str, dump: String, first: bool) {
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
        keep_stream: false,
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
        // What a rebuild numbers anew is left out: a composition's version, a
        // generation, which only ever counts up, and the IDs a row is given as written.
        let q = format!(
            "SELECT '{table}|' || (row_to_json(t)::jsonb - 'resolved_version' - 'generation'
                    - 'logid' - 'resolved_at' - 'updated_at')::text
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
async fn labels_of(c: &mut Client, id: &str) -> (Option<String>, Option<String>) {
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

    // The takedown.
    let r = alice
        .rest("POST", "/entity/XDQ21/mirror/erase", Some(body(&t)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["erased"]["entity"], "XDQ21", "{}", r.body);
    assert!(r.body["erase"]["offset"].is_u64(), "{}", r.body);
    // The takedown withdraws the dump, which every tenant's could hold.
    let listed = anon.send("GET", "/dumps/", None, None, &[]).await;
    assert_eq!(listed.body["dumps"], json!([]), "{}", listed.body);
    assert!(r.body["hold"]["offset"].is_u64(), "{}", r.body);
    drain(&database).await;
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
