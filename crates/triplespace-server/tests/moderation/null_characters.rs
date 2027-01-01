//! U+0000, which Postgres stores in no text and no jsonb, so that a projection cannot store
//! a record that holds one. What is sent with one is read with U+FFFD in its place (18
//! §1.9), and a log that took one before it refused them stops nothing (01 §3.5).

use scatter_ingest::store::{IngestStore as _, Sequence};
use scatter_log::cbor::{Value as Cbor, holds_null};
use scatter_log::store::Slot;
use scatter_log_postgres::ids::{partition_from_db, partition_to_db};
use scatter_log_postgres::log;
use scatter_projection::{Backend as _, Budget};

use super::erasure::rebuilds_alike;
use super::moves::{moderated, save};
use super::not_composed::partition;
use super::*;

/// How many records of the tenant's hold one, in any part.
async fn holding(database: &str) -> usize {
    let db = direct(database).await;
    let partitions = "SELECT partition, next_offset FROM log.partition WHERE tenant = $1";
    let mut n = 0;
    for row in db.query(partitions, &[&TENANT]).await.unwrap() {
        let p = partition_from_db(row.get(0));
        for offset in 0..u64::try_from(row.get::<_, i64>(1)).unwrap() {
            let slot = log::read(&db, p, offset).await.unwrap();
            let parts = slot.record().expect("a record").body().parts();
            let has = |p: &scatter_log::body::Part| p.bytes().is_some_and(holds_null);
            n += usize::from(parts.iter().any(has));
        }
    }
    n
}

