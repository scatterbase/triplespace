//! The one viewer (09 §9.2; 0118 §3): what the chain and the hidden set each say of the
//! same target, and the two findings of the audit of 2026-12-08 that waited on it (R20, and
//! what was left of R7).

use super::gone::a_thread_on;
use super::*;

/// An item of the loaded source `lb` that nothing restricts by itself.
const LOADED_OPEN: &str = "lb:Q73000002";

/// R20 (0118 §3; 09 §9.2): an entity held in two graphs answers to both. A loaded item
/// given a local label is served from its local record and the source's together, so a
/// `read` restriction on the source's graph hides it, where the gate had read the first
/// contribution's graph alone, `local`, and served the source's content with it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_fused_entity_answers_to_every_graph_that_contributes() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("fused").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    grant(&app, "Bob", "sysop").await;
    let db = direct(&database).await;
    marker::loaded_source(&database).await;
    let at = alice.csrf().await;
    let t = enc(&at);

    // A local addition to the loaded item: it is now held in `local` and in `source/lb`.
    let r = alice
        .api_post(&format!(
            "action=wbsetdescription&id={LOADED_OPEN}&language=en&value=Localword9911&token={t}"
        ))
        .await;
    assert_eq!(r["success"], 1, "{r}");
    let graphs: Vec<String> = db
        .query(
            "SELECT graph FROM view.entity_source
             WHERE entity_id = $1 AND tenant IN ($2, '') ORDER BY graph",
            &[&LOADED_OPEN, &TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(graphs, ["local", "source/lb"], "the item is fused");
    let get = format!("action=wbgetentities&ids={LOADED_OPEN}");
    let served = anon.api(&get).await;
    assert_eq!(
        served["entities"][LOADED_OPEN]["labels"]["en"]["value"], "An open loaded item",
        "{served}"
    );
    assert_eq!(
        served["entities"][LOADED_OPEN]["descriptions"]["en"]["value"], "Localword9911",
        "{served}"
    );
    let missing = anon.api("action=wbgetentities&ids=lb:Q73999999").await;

    // The source's graph is restricted to the board.
    common::write_acl(
        &db,
        TENANT,
        "acl:graph:source/lb",
        "board",
        "confidential",
        None,
    )
    .await;
    let named = |v: &Value| v.to_string().replace("lb:Q73999999", LOADED_OPEN);
    for (who, client) in [("anonymous", &mut anon), ("a sysop", &mut bob)] {
        let got = client.api(&get).await;
        assert_eq!(named(&missing), got.to_string(), "wbgetentities as {who}");
        let r = client
            .rest("GET", &format!("/entity/{LOADED_OPEN}"), None)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{who}: {}", r.body);
        for search in ["Localword9911", "An+open+loaded"] {
            let found = client
                .api(&format!(
                    "action=wbsearchentities&search={search}&language=en&type=item"
                ))
                .await;
            assert!(
                !found.to_string().contains(LOADED_OPEN),
                "{who} searching: {found}"
            );
        }
        let info = client
            .api(&format!("action=query&prop=info&titles=Item:{LOADED_OPEN}"))
            .await;
        assert!(
            !info.to_string().contains("\"pageid\""),
            "{who}, by title: {info}"
        );
        let r = client
            .send(
                "GET",
                &format!("/wiki/Special:EntityData/{LOADED_OPEN}.json"),
                None,
                None,
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{who}, entity data");
    }
    // The board reads it whole.
    let e = alice.api(&get).await;
    assert_eq!(
        e["entities"][LOADED_OPEN]["descriptions"]["en"]["value"], "Localword9911",
        "{e}"
    );
    // The restriction lifted, it is served again.
    common::remove_acl(&db, TENANT, "acl:graph:source/lb").await;
    let e = anon.api(&get).await;
    assert_eq!(
        e["entities"][LOADED_OPEN]["descriptions"]["en"]["value"], "Localword9911",
        "{e}"
    );
}

/// What was left of R7 (0118 §3; 09 §4.4, §9.2): a thread goes with its home in a list as
/// it does at its own address. With its talk page deleted, no list of pages, search,
/// backlink, report or feed row names it, to a reader outside the deletion group or
/// inside it, as none names the deleted talk page.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_thread_under_a_deleted_home_is_in_no_list() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("homeless").await;
    let mut bob = account(&alice.router, "Bob", "bob-secret-1234").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Bob", "sysop").await;
    let at = alice.csrf().await;
    let t = enc(&at);

    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Open&text=Public.&token={t}"
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    let open = r["edit"]["pageid"].as_u64().unwrap();
    let r = alice
        .api_post(&format!(
            "action=edit&title=Project:Linked&text=Here.&token={t}"
        ))
        .await;
    assert_eq!(r["edit"]["result"], "Success", "{r}");
    // Two threads on the page's talk page: one is left where it is, the other shows what
    // the lists hold while the home stands. Each links a page and carries a word.
    let mut threads = Vec::new();
    for (subject, word) in [
        ("Minutes7731", "minuted7732"),
        ("Agenda7733", "agendaed7734"),
    ] {
        let r = alice
            .rest(
                "POST",
                "/thread",
                Some(
                    json!({"target": {"kind": "page", "id": open}, "subject": subject,
                    "text": format!("{word} [[Project:Linked]]"), "token": at}),
                ),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        threads.push(r.body["thread"].as_u64().unwrap());
    }
    let thread = threads[0];
    let home = alice.rest("GET", &format!("/thread/{thread}"), None).await;
    let talk = home.body["home"]["talk_page_id"].as_u64().unwrap();
    let title: String = alice
        .api(&format!("action=query&pageids={thread}&prop=info"))
        .await["query"]["pages"][0]["title"]
        .as_str()
        .unwrap()
        .to_string();

    let bare = title
        .split_once(':')
        .map_or(title.as_str(), |(_, rest)| rest);
    // Every list that can name the thread, and whether it does.
    let lists: Vec<(&str, String)> = vec![
        (
            "allpages",
            "action=query&list=allpages&apnamespace=214&aplimit=max".into(),
        ),
        (
            "prefixsearch",
            format!(
                "action=query&list=prefixsearch&pssearch={}&psnamespace=214&pslimit=max",
                enc(bare.trim_end_matches("7731"))
            ),
        ),
        (
            "search",
            format!(
                "action=query&list=search&srsearch={}&srnamespace=214",
                enc(bare)
            ),
        ),
        (
            "backlinks",
            "action=query&list=backlinks&bltitle=Project:Linked&bllimit=max".into(),
        ),
        (
            "recentchanges",
            "action=query&list=recentchanges&rcprop=title|ids&rclimit=max".into(),
        ),
        (
            "usercontribs",
            "action=query&list=usercontribs&ucuser=Alice&ucprop=title|ids&uclimit=max".into(),
        ),
        (
            "allrevisions",
            "action=query&list=allrevisions&arvnamespace=214&arvprop=ids&arvlimit=max".into(),
        ),
        (
            "random",
            "action=query&list=random&rnnamespace=214&rnlimit=max".into(),
        ),
    ];
    let names = |v: &Value| {
        let s = v.to_string();
        s.contains(&format!("\"pageid\":{thread}"))
            || s.contains(&format!("\"id\":{thread}"))
            || s.contains(&format!("\"title\":\"{title}\""))
    };
    // While the home stands, which of them name it: a list that never does proves nothing.
    let mut naming = Vec::new();
    for (list, q) in &lists {
        if names(&anon.api(q).await) {
            naming.push(*list);
        }
    }
    for must in ["allpages", "search", "backlinks", "recentchanges"] {
        assert!(naming.contains(&must), "{must} names an open thread");
    }

    let r = alice
        .api_post(&format!(
            "action=delete&pageid={talk}&reason=Gone&token={t}"
        ))
        .await;
    assert!(r.get("delete").is_some(), "{r}");
    // At its own address it is gone (the part of R7 fixed before).
    let r = anon.rest("GET", &format!("/thread/{thread}"), None).await;
    assert_eq!(r.status, StatusCode::GONE, "{}", r.body);

    let mut wrong = Vec::new();
    for (who, client) in [
        ("anonymous", &mut anon),
        ("a sysop", &mut bob),
        ("the owner", &mut alice),
    ] {
        for (list, q) in &lists {
            let v = client.api(q).await;
            if names(&v) {
                wrong.push(format!("{list} as {who}"));
            }
        }
        let r = client.rest("GET", "/activity?limit=200", None).await;
        if r.body
            .to_string()
            .contains(&format!("\"page_id\":{thread}"))
            || r.body.to_string().contains(&title)
        {
            wrong.push(format!("GET /activity as {who}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "a thread under a deleted home is still listed by: {}",
        wrong.join(", ")
    );
}

/// One principal of the agreement: who it is called, and what it may do.
struct Principal {
    name: &'static str,
    who: scatter_actors::Effective,
}

/// What one pass of the agreement saw, so that a pass that decided nothing fails.
#[derive(Default)]
struct Seen {
    readable: usize,
    removed: usize,
    absent: usize,
}

fn now() -> scatter_actors::Timestamp {
    scatter_actors::Timestamp(triplespace_api_action::edit::now_micros())
}

/// One pass of 09 §5.8 case 9: for every page and thread of the tenant, every entity it
/// holds and two IDs nothing holds, and for each principal, the chain's decision set
/// against the index's, with the index read from the tables and through L0.
///
/// What agreement is. *Absent* is the index's confidential kind, both ways. *Removed* is
/// the index's moderation kind, or the form a deletion takes in a list, which is the same
/// for every viewer: the row's own `deleted` and a thread's deleted home
/// (`acl_read::page_stands`), which the chain holds as a moderation restriction whoever
/// reads. *Readable* is a target the index does not name.
#[allow(clippy::too_many_lines)]
async fn agreement(
    app: &App,
    db: &tokio_postgres::Client,
    principals: &[Principal],
    pass: &str,
) -> Seen {
    use scatter_actors::ReadDecision;
    use scatter_actors::acl::ReadKind;
    use triplespace_projections::acl_read::{self, Held, Viewer};

    let at = now();
    let pages: Vec<(u64, i32, String, bool)> = db
        .query(
            "SELECT page_id, ns, title, deleted FROM view.page WHERE tenant = $1 ORDER BY page_id",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.get::<_, i64>(0).cast_unsigned(),
                r.get(1),
                r.get(2),
                r.get(3),
            )
        })
        .collect();
    let mut entities: Vec<(String, bool)> = db
        .query(
            "SELECT id, bool_or(deleted) FROM view.entity WHERE tenant IN ($1, '')
             GROUP BY id ORDER BY id",
            &[&TENANT],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    // IDs nothing holds: one of the tenant's own form and one of the source's.
    entities.push(("Q999999999".into(), false));
    entities.push(("lb:Q73999999".into(), false));
    assert!(pages.len() > 20 && entities.len() > 6, "the fixtures");

    let mut seen = Seen::default();
    let mut failures: Vec<String> = Vec::new();
    let reader = app.l0().reader(db);
    for p in principals {
        let direct = Viewer::build(db, TENANT, &p.who, at).await.unwrap();
        let cached = Viewer::build(&reader, TENANT, &p.who, at).await.unwrap();
        // The same index whichever way it is read (09 §9.2: one source for both).
        assert_eq!(
            direct.hidden, cached.hidden,
            "{pass}: {}'s index from the tables and through L0",
            p.name
        );
        // And the same again from what L0 now holds.
        let again = Viewer::build(&reader, TENANT, &p.who, at).await.unwrap();
        assert_eq!(cached.hidden, again.hidden, "{pass}: {} read twice", p.name);
        let v = &cached;
        for (id, ns, title, deleted) in &pages {
            let chain = acl_read::page_chain(&reader, TENANT, *id).await.unwrap();
            assert_eq!(
                chain,
                acl_read::page_chain(db, TENANT, *id).await.unwrap(),
                "{pass}: the chain of page {id} from the tables and through L0"
            );
            let decision = v.decide(&chain);
            let kind = v.hidden.page_kind(*ns, *id);
            let stands = acl_read::page_stands(db, TENANT, *id).await.unwrap();
            assert!(stands || !*deleted || !acl_read::page_stands(db, TENANT, *id).await.unwrap());
            let ok = match &decision {
                ReadDecision::Absent => kind == Some(ReadKind::Confidential),
                ReadDecision::Removed { .. } => kind == Some(ReadKind::Moderation) || !stands,
                ReadDecision::Readable => kind.is_none(),
            };
            // A page no list names for anyone is one the chain holds a moderation
            // restriction on, whoever reads it.
            let flagged = stands || acl_read::removed(&chain, at);
            if !ok || !flagged {
                failures.push(format!(
                    "{} on page {id} ({ns}:{title}): the chain says {decision:?}, the index \
                     {kind:?}, listed {stands}, deleted {deleted}",
                    p.name
                ));
            }
            match decision {
                ReadDecision::Readable => seen.readable += 1,
                ReadDecision::Removed { .. } => seen.removed += 1,
                ReadDecision::Absent => seen.absent += 1,
            }
        }
        for (id, deleted) in &entities {
            let held = Held::read(&reader, TENANT, id).await.unwrap();
            assert_eq!(
                held,
                Held::read(db, TENANT, id).await.unwrap(),
                "{pass}: how {id} is held"
            );
            let decision = v.entity(&reader, id, &held).await.unwrap();
            let kind = v.hidden.entity_kind(id, &held);
            let ok = match &decision {
                ReadDecision::Absent => kind == Some(ReadKind::Confidential),
                ReadDecision::Removed { .. } => kind == Some(ReadKind::Moderation) || *deleted,
                ReadDecision::Readable => kind.is_none(),
            };
            // The one answer a list gives: left out exactly where the chain refuses.
            let listed = !v.hidden.entity(id, &held);
            if !ok || listed != (kind.is_none()) {
                failures.push(format!(
                    "{} on entity {id} (held {held:?}): the chain says {decision:?}, the \
                     index {kind:?}, deleted {deleted}",
                    p.name
                ));
            }
            match decision {
                ReadDecision::Readable => seen.readable += 1,
                ReadDecision::Removed { .. } => seen.removed += 1,
                ReadDecision::Absent => seen.absent += 1,
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{pass}: the chain and its index disagree on {} of the targets:\n{}",
        failures.len(),
        failures.join("\n")
    );
    seen
}

/// The decision of one principal on one page, and the index's, for the cases the
/// agreement names one answer for.
async fn page_answer(
    app: &App,
    db: &tokio_postgres::Client,
    who: &scatter_actors::Effective,
    page: u64,
) -> (
    scatter_actors::ReadDecision,
    Option<scatter_actors::acl::ReadKind>,
) {
    use triplespace_projections::acl_read::Viewer;
    let reader = app.l0().reader(db);
    let v = Viewer::build(&reader, TENANT, who, now()).await.unwrap();
    let ns: i32 = db
        .query_one(
            "SELECT ns FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&TENANT, &page.cast_signed()],
        )
        .await
        .unwrap()
        .get(0);
    (
        v.page(&reader, page).await.unwrap(),
        v.hidden.page_kind(ns, page),
    )
}

/// 09 §5.8 case 9 (0118 §3; 09 §9.2): the chain and its index agree. For every target of
/// the attack battery's fixtures and each of its principals, what the chain decides of a
/// read is what the index says a list does with it; and each of the six cases on which
/// the two had differed (the audit of 2026-12-08, §4) has the one answer 09 §9.2 gives
/// it. The restrictions on an enclosure that no route writes (a namespace's, a graph's,
/// the tenant's, as moderation and as confidential) are each put on in turn and the whole
/// agreement run again under it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn the_chain_and_its_index_agree_on_every_target_of_the_battery() {
    use scatter_actors::ReadDecision;
    use scatter_actors::acl::ReadKind;

    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) = instance("agree").await;
    marker::loaded_source(&database).await;
    let router = alice.router.clone();
    let db = direct(&database).await;
    grant(&app, "Alice", "board").await;
    grant(&app, "Alice", "suppress").await;
    let _bob = account(&router, "Bob", "bob-secret-1234").await;
    grant(&app, "Bob", "sysop").await;
    let _carol = account(&router, "Carol", "carol-secret-1234").await;
    let mut dana = account(&router, "Dana", "dana-secret-1234").await;
    grant(&app, "Dana", "board").await;
    // The battery's fixtures, as the marker test makes them.
    let _fixtures = marker::fixtures(&database, &mut alice, &mut dana, &db, &app).await;

    let at = alice.csrf().await;
    let t = enc(&at);
    let edit = |title: &str| {
        // A saved query is SPARQL; every other page here is prose.
        let text = if title == "Query:Taken" {
            "SELECT * WHERE { ?s ?p ?o } LIMIT 1"
        } else {
            "Agreed."
        };
        format!(
            "action=edit&title={}&text={}&token={t}",
            enc(title),
            enc(text)
        )
    };
    let mut made = std::collections::BTreeMap::new();
    // The hidden user's own pages, a page that will take its talk page with it, and two
    // that will be deleted while confidential, one with its talk page and one without.
    let hidden_user = format!("User:{}", marker::HIDDEN_USER);
    for title in [
        hidden_user.clone(),
        format!("{hidden_user}/Notes"),
        "Project:Taken".to_string(),
        "Project:Taken/Archive".to_string(),
        "Query:Taken".to_string(),
        "Query:Taken/doc".to_string(),
        "Project:Keptgone".to_string(),
        "Project:Bothgone".to_string(),
        "Project:Plain".to_string(),
    ] {
        let r = alice.api_post(&edit(&title)).await;
        assert_eq!(r["edit"]["result"], "Success", "{title}: {r}");
        made.insert(title, r["edit"]["pageid"].as_u64().unwrap());
    }
    // A thread on each, which makes its talk page. A talk page is written by its threads
    // alone, so a subpage of one is the talk page of its subject's subpage, and only in
    // a talk namespace that has subpages, which of the registry's `Query talk` alone does.
    let mut threads = std::collections::BTreeMap::new();
    let mut talks = std::collections::BTreeMap::new();
    for title in [
        hidden_user.as_str(),
        "Project:Taken",
        "Project:Taken/Archive",
        "Query:Taken",
        "Query:Taken/doc",
        "Project:Keptgone",
        "Project:Bothgone",
    ] {
        let r = alice
            .rest(
                "POST",
                "/thread",
                Some(json!({"target": {"kind": "page", "id": made[title]},
                    "subject": "Agreement", "text": "Agreed here.", "token": at})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{title}: {}", r.body);
        let thread = r.body["thread"].as_u64().unwrap();
        let home = alice.rest("GET", &format!("/thread/{thread}"), None).await;
        threads.insert(title, thread);
        talks.insert(title, home.body["home"]["talk_page_id"].as_u64().unwrap());
    }
    for title in [
        "Project:Taken",
        "Query:Taken",
        "Project:Keptgone",
        "Project:Bothgone",
    ] {
        let r = alice
            .rest(
                "PUT",
                &format!("/acl/page/{}", made[title]),
                Some(
                    json!({"restrictions": {"read": {"group": "board"}}, "talk": true,
                    "token": at}),
                ),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{title}: {}", r.body);
        assert_eq!(r.body["acl"]["talk"], true, "{}", r.body);
    }
    let r = alice
        .api_post(&format!(
            "action=delete&title=Project:Keptgone&reason=Agreed&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let r = alice
        .api_post(&format!(
            "action=delete&title=Project:Bothgone&deletetalk=1&reason=Agreed&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    // The same of items, whose ACL is keyed by the entity and whose talk page by its page ID:
    // one confidential, one deleted while it is, and that with its talk page (0023 A35).
    for (label, flag) in [
        ("Taken", None),
        ("Keptgone", Some("")),
        ("Bothgone", Some("&deletetalk=1")),
    ] {
        let id = item(&mut alice, label, &t).await;
        let about = "SELECT page_id FROM view.entity WHERE tenant = $1 AND id = $2";
        let about: i64 = db.query_one(about, &[&TENANT, &id]).await.unwrap().get(0);
        let on = json!({"kind": "page", "id": about});
        a_thread_on(&mut alice, &at, on).await;
        let body = json!({"restrictions": {"read": {"group": "board"}}, "talk": true,
                          "token": at});
        let r = alice
            .rest("PUT", &format!("/acl/entity/{id}"), Some(body))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{label}: {}", r.body);
        if let Some(flag) = flag {
            let r = alice
                .api_post(&format!(
                    "action=delete&title=Item:{id}{flag}&reason=Agreed&token={t}"
                ))
                .await;
            assert!(r.get("error").is_none(), "{label}: {r}");
        }
    }
    app.work_until_idle(100_000).await.unwrap();

    // The principals: the battery's five, the hidden account itself, and one that holds
    // no `read` at all, which no account of this tenant is.
    let mut principals = Vec::new();
    for name in ["Alice", "Bob", "Carol", "Dana", marker::HIDDEN_USER] {
        let key: String = db
            .query_one(
                "SELECT actor_key FROM view.actor WHERE tenant = $1 AND name = $2",
                &[&TENANT, &name],
            )
            .await
            .unwrap()
            .get(0);
        let who = triplespace_accounts::identity::effective_of(&db, TENANT, &key)
            .await
            .unwrap()
            .expect("an account of the tenant");
        principals.push(Principal { name, who });
    }
    principals.push(Principal {
        name: "anonymous",
        who: triplespace_accounts::identity::resolve(
            &db,
            TENANT,
            triplespace_accounts::identity::Auth::None,
        )
        .await
        .unwrap()
        .effective,
    });
    principals.push(Principal {
        name: "a principal with no read",
        who: scatter_actors::Effective::default(),
    });
    let who = |name: &str| {
        &principals
            .iter()
            .find(|p| p.name == name)
            .expect("a principal")
            .who
    };

    // The restrictions as the routes wrote them.
    let written = agreement(&app, &db, &principals, "as written").await;
    assert!(
        written.readable > 50 && written.removed > 5 && written.absent > 50,
        "each answer is given: {} readable, {} removed, {} absent",
        written.readable,
        written.removed,
        written.absent
    );

    // The six cases, each with its one answer (09 §9.2).
    // 1. A principal that holds no `read` reads nothing: absent, and the whole tenant in
    //    its index.
    let (d, k) = page_answer(
        &app,
        &db,
        who("a principal with no read"),
        made["Project:Plain"],
    )
    .await;
    assert_eq!((d, k), (ReadDecision::Absent, Some(ReadKind::Confidential)));
    let (d, k) = page_answer(&app, &db, who("Carol"), made["Project:Plain"]).await;
    assert_eq!((d, k), (ReadDecision::Readable, None));
    // 3. A hidden user's user page, its subpage and its talk page are absent outside the
    //    group that reads the name; the hidden account's own included.
    for page in [
        made[&hidden_user],
        made[&format!("{hidden_user}/Notes")],
        talks[hidden_user.as_str()],
    ] {
        for name in ["Carol", "Bob", "anonymous", marker::HIDDEN_USER] {
            let (d, k) = page_answer(&app, &db, who(name), page).await;
            assert_eq!(
                (d, k),
                (ReadDecision::Absent, Some(ReadKind::Confidential)),
                "{name} on page {page}"
            );
        }
        let (d, k) = page_answer(&app, &db, who("Alice"), page).await;
        assert_eq!((d, k), (ReadDecision::Readable, None), "page {page}");
    }
    // 4. A thread on that talk page is removed, by the actor's restriction as it stands.
    let thread = threads[hidden_user.as_str()];
    for name in ["Carol", "Bob", "anonymous"] {
        let (d, k) = page_answer(&app, &db, who(name), thread).await;
        assert!(
            matches!(&d, ReadDecision::Removed { target } if target.starts_with("acl:actor:")),
            "{name}: {d:?}"
        );
        assert_eq!(k, Some(ReadKind::Moderation), "{name}");
    }
    let (d, k) = page_answer(&app, &db, who("Alice"), thread).await;
    assert_eq!((d, k), (ReadDecision::Readable, None));
    // 5. A talk page a restriction takes with `talk`, its threads, and its subpages
    //    with theirs: `Query talk:Taken/doc` is under `Query talk:Taken`, which the
    //    restriction on `Query:Taken` takes.
    for page in [
        talks["Project:Taken"],
        threads["Project:Taken"],
        talks["Query:Taken"],
        threads["Query:Taken"],
        talks["Query:Taken/doc"],
        threads["Query:Taken/doc"],
    ] {
        for name in ["Carol", "Bob", "anonymous"] {
            let (d, k) = page_answer(&app, &db, who(name), page).await;
            assert_eq!(
                (d, k),
                (ReadDecision::Absent, Some(ReadKind::Confidential)),
                "{name} on page {page}"
            );
        }
        let (d, k) = page_answer(&app, &db, who("Dana"), page).await;
        assert_eq!((d, k), (ReadDecision::Readable, None), "page {page}");
    }
    // Where the talk namespace has no subpages, a title with a slash is a page of its
    // own: the talk page of a confidential page's subpage is not taken with the parent's
    // (0118 Q14), and the two forms agree on that as well.
    let (d, k) = page_answer(&app, &db, who("Carol"), made["Project:Taken/Archive"]).await;
    assert_eq!((d, k), (ReadDecision::Absent, Some(ReadKind::Confidential)));
    let (d, k) = page_answer(&app, &db, who("Carol"), talks["Project:Taken/Archive"]).await;
    assert_eq!((d, k), (ReadDecision::Readable, None));
    // A confidential page deleted: the restriction it keeps still takes its talk page,
    // which the deletion took or did not (`confidential_talk`, which both had left out).
    for (title, talk_deleted) in [("Project:Keptgone", false), ("Project:Bothgone", true)] {
        let talk = talks[title];
        let (d, k) = page_answer(&app, &db, who("Bob"), talk).await;
        assert_eq!(
            (d, k),
            (ReadDecision::Absent, Some(ReadKind::Confidential)),
            "{title}: a sysop outside the group"
        );
        let (d, _) = page_answer(&app, &db, who("Dana"), talk).await;
        if talk_deleted {
            assert!(matches!(d, ReadDecision::Removed { .. }), "{title}: {d:?}");
        } else {
            assert_eq!(d, ReadDecision::Readable, "{title}");
        }
        let stands = triplespace_projections::acl_read::page_stands(&db, TENANT, talk)
            .await
            .unwrap();
        assert_eq!(stands, !talk_deleted, "{title}");
    }

    // 2. A moderation restriction on an enclosure: what is under it is removed, and not
    //    absent, in both. A namespace's, then a graph's, then the tenant's.
    let plain = made["Project:Plain"];
    let tenant = format!("acl:tenant:{TENANT}");
    for (target, covers_page) in [
        ("acl:namespace:4", true),
        ("acl:graph:local", false),
        ("acl:graph:source/lb", false),
        (tenant.as_str(), true),
    ] {
        common::write_acl(&db, TENANT, target, "sysop", "moderation", None).await;
        let seen = agreement(&app, &db, &principals, &format!("{target} as moderation")).await;
        assert!(
            seen.removed > written.removed,
            "{target} removes something: {} removed, {} without it",
            seen.removed,
            written.removed
        );
        if covers_page {
            let (d, k) = page_answer(&app, &db, who("Carol"), plain).await;
            assert!(matches!(d, ReadDecision::Removed { .. }), "{target}: {d:?}");
            assert_eq!(k, Some(ReadKind::Moderation), "{target}");
            let (d, k) = page_answer(&app, &db, who("Bob"), plain).await;
            assert_eq!((d, k), (ReadDecision::Readable, None), "{target}");
        }
        common::remove_acl(&db, TENANT, target).await;
        // The same restriction as a confidential one.
        common::write_acl(&db, TENANT, target, "board", "confidential", None).await;
        let seen = agreement(&app, &db, &principals, &format!("{target} as confidential")).await;
        assert!(
            seen.absent > written.absent,
            "{target} hides something: {} absent, {} without it",
            seen.absent,
            written.absent
        );
        if covers_page {
            let (d, k) = page_answer(&app, &db, who("Carol"), plain).await;
            assert_eq!((d, k), (ReadDecision::Absent, Some(ReadKind::Confidential)));
        }
        common::remove_acl(&db, TENANT, target).await;
    }
    // 6. A set's members are read from one place by both: the fixtures' set holds a page
    //    and an item, and every pass above compared the index from the tables with the
    //    one through L0. Lifted, and both forget it together.
    let seen = agreement(&app, &db, &principals, "after the enclosures are lifted").await;
    assert_eq!(
        (seen.readable, seen.removed, seen.absent),
        (written.readable, written.removed, written.absent),
        "as it was before them"
    );
}

/// The pages a query lists, each cut to what a query with no `prop` says of one, by title.
fn listed(answer: &Value) -> Vec<Value> {
    let mut pages: Vec<Value> = answer["query"]["pages"]
        .as_array()
        .unwrap_or_else(|| panic!("no pages: {answer}"))
        .iter()
        .map(|p| {
            let mut p = p.clone();
            p.as_object_mut().expect("a page").retain(|k, _| {
                [
                    "pageid",
                    "ns",
                    "title",
                    "missing",
                    "invalid",
                    "invalidreason",
                ]
                .contains(&k.as_str())
            });
            p
        })
        .collect();
    pages.sort_by_key(|p| p["title"].to_string());
    pages
}

/// 18 §1.1 (0012 §1): a query lists its page set whatever modules it names, as MediaWiki's
/// does: with no `prop`, with one that is not served, beside a `meta` or a `list`, and with
/// `export`. Each page has its ID, namespace and title and nothing more; a page the caller
/// may not know of is listed as one that does not exist is. An answer of `meta` alone lists
/// none, and is kept as the tenant's settings only then.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn a_query_lists_its_page_set_whatever_it_names() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (_database, app, mut alice) = instance("pageset").await;
    let mut anon = Client {
        router: alice.router.clone(),
        cookie: None,
    };
    grant(&app, "Alice", "board").await;
    let t = enc(&alice.csrf().await);
    let mut ids = Vec::new();
    for (title, text) in [
        ("Project:Listed", "Here."),
        ("Project:Old name", "#REDIRECT [[Project:Listed]]"),
        ("Project:Sealed", "For the board."),
    ] {
        let r = alice
            .api_post(&format!(
                "action=edit&title={}&text={}&token={t}",
                enc(title),
                enc(text)
            ))
            .await;
        ids.push(
            r["edit"]["pageid"]
                .as_u64()
                .unwrap_or_else(|| panic!("{r}")),
        );
    }
    let r = alice
        .api_post(&format!(
            "action=wbeditentity&new=item&data={}&token={t}",
            enc(r#"{"labels":{"en":{"language":"en","value":"Listed"}}}"#)
        ))
        .await;
    let item = r["entity"]["id"].as_str().expect("an item").to_string();
    let r = alice
        .api_post(&format!(
            "action=protect&title=Project:Sealed&protections=read%3Dboard&token={t}"
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");

    // By title: one in another form, a redirect, an item, one that no page has, one that is
    // no title, and the board's.
    let titles = format!(
        "titles={}",
        enc(&format!(
            "project:listed|Project:Old name|Item:{item}|Project:Nowhere|Talk:|Project:Sealed"
        ))
    );
    let bare = anon.api(&format!("action=query&{titles}")).await;
    let pages = listed(&bare);
    assert_eq!(bare["query"]["pages"].as_array().map(Vec::len), Some(6));
    assert_eq!(pages.len(), 6, "{bare}");
    let mut whole = bare["query"]["pages"].as_array().unwrap().clone();
    whole.sort_by_key(|p| p["title"].to_string());
    assert_eq!(whole, pages, "nothing but what names the page");
    assert_eq!(
        pages.iter().filter(|p| p["pageid"].is_u64()).count(),
        3,
        "{bare}"
    );
    let info = anon.api(&format!("action=query&prop=info&{titles}")).await;
    assert_eq!(pages, listed(&info), "the pages prop=info lists");
    assert_eq!(bare["query"]["normalized"], info["query"]["normalized"]);
    assert!(!bare["query"]["normalized"].is_null(), "{bare}");
    let of = |name: &str| {
        let mut p = pages
            .iter()
            .find(|p| p["title"].as_str().is_some_and(|t| t.ends_with(name)))
            .unwrap_or_else(|| panic!("{name}: {bare}"))
            .clone();
        p["title"] = Value::Null;
        p
    };
    assert_eq!(of(":Sealed"), of(":Nowhere"), "{bare}");
    assert_eq!(of(":Nowhere")["missing"], true, "{bare}");
    let board = alice.api("action=query&titles=Project:Sealed").await;
    assert_eq!(board["query"]["pages"][0]["pageid"], ids[2], "{board}");

    // Beside other modules, and under a `prop` that is not served.
    for with in [
        "meta=userinfo",
        "meta=siteinfo",
        "list=allpages&aplimit=1",
        "prop=nosuchprop",
        "export=1",
        "generator=nosuchgenerator",
    ] {
        let v = anon.api(&format!("action=query&{with}&{titles}")).await;
        assert_eq!(pages, listed(&v), "{with}: {v}");
    }
    let v = anon
        .api("action=query&prop=info&export=1&titles=Project:Listed|Project:Nowhere")
        .await;
    assert_eq!(listed(&v).len(), 2, "an export keeps the pages found: {v}");
    assert!(v["query"]["export"].is_string(), "{v}");
    let v = anon
        .api("action=query&generator=allpages&gapnamespace=4&gaplimit=max&prop=nosuchprop")
        .await;
    assert!(
        listed(&v).iter().any(|p| p["pageid"] == ids[0]),
        "a generator's pages: {v}"
    );
    assert!(!v.to_string().contains("Sealed"), "{v}");

    // A redirect followed, pages by ID, and the older format, keyed by page ID.
    let v = anon
        .api("action=query&redirects=1&titles=Project:Old%20name")
        .await;
    assert_eq!(v["query"]["pages"][0]["pageid"], ids[0], "{v}");
    assert_eq!(
        v["query"]["redirects"].as_array().map(Vec::len),
        Some(1),
        "{v}"
    );
    let v = anon
        .api(&format!(
            "action=query&pageids={}|{}|987654321",
            ids[0], ids[2]
        ))
        .await;
    let by_id = v["query"]["pages"].as_array().expect("pages").clone();
    assert_eq!(by_id.len(), 3, "{v}");
    for id in [ids[2], 987_654_321] {
        assert!(
            by_id.contains(&json!({"pageid": id, "missing": true})),
            "{id}: {v}"
        );
    }
    let get = async |c: &mut Client, query: &str| {
        let r = c
            .send("GET", &format!("/w/api.php?{query}"), None, None, &[])
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r
    };
    let r = get(
        &mut anon,
        "action=query&titles=Project:Listed&format=json&formatversion=1",
    )
    .await;
    let entry = &r.body["query"]["pages"][ids[0].to_string()];
    assert_eq!(entry["pageid"], ids[0], "{}", r.body);

    // No page set, no pages. What `meta=siteinfo` says alone is the wiki's settings, which
    // clients keep; with a page set it is about the page, whose purge must reach it.
    for none in ["action=query", "action=query&titles=&meta=userinfo"] {
        let v = anon.api(none).await;
        assert!(v["query"].get("pages").is_none(), "{none}: {v}");
    }
    let settings = "action=query&meta=siteinfo&format=json&formatversion=2";
    let tag = format!("page:{}", ids[0]);
    let header = |r: &Reply, name: &str| {
        r.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let alone = get(&mut anon, settings).await;
    assert!(!header(&alone, "cache-tag").contains("page:"));
    assert!(
        !header(&alone, "cache-control").contains("max-age=0"),
        "{:?}",
        alone.headers
    );
    for about in ["action=query&format=json", settings] {
        let r = get(&mut anon, &format!("{about}&titles=Project:Listed")).await;
        assert!(
            header(&r, "cache-tag").split(", ").any(|t| t == tag),
            "{about}: {:?}",
            r.headers
        );
        assert!(
            header(&r, "cache-control").contains("max-age=0"),
            "{about}: {:?}",
            r.headers
        );
    }
}
