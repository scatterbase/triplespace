//! The erasure battery's search of the stores (03 §9.11 step 3; 0126 §3): a test plants an
//! item, a page and a thread with a marker of its own in every text of theirs, erases
//! them, and then looks for the markers in every column of every table of `view`,
//! `private` and `log`. The tables and columns are read from `information_schema`, so a
//! table added later is searched without anyone listing it.
//!
//! **A search that finds nothing proves nothing**, so each marker is looked for before the
//! erasure too, and one found in no column of `log`, or in none of `view` unless
//! [`LOG_ONLY`] lists it, then fails the test: a marker the search cannot see would pass as
//! erased.
//!
//! A known leak is listed in [`KNOWN`] with where it is recorded, and checked both ways:
//! a listed leak the search no longer finds fails the test as an unlisted one does, so the
//! list only shrinks.
//!
//! Not looked for here: an attestation's actor key, which the actor's own rows hold as
//! well, so it is no marker; the comparison with a rebuild covers it (`erasure.rs`). L1's
//! values and the outputs (steps 1 and 4) are not built.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// The item's texts. The first label and description are the first change set's alone.
const ITEM_FIRST_LABEL: &str = "Batteryfirst9101";
const ITEM_FIRST_DESC: &str = "batteryfirstdesc9102";
const ITEM_LABEL: &str = "Batterylabel9103";
const ITEM_DESC: &str = "batterydesc9104";
const ITEM_ALIAS: &str = "batteryalias9105";
const ITEM_VALUE: &str = "batteryvalue9106";
const ITEM_EXTERNAL: &str = "batteryextid9107";
const ITEM_SUMMARY: &str = "batterysummary9108";
/// The number of the source's item that a second item, minted for it, is linked to by a
/// same-as (05 §6.6): the identity tables hold IDs and no text, so the marker is an ID.
const ITEM_SAME: &str = "Q91099109";

/// The page's. The first body, link and category are the first revision's alone.
const PAGE_TITLE: &str = "Batterytitle9110";
const PAGE_FIRST_BODY: &str = "batteryfirstbody9111";
const PAGE_FIRST_LINK: &str = "Batteryfirstlink9112";
const PAGE_FIRST_CATEGORY: &str = "Batteryfirstcat9113";
const PAGE_BODY: &str = "batterybody9114";
const PAGE_LINK: &str = "Batterylink9115";
const PAGE_CATEGORY: &str = "Batterycat9116";
const PAGE_SUMMARY: &str = "batterypagesummary9117";

/// The thread's.
const THREAD_SUBJECT: &str = "Batterysubject9120";
const THREAD_TEXT: &str = "batterypost9121";
const THREAD_LINK: &str = "Batterypostlink9122";
const REPLY_TEXT: &str = "batteryreply9123";

/// What a comment's erasure takes.
const COMMENTS: &[&str] = &[ITEM_SUMMARY, PAGE_SUMMARY];

/// What the erasure of the first change set's content and of the first revision's text
/// takes.
const FIRSTS: &[&str] = &[
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    PAGE_FIRST_BODY,
    PAGE_FIRST_LINK,
    PAGE_FIRST_CATEGORY,
];

/// Everything planted, which the erasure of the three subjects takes.
const ALL: &[&str] = &[
    ITEM_FIRST_LABEL,
    ITEM_FIRST_DESC,
    ITEM_LABEL,
    ITEM_DESC,
    ITEM_ALIAS,
    ITEM_VALUE,
    ITEM_EXTERNAL,
    ITEM_SUMMARY,
    ITEM_SAME,
    PAGE_TITLE,
    PAGE_FIRST_BODY,
    PAGE_FIRST_LINK,
    PAGE_FIRST_CATEGORY,
    PAGE_BODY,
    PAGE_LINK,
    PAGE_CATEGORY,
    PAGE_SUMMARY,
    THREAD_SUBJECT,
    THREAD_TEXT,
    THREAD_LINK,
    REPLY_TEXT,
];

/// The leaks the search finds and that are not closed yet: the column as
/// `schema.table.column`, the marker, and where the leak is recorded. Checked both ways.
const KNOWN: &[(&str, &str, &str)] = &[];

/// The markers no table of `view` holds: a post's text is read from its record.
const LOG_ONLY: &[&str] = &[THREAD_TEXT, REPLY_TEXT];