/// 18 §1.9: the Action API reads U+FFFD for one wherever it is in a parameter, and says which
/// it changed, as MediaWiki does; REST reads the same; a name made of one is no name; and a
/// read with one answers.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_null_character_sent_is_replaced() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("nullsent").await;
    let t = enc(&token);

    let data = enc(r#"{"labels":{"en":{"language":"en","value":"a\u0000b"}}}"#);
    let form = format!("action=wbeditentity&new=item&data={data}&summary=s%00&token={t}");
    let r = alice.api_post(&form).await;
    assert_eq!(r["entity"]["labels"]["en"]["value"], "a\u{fffd}b", "{r}");
    let warned = r["warnings"]["wbeditentity"]["warnings"].as_str().unwrap();
    for name in ["data", "summary"] {
        let said = format!("\"{name}\" contains invalid data");
        assert!(warned.contains(&said), "{name}: {r}");
    }
    let q = r["entity"]["id"].as_str().unwrap().to_string();
    let form =
        format!("action=wbsetlabel&id={q}&language=de&value=c%00&token={t}&errorformat=plaintext");
    let r = alice.api_post(&form).await;
    assert_eq!(r["warnings"][0]["code"], "badutf8", "{r}");
    let form = format!("action=edit&title=Project:P&text=t%00&summary=why%00&token={t}");
    let r = alice.api_post(&form).await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let page = r["edit"]["pageid"].as_u64().unwrap();
    let r = alice
        .api("action=query&prop=revisions&titles=Project:P&rvprop=content|comment&rvslots=main")
        .await;
    let revision = &r["query"]["pages"][0]["revisions"][0];
    assert_eq!(revision["comment"], "why\u{fffd}", "{r}");
    assert_eq!(revision["slots"]["main"]["content"], "t\u{fffd}", "{r}");
    // No title and no account name has what stands for it.
    let form = format!("action=edit&title=Project:a%00b&text=t&token={t}");
    let r = alice.api_post(&form).await;
    assert_eq!(r["error"]["code"], "invalidtitle", "{r}");
    let (_, r) = registration(&alice.router, "Bob\0by", "bob-secret-1234").await;
    assert_eq!(r["createaccount"]["messagecode"], "noname", "{r}");

    let body = json!({"target": {"kind": "page", "id": page}, "subject": "Said",
        "text": "x\0y", "token": token});
    let r = alice.rest("POST", "/thread", Some(body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let thread = r.body["thread"].as_u64().unwrap();
    let r = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.body["posts"][0]["content"], "x\u{fffd}y", "{}", r.body);
    let base = r.body["base"].clone();
    let body = json!({"permissions": [], "reason": "w\0y", "token": token});
    let r = alice.rest("PUT", "/group/readers", Some(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // What takes no control character takes no U+FFFD for one: a subject, or a name.
    let rename = format!("/thread/{thread}/rename");
    for (method, path, body, code) in [
        (
            "POST",
            "/thread",
            json!({"target": {"kind": "page", "id": page}, "subject": "Sa\0id", "text": "x"}),
            "ts-bad-subject",
        ),
        (
            "POST",
            &rename,
            json!({"subject": "Sa\0id", "base": base}),
            "ts-bad-subject",
        ),
        (
            "PATCH",
            "/settings",
            json!({"set": {"site.name": "A\0B"}}),
            "ts-invalid-setting",
        ),
    ] {
        let mut body = body;
        body["token"] = json!(token);
        let r = alice.rest(method, path, Some(body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}: {}", r.body);
        assert_eq!(r.body["code"], code, "{path}");
    }
    let id = enc("notation:osm:a\0=b");
    let form = format!("action=wbsetlabel&id={id}&language=en&value=x&token={t}");
    let r = alice.api_post(&form).await;
    assert_eq!(r["error"]["code"], "no-such-entity", "{r}");

    // A login takes a password as it was sent, so none is set from one that was changed.
    let body = json!({"code": "x", "password": "secret\0-1234"});
    let r = alice.rest("POST", "/auth/invitation", Some(body)).await;
    assert_eq!(r.body["code"], "badbody", "{}", r.body);

    for query in [
        "action=query&titles=A%00B&prop=info",
        "action=query&list=search&srsearch=a%00b",
        "action=query&list=allpages&apfrom=%00",
        "action=query&list=usercontribs&ucuser=A%00b",
        "action=query&list=logevents&leuser=A%00b",
        "action=wbsearchentities&search=a%00&language=en",
        "action=wbgetentities&sites=enwiki&titles=T%00",
    ] {
        let r = alice.api(query).await;
        assert_ne!(r["error"]["code"], "internal_api_error", "{query}: {r}");
    }
    let r = alice.rest("GET", "/activity?user=a%00&tag=%00", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for path in ["/entity/Q%00", "/group/a%00"] {
        let r = alice.rest("GET", path, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.body);
        assert_eq!(r.body["code"], "notfound", "{path}");
    }
    assert_eq!(holding(&database).await, 0);
    rebuilds_alike(&database).await;
}

/// 01 §3.5; 03 §6.2: an installation whose log took one, and whose entities, activity and
/// search stopped there, goes on by itself under a release that reads past it: the sweep
/// composes the record and what waited behind it, what is served of it is well formed, the
/// log keeps its bytes, and a rebuild leaves the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_wiki_stopped_by_a_null_character_goes_on() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon) = moderated("nullheld").await;
    let q = item(&mut alice, "First", &enc(&token)).await;
    save(&mut alice, &token, "Project:P", "Text.").await;
    let db = direct(&database).await;
    let local = partition_from_db(partition(&db, "local").await);

    // The record as an earlier release appended it, which no append of this one does: its
    // composition failed after that had committed.
    let store = app.store();
    let mut cx = store.begin().await.unwrap();
    let revid = store.next_id(&mut cx, TENANT, &Sequence::Revision).await;
    let mut old = triplespace_cli::common::draft(
        "scatter:v0/changeset",
        &q,
        &json!({"op": "add", "id": q, "labels": {"en": "a\0b"}}),
        "librarybase:7",
        Some("why\0"),
        triplespace_api_action::edit::now_micros(),
    )
    .unwrap();
    let at = log::head(cx.conn(), local).await.unwrap().size;
    let first = log::read(&db, local, at - 1).await.unwrap();
    old.page_id = first.record().unwrap().header().page_id;
    old.revid = Some(revid.unwrap());
    let record = old.seal(local, at);
    log::append_slot(cx.conn(), local, Slot::Record(record.clone()))
        .await
        .unwrap();
    app.pipeline()
        .apply_inline(store, &mut cx, &record, Budget::NONE)
        .await
        .unwrap();
    cx.conn()
        .execute(
            "INSERT INTO ops.composition_failure
                 (partition, projection, \"offset\", error, attempts)
             VALUES ($1, 'entity', $2, 'invalid byte sequence', 9)",
            &[&partition_to_db(local), &i64::try_from(at).unwrap()],
        )
        .await
        .unwrap();
    // What the commit would compose, and could not.
    assert_eq!(cx.take_deferred().len(), 1);
    store.commit(cx).await.unwrap();
    assert!(!app.stalled().await.unwrap().is_empty());

    assert!(app.compose_behind().await.unwrap() > 0);
    assert!(app.stalled().await.unwrap().is_empty());
    let r = alice.api(&format!("action=wbgetentities&ids={q}")).await;
    assert_eq!(r["entities"][&q]["labels"]["en"]["value"], "a\u{fffd}b");
    let next = item(&mut alice, "Second", &enc(&token)).await;
    let r = alice
        .api("action=wbsearchentities&search=second&language=en")
        .await;
    assert_eq!(r["search"][0]["id"], next.as_str(), "{r}");
    let r = alice
        .api("action=query&list=recentchanges&rcprop=comment|title")
        .await;
    assert!(r.to_string().contains("why\u{fffd}"), "{r}");
    let export = format!("/w/api.php?action=query&export&exportnowrap&titles=Item:{q}");
    let r = alice.send("GET", &export, None, None, &[]).await;
    let xml = r.body.as_str().expect("a document");
    assert!(xml.contains("a\u{fffd}b"), "{xml}");
    assert!(!xml.contains(['\0']) && !xml.contains("u0000"), "{xml}");

    assert_eq!(holding(&database).await, 1, "the log keeps what it holds");
    let held = log::read(&db, local, at).await.unwrap();
    assert_eq!(held.record().unwrap().leaf(), record.leaf());
    let comment = held.record().unwrap().body().comment().value().unwrap();
    assert_eq!(comment, Some(Cbor::text("why\u{fffd}")));
    rebuilds_alike(&database).await;
}
