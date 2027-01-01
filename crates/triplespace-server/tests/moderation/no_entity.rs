//! A write to an ID that no entity can have (18 §1.5; 04 §2.1; 0009 A20): `doi:` and `url:`
//! are resolvers, which find an entity by a value it holds, and `isbn:` is nothing. Every
//! module and route that takes the ID of the entity it writes to refuses it as Wikibase
//! refuses a text that is no ID, before it touches the log.

use super::*;

/// What the log holds: the number of records, and what has been given out of the numbers a
/// keyed entity's first write takes.
async fn log_of(db: &tokio_postgres::Client) -> (i64, i64) {
    let row = db
        .query_one(
            "SELECT (SELECT count(*) FROM log.record),
                    (SELECT coalesce(sum(last_value), 0)::bigint FROM pg_sequences
                      WHERE schemaname = 'log' AND sequencename LIKE 'instance.%_surrogate')",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

/// The writes of the Action API to the entity `id`, by its ID or by the ID of a statement.
fn writes_to(id: &str) -> Vec<String> {
    let guid = enc(&format!("{id}$11111111-1111-1111-1111-111111111111"));
    let claim = enc(
        &json!({"id": format!("{id}$11111111-1111-1111-1111-111111111111"),
            "type": "statement", "rank": "normal",
            "mainsnak": {"snaktype": "somevalue", "property": "P1"}})
        .to_string(),
    );
    let snaks = enc(&json!({"P1": [{"snaktype": "somevalue", "property": "P1"}]}).to_string());
    let id = enc(id);
    let data = enc(&json!({"labels": {"en": {"language": "en", "value": "x"}}}).to_string());
    vec![
        format!("action=wbeditentity&id={id}&data={data}"),
        format!("action=wbeditentity&id={id}&clear=1&data={data}"),
        format!("action=wbsetlabel&id={id}&language=en&value=x"),
        format!("action=wbsetdescription&id={id}&language=en&value=x"),
        format!("action=wbsetaliases&id={id}&language=en&set=x"),
        format!("action=wbsetsitelink&id={id}&linksite=enwiki&linktitle=X"),
        format!("action=wbcreateclaim&entity={id}&property=P1&snaktype=somevalue"),
        format!("action=wbsetclaim&claim={claim}"),
        format!("action=wbsetclaimvalue&claim={guid}&snaktype=somevalue"),
        format!("action=wbremoveclaims&claim={guid}"),
        format!("action=wbsetqualifier&claim={guid}&property=P1&snaktype=somevalue"),
        format!("action=wbremovequalifiers&claim={guid}&qualifiers=00"),
        format!("action=wbsetreference&statement={guid}&snaks={snaks}"),
        format!("action=wbremovereferences&statement={guid}&references=00"),
    ]
}

/// The writes of REST to it: an erasure, the ACL of an entity, a sitelink, and a member of an
/// ACL set.
fn rest_writes_to(id: &str, set: &str) -> Vec<(&'static str, String, serde_json::Value)> {
    let path = enc(id);
    let acl = format!("/acl/entity/{path}");
    vec![
        (
            "POST",
            format!("/entity/{path}/erase"),
            json!({"reason": "legal", "authority": "notice:7"}),
        ),
        (
            "PUT",
            acl.clone(),
            json!({"restrictions": {"edit": {"group": "sysop"}}}),
        ),
        ("DELETE", acl, json!({})),
        (
            "PUT",
            format!("/entity/{path}/sitelinks/enwiki"),
            json!({"title": "X"}),
        ),
        (
            "DELETE",
            format!("/entity/{path}/sitelinks/enwiki"),
            json!({}),
        ),
        (
            "POST",
            format!("/acl/set/{set}/members"),
            json!({"kind": "entity", "id": id}),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_to_an_id_no_entity_can_have_is_refused() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice) = instance("noentity").await;
    let db = direct(&database).await;
    let token = alice.csrf().await;
    let q = item(&mut alice, "An item", &enc(&token)).await;
    let set = alice
        .rest(
            "POST",
            "/acl/set",
            Some(
                json!({"name": "A set", "restrictions": {"edit": {"group": "sysop"}}, "token": token}),
            ),
        )
        .await;
    let set = set.body["target"].as_str().expect("a set").to_string();
    let set = set.trim_start_matches("acl:set:");
    let before = log_of(&db).await;
    let nothing = "it is the ID of no keyed type and of no entity source.";
    for (id, says) in [
        (
            "doi:10.1000/xyz",
            &[
                "\"doi\" is a resolver",
                "cannot itself be edited",
                "Look up the page \"DOI:10.1000/xyz\"",
                "GET /resolve?q=doi:10.1000/xyz",
            ][..],
        ),
        ("DOI:10.1000/xyz", &["\"doi\" is a resolver"]),
        (
            "url:https://x.example/",
            &[
                "\"url\" is a resolver",
                "cannot itself be edited",
                "the \"sites\" and \"titles\" of wbgetentities",
            ],
        ),
        ("isbn:9780306406157", &[nothing]),
        ("wikidata:Q42", &[nothing]),
    ] {
        for form in writes_to(id) {
            let r = alice
                .api_post(&format!("{form}&token={}", enc(&token)))
                .await;
            assert_eq!(r["error"]["code"], "invalid-entity-id", "{form}: {r}");
            let info = r["error"]["info"].as_str().unwrap();
            assert!(says.iter().all(|s| info.contains(s)), "{form}: {info}");
        }
        for (method, path, mut body) in rest_writes_to(id, set) {
            body["token"] = json!(token);
            let r = alice.rest(method, &path, Some(body)).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path}: {}", r.body);
            assert_eq!(r.body["code"], "invalid-entity-id", "{path}: {}", r.body);
            let info = r.body["message"].as_str().unwrap();
            assert!(says.iter().all(|s| info.contains(s)), "{path}: {info}");
        }
        // Reads say what they said.
        let r = alice
            .api(&format!("action=wbgetentities&ids={}", enc(id)))
            .await;
        assert_eq!(r["error"]["code"], "invalid-entity-id", "{r}");
        assert!(r["error"]["info"].as_str().unwrap().contains(nothing));
    }
    assert_eq!(log_of(&db).await, before, "nothing reached the log");

    // A keyed type's ID is written to as before, and one whose key the grammar refuses is
    // refused as before; so is the ID of an entity that is not there.
    for (id, code) in [
        ("domain:bad_key!", "invalid-entity-id"),
        ("Q999999", "no-such-entity"),
        ("12", "invalid-entity-id"),
    ] {
        let r = alice
            .api_post(&format!(
                "action=wbcreateclaim&entity={}&property=P1&snaktype=somevalue&token={}",
                enc(id),
                enc(&token)
            ))
            .await;
        assert_eq!(r["error"]["code"], code, "{id}: {r}");
    }
    for id in ["domain:example.org", "Domain:Example.ORG", q.as_str()] {
        let r = alice
            .api_post(&format!(
                "action=wbsetdescription&id={}&language=en&value=of {}&token={}",
                enc(id),
                enc(id),
                enc(&token)
            ))
            .await;
        assert_eq!(r["success"], 1, "{id}: {r}");
    }
    assert_eq!(log_of(&db).await, (before.0 + 4, before.1 + 1));
}