/// What was planted.
struct Planted {
    item: String,
    item_first: u64,
    /// The item minted as the same thing as the source's [`ITEM_SAME`].
    linked: String,
    /// The item the planted one is *part of*, which an inverse rule projects *has part*
    /// onto (06 §7.5).
    whole: String,
    page: u64,
    page_first: u64,
    thread: u64,
}

fn ok(v: &Value) -> &Value {
    assert!(v.get("error").is_none(), "{v}");
    v
}

/// Plants the fixtures as Alice and runs the worker, so every projection that folds them
/// has. The tenant's update stream is on from before the first of them, a second item is
/// minted as the same thing as a source's, and the item's second change set states it is
/// part of another item under an inverse rule: so the stream's tables, the identity tables and the
/// projected statements hold what an erasure has to reach (0126 A11, A12, A13).
#[allow(clippy::too_many_lines)]
async fn plant(database: &str, alice: &mut Client) -> Planted {
    super::marker::updates_on(alice, &direct(database).await).await;
    source(database).await;
    drain(database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let property = |label: &str, datatype: &str| {
        format!(
            "action=wbeditentity&new=property&data={}&token={t}",
            enc(
                &json!({"labels": {"en": {"language": "en", "value": label}},
                    "datatype": datatype})
                .to_string()
            )
        )
    };
    let notes = alice.api_post(&property("Notes", "string")).await;
    let notes = ok(&notes)["entity"]["id"].as_str().unwrap().to_string();
    let catalog = alice.api_post(&property("Catalog", "external-id")).await;
    let catalog = ok(&catalog)["entity"]["id"].as_str().unwrap().to_string();
    // *part of* names *has part* as its inverse, and the role is bound.
    let part_of = alice.api_post(&property("Part of", "wikibase-item")).await;
    let part_of = ok(&part_of)["entity"]["id"].as_str().unwrap().to_string();
    let has_part = alice.api_post(&property("Has part", "wikibase-item")).await;
    let has_part = ok(&has_part)["entity"]["id"].as_str().unwrap().to_string();
    let inverse = alice
        .api_post(&property("Inverse property", "wikibase-property"))
        .await;
    let inverse = ok(&inverse)["entity"]["id"].as_str().unwrap().to_string();
    let pair = json!({"claims": [
        {"mainsnak": {"snaktype": "value", "property": inverse,
            "datavalue": {"value": {"entity-type": "property", "id": has_part},
                "type": "wikibase-entityid"}},
         "type": "statement", "rank": "normal"},
    ]});
    let named = alice
        .api_post(&format!(
            "action=wbeditentity&id={part_of}&data={}&token={t}",
            enc(&pair.to_string())
        ))
        .await;
    ok(&named);
    bind(database, "inverse-property", &inverse).await;
    let whole = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(&json!({"labels": {"en": {"language": "en", "value": "A whole"}}}).to_string())
        ))
        .await;
    let whole = ok(&whole)["entity"]["id"].as_str().unwrap().to_string();

    let data = json!({
        "labels": {"en": {"language": "en", "value": ITEM_FIRST_LABEL}},
        "descriptions": {"en": {"language": "en", "value": ITEM_FIRST_DESC}},
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&summary={ITEM_SUMMARY}&token={t}",
            enc(&data.to_string())
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let item_first = made["entity"]["lastrevid"].as_u64().unwrap();
    let linked = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&ts-sameas=bt:{ITEM_SAME}&token={t}",
            enc(
                &json!({"labels": {"en": {"language": "en", "value": "A linked item"}}})
                    .to_string()
            )
        ))
        .await;
    let linked = ok(&linked)["entity"]["id"].as_str().unwrap().to_string();
    let data = json!({
        "labels": {"en": {"language": "en", "value": ITEM_LABEL}},
        "descriptions": {"en": {"language": "en", "value": ITEM_DESC}},
        "aliases": {"en": [{"language": "en", "value": ITEM_ALIAS}]},
        "claims": [
            {"mainsnak": {"snaktype": "value", "property": notes,
                "datavalue": {"value": ITEM_VALUE, "type": "string"}},
             "type": "statement", "rank": "normal"},
            {"mainsnak": {"snaktype": "value", "property": catalog,
                "datavalue": {"value": ITEM_EXTERNAL, "type": "string"}},
             "type": "statement", "rank": "normal"},
            {"mainsnak": {"snaktype": "value", "property": part_of,
                "datavalue": {"value": {"entity-type": "item", "id": whole},
                    "type": "wikibase-entityid"}},
             "type": "statement", "rank": "normal"},
        ],
    });
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&summary={ITEM_SUMMARY}&token={t}",
            enc(&data.to_string())
        ))
        .await;
    ok(&made);

    let mut page = 0;
    let mut page_first = 0;
    for (i, text) in [
        format!(
            "{PAGE_FIRST_BODY} [[Project:{PAGE_FIRST_LINK}]] [[Category:{PAGE_FIRST_CATEGORY}]]"
        ),
        format!("{PAGE_BODY} [[Project:{PAGE_LINK}]] [[Category:{PAGE_CATEGORY}]]"),
    ]
    .iter()
    .enumerate()
    {
        let e = alice
            .api_post(&format!(
                "action=edit&title=Project:{PAGE_TITLE}&text={}&summary={PAGE_SUMMARY}&token={t}",
                enc(text)
            ))
            .await;
        page = ok(&e)["edit"]["pageid"].as_u64().expect("a page");
        if i == 0 {
            page_first = e["edit"]["newrevid"].as_u64().expect("a revision");
        }
    }

    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open.&token={t}"
        ))
        .await;
    let porch = ok(&e)["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": porch}, "subject": THREAD_SUBJECT,
                "text": format!("{THREAD_TEXT} [[Project:{THREAD_LINK}]]"), "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let first = r.body["revid"].as_u64().unwrap();
    let r = alice
        .rest(
            "POST",
            &format!("/thread/{thread}/post"),
            Some(json!({"inReplyTo": first, "text": REPLY_TEXT, "token": at})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // The stored reports are built on their first read and kept from then on (21 §2), so
    // the wanted pages and categories of the fixtures are rows of a table.
    let wanted = alice
        .api("action=query&list=querypage&qppage=Wantedpages&qplimit=max")
        .await;
    ok(&wanted);

    drain(database).await;
    assert_eq!(
        projected_onto(database, &whole, &item).await,
        1,
        "the inverse rule projected the item's statement"
    );
    Planted {
        item,
        item_first,
        linked,
        whole,
        page,
        page_first,
        thread,
    }
}

/// Declares the entity source `bt`, which nothing is fetched from: the item's same-as
/// names an item of it.
async fn source(database: &str) {
    use triplespace_cli::source;
    source::run(source::SourceCommand::Add(source::Add {
        which: source::Which {
            at: source::At {
                key_file: super::key_file(database),
                database: database.to_string(),
                tenant: TENANT.into(),
            },
            name: "bt".into(),
            reason: "the battery".into(),
        },
        label: "A source".into(),
        types: vec!["Q=item".into(), "P=property".into()],
        iri: "https://bt.example/entity/{upstream_id}".into(),
        api: None,
        entity_data: None,
        revision_ids: false,
        licence: None,
        namespace: None,
        namespace_aliases: vec![],
    }))
    .await
    .expect("source add");
}

/// Binds `property` to `role` on the tenant.
async fn bind(database: &str, role: &str, property: &str) {
    use triplespace_cli::role;
    role::run(role::RoleCommand::Set(role::Set {
        at: role::At {
            key_file: super::key_file(database),
            database: database.to_string(),
            tenant: TENANT.into(),
        },
        role: role.into(),
        properties: vec![property.to_string()],
        reason: "the battery".into(),
    }))
    .await
    .expect("the role is bound");
}

/// How many composed rows of `target` name `source` in their body: the statement an
/// inverse rule projects holds the source's ID and no text of its own, so no marker
/// finds it.
async fn projected_onto(database: &str, target: &str, source: &str) -> i64 {
    direct(database)
        .await
        .query_one(
            "SELECT count(*) FROM view.entity WHERE tenant = $1 AND id = $2
                AND encode(resolved, 'escape') LIKE '%\"' || $3 || '\"%'",
            &[&TENANT, &target, &source],
        )
        .await
        .unwrap()
        .get(0)
}

/// Runs the projection worker until no queued work is left.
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

/// Every column that holds one of `markers` ([`common::held_at`]).
async fn held(database: &str, markers: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    common::held_at(database, markers).await
}

/// Fails unless each of `markers` is in some column of `log` and, but for those of
/// [`LOG_ONLY`], some column of `view`: what the search cannot see, it cannot show to be
/// erased. A marker of [`LOG_ONLY`] found in a view fails too, so that list only shrinks.
async fn seen_first(database: &str, markers: &[&str]) {
    let found = held(database, markers).await;
    let in_schema = |schema: &str, m: &str| {
        found
            .iter()
            .any(|(column, ms)| column.starts_with(schema) && ms.contains(m))
    };
    for m in markers {
        assert!(
            in_schema("log.", m),
            "`{m}` is in no column of `log` before the erasure, so the search would not see \
             it left behind: {found:#?}"
        );
        assert_eq!(
            in_schema("view.", m),
            !LOG_ONLY.contains(m),
            "`{m}` in a column of `view` before the erasure, against the list of what no \
             view holds: {found:#?}"
        );
    }
}

/// Fails if a marker of `markers` is in any column, but for the leaks [`KNOWN`] lists, and
/// fails if a listed leak of one of these markers is no longer found.
async fn gone(database: &str, markers: &[&str], when: &str) {
    let found = held(database, markers).await;
    let mut problems = Vec::new();
    for (column, ms) in &found {
        for m in ms {
            if !KNOWN.iter().any(|(c, k, _)| c == column && k == m) {
                problems.push(format!("`{m}` is still in {column}"));
            }
        }
    }
    for (column, m, recorded) in KNOWN {
        if markers.contains(m) && !found.get(*column).is_some_and(|ms| ms.contains(*m)) {
            problems.push(format!(
                "`{m}` is no longer in {column}: take it off the list ({recorded})"
            ));
        }
    }
    assert!(problems.is_empty(), "{when}:\n{}", problems.join("\n"));
}

/// Every entry of the tenant's stored reports.
async fn report_entries(database: &str) -> Vec<(String, String, Option<i64>)> {
    direct(database)
        .await
        .query(
            "SELECT report, key, sort_value FROM view.report_entry
             WHERE tenant = $1 ORDER BY report, key",
            &[&TENANT],
        )
        .await
        .expect("the reports' entries")
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

fn body(parts: Option<Value>, token: &str) -> Value {
    let mut b = json!({"reason": "privacy", "authority": "ticket:9100", "token": token});
    if let Some(p) = parts {
        b["parts"] = p;
    }
    b
}

async fn erase_at(c: &mut Client, path: &str, body: Value) {
    let r = c.rest("POST", &format!("{path}/erase"), Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
}

/// The record of a revision, as `rvprop=record` names it.
async fn record_of(c: &mut Client, revid: u64) -> String {
    let r = c
        .api(&format!(
            "action=query&prop=revisions&revids={revid}&rvprop=ids|record"
        ))
        .await;
    let rec = &r["query"]["pages"][0]["revisions"][0]["record"];
    let partition = rec["partition"].as_u64().unwrap_or_else(|| {
        rec["partition"]
            .as_str()
            .unwrap_or_else(|| panic!("a partition: {r}"))
            .parse()
            .unwrap()
    });
    format!(
        "/record/{partition}/{}",
        rec["offset"].as_u64().expect("an offset")
    )
}

/// 0126 §3; 03 §9.11 steps 2 and 3, the comment: the summaries of an item's change sets
/// and of a page's revisions, once erased, are in no column of any table, when the
/// erasure answers and after the worker has run; the content stays.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_comment_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batterycomment").await;
    grant(&app, "Alice", "suppress").await;
    let p = plant(&database, &mut alice).await;
    seen_first(&database, COMMENTS).await;
    let at = alice.csrf().await;
    let parts = Some(json!(["comment"]));
    erase_at(
        &mut alice,
        &format!("/entity/{}", p.item),
        body(parts.clone(), &at),
    )
    .await;
    erase_at(&mut alice, &format!("/page/{}", p.page), body(parts, &at)).await;
    gone(&database, COMMENTS, "when the erasure answers").await;
    drain(&database).await;
    gone(&database, COMMENTS, "after the worker ran").await;
    seen_first(&database, &[ITEM_LABEL, PAGE_BODY]).await;
}

/// 0126 §3; 03 §9.11 steps 2 and 3, the content and the text: the first change set of an
/// item and the first revision of a page, once their content and text are erased, leave
/// what only they said in no column of any table; what the later ones say stays.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_content_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batterycontent").await;
    grant(&app, "Alice", "suppress").await;
    let p = plant(&database, &mut alice).await;
    seen_first(&database, FIRSTS).await;
    let at = alice.csrf().await;
    let record = record_of(&mut alice, p.item_first).await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    let record = record_of(&mut alice, p.page_first).await;
    erase_at(&mut alice, &record, body(Some(json!(["text"])), &at)).await;
    gone(&database, FIRSTS, "when the erasure answers").await;
    drain(&database).await;
    gone(&database, FIRSTS, "after the worker ran").await;
    seen_first(&database, &[ITEM_LABEL, PAGE_BODY]).await;
}

const STREAM_FIRST: &str = "Streamfirst9131";
const STREAM_LATER: &str = "Streamlater9132";

/// 0032 §5 (A23); 02 §6.3; 0126 §3: the update stream. An item's first label reaches the
/// stream in one delta and leaves it in the next, so two stored rows hold it; once the
/// change set that said it is erased, no row of the stream does, when the erasure
/// answers, and the stream holds a delta of patterns for the item and then its whole
/// public form again.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_content_is_in_no_row_of_the_update_stream() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batterystream").await;
    grant(&app, "Alice", "suppress").await;
    let db = direct(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    drain(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            label(STREAM_FIRST)
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let first = made["entity"]["lastrevid"].as_u64().unwrap();
    drain(&database).await;
    let edited = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={t}",
            label(STREAM_LATER)
        ))
        .await;
    ok(&edited);
    drain(&database).await;
    let stream = |marker: &'static str| {
        let database = database.clone();
        async move {
            held(&database, &[marker])
                .await
                .into_keys()
                .filter(|column| column.starts_with("view.rdf_"))
                .collect::<Vec<_>>()
        }
    };
    let before = stream(STREAM_FIRST).await;
    assert!(
        before.iter().any(|c| c.starts_with("view.rdf_delta.")),
        "the stream stored the first label: {before:?}"
    );
    let record = record_of(&mut alice, first).await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    gone(&database, &[STREAM_FIRST], "when the erasure answers").await;
    // 01 §5.2: the stream's tables are queued for the erasure worker's VACUUM, though
    // their rows went after the re-derivation queued its own.
    let queued: i64 = db
        .query_one(
            "SELECT count(*) FROM ops.erase_vacuum
              WHERE relation IN ('view.rdf_delta', 'view.rdf_shown')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(queued, 2, "the stream's tables are vacuumed");
    // Every delta stored for the item before the erasure holds patterns and no triple,
    // and the erasure's own is of patterns alone.
    let rows = db
        .query(
            "SELECT length(deleted), length(inserted), coalesce(length(retracted), 0) FROM view.rdf_delta
              WHERE entity_id = $1 AND graph = 'resolved' ORDER BY seq",
            &[&item],
        )
        .await
        .unwrap();
    assert!(rows.len() >= 3, "two edits and the erasure: {}", rows.len());
    for r in &rows {
        let (deleted, inserted, retracted): (i32, i32, i32) = (r.get(0), r.get(1), r.get(2));
        assert_eq!(
            (deleted, inserted),
            (0, 0),
            "no triple is left in a stored delta"
        );
        assert!(retracted > 0, "each holds patterns");
    }
    assert!(
        stream(STREAM_LATER).await.is_empty(),
        "the item is out of the stream until the consumer shows it again"
    );
    // The consumer then inserts what is left of the item, whole.
    drain(&database).await;
    gone(&database, &[STREAM_FIRST], "after the worker ran").await;
    let after = stream(STREAM_LATER).await;
    assert!(
        after.iter().any(|c| c.starts_with("view.rdf_delta."))
            && after.iter().any(|c| c.starts_with("view.rdf_shown.")),
        "the stream shows the item as it is now: {after:?}"
    );
}

