//! Text that no index can hold (03 §4.3), as a request brings it: an entity ID that long is
//! no entity's, and a page that names another by a title that long is saved. What the log
//! may hold of them all the same is `a_value_no_index_can_hold_stops_no_projection`'s
//! (`triplespace-projections`).

use super::erasure::rebuilds_alike;
use super::moves::save;
use super::*;

/// `n` digits that do not compress: an index takes more of a text that does.
fn digits(seed: u64, n: usize) -> String {
    let mut x = seed;
    let mut next = || {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695);
        char::from(b'1' + u8::try_from((x >> 33) % 9).unwrap())
    };
    (0..n).map(|_| next()).collect()
}

/// 03 §4.3, §4.12: what reads an entity by such an ID finds none, and what would write the ID
/// itself refuses it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn an_id_no_index_can_hold_is_no_entitys() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("longids", None, vec!["wikidata".into()]).await;
    grant(&app, "Alice", "suppress").await;
    let token = alice.csrf().await;
    let t = enc(&token);
    let id = format!("WDQ{}", digits(1, 3_000));

    // Each of these queues an entity that no mirror holds for its provider's follower.
    let r = alice.api(&format!("action=wbgetentities&ids={id}")).await;
    assert!(r["entities"][&id]["missing"].is_string(), "{r}");
    let r = alice.api(&format!("action=wbgetclaims&entity={id}")).await;
    assert_eq!(r["error"]["code"], "no-such-entity", "{r}");
    for path in ["referrers", "page", "provenance", "history"] {
        let r = alice
            .rest("GET", &format!("/entity/{id}/{path}"), None)
            .await;
        assert!(
            r.status.is_success() || r.status == 404,
            "{path}: {}",
            r.body
        );
    }
    let body = json!({"reason": "privacy", "authority": "x", "token": token});
    let r = alice
        .rest(
            "POST",
            &format!("/entity/{id}/mirror/erase"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.body["code"], "invalid-entity-id", "{}", r.body);
    let r = alice
        .rest("POST", &format!("/entity/{id}/erase"), Some(body))
        .await;
    assert!(r.status.is_client_error(), "{}", r.body);
    let body = json!({"ids": [id], "token": token});
    let r = alice
        .rest("POST", "/provider/WD/mirror/fetch", Some(body))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["code"], "ts-not-this-provider", "{}", r.body);

    let data = enc(r#"{"labels":{"en":{"language":"en","value":"One"}}}"#);
    let form = format!("action=wbeditentity&new=item&data={data}&ts-sameas={id}&token={t}");
    let r = alice.api_post(&form).await;
    assert_eq!(r["error"]["code"], "ts-sameas-invalid", "{r}");

    // One that the log took has a place in no queue, and none in the stream of updates,
    // whether that is filled or kept current.
    let db = direct(&database).await;
    let held = format!("lb:Q{}", digits(2, 2_640));
    marker::declare_source(&database, TENANT).await;
    marker::load_source(&database, TENANT, "one", &[(&held, "Held")]).await;
    marker::updates_on(&mut alice, &db).await;
    app.work_until_idle(100_000).await.unwrap();
    let data = enc(r#"{"labels":{"en":{"language":"en","value":"Changed"}}}"#);
    let form = format!(
        "action=wbeditentity&id={}&data={data}&token={t}",
        enc(&held)
    );
    let r = alice.api_post(&form).await;
    assert_eq!(r["success"], 1, "{r}");
    app.work_until_idle(100_000).await.unwrap();
    let none = "SELECT (SELECT count(*) FROM ops.projection_work WHERE attempts > 0)
                     + (SELECT count(*) FROM view.rdf_shown WHERE octet_length(entity_id) > 2000)
                     + (SELECT count(*) FROM view.rdf_delta WHERE octet_length(entity_id) > 2000)";
    let none: i64 = db.query_one(none, &[]).await.unwrap().get(0);
    assert_eq!(none, 0);

    let q = item(&mut alice, "Zebra", &t).await;
    let found = alice
        .api("action=wbsearchentities&search=zebra&language=en")
        .await;
    assert_eq!(found["search"][0]["id"], q.as_str(), "{found}");
    assert!(app.stalled().await.unwrap().is_empty());
    rebuilds_alike(&database).await;
}

/// 03 §4.3: a page is saved whatever it names, and what names no page is left out: a link, a
/// category and a redirect. A sort key is cut.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_names_what_no_index_can_hold_is_saved() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) = instance("longtitles").await;
    let token = alice.csrf().await;
    let (title, key) = (digits(1, 3_000), digits(2, 6_000));
    let text = format!("[[:{title}]] {{{{{title}}}}} [[Category:{title}]] [[Category:Soup|{key}]]");
    save(&mut alice, &token, "Help:L", &text).await;
    save(
        &mut alice,
        &token,
        "Help:R",
        &format!("#REDIRECT [[{title}]]"),
    )
    .await;
    let members = alice
        .api("action=query&list=categorymembers&cmtitle=Category:Soup")
        .await;
    let titles: Vec<&str> = members["query"]["categorymembers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Help:L"]);
    let r = alice
        .api("action=query&titles=Help:L|Help:R&prop=info")
        .await;
    assert!(!r.to_string().contains("\"redirect\":true"), "{r}");

    let over = "SELECT (SELECT count(*) FROM view.page_link WHERE octet_length(target_id) > 2000)
                     + (SELECT count(*) FROM view.page_category
                         WHERE octet_length(category || sortkey) > 2000)
                     + (SELECT count(*) FROM view.redirect WHERE octet_length(target_title) > 2000)";
    let db = direct(&database).await;
    let over: i64 = db.query_one(over, &[]).await.unwrap().get(0);
    assert_eq!(over, 0);
    rebuilds_alike(&database).await;
}
