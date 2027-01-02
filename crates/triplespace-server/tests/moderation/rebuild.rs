//! An instance while a rebuild has emptied its views and not made them again (03 §6.1; 0013
//! A133): it answers nothing and does nothing, since the views may hold a page and not yet
//! what hides it, whether the rebuild runs or has stopped; and a rebuild that comes to its
//! end puts it back.

use std::collections::BTreeSet;
use std::time::Duration;

use super::erasure::{rebuilds_alike, record_of};
use super::moves::{history, moderated, save};
use super::*;
use triplespace_cli::status::{Rebuild, Target, rebuild, rebuild_in};
use triplespace_cli::{log_bundle, tenant, worker};

/// What a hidden revision says, in a word no other text has.
const SECRET: &str = "zz9secret";

/// The error that names what to run.
const RUN: &str = "triplespace rebuild";

/// Every API path of the route catalogue that `GET` reaches (18 §3.2), its placeholders
/// filled, with the Action API's and those of `ours`.
fn every_get(ours: &[String]) -> Vec<String> {
    const ROUTES: &str = include_str!("../../../../docs/registry/routes.toml");
    let mut paths = BTreeSet::new();
    for line in ROUTES.lines().filter(|l| l.starts_with("routes = ")) {
        for route in line.split('"').skip(1).step_by(2) {
            let path = match route.split_once(' ') {
                Some(("GET", path)) => path,
                Some(_) => continue,
                None => route,
            };
            let mut filled = String::new();
            let mut rest = path;
            while let Some((before, after)) = rest.split_once('{') {
                let (_, after) = after.split_once('}').expect("a placeholder ends");
                filled.push_str(before);
                filled.push('1');
                rest = after;
            }
            filled.push_str(rest);
            let filled = filled.split(['?', '[', ' ']).next().unwrap_or(&filled);
            // `…/name` stands for the path of the row before it.
            if !filled.starts_with('/') {
                continue;
            }
            paths.insert(format!("{REST}{filled}"));
            paths.insert(filled.to_string());
        }
    }
    paths.extend(ours.iter().cloned());
    paths.into_iter().collect()
}

/// What a path is answered with: a stream's body is what it sends within a moment.
pub(super) struct Answer {
    pub(super) status: StatusCode,
    headers: header::HeaderMap,
    pub(super) body: String,
}

pub(super) async fn ask(router: &Router, cookie: Option<&str>, method: &str, path: &str) -> Answer {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, format!("triplespace_session={c}"));
    }
    let mut req = req.body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 50000))));
    let r = router.clone().oneshot(req).await.unwrap();
    let (parts, mut body) = r.into_parts();
    let mut read = Vec::new();
    while let Ok(Some(Ok(frame))) =
        tokio::time::timeout(Duration::from_millis(1500), body.frame()).await
    {
        read.extend_from_slice(frame.data_ref().map_or(&[], |d| &d[..]));
    }
    Answer {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&read).into_owned(),
    }
}

/// The API with the site as its fallback, as the server's `with_site` puts it.
pub(super) fn with_site(app: &App) -> Router {
    let api = router_with(app.clone(), triplespace_api_rest::routes());
    let client =
        triplespace_client::Client::new(triplespace_client::ServiceTransport::new(api.clone()));
    api.fallback_service(triplespace_ui::router(client).layer(
        axum::middleware::from_fn_with_state(app.clone(), triplespace_api_action::rate::page),
    ))
}

/// Whether the mark of a rebuild that has not finished stands.
async fn marked(database: &str) -> bool {
    direct(database)
        .await
        .query_one("SELECT count(*) FROM ops.rebuild", &[])
        .await
        .expect("the mark's table")
        .get::<_, i64>(0)
        > 0
}

/// Stops the replay at the first record that hides one, every record before it replayed:
/// a rebuild that failed there, or one that has come that far.
async fn stop_before_the_hidings(database: &str) {
    direct(database)
        .await
        .batch_execute(
            "CREATE FUNCTION view.stop_here() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'stopped here'; END $$;
             CREATE TRIGGER stop_here BEFORE INSERT OR UPDATE ON view.acl
               FOR EACH ROW WHEN (NEW.target LIKE 'acl:record:%')
               EXECUTE FUNCTION view.stop_here()",
        )
        .await
        .expect("the trigger");
    let farm = triplespace_cli::common::farm_at(database).await.unwrap();
    let e = rebuild_in(database, &farm, 1)
        .await
        .expect_err("the replay stops");
    assert!(format!("{e:#}").contains("stopped here"), "{e:#}");
}

/// Takes away what [`stop_before_the_hidings`] put in the way.
async fn unstop(database: &str) {
    direct(database)
        .await
        .batch_execute("DROP TRIGGER stop_here ON view.acl; DROP FUNCTION view.stop_here()")
        .await
        .expect("the cause, fixed");
}

/// A page whose first revision, which says [`SECRET`], is hidden, on an instance of its
/// own; its title is `Project:Hidden`.
async fn hidden_page(name: &str) -> (String, App, Client, String, Client, u64) {
    let (database, app, mut alice, token, anon) = moderated(name).await;
    let first = save(
        &mut alice,
        &token,
        "Project:Hidden",
        &format!("It says {SECRET} here."),
    )
    .await;
    save(&mut alice, &token, "Project:Hidden", "It says nothing.").await;
    let r = alice
        .api_post(&format!(
            "action=revisiondelete&type=revision&ids={first}&hide=content&reason=test&token={}",
            enc(&token)
        ))
        .await;
    assert!(r.get("error").is_none(), "{r}");
    (database, app, alice, token, anon, first)
}