/// 0127 A7; 03 §10.5: hiding a post queues the tag of the talk page that lists its
/// thread, whose history and listing draw the post, beside the thread's own.
#[tokio::test(flavor = "multi_thread")]
async fn hiding_a_post_purges_the_talk_page_that_lists_it() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryposthide").await;
    grant(&app, "Alice", "suppress").await;
    let db = direct(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let e = alice
        .api_post(&format!(
            "action=edit&title=Project:Porch&text=Open.&token={t}"
        ))
        .await;
    let porch = ok(&e)["edit"]["pageid"].as_u64().expect("a page");
    let r = alice
        .rest(
            "POST",
            "/thread",
            Some(
                json!({"target": {"kind": "page", "id": porch}, "subject": "A subject",
                "text": "A post.", "token": at}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let post = r.body["revid"].as_u64().unwrap();
    let before: i64 = db
        .query_one("SELECT coalesce(max(id), 0) FROM ops.purge", &[])
        .await
        .unwrap()
        .get(0);
    let hidden = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={post}&hide=content&reason=test&token={t}"
        ))
        .await;
    ok(&hidden);
    let queued: Vec<String> = db
        .query(
            "SELECT tag FROM ops.purge WHERE tenant = $1 AND id > $2",
            &[&TENANT, &before],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(queued.contains(&format!("page:{thread}")), "{queued:?}");
    let talk: i64 = db
        .query_one(
            "SELECT talk_page_id FROM view.talk_page_thread WHERE tenant = $1 AND thread_id = $2",
            &[&TENANT, &i64::try_from(thread).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        queued.contains(&format!("page:{talk}")),
        "the talk page that lists the thread: {queued:?}"
    );
}

/// 02 §6.3; 0032 A24: a wiki made private keeps what its stream stored while it was
/// public, and an erasure takes an entity out of that as it does on a public wiki.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_reaches_the_stream_of_a_wiki_made_private() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batteryprivate").await;
    grant(&app, "Alice", "suppress").await;
    grant(&app, "Alice", "board").await;
    let db = direct(&database).await;
    super::marker::updates_on(&mut alice, &db).await;
    drain(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);
    let label = |value: &str| {
        enc(&json!({"labels": {"en": {"language": "en", "value": value}}}).to_string())
    };
    let made = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            label(STREAM_FIRST)
        ))
        .await;
    let item = ok(&made)["entity"]["id"].as_str().unwrap().to_string();
    let first = made["entity"]["lastrevid"].as_u64().unwrap();
    drain(&database).await;
    let edited = alice
        .api_post(&format!(
            "action=wbeditentity&id={item}&data={}&token={t}",
            label(STREAM_LATER)
        ))
        .await;
    ok(&edited);
    drain(&database).await;
    let in_stream = |marker: &'static str| {
        let database = database.clone();
        async move {
            held(&database, &[marker])
                .await
                .into_keys()
                .any(|column| column.starts_with("view.rdf_"))
        }
    };
    assert!(in_stream(STREAM_FIRST).await, "stored while public");
    let record = record_of(&mut alice, first).await;
    common::write_acl(
        &db,
        TENANT,
        &format!("acl:tenant:{TENANT}"),
        "board",
        "confidential",
        None,
    )
    .await;
    erase_at(&mut alice, &record, body(Some(json!(["content"])), &at)).await;
    assert!(
        !in_stream(STREAM_FIRST).await,
        "the erased label is out of the private wiki's stream"
    );
}

