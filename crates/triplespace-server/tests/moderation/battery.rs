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
    page: u64,
    page_first: u64,
    thread: u64,
}

fn ok(v: &Value) -> &Value {
    assert!(v.get("error").is_none(), "{v}");
    v
}

/// Plants the fixtures as Alice and runs the worker, so every projection that folds them
/// has.
#[allow(clippy::too_many_lines)]
async fn plant(database: &str, alice: &mut Client) -> Planted {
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
    Planted {
        item,
        item_first,
        page,
        page_first,
        thread,
    }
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

/// Every column of every table of `view`, `private` and `log` that holds one of
/// `markers`, in any case, with the markers it holds. A byte column is read as its bytes'
/// text, and every other column as its text form, so a text array, a JSON document and a
/// search vector are searched as a text column is.
async fn held(database: &str, markers: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    let db = direct(database).await;
    let columns = db
        .query(
            "SELECT c.table_schema::text, c.table_name::text, c.column_name::text, c.data_type::text
             FROM information_schema.columns c
             JOIN information_schema.tables t USING (table_schema, table_name)
             WHERE c.table_schema IN ('view', 'private', 'log') AND t.table_type = 'BASE TABLE'
             ORDER BY 1, 2, 3",
            &[],
        )
        .await
        .expect("the columns");
    assert!(
        columns.len() > 100,
        "the schemas are read: {}",
        columns.len()
    );
    let markers: Vec<String> = markers.iter().map(ToString::to_string).collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for c in &columns {
        let (schema, table, column, kind): (String, String, String, String) =
            (c.get(0), c.get(1), c.get(2), c.get(3));
        let text = if kind == "bytea" {
            format!("encode(t.\"{column}\", 'escape')")
        } else {
            format!("t.\"{column}\"::text")
        };
        let q = format!(
            "SELECT m FROM unnest($1::text[]) m WHERE EXISTS (
                 SELECT 1 FROM \"{schema}\".\"{table}\" t WHERE {text} ILIKE '%' || m || '%')"
        );
        let rows = db
            .query(&q, &[&markers])
            .await
            .unwrap_or_else(|e| panic!("{schema}.{table}.{column}: {e}"));
        for r in rows {
            out.entry(format!("{schema}.{table}.{column}"))
                .or_default()
                .insert(r.get(0));
        }
    }
    out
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
    erase_at(&mut alice, &format!("/page/{}", p.page), body(None, &at)).await;
    let whole = Some(json!(["attestation", "content", "comment", "text"]));
    erase_at(&mut alice, &format!("/page/{}", p.thread), body(whole, &at)).await;
    gone(&database, ALL, "when the erasure answers").await;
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