/// 03 §6.1; 0013 A133: a rebuild that has replayed a page and not the hiding of its first
/// revision, stopped there or still at work: no path of the API or the site answers anyone
/// from the views it is making, and each says that it will. Before the mark each served the
/// hidden text or 421.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn nothing_is_served_from_views_a_rebuild_has_not_finished() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, _token, mut anon, first) = hidden_page("rebuildserves").await;
    let (partition, offset) = record_of(&mut alice, first).await;
    let action = |q: &str| format!("/w/api.php?{q}&format=json&formatversion=2");
    let ours = [
        action("action=query&meta=siteinfo"),
        action("action=query&meta=userinfo%7Ctokens"),
        action(&format!(
            "action=query&prop=revisions&revids={first}&rvprop=content%7Cids%7Ccomment&rvslots=main"
        )),
        action(
            "action=query&prop=revisions&titles=Project:Hidden&rvprop=content%7Cids&rvslots=main&rvlimit=10",
        ),
        action(&format!("action=parse&oldid={first}")),
        action("action=query&list=recentchanges&rcprop=title%7Cids%7Ccomment"),
        action("action=query&list=allpages&apnamespace=4"),
        "/api.php?action=query&meta=siteinfo&format=json".to_string(),
        "/wiki/Special:EntityData/Q1.json".to_string(),
        "/entity/Q1".to_string(),
        "/dumps/".to_string(),
        "/dumps/local/".to_string(),
        format!("/.well-known/tlog/{partition}/checkpoint"),
        format!("{REST}/record/{partition}/{offset}"),
        // The site, embedded.
        "/".to_string(),
        "/wiki/Project:Hidden".to_string(),
        format!("/w/index.php?title=Project:Hidden&oldid={first}"),
        // What these are asked for in the query, which the catalogue's paths leave out.
        format!("{REST}/identifiers?property=P1&value=x"),
        format!("{REST}/sitelinks?host=museum.example"),
        format!("{REST}/sitelinks/resolve?url=https://museum.example/7"),
        format!("{REST}/labels?ids=Q1&language=en"),
        format!("{REST}/resolve?q=Q1"),
        format!("{REST}/suggest?q=Hidden&language=en"),
        format!("{REST}/record/proofs?partition={partition}&from=0&to=1"),
        "/w/index.php?title=Project:Hidden&action=history".to_string(),
        "/w/index.php?title=Project:Hidden&action=raw".to_string(),
        "/wiki/Special:RecentChanges".to_string(),
        "/wiki/Special:Version".to_string(),
        "/wiki/Special:Search?search=Hidden".to_string(),
        "/wiki/Special:Export/Project:Hidden".to_string(),
    ];
    let dumps = std::env::temp_dir().join(format!("tsrebuilddumps-{}", std::process::id()));
    std::fs::create_dir_all(&dumps).unwrap();
    app.set_dumps_dir(dumps.clone());
    let router = with_site(&app);
    let cookie = alice.cookie.clone();
    // The paths this server has, and what each answers while the views are whole, which also
    // fills the caches. Of the catalogue's, one that is not built is the site's 404, which
    // says nothing of caching, as each of the API's answers does; and one that is answered
    // from the request alone, a redirect or what is wrong with it, reads nothing.
    let mut served = Vec::new();
    for path in every_get(&ours) {
        let a = ask(&router, None, "GET", &path).await;
        assert!(!a.body.contains(SECRET), "{path}: {}", a.body);
        let absent = a.status == StatusCode::NOT_FOUND
            && !a.headers.contains_key(header::CACHE_CONTROL)
            || a.status == StatusCode::METHOD_NOT_ALLOWED;
        assert!(!absent || !ours.contains(&path), "{path}: {}", a.status);
        let of_the_request = path.starts_with("/entity/") && a.status == StatusCode::SEE_OTHER
            || path.starts_with(REST)
                && a.status == StatusCode::BAD_REQUEST
                && !ours.contains(&path)
            || a.body.starts_with("no such log resource");
        if !absent && !of_the_request && path != "/healthz" {
            served.push(path);
        }
    }
    assert!(served.len() > 60, "{} paths: {served:#?}", served.len());

    stop_before_the_hidings(&database).await;
    // The state in question: the revision is there, and nothing says that it is hidden.
    let db = direct(&database).await;
    let bits: i32 = db
        .query_one(
            "SELECT visibility::int FROM view.activity WHERE partition = $1 AND \"offset\" = $2",
            &[
                &scatter_log_postgres::ids::partition_to_db(partition),
                &i64::try_from(offset).unwrap(),
            ],
        )
        .await
        .expect("the revision, replayed")
        .get(0);
    assert_eq!(bits, 0);

    let mut wrong = Vec::new();
    for path in &served {
        for who in [None, cookie.as_deref()] {
            let a = ask(&router, who, "GET", path).await;
            let header = |h: header::HeaderName| {
                a.headers
                    .get(h)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string()
            };
            let whom = who.map_or("anyone", |_| "Alice");
            if a.body.contains(SECRET) {
                wrong.push(format!("{path}, to {whom}: the hidden text, {}", a.status));
            } else if a.status != StatusCode::SERVICE_UNAVAILABLE
                || header(header::RETRY_AFTER).parse::<u64>().is_err()
                || header(header::CACHE_CONTROL) != "private, no-store"
            {
                wrong.push(format!(
                    "{path}, to {whom}: {}, Retry-After {:?}, Cache-Control {:?}",
                    a.status,
                    header(header::RETRY_AFTER),
                    header(header::CACHE_CONTROL)
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());

    // A client of the Action API is told in its own terms, and a write is not taken.
    let r = anon
        .send(
            "GET",
            &action("action=query&meta=siteinfo"),
            None,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.body["error"]["code"], "ts-rebuilding", "{}", r.body);
    assert_eq!(r.headers["mediawiki-api-error"], "ts-rebuilding");
    let r = alice
        .send(
            "POST",
            "/w/api.php",
            Some("application/x-www-form-urlencoded"),
            Some("action=edit&title=Project:New&text=New&token=x&format=json".into()),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    // The process itself is well, and says so.
    let a = ask(&router, None, "GET", "/healthz").await;
    assert_eq!((a.status, a.body.as_str()), (StatusCode::OK, "ok"));

    // Run again, it starts over and comes to its end: served again, and hidden still.
    unstop(&database).await;
    assert!(marked(&database).await);
    rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("run again, it comes to its end");
    assert!(!marked(&database).await);
    for path in &served {
        let a = ask(&router, None, "GET", path).await;
        assert_ne!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(!a.body.contains(SECRET), "{path}: {}", a.body);
    }
    let h = history(&mut anon, "Project:Hidden").await;
    assert_eq!(h.len(), 2, "{h:?}");
    assert!(!format!("{h:?}").contains(SECRET), "{h:?}");
    let _ = std::fs::remove_dir_all(&dumps);
}

/// 0013 A133: nothing works on views a rebuild has not finished: neither what a server does
/// beside answering, nor a command that reads them. What reads the log alone still does.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn nothing_works_on_views_a_rebuild_has_not_finished() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon, _) = hidden_page("rebuildworks").await;
    stop_before_the_hidings(&database).await;
    unstop(&database).await;
    let db = direct(&database).await;
    let applied = async || {
        db.query_one(
            "SELECT sum(applied_offset)::bigint FROM ops.projection_state",
            &[],
        )
        .await
        .unwrap()
        .get::<_, i64>(0)
    };
    let before = applied().await;

    // A running server's sweep would compose partition by partition, and lose what hides.
    let mut done = Vec::new();
    for (what, outcome) in [
        // What it could not compose it passes over, and counts what it could.
        (
            "composition",
            app.compose_behind().await.map(|composed| composed > 0),
        ),
        ("addressing", app.catch_up_async().await.map(|_| true)),
        ("the worker", app.work_once().await.map(|_| true)),
    ] {
        match outcome {
            Ok(worked) => done.extend(worked.then(|| what.to_string())),
            Err(e) => assert!(e.contains(RUN), "{what}: {e}"),
        }
    }
    // The commands.
    let out = std::env::temp_dir().join(format!("tsrebuild-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let bundle = |scope, name: &str| log_bundle::Export {
        database: database.clone(),
        scope,
        tenant: matches!(scope, log_bundle::Scope::Export).then(|| TENANT.to_string()),
        out: out.join(name),
        without_private: true,
        blobs: None,
        blob_dir: None,
    };
    let farm = triplespace_cli::common::farm_in(&scatter_log_postgres::PgLog::new(
        direct(&database).await,
    ))
    .await
    .unwrap();
    let mut command = |what: &str, outcome: anyhow::Result<()>| match outcome {
        Ok(()) => done.push(what.to_string()),
        Err(e) => assert!(format!("{e:#}").contains(RUN), "{what}: {e:#}"),
    };
    command(
        "worker run",
        worker::run(worker::WorkerCommand::Run(worker::Run {
            at: worker::At {
                database: database.clone(),
            },
            workers: 1,
            idle_ms: 10,
            until_idle: true,
        }))
        .await,
    );
    command(
        "a public export",
        log_bundle::run_export(bundle(log_bundle::Scope::Export, "export")).await,
    );
    command(
        "a dump",
        triplespace_cli::dump::run(triplespace_cli::dump::Dump {
            database: database.clone(),
            replica: None,
            tenant: TENANT.into(),
            dir: out.join("dumps"),
            keep: None,
        })
        .await,
    );
    command(
        "tenant list",
        tenant::run(tenant::TenantCommand::List(tenant::List {
            database: database.clone(),
        }))
        .await,
    );
    command(
        "projecting a partition",
        match triplespace_cli::common::connect(&database).await {
            Ok(client) => tenant::project(&database, &farm, client, &[]).await,
            Err(e) => Err(e),
        },
    );
    assert!(done.is_empty(), "went to work on them: {done:?}");
    assert_eq!(applied().await, before, "no view moved");

    // What reads the log, or makes the views, runs.
    triplespace_cli::status::status(Target {
        database: database.clone(),
    })
    .await
    .expect("status");
    triplespace_cli::status::migrate(triplespace_cli::status::Database {
        database: database.clone(),
    })
    .await
    .expect("migrate");
    log_bundle::run_export(bundle(log_bundle::Scope::Backup, "backup"))
        .await
        .expect("a backup, which holds the log");
    rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("rebuild");
    app.compose_behind().await.expect("whole again");
    log_bundle::run_export(bundle(log_bundle::Scope::Export, "export"))
        .await
        .expect("whole again");
    save(&mut alice, &token, "Project:After", "Written after.").await;
    rebuilds_alike(&database).await;
    let _ = std::fs::remove_dir_all(&out);
}

/// 03 §6.1; 0013 A131, A133: the views are emptied before the replay, so a rebuild that
/// stops leaves them short of the log. Its error says so, and what to run, and what it says
/// is so.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_that_stops_says_what_it_left_and_what_to_run() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("rebuildstops").await;
    save(&mut alice, &token, "Project:Stops", "The page.").await;
    let db = direct(&database).await;
    db.batch_execute(
        "ALTER TABLE view.page ADD CONSTRAINT stops CHECK (title <> 'Stops') NOT VALID",
    )
    .await
    .expect("a view the replay cannot write");
    let run = || {
        rebuild(Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
    };
    let e = run().await.expect_err("the replay stops");
    let said = e.to_string();
    for part in [
        "the log is untouched",
        "tenant `lbwiki`: ",
        "`pages`",
        "503",
        RUN,
        "triplespace status",
    ] {
        assert!(said.contains(part), "`{part}` in: {said}");
    }
    let why = format!("{e:#}");
    assert!(why.contains("projection `page`"), "{why}");
    assert!(why.contains("stops"), "{why}");
    let api = "/w/api.php?action=query&meta=siteinfo&format=json";
    let r = alice.send("GET", api, None, None, &[]).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    // Every other command says to run it too.
    let e = triplespace_cli::common::farm_at(&database)
        .await
        .expect_err("the views are not whole");
    assert!(e.to_string().contains(RUN), "{e}");
    // `status`, which the error names, reads what it can.
    triplespace_cli::status::status(Target {
        database: database.clone(),
    })
    .await
    .expect("status reads the log");

    db.batch_execute("ALTER TABLE view.page DROP CONSTRAINT stops")
        .await
        .expect("the cause, fixed");
    run().await.expect("run again, it comes to its end");
    let h = history(&mut alice, "Project:Stops").await;
    assert_eq!(h[0]["slots"]["main"]["content"], "The page.", "{h:?}");
    rebuilds_alike(&database).await;
    assert!(!marked(&database).await, "with an App connected throughout");
}

/// 03 §6.1; 0013 A144: a request that was being answered as a rebuild began ends on the
/// views it began on. The mark stands first, so nothing more is answered from them, and they
/// are emptied after the wait. Before, they were emptied with the mark, and such a request
/// said that a page is not there, or showed what the replay had not hidden yet, in an answer
/// a proxy may keep.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_being_read_as_a_rebuild_began_ends_on_whole_views() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon, first) = hidden_page("rebuildreads").await;
    save(&mut alice, &token, "Project:Shown", "A page to read.").await;
    let router = with_site(&app);
    let shown = "/w/index.php?title=Project:Shown&action=raw".to_string();
    let hidden = format!(
        "/w/api.php?action=query&prop=revisions&revids={first}&rvprop=content&rvslots=main&format=json&formatversion=2"
    );
    let db = direct(&database).await;
    let pages = async || -> i64 {
        db.query_one("SELECT count(*) FROM view.page", &[])
            .await
            .unwrap()
            .get(0)
    };
    let before = pages().await;

    // Both have found their tenant, and wait for the revision they are asked for.
    let held = Held {
        database: database.clone(),
        locks: direct(&database).await,
    };
    held.locks
        .batch_execute("BEGIN; LOCK TABLE view.entity_revision IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let reading = [shown.clone(), hidden.clone()].map(|path| {
        let router = router.clone();
        tokio::spawn(async move { ask(&router, None, "GET", &path).await })
    });
    held.until_wait(2, async || false).await;

    let rebuild = tokio::spawn(rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 4,
    }));
    let end = std::time::Instant::now() + Duration::from_secs(20);
    while !marked(&database).await {
        assert!(std::time::Instant::now() < end, "no mark");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(pages().await, before, "emptied under what is being read");
    let a = ask(&router, None, "GET", &shown).await;
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{}", a.body);
    held.let_the_writes_go().await;
    let [a, b] = reading;
    let (a, b) = (a.await.unwrap(), b.await.unwrap());
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert!(a.body.contains("A page to read."), "{}", a.body);
    assert_eq!(b.status, StatusCode::OK, "{}", b.body);
    assert!(
        b.body.contains("texthidden") && !b.body.contains(SECRET),
        "{}",
        b.body
    );
    assert!(!rebuild.is_finished());
    rebuild.await.unwrap().expect("the rebuild");
    assert!(!marked(&database).await);
    assert_eq!(pages().await, before);
    let a = ask(&router, None, "GET", &shown).await;
    assert!(a.body.contains("A page to read."), "{}", a.body);
}

/// 0013 A133, A144: a rebuild that could not empty the views has changed nothing: there is no
/// mark, the instance is served from the views it had, and the error says that it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_that_empties_nothing_leaves_the_instance_served() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("rebuildnothing").await;
    save(&mut alice, &token, "Project:Stays", "The page.").await;
    let db = direct(&database).await;
    db.batch_execute(
        "CREATE FUNCTION view.keep() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'kept'; END $$;
         CREATE TRIGGER keep BEFORE DELETE ON view.page
           FOR EACH STATEMENT EXECUTE FUNCTION view.keep()",
    )
    .await
    .expect("a view that cannot be emptied");
    let e = rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect_err("the views are not emptied");
    assert!(format!("{e:#}").contains("kept"), "{e:#}");
    let said = e.to_string();
    assert!(said.contains("the views are as they were"), "{said}");
    assert!(!said.contains("503"), "{said}");
    assert!(!marked(&database).await);
    let h = history(&mut anon, "Project:Stays").await;
    assert_eq!(h[0]["slots"]["main"]["content"], "The page.", "{h:?}");
    save(&mut alice, &token, "Project:Stays", "Written after.").await;
}