/// 0126 §3; 03 §9.11 steps 2 and 3, a subject: an item, a page and a thread erased whole
/// leave no text of theirs in any column of any table.
#[tokio::test(flavor = "multi_thread")]
async fn an_erased_subject_is_in_no_store() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("batterysubject").await;
    grant(&app, "Alice", "suppress").await;
    let p = plant(&database, &mut alice).await;
    seen_first(&database, ALL).await;
    assert!(
        !report_entries(&database).await.is_empty(),
        "the reports are built, so the erasure has entries to take"
    );
    let at = alice.csrf().await;
    erase_at(&mut alice, &format!("/entity/{}", p.item), body(None, &at)).await;
    erase_at(
        &mut alice,
        &format!("/entity/{}", p.linked),
        body(None, &at),
    )
    .await;
    erase_at(&mut alice, &format!("/page/{}", p.page), body(None, &at)).await;
    let whole = Some(json!(["attestation", "content", "comment", "text"]));
    erase_at(&mut alice, &format!("/page/{}", p.thread), body(whole, &at)).await;
    gone(&database, ALL, "when the erasure answers").await;
    // 0126 A13: and the item it was part of no longer says it has the part.
    assert_eq!(projected_onto(&database, &p.whole, &p.item).await, 0);
    // 0126 A7: the erasure recomputed the reports itself, to what a build derives.
    let kept = report_entries(&database).await;
    triplespace_projections::reports::rebuild(app.pool(), TENANT)
        .await
        .expect("the reports' build");
    assert_eq!(
        report_entries(&database).await,
        kept,
        "a build of the reports derives what the erasure left"
    );
    drain(&database).await;
    gone(&database, ALL, "after the worker ran").await;
}
