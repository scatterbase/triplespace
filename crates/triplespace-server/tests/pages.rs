//! Document pages end to end (0008 §9.3): Librarybase's wikitext pages, adopted with their history from
//! its own export (`docs/samples/librarybase/dump/librarybase-wikitext.xml.gz`, 39 pages, 147 revisions),
//! projected, and served through the Action API. Needs `TRIPLESPACE_TEST_DATABASE_URL`;
//! vacuous without it.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tokio_postgres::{Config, NoTls};
use tower::ServiceExt as _;
use triplespace_accounts::Secret;
use triplespace_api_action::{App, Config as ServerConfig, Mode, router_with};
use triplespace_cli::{adopt, instance};

const DB: &str = "tspages_test";
const TENANT: &str = "librarybase";
const HOST: &str = "librarybase.org";

fn admin_config() -> Option<Config> {
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").ok()?;
    Some(url.parse().expect("TRIPLESPACE_TEST_DATABASE_URL parses"))
}

async fn fresh_database(name: &str) -> String {
    // This run's own database, so that two runs on one server do not drop each other's.
    let name = &triplespace_db::scratch::name(name);
    let admin = admin_config().expect("checked by the caller");
    let (client, connection) = admin.connect(NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let _ = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await;
    client
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create database");
    triplespace_db::scratch::drop_at_thread_end(name);
    let url = std::env::var("TRIPLESPACE_TEST_DATABASE_URL").unwrap();
    url.rsplit_once('/')
        .map(|(head, _)| format!("{head}/{name}"))
        .unwrap()
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/samples/librarybase/dump/librarybase-wikitext.xml.gz")
}

async fn setup(name: &str) -> Option<(String, PathBuf)> {
    admin_config()?;
    let database = fresh_database(name).await;
    let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: Some(format!("https://{HOST}/")),
        owner: Some(1),
        owner_name: "Librarybase".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.clone(),
        tenant: TENANT.into(),
        dump: fixture(),
        source: format!("https://{HOST}/"),
        version: Some("LibrarybaseWikitext-20261010030044".into()),
        frozen: true,
        current_only: false,
        counters: Some("item=0,property=0".into()),
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 50,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await
    .expect("adopt");
    Some((database, key_file))
}

async fn query(database: &str, sql: &str) -> Vec<tokio_postgres::Row> {
    let client = triplespace_cli::common::connect(database).await.unwrap();
    client.query(sql, &[]).await.unwrap()
}

/// Harej's talk page, a welcome he posted to himself on 2025-08-31: one archived thread
/// whose single post is his, dated from its signature, with its DiscussionTools name; and
/// the thread's `create` names the page it was imported from, so a second adoption
/// does not write it again (checked where the test adopts twice).
async fn talk_pages_became_threads(database: &str) {
    let threads = query(
        database,
        "SELECT t.subject, t.status, t.post_count, t.target_kind, t.target_id, p.title
         FROM view.thread t JOIN view.page p ON p.tenant = t.tenant AND p.page_id = t.page_id
         WHERE t.tenant = 'librarybase'",
    )
    .await;
    assert_eq!(threads.len(), 1);
    let t = &threads[0];
    assert_eq!(t.get::<_, String>(0), "Welcome to Librarybase!");
    assert_eq!(t.get::<_, String>(1), "archived");
    assert_eq!(t.get::<_, i32>(2), 1);
    assert_eq!(t.get::<_, i16>(3), 2, "an actor target: a user talk page");
    assert!(t.get::<_, String>(4).ends_with(":3"), "Harej is user 3");
    assert_eq!(t.get::<_, String>(5), "2025-08-31/Welcome to Librarybase!");
    let posts = query(
        database,
        // Rendered in UTC here: `original::text` follows the session's time zone, which is
        // the machine's on a default Postgres.app or Homebrew server.
        "SELECT actor, dt_name, to_char(original AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI')
         FROM view.post WHERE tenant = 'librarybase'",
    )
    .await;
    assert_eq!(posts.len(), 1);
    assert!(posts[0].get::<_, String>(0).ends_with(":3"));
    assert_eq!(posts[0].get::<_, String>(1), "c-Harej-20250831155600");
    assert_eq!(posts[0].get::<_, String>(2), "2025-08-31 15:56");
}

/// Adopting the same dump again writes no revision and converts no talk page twice.
async fn adopting_again_changes_nothing(database: &str) {
    // Adopting again changes nothing.
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.to_string(),
        tenant: TENANT.into(),
        dump: fixture(),
        source: format!("https://{HOST}/"),
        version: Some("LibrarybaseWikitext-20261010030044".into()),
        frozen: true,
        current_only: false,
        counters: Some("item=0,property=0".into()),
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 50,
        skip_talk: false,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await
    .expect("adopt again");
    let again = query(
        database,
        "SELECT count(*)::bigint FROM view.activity WHERE tenant = 'librarybase' AND target_kind = 2",
    )
    .await;
    assert_eq!(
        again[0].get::<_, i64>(0),
        141,
        "140 page revisions and the thread's create"
    );
    let threads = query(
        database,
        "SELECT count(*)::bigint FROM view.thread WHERE tenant = 'librarybase'",
    )
    .await;
    assert_eq!(
        threads[0].get::<_, i64>(0),
        1,
        "the talk page is converted once"
    );
}

#[tokio::test]
async fn librarybase_pages_are_adopted_with_their_history() {
    let Some((database, key_file)) = setup(DB).await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };

    // 27 Project, 4 User and 2 Template pages. Of the 6 User talk pages, one converts to
    // a thread (0090 §10): two are redirects and three belong to users the dump never
    // names as accounts, so they have no home here.
    let by_ns = query(
        &database,
        "SELECT ns, count(*)::bigint FROM view.page WHERE tenant = 'librarybase' GROUP BY ns ORDER BY ns",
    )
    .await;
    let by_ns: Vec<(i32, i64)> = by_ns.iter().map(|r| (r.get(0), r.get(1))).collect();
    // The thread's home mints its talk page (ns 3) as a page too (14 §1.5).
    assert_eq!(by_ns, [(2, 4), (3, 1), (4, 27), (10, 2), (214, 1)]);
    talk_pages_became_threads(&database).await;

    // Pages keep their source page IDs, and their latest revision the source's ID.
    let home = query(
        &database,
        "SELECT page_id, latest_revid, revisions, is_redirect, len FROM view.page
         WHERE tenant = 'librarybase' AND ns = 4 AND title = 'Home'",
    )
    .await;
    assert_eq!(home[0].get::<_, i64>(0), 489);
    assert_eq!(home[0].get::<_, i32>(2), 18);
    assert!(!home[0].get::<_, bool>(3));

    // Every revision of an adopted page has its text, under its source revision ID.
    let revisions = query(
        &database,
        "SELECT count(*)::bigint FROM view.entity_revision r JOIN view.page p
           ON p.tenant = r.tenant AND r.entity_id = p.page_id::text
         WHERE p.tenant = 'librarybase'",
    )
    .await;
    assert_eq!(revisions[0].get::<_, i64>(0), 140);

    // Redirects resolve to their targets.
    let redirects = query(
        &database,
        "SELECT p.title, r.target_ns, r.target_title, r.target_page_id FROM view.redirect r
         JOIN view.page p ON p.tenant = r.tenant AND p.page_id = r.page_id
         WHERE r.tenant = 'librarybase' ORDER BY p.title",
    )
    .await;
    let notability = redirects
        .iter()
        .find(|r| r.get::<_, String>(0) == "Notability")
        .expect("Project:Notability is a redirect");
    assert_eq!(notability.get::<_, Option<i32>>(1), Some(4));
    assert_eq!(notability.get::<_, String>(2), "Scope");
    assert_eq!(notability.get::<_, Option<i64>>(3), Some(10));

    // Links are indexed from the text: Project:Home links to Project:Principles and
    // to Item:Q2.
    let links = query(
        &database,
        "SELECT target_kind, target_id FROM view.page_link WHERE tenant = 'librarybase' AND from_page = 489
         ORDER BY target_kind, target_id",
    )
    .await;
    let links: Vec<(i16, String)> = links.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert!(links.contains(&(6, "4:Principles".into())), "{links:?}");
    assert!(links.contains(&(1, "Q2".into())), "{links:?}");

    // History is activity: one edit row per revision, at the source's time, by the
    // source's author.
    let history = query(
        &database,
        "SELECT revid, time, actor_key, new, bot FROM view.activity
         WHERE tenant = 'librarybase' AND target_kind = 2 AND target_id = '489' ORDER BY revid",
    )
    .await;
    assert_eq!(history.len(), 18);
    assert!(history[0].get::<_, Option<bool>>(3).unwrap_or(false));
    assert_eq!(history[0].get::<_, Option<bool>>(4), Some(true));
    assert!(
        history[0]
            .get::<_, Option<String>>(2)
            .is_some_and(|a| a.ends_with(":3")),
        "the source's user 3, Harej"
    );

    adopting_again_changes_nothing(&database).await;
    api(&database, &key_file).await;
}

/// A client with one cookie.
struct Client {
    router: Router,
    cookie: Option<String>,
}

impl Client {
    async fn call(&mut self, method: &str, query: &str, form: Option<&str>) -> Value {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/w/api.php?{query}&format=json&formatversion=2"))
            .header(header::HOST, HOST);
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match form {
            Some(f) => req
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(f.to_string()))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        if let Some(sc) = response.headers().get(header::SET_COOKIE) {
            let value = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
                .unwrap_or_default()
                .to_string();
            self.cookie = (!value.is_empty()).then_some(value);
        }
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    async fn get(&mut self, query: &str) -> Value {
        self.call("GET", query, None).await
    }

    async fn post(&mut self, query: &str, form: &str) -> Value {
        self.call("POST", query, Some(form)).await
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// The Action API and REST routes over the database.
async fn router(database: &str, key_file: &std::path::Path) -> Router {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let signing = triplespace_cli::common::signing_key(key_file).unwrap();
    let app = App::new(
        triplespace_db::scratch::pools(database, 4),
        Secret::derive(&signing.to_bytes()),
        ServerConfig {
            mode: Mode::Production,
            trusted_proxies: vec![],
            dev_tenant: None,
            farm,
            auth_base: None,
            generator: "Triplespace test".into(),
            version: None,
        },
    )
    .unwrap();
    router_with(app, triplespace_api_rest::routes())
}

#[allow(clippy::too_many_lines)]
async fn api(database: &str, key_file: &std::path::Path) {
    let api = router(database, key_file).await;
    let site =
        api.clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(api.clone()),
            )));
    let mut c = Client {
        router: api,
        cookie: None,
    };

    // The Template namespace is listed: templates are part of wikitext (0042 A19).
    let si = c.get("action=query&meta=siteinfo&siprop=namespaces").await;
    assert!(si["query"]["namespaces"]["10"].is_object(), "{si}");
    let project = si["query"]["namespaces"]["4"]["name"]
        .as_str()
        .unwrap()
        .to_string();

