//! A name belongs to the issuer that gave it (07 §1.1; 0007 §1): the authors an import
//! brings from another wiki are that wiki's accounts, and one with the name of an account
//! here is somebody else. Every lookup by name means the tenant's own (0013 A129).

use super::*;

/// A page by enwiki's Alice, Bob and Carol.
const DUMP: &str = r#"<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/" version="0.11" xml:lang="en">
  <siteinfo>
    <sitename>Wikipedia</sitename>
    <dbname>enwiki</dbname>
    <base>https://en.wikipedia.org/wiki/Main_Page</base>
    <generator>MediaWiki 1.43.0</generator>
    <case>first-letter</case>
    <namespaces>
      <namespace key="0" case="first-letter" />
      <namespace key="10" case="first-letter">Template</namespace>
    </namespaces>
  </siteinfo>
  <page>
    <title>Template:Shared</title>
    <ns>10</ns>
    <id>5</id>
    <revision><id>11</id><timestamp>2026-01-01T00:00:00Z</timestamp>
      <contributor><username>Alice</username><id>42</id></contributor>
      <model>wikitext</model><format>text/x-wiki</format><text xml:space="preserve">a</text></revision>
    <revision><id>12</id><timestamp>2026-01-02T00:00:00Z</timestamp>
      <contributor><username>Bob</username><id>43</id></contributor>
      <model>wikitext</model><format>text/x-wiki</format><text xml:space="preserve">ab</text></revision>
    <revision><id>13</id><timestamp>2026-01-03T00:00:00Z</timestamp>
      <contributor><username>Carol</username><id>44</id></contributor>
      <model>wikitext</model><format>text/x-wiki</format><text xml:space="preserve">abc</text></revision>
  </page>
</mediawiki>
"#;