/// Answers as every handler does where it finds no tenant, the mark gone by then.
async fn ends_meanwhile(
    axum::extract::State(app): axum::extract::State<App>,
    headers: header::HeaderMap,
) -> StatusCode {
    use triplespace_api_action::{forwarded::Origin, lease, tenant};
    let client = lease::get(app.pool()).await.unwrap();
    let found = tenant::resolve(&app, &**client, &Origin::default(), &headers)
        .await
        .unwrap();
    client
        .execute("DELETE FROM ops.rebuild", &[])
        .await
        .unwrap();
    found.map_or(StatusCode::MISDIRECTED_REQUEST, |_| StatusCode::OK)
}

/// 03 §6.1; 18 §1.2; 0013 A133: a request that found no tenant because of a rebuild is told so
/// though the rebuild has ended by the time it answers. Before, the mark was looked at again
/// then, and was gone, so the host was said to be no tenant's; the site made a 502 of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_a_rebuild_turned_away_is_told_so_once_it_has_ended() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, ..) = moderated("rebuildends").await;
    let router = router_with(
        app,
        Router::new().route("/ends", axum::routing::get(ends_meanwhile)),
    );
    mark_with(&database, "").await;
    let a = ask(&router, None, "GET", "/ends").await;
    assert!(!marked(&database).await);
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{}", a.body);
    assert_eq!(a.headers[header::RETRY_AFTER], "30");
    assert_eq!(a.headers[header::CACHE_CONTROL], "private, no-store");
    let a = ask(&router, None, "GET", "/ends").await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);

    // A host that is no tenant's is still told that, with no rebuild about.
    let r = router
        .oneshot(
            Request::builder()
                .uri("/ends")
                .header(header::HOST, "nobody.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::MISDIRECTED_REQUEST);
}

/// The mark of a rebuild, set as one sets it: with what `sql` does to the views, in one
/// transaction.
async fn mark_with(database: &str, sql: &str) {
    direct(database)
        .await
        .batch_execute(&format!(
            "BEGIN; INSERT INTO ops.rebuild DEFAULT VALUES; {sql}; COMMIT"
        ))
        .await
        .expect("the mark");
}

/// What comes until `part` does, or the end, and whether it was the end, within ten seconds.
async fn until(body: &mut Body, part: &str) -> (String, bool) {
    let mut seen = String::new();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
            .await
            .unwrap_or_else(|_| panic!("neither `{part}` nor the end: {seen}"));
        match frame {
            Some(Ok(f)) => seen.push_str(&String::from_utf8_lossy(
                f.data_ref().map_or(&[], |d| &d[..]),
            )),
            Some(Err(_)) | None => return (seen, true),
        }
        if seen.contains(part) {
            return (seen, false);
        }
    }
}