    // Project:Home renders with its footer expanded and its links resolved.
    let home = c.get("action=parse&page=Project:Home").await;
    let p = &home["parse"];
    assert_eq!(p["pageid"], 489, "{home}");
    // 03 §10.1: a response about a page carries the page's `Cache-Tag`, `page:{page ID}`,
    // which is the tag a purge of the page names (03 §9.6).
    let tagged = c
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/w/api.php?action=parse&page=Project:Home&format=json")
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        tagged.headers()["cache-tag"],
        "page:489, tenant:librarybase",
        "{:?}",
        tagged.headers()
    );
    let html = p["text"].as_str().unwrap();
    assert!(html.contains("Cool Wikibase Network"), "{html}");
    let principles = format!("{project}:Principles");
    assert!(
        p["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["title"] == principles.as_str() && l["exists"] == true),
        "{p}"
    );
    assert!(
        p["templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["title"] == "Template:Cwbn" && t["exists"] == true),
        "{p}"
    );

    // A revision's content is its stored text.
    let revs = c
        .get(
            "action=query&prop=revisions&titles=Project:Scope&rvprop=ids|content|size&rvslots=main",
        )
        .await;
    let page = &revs["query"]["pages"][0];
    assert_eq!(page["pageid"], 10, "{revs}");
    let content = page["revisions"][0]["slots"]["main"]["content"]
        .as_str()
        .unwrap();
    assert!(content.starts_with("Entities are eligible"), "{content}");
    assert_eq!(
        page["revisions"][0]["slots"]["main"]["contentmodel"],
        "wikitext"
    );
    assert_eq!(
        revs["query"]["normalized"][0]["to"],
        format!("{project}:Scope")
    );

    // A redirect is followed, and prop=info says what the page is.
    let info = c
        .get("action=query&prop=info&titles=Project:Notability&redirects=1")
        .await;
    assert_eq!(
        info["query"]["redirects"][0]["to"],
        format!("{project}:Scope"),
        "{info}"
    );
    assert_eq!(info["query"]["pages"][0]["pageid"], 10);
    assert_eq!(info["query"]["pages"][0]["contentmodel"], "wikitext");

    // prop=templates: what a page transcludes, beside prop=info's fields.
    let tl = c
        .get("action=query&prop=info|templates&titles=Project:Home|Project:Scope")
        .await;
    let pages = tl["query"]["pages"].as_array().unwrap();
    let home = pages.iter().find(|p| p["pageid"] == 489).unwrap();
    assert_eq!(home["templates"][0]["title"], "Template:Cwbn", "{tl}");
    assert_eq!(home["contentmodel"], "wikitext");
    let scope = pages.iter().find(|p| p["pageid"] == 10).unwrap();
    assert!(scope.get("templates").is_none(), "{tl}");

    // allpages lists Project pages in title order, with continuation.
    let all = c
        .get("action=query&list=allpages&apnamespace=4&aplimit=5")
        .await;
    assert_eq!(
        all["query"]["allpages"].as_array().unwrap().len(),
        5,
        "{all}"
    );
    assert_eq!(
        all["query"]["allpages"][0]["title"],
        format!("{project}:About")
    );
    let next = all["continue"]["apcontinue"].as_str().unwrap().to_string();
    let rest = c
        .get(&format!(
            "action=query&list=allpages&apnamespace=4&aplimit=max&apcontinue={}",
            enc(&next)
        ))
        .await;
    assert_eq!(
        rest["query"]["allpages"].as_array().unwrap().len(),
        22,
        "{rest}"
    );

    // As a generator (compat §5.4): the same pages become the page set, with `prop=info`
    // fields, and the continuation comes back as `gapcontinue`.
    let generated = c
        .get("action=query&generator=allpages&gapnamespace=4&gaplimit=5&prop=info")
        .await;
    let pages = generated["query"]["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 5, "{generated}");
    assert!(
        pages
            .iter()
            .any(|p| p["title"] == format!("{project}:About")),
        "{generated}"
    );
    assert!(
        pages.iter().all(|p| p["contentmodel"].is_string()),
        "{generated}"
    );
    assert_eq!(generated["continue"]["gapcontinue"], next, "{generated}");
    assert!(generated["query"].get("allpages").is_none(), "{generated}");
    // A generator not served is warned about and ignored, the rest of the query answered:
    // Pywikibot's `Page.save` sends `generator=templates` and must still save.
    let ignored = c
        .get(&format!(
            "action=query&generator=templates&prop=info&titles={}",
            enc(&format!("{project}:About"))
        ))
        .await;
    assert!(ignored.get("error").is_none(), "{ignored}");
    assert!(
        ignored["warnings"].to_string().contains("generator"),
        "{ignored}"
    );
    assert_eq!(
        ignored["query"]["pages"][0]["title"],
        format!("{project}:About"),
        "{ignored}"
    );

    // prefixsearch finds pages by a case-insensitive title prefix (0010 §3; 0052 §6): in
    // the main namespace by default, in every page namespace for `*`, and in the
    // namespace the text names, with continuation; the exact title leads.
    let none = c.get("action=query&list=prefixsearch&pssearch=abo").await;
    assert_eq!(
        none["query"]["prefixsearch"],
        serde_json::json!([]),
        "{none}"
    );
    let about = c
        .get("action=query&list=prefixsearch&pssearch=abo&psnamespace=*")
        .await;
    assert_eq!(
        about["query"]["prefixsearch"][0]["title"],
        format!("{project}:About"),
        "{about}"
    );
    assert_eq!(about["query"]["prefixsearch"][0]["ns"], 4);
    let named = c
        .get("action=query&list=prefixsearch&pssearch=project%3Aanalytics&pslimit=2")
        .await;
    let found = named["query"]["prefixsearch"].as_array().unwrap();
    assert_eq!(found.len(), 2, "{named}");
    assert_eq!(found[0]["title"], format!("{project}:Analytics"));
    assert_eq!(named["continue"]["psoffset"], 2, "{named}");
    let more = c
        .get("action=query&list=prefixsearch&pssearch=project%3Aanalytics&pslimit=2&psoffset=2")
        .await;
    assert_ne!(
        more["query"]["prefixsearch"][0]["title"], found[0]["title"],
        "{more}"
    );
    let entity_ns = c
        .get("action=query&list=prefixsearch&pssearch=Item%3AQ&psnamespace=*")
        .await;
    assert_eq!(
        entity_ns["query"]["prefixsearch"],
        serde_json::json!([]),
        "{entity_ns}"
    );

    // search finds pages by the words of their text and title (0014 §8; 03 §11.6),
    // whatever their case, every word asked for; a title that begins with the text
    // leads; the snippet marks the words.
    let words = c
        .get("action=query&list=search&srsearch=wikiapiary%20CRAWLERS&srnamespace=*")
        .await;
    let found = words["query"]["search"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{words}");
    assert_eq!(
        found[0]["title"],
        format!("{project}:Analytics/EveryMediaWiki"),
        "{words}"
    );
    assert_eq!(found[0]["ns"], 4, "{words}");
    let snippet = found[0]["snippet"].as_str().unwrap();
    assert!(
        snippet.contains("<span class=\"searchmatch\">WikiApiary</span>"),
        "{words}"
    );
    assert!(found[0]["size"].as_u64().unwrap() > 0, "{words}");
    assert!(found[0]["wordcount"].as_u64().unwrap() > 0, "{words}");
    assert!(
        found[0]["timestamp"].as_str().unwrap().ends_with('Z'),
        "{words}"
    );
    assert_eq!(words["query"]["searchinfo"]["totalhits"], 1, "{words}");
    // The main namespace alone by default; a namespace prefix picks its namespace.
    let main = c.get("action=query&list=search&srsearch=wikiapiary").await;
    assert_eq!(main["query"]["search"], serde_json::json!([]), "{main}");
    let prefixed = c
        .get("action=query&list=search&srsearch=project%3Awikiapiary&srlimit=1")
        .await;
    assert_eq!(
        prefixed["query"]["search"].as_array().unwrap().len(),
        1,
        "{prefixed}"
    );
    // A title that begins with the text leads the pages that only mention it, with
    // continuation; a redirect is not listed.
    let titled = c
        .get("action=query&list=search&srsearch=analytics&srnamespace=4&srlimit=1")
        .await;
    assert_eq!(
        titled["query"]["search"][0]["title"],
        format!("{project}:Analytics"),
        "{titled}"
    );
    assert_eq!(titled["continue"]["sroffset"], 1, "{titled}");
    assert!(
        titled["query"]["searchinfo"]["totalhits"].as_u64().unwrap() > 1,
        "{titled}"
    );
    let about = c
        .get("action=query&list=search&srsearch=about&srnamespace=4&srwhat=title")
        .await;
    assert!(
        about["query"]["search"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["title"] != format!("{project}:About")),
        "{about}"
    );
    // Every page with text has its words indexed.
    let unindexed = query(
        database,
        "SELECT count(*) FROM view.page p
         WHERE p.latest_revid IS NOT NULL AND p.len > 0 AND NOT EXISTS (
           SELECT 1 FROM view.page_text x WHERE x.tenant = p.tenant AND x.page_id = p.page_id)",
    )
    .await;
    assert_eq!(unindexed[0].get::<_, i64>(0), 0);

    // The suggest route offers pages by title, and the exact title of one as a Go to
    // (19 §2.1), however cased.
    let suggest = |q: &str| {
        let req = Request::builder()
            .uri(format!("/w/rest.php/triplespace/v0/suggest?q={q}"))
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let router = c.router.clone();
        async move {
            let response = router.oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        }
    };
    let offered = suggest("project%3Aanalyt").await;
    assert_eq!(offered["groups"][0]["kind"], "page", "{offered}");
    assert_eq!(
        offered["groups"][0]["hits"][0]["title"],
        format!("{project}:Analytics"),
        "{offered}"
    );
    assert!(offered.get("goto").is_none(), "{offered}");
    let named_page = suggest("project%3Aanalytics").await;
    assert_eq!(named_page["goto"]["kind"], "page", "{named_page}");
    assert_eq!(
        named_page["goto"]["title"],
        format!("{project}:Analytics"),
        "{named_page}"
    );

    // backlinks lists the pages whose text links to a title (0008 §10): Project:Home
    // links to Project:Principles, by title, and to Item:Q2, by the item's ID.
    for target in ["Project:Principles", "Item:Q2"] {
        let bl = c
            .get(&format!(
                "action=query&list=backlinks&bltitle={}&bllimit=max",
                enc(target)
            ))
            .await;
        let ids: Vec<i64> = bl["query"]["backlinks"]
            .as_array()
            .unwrap_or_else(|| panic!("{bl}"))
            .iter()
            .filter_map(|p| p["pageid"].as_i64())
            .collect();
        assert!(ids.contains(&489), "{target}: {bl}");
    }
    let one = c
        .get("action=query&list=backlinks&bltitle=Project:Principles&bllimit=1")
        .await;
    if let Some(next) = one["continue"]["blcontinue"].as_str() {
        let more = c
            .get(&format!(
                "action=query&list=backlinks&bltitle=Project:Principles&bllimit=max&blcontinue={}",
                enc(next)
            ))
            .await;
        assert_ne!(
            more["query"]["backlinks"][0]["pageid"], one["query"]["backlinks"][0]["pageid"],
            "{more}"
        );
    }

    // The owner logs in and edits.
    let t = c.get("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = c
        .post(
            "action=clientlogin",
            &format!(
                "username=Librarybase&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(&login)
            ),
        )
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let csrf = c.get("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();

    let created = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Sandbox&text={}&summary=hello&token={}",
                enc("Hello ~~~~"),
                enc(&csrf)
            ),
        )
        .await;
    let e = &created["edit"];
    assert_eq!(e["result"], "Success", "{created}");
    assert_eq!(e["new"], true);
    let first = e["newrevid"].as_u64().unwrap();
    let sandbox = c
        .get("action=parse&page=Project:Sandbox&prop=text|wikitext")
        .await;
    let wikitext = sandbox["parse"]["wikitext"].as_str().unwrap();
    assert!(
        wikitext.starts_with("Hello [[User:Librarybase|Librarybase]]"),
        "{wikitext}"
    );
    assert!(!wikitext.contains("~~~~"));

    // 0038 §13 (A19): `list=categorymembers` pages through a category by sort key, and
    // `cmcontinue` resumes after the last member listed, so a client that follows it ends.
    for (title, text) in [
        ("Project:CatA", "[[Category:Kumquats|b]]"),
        ("Project:CatB", "[[Category:Kumquats|a]]"),
        ("Project:CatC", "[[Category:Kumquats|c]]"),
        ("Category:Subkumquats", "[[Category:Kumquats|d]]"),
    ] {
        let made = c
            .post(
                "action=edit",
                &format!("title={title}&text={}&token={}", enc(text), enc(&csrf)),
            )
            .await;
        assert_eq!(made["edit"]["result"], "Success", "{made}");
    }
    let members = "action=query&list=categorymembers&cmtitle=Category:Kumquats";
    let titles_of = |v: &Value| -> Vec<String> {
        v["query"]["categorymembers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["title"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    let one = c.get(&format!("{members}&cmlimit=2")).await;
    assert_eq!(
        titles_of(&one),
        [format!("{project}:CatB"), format!("{project}:CatA")],
        "{one}"
    );
    assert!(
        one["query"]["categorymembers"][0]["pageid"].is_u64(),
        "{one}"
    );
    let mut token = one["continue"]["cmcontinue"].as_str().unwrap().to_string();
    assert!(!token.is_empty(), "{one}");
    let mut all = titles_of(&one);
    for _ in 0..4 {
        let next = c
            .get(&format!("{members}&cmlimit=2&cmcontinue={}", enc(&token)))
            .await;
        all.extend(titles_of(&next));
        let Some(t) = next["continue"]["cmcontinue"].as_str() else {
            token.clear();
            break;
        };
        token = t.to_string();
    }
    assert!(token.is_empty(), "the continuation ends");
    assert_eq!(
        all,
        [
            format!("{project}:CatB"),
            format!("{project}:CatA"),
            format!("{project}:CatC"),
            "Category:Subkumquats".to_string(),
        ],
        "every member once, by sort key"
    );
    let whole = c.get(&format!("{members}&cmlimit=4")).await;
    assert!(whole.get("continue").is_none(), "nothing follows: {whole}");
    let bad = c.get(&format!("{members}&cmcontinue=nonsense")).await;
    assert_eq!(bad["error"]["code"], "badcontinue", "{bad}");
    // The category is a title in the Category namespace, by MediaWiki's rule.
    for not_a_category in ["Kumquats", "Project:CatA"] {
        let refused = c
            .get(&format!(
                "action=query&list=categorymembers&cmtitle={not_a_category}"
            ))
            .await;
        assert_eq!(refused["error"]["code"], "invalidcategory", "{refused}");
    }
    let spelled = c
        .get("action=query&list=categorymembers&cmtitle=category:kumquats&cmlimit=max")
        .await;
    assert_eq!(titles_of(&spelled).len(), 4, "{spelled}");
    let none = c
        .get("action=query&list=categorymembers&cmtitle=Category:No_such_kumquats")
        .await;
    assert_eq!(
        none["query"]["categorymembers"],
        serde_json::json!([]),
        "{none}"
    );
    // `cmtype` and `cmnamespace` narrow the members; `cmprop` chooses what a row says.
    let subcats = c
        .get(&format!("{members}&cmtype=subcat&cmprop=title|type"))
        .await;
    assert_eq!(
        subcats["query"]["categorymembers"],
        serde_json::json!([{"ns": 14, "title": "Category:Subkumquats", "type": "subcat"}]),
        "{subcats}"
    );
    let pages = c.get(&format!("{members}&cmtype=page|file")).await;
    assert_eq!(titles_of(&pages).len(), 3, "{pages}");
    let in_ns = c.get(&format!("{members}&cmnamespace=14|0")).await;
    assert_eq!(titles_of(&in_ns), ["Category:Subkumquats"], "{in_ns}");
    let ids = c.get(&format!("{members}&cmprop=ids&cmlimit=1")).await;
    let row = &ids["query"]["categorymembers"][0];
    assert!(
        row["pageid"].is_u64() && row.get("title").is_none(),
        "{ids}"
    );
    let wrong = c.get(&format!("{members}&cmtype=article")).await;
    assert_eq!(wrong["error"]["code"], "badvalue", "{wrong}");
    // The generator pages the same way, whatever `gcmprop` says.
    let generated = "action=query&generator=categorymembers&gcmtitle=Category:Kumquats&gcmlimit=3&gcmprop=ids&prop=info";
    let first_three = c.get(generated).await;
    assert_eq!(
        first_three["query"]["pages"].as_array().map(Vec::len),
        Some(3),
        "{first_three}"
    );
    let token = first_three["continue"]["gcmcontinue"].as_str().unwrap();
    let rest = c
        .get(&format!("{generated}&gcmcontinue={}", enc(token)))
        .await;
    assert_eq!(
        rest["query"]["pages"][0]["title"], "Category:Subkumquats",
        "{rest}"
    );
    assert!(rest.get("continue").is_none(), "{rest}");

    // A second edit without a base edits the latest; one from the first revision conflicts.
    let second = c
        .post(
            "action=edit",
            &format!("title=Project:Sandbox&text=Two&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(second["edit"]["result"], "Success", "{second}");
    assert_eq!(second["edit"]["oldrevid"], first);
    let stale = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Sandbox&text=Three&baserevid={first}&token={}",
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(stale["error"]["code"], "editconflict", "{stale}");
    let same = c
        .post(
            "action=edit",
            &format!("title=Project:Sandbox&text=Two&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(same["edit"]["nochange"], true, "{same}");
    // 18 §1.5 (0012 A90): an action that changes nothing warns.
    assert!(
        same["warnings"]["edit"]
            .to_string()
            .contains("The page already has this text. Nothing was written."),
        "{same}"
    );
    // The Interface namespace (0095 §1): MediaWiki's number and canonical name, shown as
    // Interface; `MediaWiki:` titles reach it. Its pages override messages and name IDs,
    // which siteinfo reports (§5).
    let ns = c.get("action=query&meta=siteinfo&siprop=namespaces").await;
    assert_eq!(ns["query"]["namespaces"]["8"]["name"], "Interface", "{ns}");
    assert_eq!(ns["query"]["namespaces"]["8"]["canonical"], "MediaWiki");
    assert_eq!(ns["query"]["namespaces"]["9"]["name"], "Interface talk");
    for (title, text) in [
        ("MediaWiki:Ts-new", "Create"),
        ("Interface:Ts-new/de", "Anlegen"),
        ("Interface:Name/instance:far", "Far Farm"),
    ] {
        let e = c
            .post(
                "action=edit",
                &format!(
                    "title={}&text={}&token={}",
                    enc(title),
                    enc(text),
                    enc(&csrf)
                ),
            )
            .await;
        assert_eq!(e["edit"]["result"], "Success", "{e}");
    }
    let info = c
        .get("action=query&prop=info&titles=MediaWiki:Ts-new")
        .await;
    let page = &info["query"]["pages"][0];
    assert_eq!(page["title"], "Interface:Ts-new", "{info}");
    assert_eq!(page["contentmodel"], "text");
    let si = c.get("action=query&meta=siteinfo&siprop=triplespace").await;
    let messages = &si["query"]["triplespace"]["interface"]["messages"];
    assert_eq!(messages["ts-new"][""], "Create", "{si}");
    assert_eq!(messages["ts-new"]["de"], "Anlegen");
    assert_eq!(messages["name/instance:far"][""], "Far Farm");
    // `{{int:}}` reads the wiki's overrides; `meta=allmessages` lists them over the
    // shipped messages (0095 §2, §8).
    let e = c
        .post(
            "action=edit",
            &format!(
                "title=Interface:Greeting&text={}&token={}",
                enc("Hello, $1!"),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(e["edit"]["result"], "Success", "{e}");
    let parsed = c
        .post(
            "action=parse",
            &format!(
                "contentmodel=wikitext&prop=text&title=Project:Sandbox&text={}",
                enc("{{int:greeting|Bob}} and {{int:no-such-message}}")
            ),
        )
        .await;
    let html = parsed["parse"]["text"].as_str().unwrap_or_default();
    assert!(html.contains("Hello, Bob!"), "{parsed}");
    let all = c
        .get("action=query&meta=allmessages&ammessages=ts-new|greeting|ts-login|no-such-message")
        .await;
    let all = all["query"]["allmessages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(all[0]["content"], "Create", "{all:?}");
    assert_eq!(all[0]["customised"], true);
    assert_eq!(all[1]["content"], "Hello, $1!");
    assert_eq!(all[2]["content"], "Log in");
    assert!(all[2].get("customised").is_none());
    assert_eq!(all[3]["missing"], true);
    // `amprop=default`: the shipped text beside the override, as Special:AllMessages
    // shows them; `defaultmissing` for a message only the wiki has.
    let with_default = c
        .get("action=query&meta=allmessages&ammessages=ts-new|greeting&amprop=default")
        .await;
    let rows = &with_default["query"]["allmessages"];
    assert_eq!(rows[0]["content"], "Create", "{with_default}");
    assert!(
        rows[0]["default"]
            .as_str()
            .is_some_and(|d| !d.is_empty() && d != "Create"),
        "{with_default}"
    );
    assert_eq!(rows[1]["defaultmissing"], true, "{with_default}");
    // A namespace alias the tenant gives (0008 A37; 10 §3.5): siteinfo lists it, and a
    // link through it renders and is recorded as a Project link.
    namespace_record(
        database,
        4,
        &serde_json::json!({"kind": "namespace", "id": 4, "canonical": "Project", "aliases": ["LB"]}),
    )
    .await;
    let aliases = c
        .get("action=query&meta=siteinfo&siprop=namespacealiases")
        .await;
    assert!(
        aliases["query"]["namespacealiases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == 4 && a["alias"] == "LB"),
        "{aliases}"
    );
    let through = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Aliased&text={}&createonly=1&token={}",
                enc("[[LB:Home]] and [[Librarybase talk:Home]]"),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(through["edit"]["result"], "Success", "{through}");
    let parsed = c.get("action=parse&page=Project:Aliased&prop=links").await;
    let links = parsed["parse"]["links"].as_array().unwrap();
    assert!(
        links.iter().any(|l| l["ns"] == 4 && l["exists"] == true),
        "{parsed}"
    );
    assert!(links.iter().any(|l| l["ns"] == 5), "{parsed}");
    let (db, conn) = tokio_postgres::connect(database, NoTls).await.unwrap();
    tokio::spawn(conn);
    let rows = db
        .query(
            "SELECT l.target_id FROM view.page_link l JOIN view.page p
               ON p.tenant = l.tenant AND p.page_id = l.from_page
             WHERE l.tenant = $1 AND p.ns = 4 AND p.title = 'Aliased' ORDER BY 1",
            &[&TENANT],
        )
        .await
        .unwrap();
    let targets: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    assert_eq!(targets, ["4:Home", "5:Home"]);

    // A namespace of the wiki's own (10 §1.3 rule 4; 0008 A54): a record numbered 3000
    // adds `Recipe` and `Recipe talk`. Pages are made in it, links through its alias are
    // recorded as links into it, and siteinfo and `list=allpages` list it.
    namespace_record(
        database,
        3000,
        &serde_json::json!({"kind": "namespace", "id": 3000, "canonical": "Recipe",
                            "namespace_kind": "pages", "aliases": ["R"]}),
    )
    .await;
    let soup = c
        .post(
            "action=edit",
            &format!(
                "title=Recipe:Soup&text={}&createonly=1&token={}",
                enc("Hot."),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(soup["edit"]["result"], "Success", "{soup}");
    let info = c.get("action=query&titles=Recipe:Soup&prop=info").await;
    assert_eq!(info["query"]["pages"][0]["ns"], 3000, "{info}");
    let linking = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Menu&text={}&createonly=1&token={}",
                enc("[[R:Soup]] and [[Recipe talk:Soup]]"),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(linking["edit"]["result"], "Success", "{linking}");
    let parsed = c.get("action=parse&page=Project:Menu&prop=links").await;
    let links = parsed["parse"]["links"].as_array().unwrap();
    assert!(
        links.iter().any(|l| l["ns"] == 3000 && l["exists"] == true),
        "{parsed}"
    );
    assert!(links.iter().any(|l| l["ns"] == 3001), "{parsed}");
    let site_ns = c
        .get("action=query&meta=siteinfo&siprop=namespaces|triplespace")
        .await;
    assert_eq!(
        site_ns["query"]["namespaces"]["3000"]["name"], "Recipe",
        "{site_ns}"
    );
    assert_eq!(
        site_ns["query"]["namespaces"]["3001"]["defaultcontentmodel"],
        "triplespace-talk"
    );
    assert_eq!(
        site_ns["query"]["triplespace"]["own_namespaces"][0]["id"], 3000,
        "{site_ns}"
    );
    let all = c.get("action=query&list=allpages&apnamespace=3000").await;
    assert_eq!(all["query"]["allpages"][0]["title"], "Recipe:Soup", "{all}");
    let back = c
        .get("action=query&list=backlinks&bltitle=Recipe:Soup")
        .await;
    assert_eq!(back["query"]["backlinks"][0]["ns"], 4, "{back}");
    assert!(
        back["query"]["backlinks"][0]["title"]
            .as_str()
            .is_some_and(|t| t.ends_with(":Menu")),
        "{back}"
    );
    // A record numbered outside rule 4 adds nothing: `Nowhere:X` stays a main-namespace
    // title.
    namespace_record(
        database,
        250,
        &serde_json::json!({"kind": "namespace", "id": 250, "canonical": "Nowhere"}),
    )
    .await;
    let nowhere = c.get("action=query&titles=Nowhere:X&prop=info").await;
    assert_eq!(nowhere["query"]["pages"][0]["ns"], 0, "{nowhere}");

    // `appendtext` on a page whose latest text is not stored, as a withheld or erased text
    // leaves it, is refused as MediaWiki refuses content it cannot load, and the page keeps
    // what it had rather than becoming the fragment.
    let made = c
        .post(
            "action=edit",
            &format!("title=Project:Unstored&text=Original&token={}", enc(&csrf)),
        )
        .await;
    let revid = made["edit"]["newrevid"].as_i64().unwrap();
    db.execute(
        "DELETE FROM view.entity_revision WHERE tenant = $1 AND revid = $2",
        &[&TENANT, &revid],
    )
    .await
    .unwrap();
    for param in ["appendtext", "prependtext"] {
        let refused = c
            .post(
                "action=edit",
                &format!("title=Project:Unstored&{param}=More&token={}", enc(&csrf)),
            )
            .await;
        assert_eq!(
            refused["error"]["code"], "missingcontent-pageid",
            "{param}: {refused}"
        );
    }
    let latest = c
        .get("action=query&prop=revisions&titles=Project:Unstored&rvprop=ids")
        .await;
    assert_eq!(
        latest["query"]["pages"][0]["revisions"][0]["revid"], revid,
        "nothing was saved: {latest}"
    );

    // A base by time: the latest revision's own timestamp, shown to the second, names it
    // and not the revision before it, however far into the second it was made. The
    // revision is made in a second of its own, after the earlier ones.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let own = c
        .post(
            "action=edit",
            &format!("title=Project:Sandbox&text=Two.&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(own["edit"]["result"], "Success", "{own}");
    let latest = c
        .get("action=query&prop=revisions&titles=Project:Sandbox&rvprop=ids|timestamp")
        .await;
    let ts = latest["query"]["pages"][0]["revisions"][0]["timestamp"]
        .as_str()
        .unwrap()
        .to_string();
    let by_time = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Sandbox&text=Two!&basetimestamp={}&token={}",
                enc(&ts),
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(by_time["edit"]["result"], "Success", "{by_time}");
    let back = c
        .post(
            "action=edit",
            &format!("title=Project:Sandbox&text=Two&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(back["edit"]["result"], "Success", "{back}");
    let exists = c
        .post(
            "action=edit",
            &format!(
                "title=Project:Sandbox&text=x&createonly=1&token={}",
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(exists["error"]["code"], "articleexists", "{exists}");
    let entity = c
        .post(
            "action=edit",
            &format!("title=Item:Q1&text=x&token={}", enc(&csrf)),
        )
        .await;
    assert_eq!(entity["error"]["code"], "no-direct-editing", "{entity}");
    // Namespace 0 holds articles (10 §3.3; 0038 A17): a bare title is an article whatever
    // its shape, an entity ID's (`Q1`, whose item's page is `Item:Q1`) or a foreign ID's
    // (`Citing sources` parses as `CITing sources`).
    for title in ["Citing_sources", "Stub", "Q1"] {
        let article = c
            .post(
                "action=edit",
                &format!("title={title}&text=Short.&token={}", enc(&csrf)),
            )
            .await;
        assert_eq!(article["edit"]["result"], "Success", "{title}: {article}");
    }

    let history = c
        .get(
            "action=query&prop=revisions&titles=Project:Sandbox&rvprop=ids|comment|user&rvlimit=10",
        )
        .await;
    let revisions = history["query"]["pages"][0]["revisions"]
        .as_array()
        .unwrap();
    assert_eq!(revisions.len(), 5, "{history}");
    assert_eq!(revisions[4]["comment"], "hello");
    assert_eq!(revisions[0]["user"], "Librarybase");
    // parentid chains the revisions, the first's being 0, also at the end of a short page.
    let ids: Vec<u64> = revisions
        .iter()
        .map(|r| r["revid"].as_u64().unwrap())
        .collect();
    for (i, r) in revisions.iter().enumerate() {
        let parent = ids.get(i + 1).copied().unwrap_or(0);
        assert_eq!(r["parentid"].as_u64(), Some(parent), "{history}");
    }
    let first_page = c
        .get("action=query&prop=revisions&titles=Project:Sandbox&rvprop=ids&rvlimit=2")
        .await;
    assert_eq!(
        first_page["query"]["pages"][0]["revisions"][1]["parentid"].as_u64(),
        Some(ids[2]),
        "{first_page}"
    );

    // action=compare: two revisions, MediaWiki's table rows.
    let (oldest, newest) = (ids[4], ids[0]);
    let cmp = c
        .get(&format!(
            "action=compare&fromrev={oldest}&torev={}&prop=diff|ids|title|user|comment|size|rel",
            ids[3]
        ))
        .await;
    let body = cmp["compare"]["body"]
        .as_str()
        .unwrap_or_else(|| panic!("{cmp}"));
    assert!(body.contains("class=\"diff-lineno\">Line 1:"), "{body}");
    assert!(
        body.contains("diff-deletedline") && body.contains("diff-addedline"),
        "{body}"
    );
    assert_eq!(cmp["compare"]["fromrevid"].as_u64(), Some(oldest));
    assert_eq!(cmp["compare"]["fromtitle"], format!("{project}:Sandbox"));
    assert_eq!(cmp["compare"]["fromcomment"], "hello");
    assert_eq!(cmp["compare"]["touser"], "Librarybase");
    assert_eq!(cmp["compare"]["next"].as_u64(), Some(ids[2]));
    assert!(cmp["compare"].get("prev").is_none(), "the first has none");
    // difftype=inline: the same diff in one column, no table rows.
    let inline = c
        .get(&format!(
            "action=compare&fromrev={oldest}&torev={}&difftype=inline",
            ids[3]
        ))
        .await;
    let ib = inline["compare"]["body"]
        .as_str()
        .unwrap_or_else(|| panic!("{inline}"));
    assert!(ib.contains("mw-diff-inline-"), "{ib}");
    assert!(!ib.contains("<tr"), "{ib}");
    let unified = c
        .get(&format!(
            "action=compare&fromrev={oldest}&torev={}&difftype=unified",
            ids[3]
        ))
        .await;
    assert_eq!(unified["error"]["code"], "badvalue", "{unified}");
    // torelative=prev diffs the previous revision against `from`; the first is a creation.
    let prev = c
        .get(&format!(
            "action=compare&fromrev={}&torelative=prev",
            ids[3]
        ))
        .await;
    assert_eq!(
        prev["compare"]["fromrevid"].as_u64(),
        Some(oldest),
        "{prev}"
    );
    assert_eq!(prev["compare"]["torevid"].as_u64(), Some(ids[3]));
    let created = c
        .get(&format!("action=compare&fromrev={oldest}&torelative=prev"))
        .await;
    assert!(created["compare"].get("fromrevid").is_none(), "{created}");
    assert!(
        created["compare"]["body"]
            .as_str()
            .unwrap()
            .contains("diff-addedline")
    );
    assert!(
        !created["compare"]["body"]
            .as_str()
            .unwrap()
            .contains("diff-deletedline")
    );
    assert!(
        created["warnings"]
            .to_string()
            .contains("no previous revision"),
        "{created}"
    );
    // A title names its latest revision; next of the latest is itself.
    let latest = c
        .get("action=compare&fromtitle=Project:Sandbox&torelative=next")
        .await;
    assert_eq!(
        latest["compare"]["fromrevid"].as_u64(),
        Some(newest),
        "{latest}"
    );
    assert_eq!(latest["compare"]["body"], "");
    assert!(latest["warnings"].to_string().contains("no next revision"));
    // Errors.
    let none = c
        .get("action=compare&fromrev=99999999&torelative=prev")
        .await;
    assert_eq!(none["error"]["code"], "nosuchrevid", "{none}");
    let half = c.get(&format!("action=compare&fromrev={oldest}")).await;
    assert_eq!(half["error"]["code"], "missingparam", "{half}");

    pages_on_the_site(site, &project).await;
}

/// Writes a tenant `namespace` record, as the namespace settings will.
async fn namespace_record(database: &str, id: i32, content: &Value) {
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let (store, pipeline) = triplespace_cli::common::store(database, &farm).unwrap();
    let mut cx = scatter_projection::Backend::begin(&store).await.unwrap();
    let config = scatter_ingest::store::IngestStore::partition(&store, &mut cx, TENANT, "config")
        .await
        .unwrap()
        .expect("the tenant has a config partition");
    let d = triplespace_cli::common::draft(
        scatter_log::registry::PAYLOAD_CONFIG,
        &format!("namespace:{id}"),
        content,
        &format!(
            "{}:7",
            triplespace_cli::common::issuer_at(database, TENANT)
                .await
                .unwrap()
        ),
        None,
        triplespace_cli::common::now(),
    )
    .unwrap();
    scatter_ingest::write::append_projected(
        &store,
        &pipeline,
        &mut cx,
        config,
        d,
        scatter_projection::Budget::NONE,
    )
    .await
    .unwrap();
    scatter_projection::Backend::commit(&store, cx)
        .await
        .unwrap();
}

/// What a browser got.
struct Got {
    status: StatusCode,
    location: String,
    cache_control: String,
    content_type: String,
    disposition: String,
    body: String,
}

impl Got {
    /// The value of the first input of a name.
    fn field(&self, name: &str) -> String {
        let marker = format!("name=\"{name}\" value=\"");
        let at = self
            .body
            .find(&marker)
            .unwrap_or_else(|| panic!("no {name} field in {}", self.body));
        let rest = &self.body[at + marker.len()..];
        rest[..rest.find('"').unwrap()]
            .replace("&#43;", "+")
            .replace("&#92;", "\\")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    }
}

/// A browser on the site: one cookie.
struct Browser {
    router: Router,
    cookie: Option<String>,
}

impl Browser {
    async fn send(&mut self, method: &str, path: &str, form: Option<&[(&str, &str)]>) -> Got {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("https://{HOST}"));
        if let Some(c) = &self.cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        let req = match form {
            Some(pairs) => req
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    pairs
                        .iter()
                        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
                        .collect::<Vec<_>>()
                        .join("&"),
                ))
                .unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let r = self.router.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let header = |h: header::HeaderName| {
            r.headers()
                .get(h)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let location = header(header::LOCATION);
        let cache_control = header(header::CACHE_CONTROL);
        let content_type = header(header::CONTENT_TYPE);
        let disposition = header(header::CONTENT_DISPOSITION);
        for sc in r.headers().get_all(header::SET_COOKIE) {
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("triplespace_session=")
                .and_then(|r| r.split(';').next())
            {
                self.cookie = (!v.is_empty()).then(|| v.to_string());
            }
            // The notice a redirect leaves (0057 §5) rides beside the session.
            if let Some(v) = sc
                .to_str()
                .unwrap()
                .strip_prefix("tsnotice=")
                .and_then(|r| r.split(';').next())
                && let Some(c) = &mut self.cookie
            {
                if let Some(at) = c.find("; tsnotice=") {
                    c.truncate(at);
                }
                if !v.is_empty() {
                    c.push_str("; tsnotice=");
                    c.push_str(v);
                }
            }
        }
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        Got {
            status,
            location,
            cache_control,
            content_type,
            disposition,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&mut self, path: &str) -> Got {
        self.send("GET", path, None).await
    }

    async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Got {
        self.send("POST", path, Some(form)).await
    }
}

/// Reading, editing and the history of document pages through the site (19 §3).
#[allow(clippy::too_many_lines)]
async fn pages_on_the_site(site: Router, project: &str) {
    let mut reader = Browser {
        router: site.clone(),
        cookie: None,
    };
    // The main page is the adopted one, not the generated one, with its tabs.
    let home = reader.get("/wiki/Project:Home").await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    assert!(
        home.cache_control.starts_with("public"),
        "{}",
        home.cache_control
    );
    assert!(home.body.contains("Cool Wikibase Network"), "{}", home.body);
    assert!(!home.body.contains("This page is generated"));
    assert!(home.body.contains("ts-document__content"));
    assert!(
        home.body
            .contains(&format!("href=\"/wiki/{project}:Home?action=history\""))
    );
    assert!(
        home.body
            .contains(&format!("href=\"/wiki/{project}:Home?action=edit\""))
    );
    assert!(
        home.body.contains(&format!("<title>{project}:Home – ")),
        "{}",
        home.body
    );

    // A redirect is followed and said, and can be read itself.
    let scope = reader.get("/wiki/Project:Notability").await;
    assert!(scope.body.contains("(Redirected from"), "{}", scope.body);
    assert!(scope.body.contains("Entities are eligible"));
    assert!(
        scope
            .body
            .contains(&format!("href=\"/wiki/{project}:Notability?redirect=no\""))
    );
    let itself = reader.get("/wiki/Project:Notability?redirect=no").await;
    assert!(!itself.body.contains("(Redirected from"));
    assert!(itself.body.contains("redirect"), "{}", itself.body);

    // `action=render`: the content alone.
    let r = reader.get("/wiki/Project:Home?action=render").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.starts_with("<div class=\"ts-document__content\">"),
        "{}",
        r.body
    );

    // A fragment's links are full URLs, and it is cached as its page (0057 §8).
    assert!(!r.body.contains("href=\"/wiki/"), "{}", r.body);
    let tags_of = |path: &'static str| {
        let site = site.clone();
        async move {
            let req = Request::get(path).header(header::HOST, HOST);
            let r = site
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            r.headers()
                .get("cache-tag")
                .map(|v| v.to_str().unwrap().to_string())
        }
    };
    let tags = tags_of("/wiki/Project:Home?action=render").await;
    assert!(tags.is_some(), "a fragment is tagged");
    assert_eq!(tags, tags_of("/wiki/Project:Home").await);
    // A document page has no regions: one that is named is unknown, as on an entity.
    let r = reader
        .get("/wiki/Project:Home?action=render&region=terms")
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // A component of another build is told to reload; a request that names none is
    // served, as the first was.
    let skewed = site
        .clone()
        .oneshot(
            Request::get("/wiki/Project:Home?action=render")
                .header(header::HOST, HOST)
                .header("x-triplespace-ui-build", "an-older-build")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(skewed.status(), StatusCode::CONFLICT);

    // The history: the adoption's rows, by the page's own editors.
    let history = reader.get("/wiki/Project:Home?action=history").await;
    assert_eq!(history.status, StatusCode::OK, "{}", history.body);
    assert_eq!(
        history.body.matches("class=\"ts-change ").count(),
        18,
        "{}",
        history.body
    );
    assert!(history.body.contains("aria-current=\"page\">History</a>"));

    // Each history row links to its diff (19 §3.8); the diff walks along the history.
    let marker = "href=\"/wiki/Project:Home?diff=";
    let diff_links: Vec<String> = history
        .body
        .match_indices(marker)
        .map(|(i, _)| {
            let rest = &history.body[i + "href=\"".len()..];
            rest[..rest.find('"').unwrap()].to_string()
        })
        .collect();
    assert_eq!(diff_links.len(), 18, "{}", history.body);
    let newest = reader.get(&diff_links[0]).await;
    assert_eq!(newest.status, StatusCode::OK, "{}", newest.body);
    assert!(newest.body.contains("ts-page-diff__table"));
    assert!(
        newest
            .body
            .contains("class=\"ts-page-diff__inline mw-diff-inline\""),
        "the one-column layout too"
    );
    assert!(
        newest.body.contains("Latest revision as of"),
        "{}",
        newest.body
    );
    assert!(newest.body.contains("← Older edit"));
    assert!(!newest.body.contains("Newer edit →"));
    assert!(
        newest.body.contains("diff-addedline") || newest.body.contains("diff-deletedline"),
        "{}",
        newest.body
    );
    assert!(
        newest.body.contains("ts-document__content"),
        "the revision below"
    );
    assert!(
        newest.cache_control.starts_with("public"),
        "{}",
        newest.cache_control
    );
    let first = reader.get(&diff_links[17]).await;
    assert!(first.body.contains("(Page created)"), "{}", first.body);
    assert!(first.body.contains("Newer edit →"));
    assert!(!first.body.contains("diff-deletedline"));
    let only = reader.get(&format!("{}&diffonly=1", diff_links[0])).await;
    assert!(!only.body.contains("ts-document__content"));
    let bad = reader
        .get(&format!("/wiki/{project}:Home?diff=nonsense"))
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let gone = reader
        .get(&format!("/wiki/{project}:Home?diff=99999999"))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);

    // The redirecting special pages find a revision's page through the API (21 §6.1).
    let revid: String = diff_links[17]
        .split(['=', '&'])
        .find(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .expect("a revision ID in the first diff link")
        .to_string();
    let permanent = reader
        .get(&format!("/wiki/Special:PermanentLink/{revid}"))
        .await;
    assert_eq!(permanent.status, StatusCode::FOUND, "{}", permanent.body);
    assert_eq!(
        permanent.location,
        format!("/wiki/{project}:Home?oldid={revid}")
    );
    assert_eq!(reader.get(&permanent.location).await.status, StatusCode::OK);
    let diff = reader.get(&format!("/wiki/Special:Diff/{revid}")).await;
    assert_eq!(diff.location, format!("/wiki/{project}:Home?diff={revid}"));
    let by_type = reader
        .get(&format!(
            "/w/index.php?title=Special:Redirect&wptype=revision&wpvalue={revid}"
        ))
        .await;
    assert_eq!(by_type.location, permanent.location);
    let nowhere = reader.get("/wiki/Special:PermanentLink/99999999").await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND, "{}", nowhere.body);

    // AllPages and PrefixIndex over the adopted pages: titles without the namespace, the
    // redirect in italics (a second, standard `list=allpages` call finds it).
    let all = reader.get("/wiki/Special:AllPages?namespace=4").await;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    assert!(
        all.body.contains(&format!(
            "<li><a href=\"/wiki/{project}:Home\">Home</a></li>"
        )),
        "{}",
        all.body
    );
    assert!(
        all.body.contains(&format!(
            "<li class=\"ts-allpages__redirect\"><a href=\"/wiki/{project}:Notability\">Notability</a></li>"
        )),
        "{}",
        all.body
    );
    let hidden = reader
        .get("/wiki/Special:AllPages?namespace=4&hideredirects=1")
        .await;
    assert!(!hidden.body.contains("Notability</a></li>"));
    assert!(hidden.body.contains("Home</a></li>"));
    let prefixed = reader.get("/wiki/Special:PrefixIndex/Project:No").await;
    assert_eq!(prefixed.status, StatusCode::OK, "{}", prefixed.body);
    assert!(
        prefixed.body.contains("Notability</a></li>"),
        "{}",
        prefixed.body
    );
    assert!(!prefixed.body.contains(">Home</a></li>"));
    let stripped = reader
        .get("/w/index.php?title=Special:PrefixIndex&prefix=No&namespace=4&stripprefix=1")
        .await;
    assert!(stripped.body.contains(">tability</a>"), "{}", stripped.body);

    // The read-only pages about the wiki, from what the API reports (21 §6.1).
    let compared = reader
        .get(&format!(
            "/w/index.php?title=Special:ComparePages&page1=Project:Notability&rev2={revid}"
        ))
        .await;
    assert_eq!(compared.status, StatusCode::OK, "{}", compared.body);
    assert!(
        compared.body.contains("ts-page-diff__table"),
        "{}",
        compared.body
    );
    assert!(compared.body.contains("diff-deletedline") || compared.body.contains("diff-addedline"));
    let namespaces = reader.get("/wiki/Special:NamespaceInfo").await;
    assert_eq!(namespaces.status, StatusCode::OK, "{}", namespaces.body);
    assert!(namespaces.body.contains("<td>4</td>"));
    assert!(namespaces.body.contains("<td>120</td><td>Item</td>"));
    let groups = reader.get("/wiki/Special:ListGroupRights").await;
    assert_eq!(groups.status, StatusCode::OK);
    assert!(
        groups.body.contains("<code>sysop</code>"),
        "{}",
        groups.body
    );
    let types = reader.get("/wiki/Special:ListDatatypes").await;
    assert!(
        types.body.contains("<code>wikibase-item</code>"),
        "{}",
        types.body
    );
    let chain = reader
        .get("/wiki/Special:MyLanguageFallbackChain?uselang=pt-br")
        .await;
    assert!(chain.body.contains("<code lang=\"pt\">pt</code>"));
    let titles = reader.get("/wiki/Special:ProtectedTitles").await;
    assert_eq!(titles.status, StatusCode::OK, "{}", titles.body);
    let messages = reader
        .get("/w/index.php?title=Special:AllMessages&prefix=ts-allmessages-")
        .await;
    assert_eq!(messages.status, StatusCode::OK, "{}", messages.body);
    assert!(
        messages.body.contains("<td>The interface&#39;s messages."),
        "{}",
        messages.body
    );
    assert!(
        messages
            .body
            .contains("href=\"/wiki/Interface:Ts-allmessages-title\"")
    );

    // A title with no page: the notice, and Create for a signed-in reader only.
    let none = reader.get("/wiki/Project:Nothing_here").await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);
    assert!(
        none.body
            .contains("There is currently no text in this page.")
    );
    assert!(!none.body.contains("Create this page"));
    let anon_edit = reader.get("/wiki/Project:Sandbox?action=edit").await;
    assert!(
        anon_edit.body.contains("Log in to edit pages."),
        "{}",
        anon_edit.body
    );
    assert!(!anon_edit.body.contains("wpTextbox1"));
    // A title outside the page namespaces is the site's 404, and Main Page still redirects.
    assert_eq!(
        reader.get("/wiki/Main_Page").await.status,
        StatusCode::FOUND
    );

    // The owner logs in through the site.
    let mut owner = Browser {
        router: site.clone(),
        cookie: None,
    };
    let login = owner.get("/wiki/Special:UserLogin").await;
    let r = owner
        .post(
            "/w/index.php?title=Special:UserLogin",
            &[
                ("logintoken", &login.field("logintoken")),
                ("returnto", "Project:Sandbox"),
                ("username", "Librarybase"),
                ("password", "owner-secret-1234"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);

    // The edit form: the source, the base, and the token.
    let form = owner.get("/wiki/Project:Sandbox?action=edit").await;
    assert_eq!(form.status, StatusCode::OK, "{}", form.body);
    assert!(form.cache_control.starts_with("private"));
    assert!(form.body.contains(">\nTwo</textarea>"), "{}", form.body);
    assert!(form.body.contains(&format!("Editing {project}:Sandbox")));
    let token = form.field("wpEditToken");
    let base = form.field("baseRevId");
    let edittime = form.field("wpEdittime");
    let path = format!("/w/index.php?title={project}:Sandbox&action=submit");

    // A preview renders, with the signature expanded, and saves nothing.
    let preview = owner
        .post(
            &path,
            &[
                ("wpEditToken", &token),
                ("baseRevId", &base),
                ("wpEdittime", &edittime),
                ("wpTextbox1", "'''Three''' ~~~"),
                ("wpSummary", "third"),
                ("wpPreview", "1"),
            ],
        )
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
    assert!(preview.body.contains("<b>Three</b>"), "{}", preview.body);
    assert!(preview.body.contains("User:Librarybase"));
    assert!(preview.body.contains("This is only a preview"));
    assert!(preview.body.contains("value=\"third\""));

    // A save goes on to the page.
    let saved = owner
        .post(
            &path,
            &[
                ("wpEditToken", &token),
                ("baseRevId", &base),
                ("wpEdittime", &edittime),
                ("wpTextbox1", "'''Three'''\r\nlines"),
                ("wpSummary", "third"),
                ("wpSave", "1"),
            ],
        )
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER, "{}", saved.body);
    assert_eq!(saved.location, format!("/wiki/{project}:Sandbox"));
    let after = owner.get(&saved.location).await;
    assert!(after.body.contains("<b>Three</b>"), "{}", after.body);
    // The redirect left a notice (0057 §5): the page it leads to shows it once, and is
    // kept by no one.
    assert!(
        after.body.contains("Your edit was saved."),
        "{}",
        after.body
    );
    assert_eq!(after.cache_control, "private, no-store");
    let again = owner.get(&saved.location).await;
    assert!(again.body.contains("<b>Three</b>"));
    assert!(!again.body.contains("Your edit was saved."), "shown once");
    assert_ne!(again.cache_control, "private, no-store");

    // A second save from the same base conflicts: the text is kept, the current shown,
    // and the base moved on, so saving again succeeds.
    let conflict = owner
        .post(
            &path,
            &[
                ("wpEditToken", &token),
                ("baseRevId", &base),
                ("wpEdittime", &edittime),
                ("wpTextbox1", "Four"),
                ("wpSummary", "fourth"),
                ("wpSave", "1"),
            ],
        )
        .await;
    assert_eq!(conflict.status, StatusCode::OK, "{}", conflict.body);
    assert!(
        conflict.body.contains("Someone else changed this page"),
        "{}",
        conflict.body
    );
    assert!(conflict.body.contains(">\nFour</textarea>"));
    assert!(
        conflict
            .body
            .contains("&#39;&#39;&#39;Three&#39;&#39;&#39;\nlines</textarea>"),
        "{}",
        conflict.body
    );
    let moved = conflict.field("baseRevId");
    assert_ne!(moved, base);
    let again = owner
        .post(
            &path,
            &[
                ("wpEditToken", &token),
                ("baseRevId", &moved),
                ("wpEdittime", &conflict.field("wpEdittime")),
                ("wpTextbox1", "Four"),
                ("wpSummary", "fourth"),
                ("wpSave", "1"),
            ],
        )
        .await;
    assert_eq!(again.status, StatusCode::SEE_OTHER, "{}", again.body);

    // An old revision says so; one that does not exist is a 404.
    let old = owner
        .get(&format!("/wiki/{project}:Sandbox?oldid={base}"))
        .await;
    assert_eq!(old.status, StatusCode::OK, "{}", old.body);
    assert!(old.body.contains("This is an old revision of this page."));
    assert!(
        old.body.contains("<p>Two\n</p>") || old.body.contains("<p>Two</p>"),
        "{}",
        old.body
    );
    let gone = owner
        .get(&format!("/wiki/{project}:Sandbox?oldid=99999999"))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);

    // A new page: the New page form, then the edit form that creates it.
    let new = owner.get("/w/index.php?action=edit").await;
    assert_eq!(new.status, StatusCode::OK, "{}", new.body);
    assert!(new.body.contains("name=\"title\""));
    let create = owner
        .get("/w/index.php?title=Project:Fresh&action=edit")
        .await;
    assert!(
        create.body.contains(&format!("Creating {project}:Fresh")),
        "{}",
        create.body
    );
    assert!(create.body.contains("name=\"wpCreateonly\""));
    let made = owner
        .post(
            &format!("/w/index.php?title={project}:Fresh&action=submit"),
            &[
                ("wpEditToken", &create.field("wpEditToken")),
                ("wpCreateonly", "1"),
                ("wpTextbox1", "Fresh [[Project:Home]]"),
                ("wpSummary", "new"),
                ("wpSave", "1"),
            ],
        )
        .await;
    assert_eq!(made.status, StatusCode::SEE_OTHER, "{}", made.body);
    let fresh = owner.get(&made.location).await;
    assert!(
        fresh
            .body
            .contains(&format!("href=\"/wiki/{project}:Home\"")),
        "{}",
        fresh.body
    );

    // An expired token keeps the text and asks again.
    let stale = owner
        .post(
            &path,
            &[
                ("wpEditToken", "nonsense+\\"),
                ("baseRevId", &moved),
                ("wpTextbox1", "Five"),
                ("wpSave", "1"),
            ],
        )
        .await;
    assert_eq!(stale.status, StatusCode::OK, "{}", stale.body);
    assert!(
        stale.body.contains("Your session expired"),
        "{}",
        stale.body
    );
    assert!(stale.body.contains(">\nFive</textarea>"));
}

/// A `records` export of Librarybase pages verifies on its own (21 §4.4; 0047 §8.2;
/// 0006 §9.4): signed, exported over `POST /export` with history, checked with
/// `triplespace verify --records` holding only the file, and again as a third party
/// checks it, against the key chain published at `/.well-known/tlog/keys` (`--keys`),
/// which refuses a file whose keys it does not hold.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_records_export_of_librarybase_pages_verifies() {
    let Some((database, key_file)) = setup("tspages_records_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    triplespace_cli::log_bundle::checkpoint(&triplespace_cli::log_bundle::Checkpoint {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: None,
    })
    .await
    .unwrap();
    let api = router(&database, &key_file).await;
    let export = |body: Value| {
        let api = api.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/w/rest.php/triplespace/v0/export")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = api.oneshot(req).await.unwrap();
            let status = resp.status();
            let headers = resp.headers().clone();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, headers, bytes.to_vec())
        }
    };
    let (status, headers, bytes) = export(serde_json::json!({
        "format": "records",
        "pages": ["Project:Home", "No such page"],
        "history": true,
    }))
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/vnd.triplespace.records+cbor"
    );
    let file = std::env::temp_dir().join(format!("tspages-records-{}.cbor", std::process::id()));
    std::fs::write(&file, &bytes).unwrap();
    let (read, reports) = triplespace_cli::log_bundle::verify_records(&file, None).unwrap();
    // A third party holds the published key chain, not the file's word for it.
    let req = Request::builder()
        .uri("/.well-known/tlog/keys")
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let resp = api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let published = resp.into_body().collect().await.unwrap().to_bytes();
    let keys = std::env::temp_dir().join(format!("tspages-keys-{}.seq", std::process::id()));
    std::fs::write(&keys, &published).unwrap();
    let (_, with_published) =
        triplespace_cli::log_bundle::verify_records(&file, Some(&keys)).unwrap();
    assert_eq!(with_published, reports);
    std::fs::write(&keys, b"").unwrap();
    let refused = triplespace_cli::log_bundle::verify_records(&file, Some(&keys));
    assert!(
        refused
            .err()
            .is_some_and(|e| e.to_string().contains("does not hold")),
        "a key chain that lacks the file's keys refuses it"
    );
    let _ = std::fs::remove_file(&keys);
    let _ = std::fs::remove_file(&file);
    assert_eq!(read.missing, ["No such page"]);
    assert_eq!(reports.len(), 1, "only the `pages` partition: {reports:?}");
    let pages = &reports[0];
    assert!(pages.is_clean(), "{:?}", pages.problems);
    assert!(pages.origin.ends_with("/log/pages"), "{}", pages.origin);
    // Project:Home has 18 revisions, every one checkpointed and proved.
    assert_eq!((pages.records, pages.pending), (18, 0), "{pages:?}");
    // Without history, the current revision alone.
    let (_, _, bytes) = export(serde_json::json!({
        "format": "records",
        "pages": "Project:Home",
    }))
    .await;
    let current = records_in(&bytes);
    assert_eq!(current, 1);
    // The XML format is the other one `POST /export` serves (21 §4.2).
    let (status, headers, _) =
        export(serde_json::json!({"format": "xml", "pages": ["Project:Home"]})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/xml")
    );
    // 0047 §8.2: `export.max_history` keeps the newest records of a page, and a selection
    // over `export.sync_revisions` is refused, counted after the cap.
    let with_history =
        serde_json::json!({"format": "records", "pages": ["Project:Home"], "history": true});
    set_setting(&database, &key_file, "export.max_history", "5").await;
    let (status, _, bytes) = export(with_history.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(records_in(&bytes), 5);
    set_setting(&database, &key_file, "export.sync_revisions", "5").await;
    let (status, _, _) = export(with_history.clone()).await;
    assert_eq!(status, StatusCode::OK, "at the limit");
    set_setting(&database, &key_file, "export.sync_revisions", "4").await;
    let (status, _, bytes) = export(with_history).await;
    let refusal = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{refusal}");
    assert!(
        refusal.contains("export-too-large") && refusal.contains("holds 5 records"),
        "{refusal}"
    );
    let (status, _, bytes) =
        export(serde_json::json!({"format": "records", "pages": ["Project:Home"]})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(records_in(&bytes), 1, "the current revision is under it");
}

/// Sets a setting of the tenant.
async fn set_setting(database: &str, key_file: &std::path::Path, key: &str, value: &str) {
    use triplespace_cli::settings;
    settings::run(settings::Settings::Set(settings::Set {
        at: settings::Where {
            key_file: key_file.to_path_buf(),
            database: database.to_string(),
            tenant: Some(TENANT.into()),
            instance: false,
        },
        key: key.into(),
        value: value.into(),
        default: false,
        lock: false,
        tenancy: false,
        summary: None,
    }))
    .await
    .unwrap_or_else(|e| panic!("set {key}: {e}"));
}

fn records_in(bytes: &[u8]) -> u64 {
    let file = std::env::temp_dir().join(format!("tspages-current-{}.cbor", std::process::id()));
    std::fs::write(&file, bytes).unwrap();
    let (_, reports) = triplespace_cli::log_bundle::verify_records(&file, None).unwrap();
    let _ = std::fs::remove_file(&file);
    assert!(
        reports
            .iter()
            .all(scatter_integrity::records::PartitionReport::is_clean)
    );
    reports.iter().map(|r| r.records).sum()
}

/// The MediaWiki XML export of Librarybase pages and items round-trips through the
/// reader (21 §4.2; 0047 §8.1): `POST /export` with `format: xml` streams a schema-0.11
/// document holding the pages' revisions and the items' local-graph states, which
/// `mwdump` reads back, writes again and reads to the same pages; a
/// revision-deleted text is written as MediaWiki writes it; `action=query&export`,
/// `exportnowrap` and `Special:Export` give the same document.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_xml_export_of_librarybase_pages_round_trips() {
    use mwdump::Writer;
    let Some((database, key_file)) = setup("tspages_xml_test").await else {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    };
    let api = router(&database, &key_file).await;
    let export = |body: Value| export_from(api.clone(), body);
    let read = read_xml;

    // Full history of a page; a title that does not exist is missing; `templates` is
    // answered with a notice.
    let (status, headers, bytes) = export(serde_json::json!({
        "format": "xml",
        "pages": ["Project:Home", "No such page"],
        "history": true,
        "templates": true,
    }))
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/xml"),
        "{headers:?}"
    );
    assert_eq!(headers["x-export-missing"], "1");
    assert!(
        headers["x-export-notice"]
            .to_str()
            .unwrap()
            .contains("no templates were added"),
        "{headers:?}"
    );
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(text.starts_with("<mediawiki xmlns=\"http://www.mediawiki.org/xml/export-0.11/\""));
    assert!(
        text.contains("  <!-- templates: no templates were added"),
        "{text}"
    );
    let (site, pages) = read(&bytes);
    assert_eq!(site.sitename.as_deref(), Some("librarybase"));
    assert_eq!(site.generator.as_deref(), Some("Triplespace test"));
    assert!(
        site.base
            .as_deref()
            .is_some_and(|b| b.starts_with("https://librarybase.org/wiki/")),
        "{:?}",
        site.base
    );
    assert!(
        site.namespaces.iter().any(|n| n.key == 4),
        "{:?}",
        site.namespaces
    );
    assert_eq!(
        pages.len(),
        1,
        "{:?}",
        pages.iter().map(|p| &p.header.title).collect::<Vec<_>>()
    );
    let home = pages
        .iter()
        .find(|p| p.header.ns == 4)
        .expect("Project:Home");
    assert_eq!(home.header.id, 489);
    assert!(
        home.header.title.ends_with(":Home"),
        "{}",
        home.header.title
    );
    assert_eq!(home.revisions.len(), 18, "every revision of the page");
    assert!(
        home.revisions
            .windows(2)
            .all(|w| w[0].id < w[1].id && w[1].parent_id == Some(w[0].id))
    );
    assert_eq!(home.revisions[0].parent_id, None);
    assert_eq!(home.revisions[0].model.as_deref(), Some("wikitext"));
    assert_eq!(home.revisions[0].format.as_deref(), Some("text/x-wiki"));
    let latest = home.latest().unwrap();
    let mut api_client = Client {
        router: api.clone(),
        cookie: None,
    };
    let served = api_client
        .get("action=query&prop=revisions&titles=Project:Home&rvprop=ids|content&rvslots=main")
        .await;
    let rev = &served["query"]["pages"][0]["revisions"][0];
    assert_eq!(rev["revid"].as_u64().unwrap(), latest.id);
    assert_eq!(
        rev["slots"]["main"]["content"].as_str().unwrap(),
        latest.text
    );
    assert_eq!(
        latest.sha1.as_deref(),
        Some(mwdump::sha1_base36(&latest.text).as_str())
    );
    // Written again by the same crate, it reads to the same pages.
    let mut writer = Writer::new(Vec::new());
    writer.start(&site).unwrap();
    for p in &pages {
        writer.page(&p.header, &p.revisions).unwrap();
    }
    let (site_again, again) = read(&writer.finish().unwrap());
    assert_eq!(site_again, site);
    assert_eq!(again, pages);

    // Without `history`, the current revision alone; a namespace needs the setting.
    let (_, _, bytes) =
        export(serde_json::json!({"format": "xml", "pages": "Project:Home\nProject:Scope"})).await;
    let (_, current) = read(&bytes);
    assert_eq!(current.len(), 2);
    assert!(
        current.iter().all(|p| p.revisions.len() == 1),
        "{current:?}"
    );
    assert_eq!(current[0].revisions[0].id, latest.id);
    let (status, _, bytes) = export(serde_json::json!({"format": "xml", "namespaces": [4]})).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let (status, _, bytes) = export(serde_json::json!({"format": "xml", "pages": []})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&bytes)
    );

    // `action=query&export` wraps the same document; `exportnowrap` sends it bare.
    let v = api_client
        .get("action=query&export&titles=Project:Home|Project:Scope")
        .await;
    let wrapped = v["query"]["export"].as_str().unwrap_or_default();
    assert!(wrapped.starts_with("<mediawiki "), "{v}");
    assert!(wrapped.contains(":Scope</title>"), "{wrapped}");
    let (_, from_api) = read(wrapped.as_bytes());
    assert_eq!(from_api.len(), 2);
    assert_eq!(
        from_api[0].revisions.len(),
        1,
        "current revisions, as MediaWiki exports"
    );
    let req = Request::builder()
        .uri("/w/api.php?action=query&export&exportnowrap&titles=Project:Scope&format=json")
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let resp = api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/xml")
    );
    let bare = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bare.starts_with(b"<mediawiki "));
    let (_, nowrap) = read(&bare);
    assert!(
        nowrap[0].header.title.ends_with(":Scope"),
        "{}",
        nowrap[0].header.title
    );

    // A revision-deleted text is written as MediaWiki writes it, for everyone.
    let t = api_client.get("action=query&meta=tokens&type=login").await;
    let login = t["query"]["tokens"]["logintoken"]
        .as_str()
        .unwrap()
        .to_string();
    let cl = api_client
        .post(
            "action=clientlogin",
            &format!(
                "username=Librarybase&password=owner-secret-1234&logintoken={}&loginreturnurl=https://{HOST}/",
                enc(&login)
            ),
        )
        .await;
    assert_eq!(cl["clientlogin"]["status"], "PASS", "{cl}");
    let csrf = api_client.get("action=query&meta=tokens").await["query"]["tokens"]["csrftoken"]
        .as_str()
        .unwrap()
        .to_string();
    let hidden_id = home.revisions[0].id;
    let h = api_client
        .post(
            "action=revisiondelete",
            &format!(
                "type=revision&ids={hidden_id}&hide=content&reason=test&token={}",
                enc(&csrf)
            ),
        )
        .await;
    assert_eq!(h["revisiondelete"]["items"][0]["texthidden"], true, "{h}");
    let (_, _, bytes) =
        export(serde_json::json!({"format": "xml", "pages": ["Project:Home"], "history": true}))
            .await;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(
        text.contains("deleted=\"deleted\" />\n      <sha1 />"),
        "{text}"
    );
    let (_, redacted) = read(&bytes);
    let first = &redacted[0].revisions[0];
    assert_eq!(first.id, hidden_id);
    assert!(first.text_hidden && first.text.is_empty());
    assert!(!first.user_hidden && first.user_id.zip(first.user_name.as_ref()).is_some());
    assert!(redacted[0].revisions[1..].iter().all(|r| !r.text_hidden));

    // `Special:Export` through the site: the form, and the file it posts for.
    let site_router =
        api.clone()
            .fallback_service(triplespace_ui::router(triplespace_client::Client::new(
                triplespace_client::ServiceTransport::new(api.clone()),
            )));
    let mut b = Browser {
        router: site_router,
        cookie: None,
    };
    let form = b.get("/wiki/Special:Export/Project:Home").await;
    assert_eq!(form.status, StatusCode::OK, "{}", form.body);
    assert!(form.body.contains("name=\"pages\""), "{}", form.body);
    assert!(
        form.body.contains(">Project:Home\n</textarea>"),
        "{}",
        form.body
    );
    assert!(form.body.contains("name=\"curonly\"") && form.body.contains("name=\"wpDownload\""));
    assert!(
        form.body.contains("name=\"format\" value=\"records\""),
        "{}",
        form.body
    );
    assert!(
        !form.body.contains("name=\"nsindex\""),
        "addns waits for export.from_namespaces"
    );
    let file = b
        .post(
            "/wiki/Special:Export",
            &[
                ("pages", "Project:Home\nProject:Scope"),
                ("curonly", "1"),
                ("format", "xml"),
                ("wpDownload", "1"),
            ],
        )
        .await;
    assert_eq!(file.status, StatusCode::OK, "{}", file.body);
    assert!(
        file.content_type.starts_with("application/xml"),
        "{}",
        file.content_type
    );
    assert!(
        file.disposition
            .starts_with("attachment; filename=\"librarybase-"),
        "{}",
        file.disposition
    );
    let (_, from_site) = read(file.body.as_bytes());
    assert_eq!(from_site.len(), 2);
    assert_eq!(from_site[0].revisions.len(), 1);
    // Shown rather than saved, without `wpDownload`; and the records format.
    let shown = b
        .post(
            "/wiki/Special:Export",
            &[
                ("pages", "Project:Scope"),
                ("curonly", "1"),
                ("format", "xml"),
            ],
        )
        .await;
    assert_eq!(shown.status, StatusCode::OK);
    assert!(shown.disposition.is_empty(), "{}", shown.disposition);
    let records = b
        .post(
            "/wiki/Special:Export",
            &[
                ("pages", "Project:Home"),
                ("curonly", "1"),
                ("format", "records"),
                ("wpDownload", "1"),
            ],
        )
        .await;
    assert_eq!(records.status, StatusCode::OK);
    assert_eq!(
        records.content_type,
        "application/vnd.triplespace.records+cbor"
    );
    // An empty list comes back as the form with a warning; Add from a category too.
    let empty = b
        .post("/wiki/Special:Export", &[("pages", ""), ("format", "xml")])
        .await;
    assert_eq!(empty.status, StatusCode::OK);
    assert!(
        empty.body.contains("List at least one page."),
        "{}",
        empty.body
    );
    let added = b
        .post(
            "/wiki/Special:Export",
            &[
                ("pages", "Project:Home"),
                ("catname", "Nothing here"),
                ("addcat", "1"),
            ],
        )
        .await;
    assert_eq!(added.status, StatusCode::OK);
    assert!(added.body.contains("Added 0 pages."), "{}", added.body);
    assert!(
        added.body.contains(">Project:Home\n</textarea>"),
        "{}",
        added.body
    );

    // 0047 §8.1: `export.max_history` keeps the newest revisions of a page, the oldest
    // kept naming the revision before it as its parent; a selection over
    // `export.sync_revisions`, counted after the cap, is refused before any byte.
    let with_history =
        serde_json::json!({"format": "xml", "pages": ["Project:Home"], "history": true});
    let (_, _, bytes) = export(with_history.clone()).await;
    let (_, uncapped) = read(&bytes);
    assert_eq!(uncapped[0].revisions.len(), 18);
    set_setting(&database, &key_file, "export.max_history", "5").await;
    let (status, _, bytes) = export(with_history.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (_, capped) = read(&bytes);
    assert_eq!(
        capped[0].revisions,
        uncapped[0].revisions[13..],
        "the newest five, each as the whole history writes it"
    );
    assert_eq!(
        capped[0].revisions[0].parent_id,
        Some(uncapped[0].revisions[12].id)
    );
    set_setting(&database, &key_file, "export.sync_revisions", "5").await;
    let (status, _, at_limit) = export(with_history.clone()).await;
    assert_eq!(status, StatusCode::OK, "at the limit");
    assert_eq!(at_limit, bytes, "the same document");
    set_setting(&database, &key_file, "export.sync_revisions", "4").await;
    let (status, _, bytes) = export(with_history).await;
    let refusal = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{refusal}");
    assert!(
        refusal.contains("export-too-large") && refusal.contains("holds 5 records"),
        "{refusal}"
    );
    let (status, _, bytes) =
        export(serde_json::json!({"format": "xml", "pages": ["Project:Home", "Project:Scope"]}))
            .await;
    assert_eq!(status, StatusCode::OK, "two current revisions are under it");
    assert_eq!(read(&bytes).1.len(), 2);
}

/// `POST /export` on a router: the status, the headers and the body.
async fn export_from(api: Router, body: Value) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri("/w/rest.php/triplespace/v0/export")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = api.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

/// A MediaWiki XML export read back: its `<siteinfo>` and its pages.
fn read_xml(bytes: &[u8]) -> (mwdump::SiteInfo, Vec<mwdump::Page>) {
    let mut dump = mwdump::DumpReader::new(bytes).pages();
    let pages: Vec<mwdump::Page> = dump
        .by_ref()
        .map(|p| p.expect("a well-formed page"))
        .collect();
    (dump.site_info().cloned().unwrap_or_default(), pages)
}

/// Librarybase's items and properties export as Wikibase entity pages (21 §4.2; 0047
/// §8.1): from an instance that adopted the entity sample (its own, since the sample and
/// the wikitext dump are dumps of two builds of the wiki and share revision IDs), each
/// entity one `wikibase-item` or `wikibase-property` page whose revisions carry the
/// canonical JSON of its local-graph state, and the document reads back, writes again
/// and reads to the same pages.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_xml_export_of_librarybase_items_round_trips() {
    use mwdump::Writer;
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let database = fresh_database("tspages_xml_items_test").await;
    let dir = std::env::temp_dir().join(format!("tspages-xml-items-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pw = dir.join("owner.pw");
    std::fs::write(&pw, "owner-secret-1234\n").unwrap();
    let key_file = dir.join("triplespace.key");
    instance::run(instance::Create {
        database: database.clone(),
        key_file: key_file.clone(),
        tenant: TENANT.into(),
        base: format!("https://{HOST}"),
        name: None,
        farm_slug: "testfarm".into(),
        tenancy: "isolated".into(),
        farm_base: None,
        providers: vec![],
        adopt: Some(format!("https://{HOST}/")),
        owner: Some(7),
        owner_name: "Alice".into(),
        owner_password_file: Some(pw),
    })
    .await
    .expect("instance create");
    adopt::run(adopt::Adopt {
        job_id: None,
        database: database.clone(),
        tenant: TENANT.into(),
        dump: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/samples/librarybase/dump/librarybase-sample.xml.gz"),
        source: format!("https://{HOST}/"),
        version: Some("LibrarybaseSample-20261101".into()),
        frozen: true,
        current_only: false,
        counters: None,
        log_floor: 0,
        entity_sources: vec![],
        subsidiary: None,
        batch: 50,
        skip_talk: true,
        wiki: triplespace_cli::common::WikiArgs::default(),
        no_accounts: false,
    })
    .await
    .expect("adopt the entity sample");
    let api = router(&database, &key_file).await;
    let (status, headers, bytes) = export_from(
        api.clone(),
        serde_json::json!({
            "format": "xml",
            "pages": ["Item:Q1", "Property:P1", "Item:Q999999999"],
            "history": true,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(headers["x-export-missing"], "1");
    let (site, pages) = read_xml(&bytes);
    assert!(
        site.namespaces
            .iter()
            .any(|n| n.key == 120 && n.name == "Item"),
        "{:?}",
        site.namespaces
    );
    assert_eq!(
        pages.len(),
        2,
        "{:?}",
        pages.iter().map(|p| &p.header.title).collect::<Vec<_>>()
    );
    let q1 = pages
        .iter()
        .find(|p| p.header.title == "Item:Q1")
        .expect("Item:Q1");
    assert_eq!(q1.header.ns, 120);
    assert_eq!(q1.revisions.len(), 6, "every local revision of the item");
    assert_eq!((q1.revisions[0].id, q1.revisions[1].id), (2, 3));
    assert!(
        q1.revisions
            .windows(2)
            .all(|w| w[1].parent_id == Some(w[0].id))
    );
    let user = |r: &mwdump::Revision| (r.user_id, r.user_name.clone());
    assert_eq!(
        user(&q1.revisions[0]),
        (Some(3), Some("Librarybase".into()))
    );
    assert_eq!(
        user(&q1.revisions[1]),
        (Some(0), Some("imported>Harej".into()))
    );
    assert_eq!(q1.revisions[1].model.as_deref(), Some("wikibase-item"));
    assert_eq!(q1.revisions[1].format.as_deref(), Some("application/json"));
    let state: Value = serde_json::from_str(&q1.revisions[1].text).unwrap();
    assert_eq!(state["id"], "Q1");
    assert_eq!(state["labels"]["en"]["value"], "Librarybase");
    assert!(
        state["claims"]
            .as_object()
            .is_some_and(|c| c.contains_key("P1")),
        "{state}"
    );
    let p1 = pages
        .iter()
        .find(|p| p.header.title == "Property:P1")
        .expect("Property:P1");
    assert_eq!(p1.header.ns, 122);
    assert_eq!(p1.revisions[0].model.as_deref(), Some("wikibase-property"));
    assert_eq!(
        serde_json::from_str::<Value>(&p1.revisions[0].text).unwrap()["datatype"],
        "url"
    );

    // Written again by the same crate, it reads to the same pages.
    let mut w = Writer::new(Vec::new());
    w.start(&site).unwrap();
    for p in &pages {
        w.page(&p.header, &p.revisions).unwrap();
    }
    let (site_again, again) = read_xml(&w.finish().unwrap());
    assert_eq!(site_again, site);
    assert_eq!(again, pages);
    // Without history, each entity's current state alone.
    let (_, _, bytes) = export_from(
        api.clone(),
        serde_json::json!({"format": "xml", "pages": ["Item:Q1", "Property:P1"]}),
    )
    .await;
    let (_, current) = read_xml(&bytes);
    assert!(
        current.iter().all(|p| p.revisions.len() == 1),
        "{current:?}"
    );
    assert_eq!(current[0].revisions[0].id, q1.latest().unwrap().id);
}