/// The actors of a name, and whether each is the tenant's own.
async fn named(app: &App, name: &str) -> Vec<(String, bool)> {
    let client = app.pool().get().await.unwrap();
    client
        .query(
            "SELECT split_part(actor_key, ':', 2), local FROM view.actor
             WHERE tenant = $1 AND name = $2 ORDER BY local DESC, actor_key",
            &[&TENANT, &name],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_imported_author_is_not_the_account_of_the_same_name() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("names").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let file = std::env::temp_dir().join(format!("tsnames-{}.xml", std::process::id()));
    std::fs::write(&file, DUMP).unwrap();
    triplespace_cli::import_pages::run(triplespace_cli::import_pages::Import {
        database: database.clone(),
        tenant: TENANT.into(),
        file: file.clone(),
        source: "enwiki".into(),
        issuer: Some("enwiki".into()),
        subsidiary: None,
        census_only: false,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
    })
    .await
    .expect("import");
    std::fs::remove_file(&file).unwrap();
    let theirs = |id: &str| (id.to_string(), false);
    assert_eq!(
        named(&app, "Alice").await,
        [("7".to_string(), true), theirs("42")]
    );
    assert_eq!(named(&app, "Carol").await, [theirs("44")]);

    // Alice still logs in, and nobody's import keeps Carol from taking her name here.
    let mut again = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    let token =
        again.api("action=query&meta=tokens&type=login").await["query"]["tokens"]["logintoken"]
            .as_str()
            .unwrap()
            .to_string();
    let login = again
        .api_post(&format!(
            "action=clientlogin&username=Alice&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
            enc(&token)
        ))
        .await;
    assert_eq!(login["clientlogin"]["status"], "PASS", "{login}");
    account(&alice.router, "Carol", "carol-secret-1234").await;
    assert_eq!(named(&app, "Carol").await.len(), 2);

    // A name names the account here: in a listing, and as an actor.
    let who = alice.rest("GET", "/actor/Bob", None).await;
    assert_eq!(who.status, StatusCode::OK, "{}", who.body);
    assert!(!who.body.to_string().contains("enwiki"), "{}", who.body);

    // An edit to a user page, and a mention, reach the account whose page it is; the
    // notifier does not stop at either (16 §5).
    let csrf = bob.csrf().await;
    for (title, text) in [
        ("User:Bob", "About me."),
        ("Project:Notes", "Ask [[User:Alice|Alice]]."),
    ] {
        let r = bob
            .api_post(&format!(
                "action=edit&title={}&text={}&token={}",
                enc(title),
                enc(text),
                enc(&csrf)
            ))
            .await;
        assert_eq!(r["edit"]["result"], "Success", "{r}");
    }
    app.catch_up_async().await.expect("addressing");
    let inbox = alice
        .api("action=query&meta=notifications&notprop=list&notlimit=50")
        .await;
    assert!(
        inbox["query"]["notifications"]["list"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["ts-reason"] == "mention" && n["title"]["text"] == "Notes"),
        "{inbox}"
    );

    // Hiding enwiki's Bob hides neither our Bob's page nor its place in a listing, which
    // two reads decide (09 §6.3); hiding ours hides both.
    grant(&app, "Alice", "suppress").await;
    let csrf = alice.csrf().await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    for (user, seen) in [("enwiki:43", true), ("Bob", false)] {
        let r = alice
            .api_post(&format!(
                "action=block&user={}&hidename=1&token={}",
                enc(user),
                enc(&csrf)
            ))
            .await;
        assert_eq!(r["block"]["hidename"], true, "{user}: {r}");
        let page = anon.api("action=query&prop=info&titles=User:Bob").await;
        assert_eq!(
            page["query"]["pages"][0]["missing"].is_null(),
            seen,
            "{user}: {page}"
        );
        let list = anon.api("action=query&list=allpages&apnamespace=2").await;
        assert_eq!(
            list["query"]["allpages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["title"] == "User:Bob"),
            seen,
            "{user}: {list}"
        );
    }
    let r = alice
        .api_post(&format!("action=unblock&user=Bob&token={}", enc(&csrf)))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // Renaming Bob renames ours.
    let csrf = alice.csrf().await;
    let r = alice
        .api_post(&format!(
            "action=renameuser&user=Bob&newuser=Robert&reason=asked&token={}",
            enc(&csrf)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert_eq!(named(&app, "Bob").await, [theirs("43")]);
    assert_eq!(named(&app, "Robert").await.len(), 1);

    // The command line finds an account by its name too.
    let password = std::env::temp_dir().join(format!("tsnames-{}.pw", std::process::id()));
    std::fs::write(&password, "another-secret-1234\n").unwrap();
    triplespace_cli::accounts::run_password_set(triplespace_cli::accounts::PasswordSet {
        database: database.clone(),
        tenant: TENANT.into(),
        name: Some("Alice".into()),
        id: None,
        password_file: Some(password.clone()),
        key_file: key_file(&database),
    })
    .await
    .expect("password set");
    std::fs::remove_file(&password).unwrap();

    // The database holds a name to one of the tenant's own accounts (03 §4.5), and to
    // that: ALICE may have come with an adopted wiki, and another wiki names whom it likes.
    let client = app.pool().get().await.unwrap();
    let insert = |key: &str, name: &str, local: bool| {
        format!(
            "INSERT INTO view.actor (tenant, actor_key, issuer, subject, kind, name, status, iri, \"offset\", local)
             VALUES ('{TENANT}', '{key}', 'x', 'x', 'registered', '{name}', 'active', 'x', 0, {local})"
        )
    };
    let twice = client
        .batch_execute(&insert("x:1", "Alice", true))
        .await
        .unwrap_err();
    assert_eq!(
        twice.as_db_error().and_then(|e| e.constraint()),
        Some("actor_local_name"),
        "{twice}"
    );
    client
        .batch_execute(&insert("x:2", "ALICE", true))
        .await
        .unwrap();
    client
        .batch_execute(&insert("x:3", "Alice", false))
        .await
        .unwrap();
    drop(client);

    // A rebuild from the log marks the same accounts, and drops what the log never held.
    triplespace_cli::status::rebuild(triplespace_cli::status::Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("rebuild");
    assert_eq!(
        named(&app, "Alice").await,
        [("7".to_string(), true), theirs("42")]
    );
}