/// 0013 A133: what is asked for before a rebuild empties the views and answered while it
/// goes on, a feed's stream or a long export, sends nothing of the views as they are then.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_more_is_sent_of_what_was_asked_for_before() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, alice, token, _anon) = moderated("rebuildstreams").await;
    let request = |method: &str, path: &str, cookie: Option<&str>, body: String| {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("{REST}{path}"))
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, format!("triplespace_session={c}"));
        }
        alice
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
    };

    let feed = request("GET", "/activity/stream", None, String::new());
    let r = feed.await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let mut feed = r.into_body();
    until(&mut feed, "event: ready").await;
    let mut writer = Client {
        router: alice.router.clone(),
        cookie: alice.cookie.clone(),
    };
    save(&mut writer, &token, "Project:Streamed", "The page.").await;
    let (_, ended) = until(&mut feed, "event: change").await;
    assert!(!ended, "the stream sends what is written");

    // A document of more chunks than wait for a client that reads none.
    let long = "A line of text, and then another line of text. ".repeat(8000);
    for n in 0..4 {
        save(&mut writer, &token, &format!("Project:Long {n}"), &long).await;
    }
    until(&mut feed, "Long 3").await;
    let pages: Vec<String> = (0..4).map(|n| format!("Project:Long {n}")).collect();
    let export = request(
        "POST",
        "/export",
        alice.cookie.as_deref(),
        json!({"pages": pages, "format": "xml", "token": token}).to_string(),
    );
    let r = export.await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let mut export = r.into_body();
    let (_, ended) = until(&mut export, "<mediawiki").await;
    assert!(!ended);

    // Emptied and marked, and what is replayed first is there to read.
    mark_with(
        &database,
        "INSERT INTO view.activity
         SELECT (jsonb_populate_record(a, jsonb_build_object(
                   'offset', a.\"offset\" + 1, 'revid', a.revid + 1000000, 'logid', NULL))).*
           FROM view.activity a WHERE a.revid IS NOT NULL ORDER BY a.revid DESC LIMIT 1",
    )
    .await;
    let (seen, ended) = until(&mut feed, "event: change").await;
    assert!(ended, "the stream went on: {seen}");
    let (seen, ended) = until(&mut export, "</mediawiki>").await;
    assert!(ended, "the export came to its end, {} bytes", seen.len());
    drop(app);
}

/// 0103 A2; 0013 A133: a backup is the log, so one is made whatever state the views are in,
/// sealed to the key set in force; and what is restored from it is whole, and served.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_made_meanwhile_restores_to_an_instance_that_is_served() {
    use triplespace_cli::{backup_key, restore};
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice, token, _anon, _) = hidden_page("rebuildbackup").await;
    let holder = scatter_integrity::backup_key::SecretKey::generate();
    let r = alice
        .rest(
            "PUT",
            "/backup-keys",
            Some(json!({"keys": [holder.public().to_text()], "token": token})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    stop_before_the_hidings(&database).await;
    // The settings too, as where it stopped before them.
    direct(&database)
        .await
        .batch_execute("DELETE FROM view.registry")
        .await
        .unwrap();

    let dir = std::env::temp_dir().join(format!("tsrebuildbackup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bundle = dir.join("backup");
    log_bundle::export(&log_bundle::Export {
        database: database.clone(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: false,
        blobs: None,
        blob_dir: None,
    })
    .await
    .expect("a sealed backup");
    let (key, share) = (dir.join("holder.key"), dir.join("holder.share"));
    std::fs::write(&key, holder.to_text()).unwrap();
    backup_key::run(backup_key::BackupKey::Unseal(backup_key::Unseal {
        sealed: restore::sealed_key_path(&bundle),
        key,
        out: share.clone(),
    }))
    .await
    .unwrap();
    let restored = fresh_database("tsmoderation_restored").await;
    restore::restore(&restore::Restore {
        database: restored.clone(),
        bundle,
        shares: vec![share],
        without_private: false,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    })
    .await
    .expect("the restore");
    assert!(!marked(&restored).await, "the backup's mark was carried");
    let served = with_site(&unlimited(&restored, app.config().farm.clone()));
    for path in [
        "/wiki/Project:Hidden",
        "/w/api.php?action=query&prop=revisions&titles=Project:Hidden&rvprop=content&rvslots=main&rvlimit=10&format=json",
    ] {
        let a = ask(&served, None, "GET", path).await;
        assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.body);
        assert!(a.body.contains("It says nothing."), "{path}: {}", a.body);
        assert!(!a.body.contains(SECRET), "{path}: {}", a.body);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The advisory lock the replay waits for at the page `Later` ([`Held`]).
const LATER: i64 = 42_420_013;

/// What stands in the way of a write and of a rebuild while a test puts them side by side.
struct Held {
    database: String,
    /// The connection that holds the locks: of the partition's row until
    /// [`Held::let_the_writes_go`], and [`LATER`] until [`Held::let_the_replay_go`].
    locks: tokio_postgres::Client,
}

impl Held {
    /// From here every write to the tenant's partition `name` waits as it appends, its unit
    /// of work open, and a replay waits before it writes the page `Project:Later`.
    async fn at(database: &str, name: &str) -> Self {
        let locks = direct(database).await;
        locks
            .batch_execute(&format!(
                "SELECT pg_advisory_lock({LATER});
                 CREATE FUNCTION view.wait_here() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN PERFORM pg_advisory_xact_lock({LATER}); RETURN NEW; END $$;
                 CREATE TRIGGER wait_here BEFORE INSERT ON view.page
                   FOR EACH ROW WHEN (NEW.title = 'Later') EXECUTE FUNCTION view.wait_here()"
            ))
            .await
            .expect("where the replay waits");
        // Apart: a `BEGIN` among other statements would hold the lock on the table, too.
        locks
            .batch_execute(&format!(
                "BEGIN;
                 SELECT 1 FROM log.partition WHERE tenant = '{TENANT}' AND name = '{name}'
                   FOR UPDATE"
            ))
            .await
            .expect("where the writes wait");
        Self {
            database: database.to_string(),
            locks,
        }
    }

    /// Waits until `n` connections wait for a lock, or `or` holds.
    async fn until_wait(&self, n: i64, or: impl AsyncFn() -> bool) {
        let db = direct(&self.database).await;
        let end = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let waiting: i64 = db
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity
                      WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waiting >= n || or().await {
                return;
            }
            assert!(
                std::time::Instant::now() < end,
                "{waiting} wait, and not {n}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn let_the_writes_go(&self) {
        self.locks.batch_execute("COMMIT").await.unwrap();
    }

    async fn let_the_replay_go(&self) {
        self.locks
            .batch_execute(&format!("SELECT pg_advisory_unlock({LATER})"))
            .await
            .unwrap();
    }
}

/// A rebuild, `batch` records to a unit of work, on a task of its own.
fn rebuilding(database: &str, batch: usize) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let database = database.to_string();
    tokio::spawn(async move {
        let farm = triplespace_cli::common::farm_at(&database).await?;
        rebuild_in(&database, &farm, batch).await.map(|_| ())
    })
}

/// 03 §6.1; 0013 A134: a rebuild waits for the units of work that were open before it, so
/// what they change is in the views it makes, whatever record of the change it replays
/// before. A unit of work asked for meanwhile is answered as one under the mark is, and
/// what only reads is served until the views are emptied. Before, a change of a group that
/// was open as the views were emptied committed beside the replay, which put back the
/// group's definition of before.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_was_open_as_a_rebuild_began_is_in_the_views_it_makes() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, mut anon) = moderated("rebuildopen").await;
    save(&mut alice, &token, "Project:Later", "A page.").await;
    let groups = ["team1", "team2", "team3"];
    let write = |permissions: Value, group: &'static str| {
        let mut c = Client {
            router: alice.router.clone(),
            cookie: alice.cookie.clone(),
        };
        let body = json!({"permissions": permissions, "token": token.clone()});
        async move { c.rest("PUT", &format!("/group/{group}"), Some(body)).await }
    };
    for group in groups {
        let r = write(json!(["delete", "protect"]), group).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }

    let held = Held::at(&database, "config").await;
    let changes = groups.map(|group| tokio::spawn(write(json!([]), group)));
    held.until_wait(3, async || false).await;
    let rebuild = rebuilding(&database, 1);
    held.until_wait(4, async || marked(&database).await).await;

    let emptied = marked(&database).await;
    if !emptied {
        let r = alice
            .rest(
                "PUT",
                "/group/team1",
                Some(json!({"permissions": ["block"], "token": token})),
            )
            .await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
        assert_eq!(r.headers[header::RETRY_AFTER], "30");
        let form = "application/x-www-form-urlencoded";
        let edit = format!(
            "action=edit&title=Project:Refused&text=x&token={}&format=json",
            enc(&token)
        );
        let r = alice
            .send("POST", "/w/api.php", Some(form), Some(edit), &[])
            .await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
        assert_eq!(r.body["error"]["code"], "ts-rebuilding", "{}", r.body);
        let r = anon
            .api("action=query&prop=info&titles=Project:Later")
            .await;
        assert!(r["query"]["pages"][0]["pageid"].is_u64(), "{r}");
    }

    held.let_the_writes_go().await;
    let mut answers = Vec::new();
    for change in changes {
        answers.push(change.await.unwrap());
    }
    held.let_the_replay_go().await;
    rebuild.await.unwrap().expect("the rebuild");
    for (group, answer) in groups.into_iter().zip(answers) {
        assert_eq!(answer.status, StatusCode::OK, "{group}: {}", answer.body);
        let r = alice.rest("GET", &format!("/group/{group}"), None).await;
        assert_eq!(
            r.body["group"]["permissions"],
            json!([]),
            "{group} was changed, answered 200, and is as it was before: {}",
            r.body
        );
    }
    assert!(
        !emptied,
        "the views were emptied under an open unit of work"
    );
    rebuilds_alike(&database).await;
}

/// 03 §6.1; 01 §5.3; 0013 A134: an erasure that was open as a rebuild began is done, is
/// answered as done, though addressing what it took is refused from then on, and what it
/// erased is in no view the rebuild makes. Before, the replay had read the record with its
/// text, and wrote it to the views after the erasure had looked for it there.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_that_was_open_as_a_rebuild_began_is_in_the_views_it_makes() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("rebuilderases").await;
    // Its first revision is where the replay waits: it has then read the text from the log,
    // and not written it.
    let revid = save(
        &mut alice,
        &token,
        "Project:Later",
        &format!("It says {SECRET} here."),
    )
    .await;
    let record = record_of(&mut alice, revid).await;
    save(&mut alice, &token, "Project:Later", "It says nothing.").await;
    common::held_first(&database, &[SECRET]).await;

    let held = Held::at(&database, "pages").await;
    let mut eraser = Client {
        router: alice.router.clone(),
        cookie: alice.cookie.clone(),
    };
    let body = json!({"reason": "privacy", "authority": "ticket:1", "token": token});
    let mut erasure =
        tokio::spawn(async move { super::erasure::erase(&mut eraser, record, body).await });
    held.until_wait(1, async || erasure.is_finished()).await;
    assert!(!erasure.is_finished(), "it waits for nothing");
    // In one unit of work, which waits at `Later`.
    let rebuild = rebuilding(&database, 500);
    held.until_wait(2, async || false).await;
    held.let_the_writes_go().await;
    // The erasure may wait for rows the replay has written, and then only that ends it.
    let answer = tokio::time::timeout(Duration::from_secs(3), &mut erasure).await;
    held.let_the_replay_go().await;
    let answer = match answer {
        Ok(answer) => answer.unwrap(),
        Err(_) => erasure.await.unwrap(),
    };
    rebuild.await.unwrap().expect("the rebuild");
    common::held_only(&database, &[SECRET], &[], "after the rebuild").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    rebuilds_alike(&database).await;
}

/// 03 §6.1; 0013 A134: an act that is in the log is answered as done, though a rebuild has
/// emptied the views as it committed and every step after the commit is refused. Before, an
/// erasure and a takedown were answered 500.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_in_the_log_is_answered_as_done() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, app, mut alice) =
        instance_mirroring("rebuildcommitted", None, vec!["internetdomains".into()]).await;
    grant(&app, "Alice", "suppress").await;
    let token = alice.csrf().await;
    let revid = save(&mut alice, &token, "Project:Erased", "It says something.").await;
    let record = record_of(&mut alice, revid).await;
    save(&mut alice, &token, "Project:Erased", "It says nothing.").await;
    let db = direct(&database).await;
    // The views are emptied under the mark as the act's own transaction commits.
    db.batch_execute(
        "CREATE FUNCTION log.emptied() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS
         $$ DECLARE name text; BEGIN
           INSERT INTO ops.rebuild DEFAULT VALUES ON CONFLICT DO NOTHING;
           FOR name IN SELECT tablename FROM pg_tables WHERE schemaname = 'view' LOOP
             EXECUTE format('DELETE FROM view.%I', name);
           END LOOP;
           RETURN NULL;
         END $$;
         CREATE CONSTRAINT TRIGGER emptied AFTER UPDATE ON log.partition
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION log.emptied()",
    )
    .await
    .unwrap();
    let edit = format!(
        "action=edit&title=Project:Written&text=x&token={}&format=json",
        enc(&token)
    );
    let form = "application/x-www-form-urlencoded";
    let erasure = json!({"reason": "privacy", "authority": "ticket:1", "token": token});
    let group = json!({"permissions": ["delete"], "token": token});
    let mut not_done = Vec::new();
    for (method, path, kind, body) in [
        ("POST", "/w/api.php".to_string(), form, edit),
        (
            "PUT",
            format!("{REST}/group/team"),
            "application/json",
            group.to_string(),
        ),
        (
            "POST",
            format!("{REST}/record/{}/{}/erase", record.0, record.1),
            "application/json",
            erasure.to_string(),
        ),
        (
            "POST",
            format!("{REST}/entity/XDQ21/mirror/erase"),
            "application/json",
            erasure.to_string(),
        ),
    ] {
        let heads = async || {
            db.query_one("SELECT sum(next_offset)::bigint FROM log.partition", &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
        };
        let before = heads().await;
        let r = alice.send(method, &path, Some(kind), Some(body), &[]).await;
        assert!(marked(&database).await, "{path} wrote nothing: {}", r.body);
        assert!(heads().await > before, "{path}");
        let done = r.status == StatusCode::OK
            && r.body["error"].is_null()
            && (method != "PUT" || r.body["group"]["permissions"] == json!(["delete"]));
        if !done {
            not_done.push(format!("{path}: {} {}", r.status, r.body));
        }
        rebuild(Rebuild {
            database: database.clone(),
            accept_lost: false,
            wait_for_reads: 0,
        })
        .await
        .expect("the rebuild");
    }
    assert!(not_done.is_empty(), "{not_done:#?}");
}

/// Appends the record of the group `name`'s definition that was written first once more, as
/// what writes to the log and is no unit of work does: a process of a version that knows
/// neither the mark nor the lock.
async fn define_as_first(database: &str, name: &str) {
    use scatter_log::store::Slot;
    use scatter_log_postgres::{check::Unchecked, ids, log};
    let mut db = direct(database).await;
    let r = db
        .query_one(
            "SELECT partition, \"offset\" FROM log.record
              WHERE key = 'group:' || $1 ORDER BY \"offset\" LIMIT 1",
            &[&name],
        )
        .await
        .expect("a definition");
    let partition = ids::partition_from_db(r.get(0));
    let offset = u64::try_from(r.get::<_, i64>(1)).unwrap();
    let tx = db.transaction().await.unwrap();
    let Slot::Record(record) = log::read(&tx, partition, offset).await.unwrap() else {
        panic!("compacted");
    };
    let h = record.header();
    let draft = scatter_log::store::Draft {
        appended_at: h.appended_at,
        payload_type: h.payload_type.clone(),
        key: h.key.clone(),
        revid: None,
        logid: None,
        page_id: None,
        body: record.body().clone(),
    };
    log::append(&tx, partition, draft, &Unchecked)
        .await
        .expect("the record");
    tx.commit().await.unwrap();
}

/// 03 §6.1; 0013 A134: the views are not called whole while one is behind the log. What was
/// written while the rebuild ran by something that does not wait for it is applied before
/// the mark is taken away, and where that cannot be brought to an end the rebuild fails and
/// the mark stays. Before, the mark was taken away with the record in no view.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_ends_only_where_nothing_is_behind_the_log() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("rebuildbehind").await;
    save(&mut alice, &token, "Project:Later", "A page.").await;
    for permissions in [json!(["delete"]), json!(["protect"])] {
        let body = json!({"permissions": permissions, "token": token});
        let r = alice.rest("PUT", "/group/team", Some(body)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }
    let held = Held::at(&database, "config").await;
    held.let_the_writes_go().await;
    let rebuild = rebuilding(&database, 1);
    held.until_wait(1, async || false).await;
    assert!(marked(&database).await);
    define_as_first(&database, "team").await;
    held.let_the_replay_go().await;
    rebuild.await.unwrap().expect("the rebuild");
    let r = alice.rest("GET", "/group/team", None).await;
    assert_eq!(
        r.body["group"]["permissions"],
        json!(["delete"]),
        "written last, and seen: {}",
        r.body
    );

    // Something that goes on writing: each time the caches are dropped, which is last, one
    // more record is there that a view has not applied.
    let db = direct(&database).await;
    db.batch_execute(
        "CREATE FUNCTION view.one_more() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN
           UPDATE ops.projection_state SET applied_offset = applied_offset - 1
            WHERE projection = 'page' AND partition =
                  (SELECT partition FROM log.partition WHERE tenant = 'lbwiki' AND name = 'pages');
           RETURN NULL;
         END $$;
         CREATE TRIGGER one_more AFTER INSERT OR UPDATE ON ops.cache_epoch
           FOR EACH ROW EXECUTE FUNCTION view.one_more()",
    )
    .await
    .unwrap();
    let e = triplespace_cli::status::rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect_err("called whole, and one view behind");
    let said = format!("{e:#}");
    for part in ["Behind the log", "tenant `lbwiki`: `pages`", "503", RUN] {
        assert!(said.contains(part), "`{part}` in: {said}");
    }
    assert!(marked(&database).await);
    db.batch_execute("DROP TRIGGER one_more ON ops.cache_epoch")
        .await
        .unwrap();
    triplespace_cli::status::rebuild(Rebuild {
        database: database.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect("the cause, fixed");
    assert!(!marked(&database).await);
}

/// A backup of the database without its `private`, for a restore to read.
async fn backup(database: &str, dir: &std::path::Path) -> std::path::PathBuf {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let bundle = dir.join("backup");
    log_bundle::export(&log_bundle::Export {
        database: database.to_string(),
        scope: log_bundle::Scope::Backup,
        tenant: None,
        out: bundle.clone(),
        without_private: true,
        blobs: None,
        blob_dir: None,
    })
    .await
    .expect("a backup");
    bundle
}

/// Restores `bundle` into `database`, and runs `sql` there when its migrations are done and
/// the log is loaded, before its rebuild empties the views.
///
/// The restore is held there, and not only watched: `sql` beside its migrations would change
/// the rows of `pg_class` that their `GRANT … ON ALL TABLES` changes, which takes no lock on
/// the tables, and the later of the two, this or the restore, then fails with "tuple
/// concurrently updated".
async fn restoring(database: &str, bundle: std::path::PathBuf, sql: &str) -> anyhow::Result<()> {
    use triplespace_db::rebuild::LOCK;
    let restore = triplespace_cli::restore::Restore {
        database: database.to_string(),
        bundle,
        shares: vec![],
        without_private: true,
        blob_dir: None,
        without_blobs: false,
        accept_lost: false,
    };
    // The share of a unit of work that is open, which the rebuild waits for.
    let db = direct(database).await;
    db.batch_execute(&format!(
        "BEGIN; SELECT pg_advisory_xact_lock_shared({LOCK})"
    ))
    .await
    .unwrap();
    let task = tokio::spawn(async move { triplespace_cli::restore::restore(&restore).await });
    while !db
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
              WHERE locktype = 'advisory' AND NOT granted AND objsubid = 1
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                AND (classid::bigint << 32) | objid::bigint = $1)",
            &[&LOCK],
        )
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(!task.is_finished(), "ended before its rebuild began");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    db.batch_execute(sql).await.unwrap();
    db.batch_execute("COMMIT").await.unwrap();
    task.await.unwrap().map(|_| ())
}

/// 03 §6.1; 0103 §4; 0013 A134: the mark of a restore is the restore's, from before it loads
/// the log to its last step. What a restore that stopped has left is half an instance, so
/// nothing serves it, a rebuild refuses it, and what is said is to restore again. Before,
/// the operator was told to run `triplespace rebuild`, which took the mark away.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_stopped_is_made_again_and_not_rebuilt() {
    if admin_config().is_none() {
        eprintln!("TRIPLESPACE_TEST_DATABASE_URL is not set; skipping");
        return;
    }
    let (database, _app, mut alice, token, _anon) = moderated("rebuildrestore").await;
    save(&mut alice, &token, "Project:Stops", "The page.").await;
    let dir = std::env::temp_dir().join(format!("tsrebuildrestore-{}", std::process::id()));
    let bundle = backup(&database, &dir).await;

    // One that comes to its end: marked at every step that writes what the backup holds.
    let whole = fresh_database("tsmoderation_restoredwhole").await;
    restoring(
        &whole,
        bundle.clone(),
        "CREATE TABLE public.seen (marks bigint);
         CREATE FUNCTION public.see() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN
           INSERT INTO public.seen SELECT count(*) FROM ops.rebuild;
           RETURN NULL;
         END $$;
         CREATE TRIGGER see AFTER INSERT OR UPDATE ON ops.visibility_epoch
           FOR EACH STATEMENT EXECUTE FUNCTION public.see()",
    )
    .await
    .expect("the restore");
    let seen = direct(&whole)
        .await
        .query_one("SELECT count(*), min(marks) FROM public.seen", &[])
        .await
        .unwrap();
    assert!(seen.get::<_, i64>(0) > 0, "no step was seen");
    assert_eq!(
        seen.get::<_, Option<i64>>(1),
        Some(1),
        "served before its last step"
    );
    assert!(!marked(&whole).await, "it came to its end");

    // One that stops in its own rebuild.
    let half = fresh_database("tsmoderation_restoredhalf").await;
    let e = restoring(
        &half,
        bundle,
        "ALTER TABLE view.page ADD CONSTRAINT stops CHECK (title <> 'Stops') NOT VALID",
    )
    .await
    .expect_err("the replay stops");
    let said = format!("{e:#}");
    assert!(
        said.contains("restore again into an empty database"),
        "{said}"
    );
    direct(&half)
        .await
        .batch_execute("ALTER TABLE view.page DROP CONSTRAINT stops")
        .await
        .unwrap();
    let e = rebuild(Rebuild {
        database: half.clone(),
        accept_lost: false,
        wait_for_reads: 0,
    })
    .await
    .expect_err("a rebuild took half a restore for an instance");
    let connected = triplespace_cli::common::connect(&half)
        .await
        .expect_err("a command read it");
    let unit =
        triplespace_projections::PgBackend::new(triplespace_db::pool::pool(&half, 1).unwrap());
    let refused = scatter_projection::Backend::begin(&unit)
        .await
        .expect_err("a unit of work was opened");
    let emptied = scatter_projection::Backend::begin_rebuild(&unit)
        .await
        .expect_err("another rebuild took the mark over");
    for said in [
        format!("{e:#}"),
        format!("{connected:#}"),
        refused.to_string(),
        emptied.to_string(),
    ] {
        assert!(
            said.contains("triplespace restore") && said.contains("empty database"),
            "{said}"
        );
        assert!(!said.contains(RUN), "{said}");
    }
    assert!(marked(&half).await);
    triplespace_cli::status::status(Target {
        database: half.clone(),
    })
    .await
    .expect("status reads the log");
    let _ = std::fs::remove_dir_all(&dir);
}
